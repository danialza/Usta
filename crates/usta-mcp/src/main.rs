//! Usta MCP stdio server.
//!
//! Exposes the workspace event bus to MCP-capable CLI agents (Claude Code,
//! etc.) so CLI panes share the same orchestration as native panes. Speaks
//! newline-delimited JSON-RPC 2.0 on stdio and proxies to the daemon over the
//! gRPC Unix socket.
//!
//! Context from env (set by Usta when it launches a CLI pane):
//!   USTA_SOCKET        UDS path of ustad
//!   USTA_WORKSPACE_ID  workspace this agent belongs to
//!   USTA_ROLE          this agent's role name (used as event from_role)
//!
//! Tools:
//!   publish_event(topic, summary)              announce a handoff
//!   list_events(topics?, limit?)               read recent team activity
//!   wait_for_event(topics, timeout_seconds?)   block until a matching event

use usta_proto::v1::{
    usta_client::UstaClient, Event, ListEventsRequest, PublishEventRequest,
};
use serde_json::{json, Value};
use std::io::Write as _;
use std::path::PathBuf;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::UnixStream;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

const PROTOCOL_VERSION: &str = "2024-11-05";

fn socket_path() -> PathBuf {
    if let Ok(s) = std::env::var("USTA_SOCKET") {
        if !s.is_empty() { return PathBuf::from(s); }
    }
    let tmp = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(tmp).join("usta.sock")
}

async fn connect() -> anyhow::Result<UstaClient<Channel>> {
    let socket = socket_path();
    let channel = Endpoint::try_from("http://[::]:50051")?
        .connect_with_connector(service_fn(move |_: Uri| {
            let p = socket.clone();
            async move {
                let s = UnixStream::connect(p).await?;
                Ok::<_, std::io::Error>(hyper_util::rt::TokioIo::new(s))
            }
        }))
        .await?;
    Ok(UstaClient::new(channel))
}

fn tool_defs() -> Value {
    json!([
        {
            "name": "publish_event",
            // Truthful hints, so a sandboxed Codex doesn't stop to ask about
            // each message to the team.
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false },
            "description": "Announce a handoff to the team. Other agents subscribed to the topic will see it (and may auto-react).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "topic": { "type": "string", "description": "dotted topic e.g. api.added, tests.needed" },
                    "summary": { "type": "string", "description": "one-line summary of what you did" }
                },
                "required": ["topic", "summary"]
            }
        },
        {
            "name": "list_events",
            "annotations": { "readOnlyHint": true, "openWorldHint": false },
            "description": "List recent team activity (handoff events) for this workspace.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "topics": { "type": "array", "items": { "type": "string" }, "description": "filter to these topics (optional)" },
                    "limit": { "type": "integer", "description": "max events (default 20)" }
                }
            }
        },
        {
            "name": "wait_for_event",
            "annotations": { "readOnlyHint": true, "openWorldHint": false },
            "description": "Block until a team event matching one of the given topics arrives, or timeout. One from the last 10 minutes that you have not been given yet counts. Use this to wait for upstream work (e.g. QA waits for tests.needed).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "topics": { "type": "array", "items": { "type": "string" } },
                    "timeout_seconds": { "type": "integer", "description": "default 120" }
                },
                "required": ["topics"]
            }
        }
    ])
}

/// Events `wait_for_event` has handed to this agent. One process serves one
/// agent, for as long as its session lasts.
static TOLD: std::sync::Mutex<Vec<i64>> = std::sync::Mutex::new(Vec::new());

/// An event that came just before the agent began to wait is what it waits for.
const JUST_NOW_MS: i64 = 10 * 60_000;

/// The oldest recent event (they come newest first) from a teammate that this
/// agent has not been told of.
fn next_event(events: &[Event], role: &str, told: &[i64], now_ms: i64) -> Option<usize> {
    events.iter().rposition(|e| {
        e.from_role != role && !told.contains(&e.id) && now_ms - e.created_unix_ms <= JUST_NOW_MS
    })
}

async fn call_tool(name: &str, args: &Value) -> anyhow::Result<String> {
    let ws = std::env::var("USTA_WORKSPACE_ID").unwrap_or_default();
    let role = std::env::var("USTA_ROLE").unwrap_or_else(|_| "cli".into());
    if ws.is_empty() {
        return Ok("error: USTA_WORKSPACE_ID not set (no workspace context)".into());
    }
    let mut client = connect().await?;

    match name {
        "publish_event" => {
            let topic = args["topic"].as_str().unwrap_or_default().to_string();
            let summary = args["summary"].as_str().unwrap_or_default().to_string();
            if topic.is_empty() { return Ok("error: topic required".into()); }
            client.publish_event(PublishEventRequest {
                workspace_id: ws, from_role: role, topic: topic.clone(), summary,
            }).await?;
            Ok(format!("published event '{topic}'"))
        }
        "list_events" => {
            let topics = args["topics"].as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let limit = args["limit"].as_i64().unwrap_or(20) as i32;
            let r = client.list_events(ListEventsRequest {
                workspace_id: ws, topics, after_id: 0, limit,
            }).await?.into_inner();
            if r.items.is_empty() { return Ok("(no events)".into()); }
            let mut out = String::new();
            for e in r.items {
                out.push_str(&format!("#{} @{} [{}]: {}\n", e.id, e.from_role, e.topic, e.summary));
            }
            Ok(out)
        }
        "wait_for_event" => {
            let topics: Vec<String> = args["topics"].as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                .unwrap_or_default();
            if topics.is_empty() { return Ok("error: topics required".into()); }
            let timeout = args["timeout_seconds"].as_i64().unwrap_or(120).max(1);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout as u64);
            loop {
                let r = client.list_events(ListEventsRequest {
                    workspace_id: ws.clone(), topics: topics.clone(), after_id: 0, limit: 20,
                }).await?.into_inner();
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as i64;
                let next = {
                    let mut told = TOLD.lock().unwrap();
                    let i = next_event(&r.items, &role, &told, now);
                    i.map(|i| { told.push(r.items[i].id); &r.items[i] })
                };
                if let Some(e) = next {
                    return Ok(format!("event #{} @{} [{}]: {}", e.id, e.from_role, e.topic, e.summary));
                }
                if std::time::Instant::now() >= deadline {
                    return Ok("timeout: no matching event".into());
                }
                tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
            }
        }
        other => Ok(format!("error: unknown tool '{other}'")),
    }
}

fn send(resp: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", serde_json::to_string(resp).unwrap_or_default());
    let _ = out.flush();
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();

    while let Ok(Some(line)) = lines.next_line().await {
        let line = line.trim();
        if line.is_empty() { continue; }
        let msg: Value = match serde_json::from_str(line) { Ok(v) => v, Err(_) => continue };
        let id = msg.get("id").cloned();
        let method = msg["method"].as_str().unwrap_or("");

        // Notifications (no id) — no response.
        if id.is_none() { continue; }
        let id = id.unwrap();

        match method {
            "initialize" => {
                send(&json!({
                    "jsonrpc": "2.0", "id": id,
                    "result": {
                        "protocolVersion": PROTOCOL_VERSION,
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "usta", "version": env!("CARGO_PKG_VERSION") }
                    }
                }));
            }
            "tools/list" => {
                send(&json!({ "jsonrpc": "2.0", "id": id, "result": { "tools": tool_defs() } }));
            }
            "tools/call" => {
                let params = &msg["params"];
                let name = params["name"].as_str().unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                let text = match call_tool(name, &args).await {
                    Ok(t) => t,
                    Err(e) => format!("error: {e}"),
                };
                send(&json!({
                    "jsonrpc": "2.0", "id": id,
                    "result": { "content": [{ "type": "text", "text": text }] }
                }));
            }
            "ping" => {
                send(&json!({ "jsonrpc": "2.0", "id": id, "result": {} }));
            }
            _ => {
                send(&json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": { "code": -32601, "message": format!("method not found: {method}") }
                }));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_finds_what_came_just_before() {
        let ev = |id, role: &str, at| Event { id, from_role: role.into(), created_unix_ms: at, ..Default::default() };
        let now = 10_000_000;
        let events = [ev(5, "qa", now), ev(4, "backend", now - 1_000), ev(3, "backend", now - 60_000), ev(2, "backend", now - JUST_NOW_MS - 1)];
        let next = |told: &[i64]| next_event(&events, "qa", told, now).map(|i| events[i].id);
        assert_eq!(next(&[]), Some(3), "not the old one, and in order");
        assert_eq!(next(&[3]), Some(4));
        assert_eq!(next(&[3, 4]), None, "its own news is no news");
    }
}

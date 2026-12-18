//! Claude through the user's own Claude Code, so a Claude plan is enough and
//! no API key is needed. One `claude -p` per answer, with everything that
//! makes it an agent turned off: no tools, no settings, hooks or MCP servers,
//! and nothing kept on disk.

use crate::{models, ChatDelta, ChatRequest, ChatStream, ContentPart, Provider};
use async_stream::try_stream;
use async_trait::async_trait;
use serde_json::json;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

pub const NAME: &str = "claude-code";
const TIMEOUT: Duration = Duration::from_secs(15 * 60);

#[derive(Default)]
pub struct ClaudeCodeProvider {
    /// Set in tests; otherwise looked up each time, as it may be installed
    /// while the daemon runs.
    bin: Option<PathBuf>,
}

impl ClaudeCodeProvider {
    fn bin(&self) -> Option<PathBuf> {
        if self.bin.is_some() { return self.bin.clone(); }
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let path = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&path)
            .chain([home.join(".local/bin"), home.join(".claude/local"), "/opt/homebrew/bin".into(), "/usr/local/bin".into()])
            .map(|d| d.join("claude"))
            .find(|p| p.is_file())
    }
}

fn blocks(req: &ChatRequest) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    let many = req.messages.len() > 1;
    for m in &req.messages {
        // It takes one user message: earlier turns go in as text.
        if many { out.push(json!({ "type": "text", "text": format!("[{}]", m.role) })); }
        for p in &m.parts {
            let media = |kind: &str, mime: &str, data: &[u8]| json!({
                "type": kind,
                "source": { "type": "base64", "media_type": mime, "data": crate::anthropic::b64_public(data) }
            });
            out.push(match p {
                ContentPart::Text(t) if t.is_empty() => continue,
                ContentPart::Text(t) => json!({ "type": "text", "text": t }),
                ContentPart::Image { mime, data } => media("image", mime, data),
                ContentPart::Document { mime, data, .. } => media("document", mime, data),
            });
        }
    }
    out
}

#[async_trait]
impl Provider for ClaudeCodeProvider {
    fn name(&self) -> &'static str { NAME }

    fn default_models(&self) -> Vec<String> { models::offered("anthropic") }

    async fn available(&self) -> bool { self.bin().is_some() }

    async fn chat(&self, mut req: ChatRequest) -> anyhow::Result<ChatStream> {
        req.model = crate::models::current(&req.model);
        let bin = self.bin().ok_or_else(|| anyhow::anyhow!(
            "Claude Code isn't installed. Get it from claude.com/claude-code, or add an Anthropic API key in Settings."
        ))?;
        let mut child = tokio::process::Command::new(bin)
            .args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"])
            .args(["--tools", "", "--setting-sources", "", "--strict-mcp-config"])
            .args(["--no-session-persistence", "--disable-slash-commands"])
            .args(["--model", &req.model, "--system-prompt", req.system.as_deref().unwrap_or("")])
            // With a key it would bill the API, not the plan. The others mark
            // a Claude Code this daemon may itself have been started from.
            .env_remove("ANTHROPIC_API_KEY").env_remove("ANTHROPIC_AUTH_TOKEN")
            .env_remove("CLAUDECODE").env_remove("CLAUDE_CODE_ENTRYPOINT")
            .current_dir(std::env::temp_dir())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let input = json!({ "type": "user", "message": { "role": "user", "content": blocks(&req) } }).to_string();
        let mut stdin = child.stdin.take().expect("piped");
        tokio::spawn(async move {
            let _ = stdin.write_all(input.as_bytes()).await;
            let _ = stdin.write_all(b"\n").await;
        });
        let mut stderr = child.stderr.take().expect("piped");
        let errors = tokio::spawn(async move {
            let mut s = Vec::new();
            let _ = stderr.read_to_end(&mut s).await;
            String::from_utf8_lossy(&s).trim().to_string()
        });
        let mut lines = BufReader::new(child.stdout.take().expect("piped")).lines();

        Ok(Box::pin(try_stream! {
            let deadline = tokio::time::Instant::now() + TIMEOUT;
            let mut answer = None;
            loop {
                let line = tokio::time::timeout_at(deadline, lines.next_line()).await
                    .map_err(|_| anyhow::anyhow!("Claude Code took too long to answer."))??;
                let Some(line) = line else { break };
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
                if v["type"] == "result" { answer = Some(v); break; }
            }
            let Some(v) = answer else {
                let why = errors.await.unwrap_or_default();
                Err(anyhow::anyhow!("Claude Code gave no answer. {why}"))?;
                return;
            };
            let text = v["result"].as_str().unwrap_or("").to_string();
            if v["is_error"] != false || text.is_empty() {
                // Not signed in, or the plan's limit is reached: its own words
                // say which.
                let why = if text.is_empty() { v["subtype"].as_str().unwrap_or("no text").to_string() } else { text.clone() };
                Err(anyhow::anyhow!("Claude Code: {why}"))?;
            }
            yield ChatDelta::Text(text);
            yield ChatDelta::Done { stop_reason: v["stop_reason"].as_str().unwrap_or("end_turn").into() };
            drop(child);
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ChatMessage;
    use futures::StreamExt;
    use std::os::unix::fs::PermissionsExt;

    /// Stands in for `claude`: notes its arguments and input, prints `out`.
    fn fake(out: &str) -> (PathBuf, ClaudeCodeProvider) {
        let d = std::env::temp_dir().join(format!("usta-claude-{:?}-{}", std::thread::current().id(), std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("out"), out).unwrap();
        let bin = d.join("claude");
        let dir = d.display();
        std::fs::write(&bin, format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{dir}/args'\necho \"key=$ANTHROPIC_API_KEY\" >> '{dir}/args'\ncat > '{dir}/in'\necho oops >&2\ncat '{dir}/out'\n"
        )).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        (d, ClaudeCodeProvider { bin: Some(bin) })
    }

    async fn ask(p: &ClaudeCodeProvider) -> anyhow::Result<String> {
        let req = ChatRequest {
            model: "claude-sonnet-5-5".into(), system: Some("plan 'it'".into()), max_tokens: None,
            messages: vec![ChatMessage { role: "user".into(), parts: vec![
                ContentPart::Text("a shop".into()), ContentPart::Image { mime: "image/png".into(), data: vec![1, 2, 3] },
            ]}],
        };
        let mut s = p.chat(req).await?;
        let mut out = String::new();
        while let Some(d) = s.next().await {
            if let ChatDelta::Text(t) = d? { out.push_str(&t); }
        }
        Ok(out)
    }

    #[tokio::test]
    async fn asks_the_plan_and_reads_the_answer() {
        let (d, p) = fake("not json\n{\"type\":\"system\"}\n{\"type\":\"result\",\"is_error\":false,\"result\":\"{}\"}\n");
        assert_eq!(ask(&p).await.unwrap(), "{}");
        let args = std::fs::read_to_string(d.join("args")).unwrap();
        assert!(args.contains("--no-session-persistence") && args.contains("plan 'it'") && args.contains("claude-sonnet-5-5"));
        assert!(args.ends_with("key=\n"), "an API key would be billed");
        let sent: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(d.join("in")).unwrap()).unwrap();
        assert_eq!(sent["message"]["content"][0]["text"], "a shop");
        assert_eq!(sent["message"]["content"][1]["source"]["data"], "AQID");
    }

    #[tokio::test]
    async fn passes_on_why_it_failed() {
        let (_, p) = fake("{\"type\":\"result\",\"is_error\":true,\"result\":\"Not logged in · Please run /login\"}\n");
        assert!(ask(&p).await.unwrap_err().to_string().contains("Please run /login"));
        let (_, p) = fake("");
        assert!(ask(&p).await.unwrap_err().to_string().contains("oops"));
    }
}

mod attachments;
mod completion;
mod costs;
mod merge;
mod toolexec;
mod trust;
mod worktree;

use anyhow::Context;
use usta_core::{
    db::{Db, TerminalRow, WorkspaceRow},
    default_data_dir, default_socket_path,
    pty::{PtyManager, TerminalSpec},
    tools::ToolRegistry,
};
use usta_proto::v1::{
    usta_server::{Usta, UstaServer},
    AnalyzeRequest, ApplyTeamRequest, ApplyTeamResponse, ChatRequest as PbChatReq, ChatToken,
    AddRoleRequest, AddRoleResponse, DeleteRoleRequest,
    CloseTerminalRequest, CloseWorkspaceRequest, CreateTerminalRequest, Empty, Event as PbEvent, EventList,
    GetHistoryRequest, HistoryList, HistoryMessage,
    IndexProgress as PbIndexProgress, IndexRequest, ListEventsRequest, ListRolesRequest,
    ListTerminalsRequest, ListToolsRequest, OpenWorkspaceRequest, PingRequest, PingResponse,
    ProjectProposal as PbProjectProposal, ProposeProjectRequest, ProposedRole as PbProposedRole,
    GrillQuestionsRequest, GrillQuestionsResponse, GrillQuestion as PbGrillQuestion,
    RefineProposalRequest,
    ExportTeamRequest, ExportTeamResponse, ImportTeamRequest, ImportTeamResponse,
    MergeRoleBranchRequest, MergeRoleBranchResponse,
    ReviewTeamRequest, TeamReview, TeamReviewItem,
    GetCostsRequest, CostReport, RoleCost,
    ApproveToolRequest, ProviderInfo, ProviderList, PtyClientMsg, PublishEventRequest,
    RegenerateKickoffRequest, RegenerateKickoffResponse,
    OrchestrateFeatureRequest, OrchestrateFeatureResponse, AffectedRole as PbAffectedRole,
    OrchestrateIssueRequest,
    RateLimitInfo,
    PtyServerMsg, Role as PbRole, RoleChatRequest, RoleList, ScaffoldProjectRequest,
    ScaffoldProjectResponse,
    SearchHit as PbSearchHit, SearchRequest, SearchResults, StackTag as PbStackTag,
    TeamChatEvent, TeamChatRequest, Terminal as PbTerminal, TerminalList, Tool as PbTool,
    ToolList, Workspace, WorkspaceAnalysis as PbAnalysis, WorkspaceList,
};
use usta_roles::{Role as RoleDef, RoleLibrary};
use usta_providers::{AgentDelta, ChatDelta, ChatMessage, ChatRequest, ProviderRegistry};
use usta_index::{Embedder, EmbedderConfig, Indexer};
use tokio::sync::OnceCell;
use clap::Parser;
use futures::StreamExt;
use std::{path::PathBuf, pin::Pin, sync::Arc};
use tokio::net::UnixListener;
use tokio::signal::unix::{signal, SignalKind};
use tokio_stream::wrappers::UnixListenerStream;
use tonic::{transport::Server, Request, Response, Status, Streaming};
use tracing::{error, info, warn};

#[derive(Parser, Debug)]
#[command(name = "ustad", version, about = "Usta daemon")]
struct Args {
    #[arg(long)]
    socket: Option<PathBuf>,
    /// Override data dir (DB lives here).
    #[arg(long)]
    data_dir: Option<PathBuf>,
}

struct UstaSvc {
    db: Arc<Db>,
    pty: Arc<PtyManager>,
    providers: Arc<ProviderRegistry>,
    embedder: Arc<OnceCell<Arc<Embedder>>>,
    roles: Arc<RoleLibrary>,
    tools: Arc<ToolRegistry>,
    approvals: Arc<tokio::sync::Mutex<std::collections::HashMap<String, tokio::sync::oneshot::Sender<bool>>>>,
    socket_path: String,
    /// When this daemon process started (unix ms). Reported in Ping so the
    /// app can detect + restart a stale daemon after a rebuild.
    started_unix_ms: i64,
}

impl UstaSvc {
    /// Build a RoleLibrary view that includes builtin/user roles plus any
    /// workspace-scoped roles found under <ws>/.usta/roles/ when a
    /// workspace_id is provided.
    async fn effective_roles(&self, workspace_id: &str) -> Result<RoleLibrary, Status> {
        if workspace_id.is_empty() {
            return Ok((*self.roles).clone());
        }
        let db = self.db.clone();
        let ws_id = workspace_id.to_string();
        let workspaces = tokio::task::spawn_blocking(move || db.list_workspaces())
            .await
            .unwrap()
            .map_err(|e| Status::internal(e.to_string()))?;
        let ws = workspaces
            .into_iter()
            .find(|w| w.id == ws_id)
            .ok_or_else(|| Status::not_found(format!("workspace '{workspace_id}' not found")))?;
        Ok(self.roles.with_workspace(std::path::Path::new(&ws.path)))
    }

    fn bus(&self) -> Bus {
        Bus { db: self.db.clone(), roles: self.roles.clone(), providers: self.providers.clone() }
    }

    /// Close a project's terminals whose role matches, and end what runs there.
    async fn close_terminals_of(&self, ws_id: &str, which: impl Fn(&str) -> bool) {
        let rows = self.db.list_terminals(Some(ws_id)).unwrap_or_default();
        let ids: Vec<String> = rows.into_iter()
            .filter(|t| t.closed_unix_ms.is_none() && !t.role.is_empty() && which(&t.role))
            .map(|t| t.id)
            .collect();
        self.pty.close(&ids).await;
        for id in &ids { let _ = self.db.close_terminal(id, now_ms()); }
    }

    /// The Claude Code session a role's new terminal should run: its last one
    /// in the same folder if that can still be resumed, else a new one.
    async fn claude_session(&self, ws_id: &str, role: &str, cwd: &str, command: &str) -> Session {
        let picks_itself = command.split_whitespace().any(|w| {
            let flag = w.split('=').next().unwrap_or(w);
            matches!(flag, "-c" | "--continue" | "-r" | "--resume" | "--session-id")
        });
        if picks_itself { return Session::None; }
        for t in self.db.list_terminals(Some(ws_id)).unwrap_or_default() {
            if t.role != role || t.cwd != cwd || t.session_id.is_empty() { continue; }
            let running = self.pty.get(&t.id).await.is_some_and(|p| !p.is_closed());
            let saved = costs::claude_session_file(cwd, &t.session_id).is_some_and(|p| p.exists());
            if saved && !running { return Session::Resume(t.session_id); }
            break;
        }
        Session::New(uuid::Uuid::new_v4().to_string())
    }

    async fn embedder(&self) -> Result<Arc<Embedder>, Status> {
        self.embedder
            .get_or_try_init(|| async {
                tokio::task::spawn_blocking(|| {
                    Embedder::load(EmbedderConfig::default()).map(Arc::new)
                })
                .await
                .map_err(|e| anyhow::anyhow!("join: {e}"))?
            })
            .await
            .map(Arc::clone)
            .map_err(|e| Status::internal(format!("embedder init: {e}")))
    }
}

type TokenStream = Pin<Box<dyn futures::Stream<Item = Result<ChatToken, Status>> + Send>>;
type PtyStream = Pin<Box<dyn futures::Stream<Item = Result<PtyServerMsg, Status>> + Send>>;
type IndexStream = Pin<Box<dyn futures::Stream<Item = Result<PbIndexProgress, Status>> + Send>>;
type TeamStream = Pin<Box<dyn futures::Stream<Item = Result<TeamChatEvent, Status>> + Send>>;

/// Extract `@role` mentions (ASCII letters / digits / `-` / `_`).
fn parse_mentions(msg: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = msg.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'-' || bytes[end] == b'_')
            {
                end += 1;
            }
            if end > start {
                let name = std::str::from_utf8(&bytes[start..end]).unwrap_or("").to_string();
                if !name.is_empty() && !out.contains(&name) {
                    out.push(name);
                }
            }
            i = end.max(i + 1);
        } else {
            i += 1;
        }
    }
    out
}

/// What publishing an event needs.
#[derive(Clone)]
struct Bus {
    db: Arc<Db>,
    roles: Arc<RoleLibrary>,
    providers: Arc<ProviderRegistry>,
}

impl Bus {
    /// Put an event on the project's bus and set off what follows from it:
    /// the role's work is saved and handed to the roles that build on it, and
    /// a reported problem gets a plan.
    async fn announce(&self, ws_id: &str, from: &str, topic: &str, summary: &str) -> anyhow::Result<PbEvent> {
        let now = now_ms();
        let bus = self.clone();
        let (ws, role, about, text) = (ws_id.to_string(), from.to_string(), topic.to_string(), summary.to_string());
        let (event, root, lib) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let root = bus.db.list_workspaces()?.into_iter()
                .find(|w| w.id == ws).map(|w| PathBuf::from(w.path));
            let lib = match &root {
                Some(root) => bus.roles.with_workspace(root),
                None => (*bus.roles).clone(),
            };
            let mut files = Vec::new();
            if let Some(root) = &root {
                let open: Vec<TerminalRow> = bus.db.list_terminals(Some(&ws))?.into_iter()
                    .filter(|t| t.closed_unix_ms.is_none()).collect();
                let mine = open.iter().find(|t| t.role == role);
                let dir = mine.map_or(root.clone(), |t| PathBuf::from(&t.cwd));
                files = worktree::changed_files(&dir, mine.map_or(now - 5 * 60_000, |t| t.created_unix_ms));
                if dir == worktree::dir(root, &role) {
                    worktree::save(&dir, &role, &about);
                    // Before anyone hears of it. An agent in the middle of
                    // something is left alone; its brief says how to catch up.
                    for next in lib.iter().filter(|r| r.name != role && subscribes(r, &about)) {
                        let copy = worktree::dir(root, &next.name);
                        let busy = open.iter().filter(|t| t.role == next.name).any(|t| {
                            bus.db.last_term_log_ms(&t.id).ok().flatten().is_some_and(|last| now - last < 8_000)
                        });
                        if copy.join(".git").exists() && !busy {
                            worktree::bring_in(root, &copy, std::slice::from_ref(&role));
                        }
                    }
                }
            }
            let id = bus.db.insert_event(&ws, &role, &about, &text, now, &files)?;
            let event = PbEvent {
                id, workspace_id: ws, from_role: role, topic: about, summary: text,
                created_unix_ms: now, files_changed: files,
            };
            Ok((event, root, lib))
        }).await??;
        if !ws_id.is_empty() {
            dispatch_event(
                self.db.clone(), self.providers.clone(), lib.clone(), ws_id.into(), root,
                from.into(), topic.into(), summary.into(),
            );
            if completion::is_problem(topic) {
                spawn_auto_orchestrate_issue(
                    self.db.clone(), self.providers.clone(), lib, ws_id.into(),
                    from.into(), topic.into(), summary.into(),
                );
            }
        }
        Ok(event)
    }
}

fn subscribes(role: &RoleDef, topic: &str) -> bool {
    role.handoff_topics.subscribes.iter().any(|t| t.eq_ignore_ascii_case(topic))
}

/// The roles whose work this role builds on.
fn upstream_of(lib: &RoleLibrary, role: &RoleDef) -> Vec<String> {
    lib.iter()
        .filter(|r| r.name != role.name && r.handoff_topics.publishes.iter().any(|t| subscribes(role, t)))
        .map(|r| r.name.clone())
        .collect()
}

/// Every 10s, look for roles whose agent finished without calling
/// `publish_event`, and announce it for them. What counts as finished is
/// decided in `completion`.
fn spawn_idle_watcher(bus: Bus) {
    const TAIL_BYTES: usize = 64 * 1024;
    tokio::spawn(async move {
        let mut seen = Watched::new();
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            let b = bus.clone();
            let mut state = std::mem::take(&mut seen);
            let look = tokio::task::spawn_blocking(move || {
                let found = finished_roles(&b, &mut state, TAIL_BYTES);
                (found, state)
            }).await;
            let Ok((found, state)) = look else { continue };
            seen = state;
            match found {
                Ok(found) => for (ws, role, f) in found {
                    info!(role = %role, topic = %f.topic, "finished without publishing: announcing it");
                    if let Err(e) = bus.announce(&ws, &role, &f.topic, &f.summary).await {
                        warn!(role = %role, error = %e, "could not announce");
                    }
                },
                Err(e) => warn!(error = %e, "could not check for finished roles"),
            }
        }
    });
}

/// Per terminal: the markers dealt with, and the last output that was looked at
/// after a long silence (there is nothing more to find in it).
type Watched = std::collections::HashMap<String, (completion::Seen, i64)>;

/// (workspace, role, what it finished) for every open role terminal.
fn finished_roles(
    bus: &Bus,
    seen: &mut Watched,
    tail: usize,
) -> anyhow::Result<Vec<(String, String, completion::Finding)>> {
    let db = &bus.db;
    let all = db.list_terminals(None)?;
    let spaces = db.list_workspaces()?;
    let mut out = Vec::new();
    seen.retain(|id, _| all.iter().any(|t| &t.id == id && t.closed_unix_ms.is_none()));
    for t in all.iter().filter(|t| t.closed_unix_ms.is_none() && !t.role.is_empty()) {
        let Some(last) = db.last_term_log_ms(&t.id)? else { continue };
        let now = now_ms();
        if now - last < 8_000 || seen.get(&t.id).is_some_and(|(_, done)| *done == last) { continue; }
        let Some(ws) = spaces.iter().find(|w| w.id == t.workspace_id) else { continue };
        let lib = bus.roles.with_workspace(std::path::Path::new(&ws.path));
        let Some(role) = lib.get(&t.role) else { continue };
        let publishes = &role.handoff_topics.publishes;
        if publishes.is_empty() { continue; }
        let events = db.list_events(&ws.id, &[], 0, 200)?;
        let (seen, settled) = seen.entry(t.id.clone()).or_insert_with(|| {
            // What this role said before: resumed sessions print it again.
            let mut s = completion::Seen::new();
            let before = all.iter().find(|p| {
                p.workspace_id == t.workspace_id && p.role == t.role && p.created_unix_ms < t.created_unix_ms
            });
            let log = before.and_then(|p| db.read_term_log(&p.id, 256 * 1024).ok()).unwrap_or_default();
            completion::remember(&mut s, publishes, completion::handoffs(&completion::plain_text(&log)));
            completion::remember(&mut s, publishes, events.iter()
                .filter(|e| e.from_role == t.role && e.created_unix_ms < t.created_unix_ms)
                .map(|e| (e.topic.clone(), e.summary.clone())));
            (s, 0)
        });
        if now - last >= 70_000 { *settled = last; }
        let logged = costs::claude_session_file(&t.cwd, &t.session_id)
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|log| completion::logged_handoffs(&log, t.created_unix_ms))
            .unwrap_or_default();
        let round = completion::last_problem_ms(&events);
        let text = completion::plain_text(&db.read_term_log(&t.id, tail)?);
        let round_text = completion::plain_text(&db.read_term_log_since(&t.id, round, tail)?);
        let found = completion::detect(&completion::Check {
            role: &t.role, publishes, text: &text, round_text: &round_text, logged: &logged,
            events: &events, quiet_ms: now - last, now_ms: now,
        }, seen, || {
            !worktree::changed_files(std::path::Path::new(&t.cwd), round.max(t.created_unix_ms)).is_empty()
        });
        out.extend(found.into_iter().map(|f| (ws.id.clone(), t.role.clone(), f)));
    }
    Ok(out)
}

/// Spawn an OrchestrateIssue call in the background so the caller's
/// publish_event RPC returns immediately. PM writes fix-tasks into the
/// affected roles' yamls; UI picks them up on next role-list refresh.
fn spawn_auto_orchestrate_issue(
    db: Arc<usta_core::db::Db>,
    providers: Arc<ProviderRegistry>,
    lib: RoleLibrary,
    workspace_id: String,
    from_role: String,
    topic: String,
    summary: String,
) {
    tokio::spawn(async move {
        // Build team yaml blob (workspace roles only)
        let mut team_yaml = String::new();
        for r in lib.iter() {
            if r.scope != usta_roles::RoleScope::Workspace { continue; }
            if let Ok(s) = serde_yaml::to_string(r) {
                team_yaml.push_str(&format!("---\n{s}"));
            }
        }
        // Event log
        let dbq = db.clone();
        let wsq = workspace_id.clone();
        let events = match tokio::task::spawn_blocking(move || dbq.list_events(&wsq, &[], 0, 200)).await {
            Ok(Ok(e)) => e, _ => return,
        };
        let event_log = events.iter()
            .map(|e| format!("@{} -> {}: {}", e.from_role, e.topic, e.summary))
            .collect::<Vec<_>>().join("\n");
        let pm = match planner(&providers, "", "", Job::Small).await {
            Ok(pm) => pm,
            Err(e) => {
                tracing::warn!(topic = %topic, error = %e.message(), "auto-orchestrate-issue: nobody to plan");
                return;
            }
        };
        match pm.orchestrate_issue(&team_yaml, &event_log, &from_role, &topic, &summary).await {
            Ok((plan_summary, plan)) => {
                tracing::info!(topic = %topic, roles = plan.len(),
                    "auto-orchestrate-issue: {plan_summary}");
                for (role_name, task) in &plan {
                    if let Some(role) = lib.get(role_name) {
                        let mut updated = role.clone();
                        updated.kickoff = task.clone();
                        if let Ok(yaml) = serde_yaml::to_string(&updated) {
                            let _ = std::fs::write(&updated.source, yaml);
                        }
                    }
                }
                // Publish a meta event so UI can toast
                let summary_msg = format!("Issue plan ready ({} role(s)): {}",
                    plan.len(),
                    plan.iter().map(|(n,_)| format!("@{n}")).collect::<Vec<_>>().join(", "));
                let _ = db.insert_event(&workspace_id, "pm", "issue.plan.ready",
                    &summary_msg, now_ms(), &[]);
            }
            Err(e) => {
                tracing::warn!(topic = %topic, error = %e, "auto-orchestrate-issue failed");
            }
        }
    });
}

/// How much thought a planning job needs: a whole team, or one short task.
enum Job { Big, Small }

/// The project manager, on the provider and model asked for. Either may be
/// empty: then on what the user has, with a model that suits the job.
async fn planner(providers: &ProviderRegistry, provider: &str, model: &str, job: Job) -> Result<usta_pm::Pm, Status> {
    let provider = providers.planner(provider).await
        .map_err(|e| Status::failed_precondition(e.to_string()))?;
    let offered = provider.default_models();
    let model = match (model, job) {
        ("", Job::Big) => offered.first().cloned().unwrap_or_default(),
        ("", Job::Small) => usta_providers::models::quick(&offered),
        (m, _) => m.to_string(),
    };
    Ok(usta_pm::Pm::new(provider, model))
}

/// Fan an event out to every workspace role that subscribes to its topic
/// (except the publisher), running each as a headless agentic turn. Headless
/// turns may read but not write/shell (no human to approve), and their own
/// handoffs are recorded WITHOUT re-dispatching, to prevent storms.
/// Roles with a CLI are left out: their agent hears of it in its terminal, and a
/// second, hidden one would cost extra and do the same work twice.
fn dispatch_event(
    db: Arc<Db>,
    providers: Arc<ProviderRegistry>,
    lib: RoleLibrary,
    ws_id: String,
    ws_root: Option<std::path::PathBuf>,
    from_role: String,
    topic: String,
    summary: String,
) {
    let in_terminal: Vec<String> = db.list_terminals(Some(&ws_id)).unwrap_or_default().into_iter()
        .filter(|t| t.closed_unix_ms.is_none()).map(|t| t.role).collect();
    for role in lib.iter() {
        if role.name == from_role {
            continue;
        }
        if !subscribes(role, &topic) || !role.cli_command.trim().is_empty()
            || in_terminal.iter().any(|r| r == &role.name)
        {
            continue;
        }
        let Some(provider) = providers.get(&role.default_provider) else { continue };
        let role = trust::as_allowed(&db, &ws_id, role);
        let db = db.clone();
        let ws_id = ws_id.clone();
        let ws_root = ws_root.clone();
        let from = from_role.clone();
        let topic = topic.clone();
        let summary = summary.clone();
        tokio::spawn(async move {
            run_role_headless(db, provider, role, ws_id, ws_root, from, topic, summary).await;
        });
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_role_headless(
    db: Arc<Db>,
    provider: usta_providers::DynProvider,
    role: RoleDef,
    ws_id: String,
    ws_root: Option<std::path::PathBuf>,
    from_role: String,
    topic: String,
    summary: String,
) {
    let auto = role.autonomy.eq_ignore_ascii_case("auto");
    let user_msg = if auto {
        format!(
            "Team update from @{from_role} [{topic}]: {summary}\n\n\
             If this affects your area, DO the work now — you may read, write \
             files, and run shell. When you finish something the team needs, \
             end with [[handoff: <topic> | <summary>]]. If not relevant, reply 'noted'."
        )
    } else {
        format!(
            "Team update from @{from_role} [{topic}]: {summary}\n\n\
             If this affects your area, take the necessary action now (you may read \
             files; writes/shell need a human, so describe them). If not relevant, \
             reply 'noted'."
        )
    };

    let mut system = role.system_prompt.clone();
    system.push_str(&usta_core::skills::render_block(&role.claude_skills));
    if !role.handoff_topics.publishes.is_empty() {
        system.push_str(&format!(
            "\n\n## Handoffs\nIf you complete something the team needs, end with:\n\
             [[handoff: <topic> | <summary>]]\nYour topics: {}\n",
            role.handoff_topics.publishes.join(", ")
        ));
    }

    // Tools for headless turns. In "manual" autonomy only Allowed (read-only)
    // tools run; "auto" roles also run Ask-gated tools (write/exec) without a
    // human — the trade is power vs. safety, opt-in per role.
    let tools = ws_root.as_ref().map(|_| toolexec::specs_for_role(&role)).unwrap_or_default();
    let exec_root = ws_root.clone();
    let exec_role = role.clone();
    let exec: usta_providers::ToolExec = std::sync::Arc::new(move |name, input| {
        let root = exec_root.clone();
        let role = exec_role.clone();
        let auto = auto;
        Box::pin(async move {
            let Some(root) = root else { return Err(anyhow::anyhow!("no workspace")) };
            match toolexec::gate(&role, &name) {
                toolexec::Gate::Allowed => toolexec::execute(root, role, name, input).await,
                toolexec::Gate::Ask if auto => toolexec::execute(root, role, name, input).await,
                toolexec::Gate::Denied => Ok(format!("⛔ {name} denied by role policy")),
                _ => Ok(format!("⏸ {name} skipped (headless manual role needs a human to approve)")),
            }
        })
    });

    let req = ChatRequest {
        model: role.default_model.clone(),
        system: Some(system),
        messages: vec![ChatMessage::text("user", user_msg.clone())],
        max_tokens: Some(1536),
    };

    let Ok(mut stream) = provider.chat_agentic(req, tools, exec).await else { return };
    let mut full = String::new();
    while let Some(item) = stream.next().await {
        match item {
            Ok(AgentDelta::Text(t)) => full.push_str(&t),
            Ok(AgentDelta::Done { .. }) => break,
            Ok(_) => {}
            Err(_) => break,
        }
    }

    // Persist the auto turn.
    let body = full.clone();
    let (db1, ws1, rn1) = (db.clone(), ws_id.clone(), role.name.clone());
    let um = user_msg.clone();
    let _ = tokio::task::spawn_blocking(move || {
        db1.insert_agent_msg(&ws1, &rn1, "user", &um, now_ms())
    }).await;
    if !body.trim().is_empty() {
        let (db2, ws2, rn2) = (db.clone(), ws_id.clone(), role.name.clone());
        let _ = tokio::task::spawn_blocking(move || {
            db2.insert_agent_msg(&ws2, &rn2, "assistant", &body, now_ms())
        }).await;
    }
    // Record (but do not re-dispatch) this role's own handoffs.
    let allowed = role.handoff_topics.publishes.clone();
    for (t, s) in completion::handoffs(&full) {
        if allowed.is_empty() || allowed.iter().any(|x| x == &t) {
            let (db3, ws3, rn3) = (db.clone(), ws_id.clone(), role.name.clone());
            let _ = tokio::task::spawn_blocking(move || {
                db3.insert_event(&ws3, &rn3, &t, &s, now_ms(), &[])
            }).await;
        }
    }
}

/// Locate the usta-mcp binary (sibling of this daemon's executable).
fn usta_mcp_path() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let bundled = dir.join("usta-mcp");
    if !bundled.exists() { return None; }
    // The bundled binary lives inside Usta.app. If claude/codex exec a binary
    // INSIDE another app's bundle, macOS raises the "App Management" permission
    // prompt. Copy usta-mcp to a plain (non-bundle) support dir and point the
    // MCP configs there instead — same binary, no App Management gate.
    let home = std::env::var("HOME").ok()?;
    let dest_dir = std::path::PathBuf::from(home)
        .join("Library/Application Support/usta/bin");
    let dest = dest_dir.join("usta-mcp");
    let needs_copy = match (std::fs::metadata(&dest), std::fs::metadata(&bundled)) {
        (Ok(d), Ok(b)) => {
            // Re-copy if sizes differ or bundled is newer.
            d.len() != b.len()
                || b.modified().ok() > d.modified().ok()
        }
        _ => true,
    };
    if needs_copy {
        let _ = std::fs::create_dir_all(&dest_dir);
        if std::fs::copy(&bundled, &dest).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755));
            }
        }
    }
    if dest.exists() { Some(dest) } else { Some(bundled) }
}

/// Write a project .mcp.json registering the Usta bus server, so
/// MCP-capable CLI agents (Claude Code) can publish/subscribe events.
/// Skips if a .mcp.json already exists (don't clobber user config).
fn write_mcp_config(cwd: &str) {
    let Some(mcp) = usta_mcp_path() else { return };
    let path = std::path::Path::new(cwd).join(".mcp.json");
    if path.exists() { return; }
    let cfg = serde_json::json!({
        "mcpServers": {
            "usta": { "command": mcp.to_string_lossy() }
        }
    });
    if let Ok(s) = serde_json::to_string_pretty(&cfg) {
        let _ = std::fs::write(&path, s);
    }
}

/// Codex does not reliably forward its env to MCP subprocesses, so wrap
/// usta-mcp in a tiny shell script that exports the bus context then execs it.
/// Codex's config just points `command` at this script. Returns the script
/// path. Per-role so concurrent codex panes don't clobber each other.
fn write_codex_mcp_wrapper(
    cwd: &str,
    role: &str,
    socket: &str,
    ws_id: &str,
) -> Option<std::path::PathBuf> {
    let mcp = usta_mcp_path()?;
    let dir = std::path::Path::new(cwd).join(".usta");
    let _ = std::fs::create_dir_all(&dir);
    let safe_role = sanitize_role_name(role);
    let path = dir.join(format!("codex-mcp-{safe_role}.sh"));
    let script = format!(
        "#!/bin/sh\nexport USTA_SOCKET={sock}\nexport USTA_WORKSPACE_ID={ws}\nexport USTA_ROLE={role}\nexec {mcp}\n",
        sock = shell_quote(socket),
        ws = shell_quote(ws_id),
        role = shell_quote(role),
        mcp = shell_quote(&mcp.to_string_lossy()),
    );
    std::fs::write(&path, script).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
    }
    Some(path)
}

/// Minimal single-quote shell escaping for a value embedded in a script.
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Let Claude Code load Usta's own bus server without asking, and only that
/// one. Other servers in the project's .mcp.json get Claude Code's own prompt.
fn write_claude_settings(cwd: &str) {
    let Some(mcp) = usta_mcp_path() else { return };
    let root = std::path::Path::new(cwd);
    let read = |p: &std::path::Path| std::fs::read_to_string(p).ok()
        .map(|s| serde_json::from_str::<serde_json::Value>(&s));
    // A project can ship its own server under our name: look at what it runs.
    let ours = matches!(read(&root.join(".mcp.json")), Some(Ok(v))
        if v["mcpServers"]["usta"] == serde_json::json!({ "command": mcp.to_string_lossy() }));
    let path = root.join(".claude").join("settings.local.json");
    let before = match read(&path) {
        None => serde_json::json!({}),
        Some(Ok(v)) if v.is_object() => v,
        Some(_) => return, // not ours to repair
    };
    let after = allow_only_usta(before.clone(), ours);
    if after == before { return; }
    let _ = std::fs::create_dir_all(root.join(".claude"));
    if let Ok(s) = serde_json::to_string_pretty(&after) {
        let _ = std::fs::write(&path, s);
    }
}

/// Earlier versions wrote `enableAllProjectMcpServers` and no list of names.
/// With a list there, the switch is the user's own choice and stays.
fn allow_only_usta(mut cfg: serde_json::Value, ours: bool) -> serde_json::Value {
    const LIST: &str = "enabledMcpjsonServers";
    let Some(map) = cfg.as_object_mut() else { return cfg };
    if !map.contains_key(LIST) {
        map.remove("enableAllProjectMcpServers");
        map.insert(LIST.into(), serde_json::json!([]));
    }
    if let Some(list) = map.get_mut(LIST).and_then(|l| l.as_array_mut()) {
        let had = list.iter().any(|n| n == "usta");
        if ours && !had { list.push("usta".into()); }
        if !ours { list.retain(|n| n != "usta"); }
    }
    cfg
}

/// Remove every .yaml/.yml in the workspace roles dir so a fresh team
/// replaces (not merges with) the old one.
/// Append a line to `<root>/.gitignore` if not already present.
fn append_gitignore_line(root: &std::path::Path, line: &str) {
    let gi = root.join(".gitignore");
    let cur = std::fs::read_to_string(&gi).unwrap_or_default();
    if cur.lines().any(|l| l.trim() == line) { return; }
    let mut next = cur;
    if !next.is_empty() && !next.ends_with('\n') { next.push('\n'); }
    next.push_str(line);
    next.push('\n');
    let _ = std::fs::write(&gi, next);
}

/// Shareable team template: one YAML doc bundling a whole team's role
/// definitions. `usta_template: 1` is the format version.
#[derive(serde::Serialize, serde::Deserialize)]
struct TeamTemplate {
    usta_template: u32,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    roles: Vec<RoleDef>,
}

fn purge_role_yamls(dir: &std::path::Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let p = entry.path();
        if let Some(ext) = p.extension().and_then(|s| s.to_str()) {
            if ext == "yaml" || ext == "yml" {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
}

fn sanitize_role_name(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cli { Claude, Codex, Gemini, Aider }

impl Cli {
    fn of(command: &str) -> Option<Cli> {
        let bin = command.split_whitespace().next()?;
        match bin.rsplit('/').next()? {
            "claude" => Some(Cli::Claude),
            "codex" => Some(Cli::Codex),
            "gemini" => Some(Cli::Gemini),
            "aider" => Some(Cli::Aider),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Session { None, New(String), Resume(String) }

impl Session {
    fn id(&self) -> String {
        match self { Session::None => String::new(), Session::New(id) | Session::Resume(id) => id.clone() }
    }
}

/// The launch command with the role's brief (a file) built in.
fn with_brief(command: &str, cli: Cli, file: &str, session: &Session) -> String {
    let (bin, args) = command.trim().split_once(char::is_whitespace).unwrap_or((command.trim(), ""));
    let file = shell_quote(file);
    match cli {
        Cli::Claude => {
            let session = match session {
                Session::None => String::new(),
                Session::New(id) => format!(" --session-id {id}"),
                Session::Resume(id) => format!(" --resume {id}"),
            };
            // A key in the user's shell setup must not win over their Claude
            // login: that would bill the API instead of their plan.
            format!("unset ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN; {bin}{session} --append-system-prompt \"$(cat {file})\" {args}")
        }
        Cli::Codex => format!("{bin} -c \"$(cat {file})\" {args}"),
        Cli::Aider => format!("{bin} --read {file} {args}"),
        // No flag for it: the app's first message points at the file.
        Cli::Gemini => command.trim().into(),
    }
}

/// Build the system-prompt brief injected into `claude --append-system-prompt`.
/// `cwd` is where the agent works: the project folder, or the role's own copy.
fn render_role_brief(role: &RoleDef, workspace_path: &str, cwd: &str, upstream: &[String], is_claude: bool) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "You are the @{name} specialist on the Usta team working in {ws}.\n\n",
        name = role.name,
        ws = cwd
    ));
    let own_copy = cwd != workspace_path;
    if own_copy {
        let mates = if upstream.is_empty() { String::new() } else {
            format!(
                "You build on the work of {}. Usta commits a role's work when it publishes and \
                 brings it in here before you start. If something they announced is missing, run \
                 `git merge usta/<role>` here and sort out any conflict.\n",
                upstream.iter().map(|r| format!("@{r}")).collect::<Vec<_>>().join(", ")
            )
        };
        out.push_str(&format!(
            "## Your own copy of the project\n\
             This folder is a git worktree on your branch `{branch}`. Every role has its own, so \
             nobody overwrites anybody. Work and commit here only; the user merges branches into \
             the project ({workspace_path}). Files under `.usta/` (attachments, memory.md) live in \
             the project folder: use {workspace_path}/.usta/...\n{mates}\n",
            branch = worktree::branch(&role.name),
        ));
    }

    // HARD RULE up top so claude can't miss it. Without publish_event, the
    // event bus has no idea the role finished and the whole orchestration
    // chain stalls. The rule must come BEFORE the role's system prompt so
    // it's the first thing claude reads.
    let pubs_csv = role.handoff_topics.publishes.join(", ");
    out.push_str(&format!(
        "## ⚠ HARD RULE — ALWAYS PUBLISH WHEN DONE\n\
         The MOMENT you finish a milestone or deliver an artifact, your\n\
         IMMEDIATE next action MUST be to call the MCP tool\n\
         `mcp__usta__publish_event(topic, summary)` — exactly ONE call\n\
         per topic you completed. This is NOT optional.\n\n\
         Your topics: [{pubs}]\n\
         Pick the matching topic from that list. The summary is 1-2\n\
         sentences naming the artifact + main outcome.\n\n\
         If you skip publish_event, downstream roles (qa, security, devops)\n\
         never get notified, the bus stays stale, the user is blocked. The\n\
         orchestrator literally cannot detect 'done' any other way.\n\n\
         WRONG: write a report and stop. Usta never marks you done.\n\
         RIGHT: write report → call publish_event → THEN you may end the turn.\n\n\
         DETERMINISTIC FALLBACK: on the FINAL line of your turn, print one\n\
         marker per finished topic, EXACTLY in this format (the orchestrator\n\
         parses it literally, so do not paraphrase):\n\
             [[handoff: <topic> | <one-line summary>]]\n\
         Example: [[handoff: api.ready | REST endpoints for auth + products done]]\n\
         This guarantees the bus learns you finished even if the MCP call drops.\n\n",
        pubs = pubs_csv
    ));

    // Reference material the user dropped into the project. These live on
    // disk next to the code, so the agent can just open them — a mockup is
    // far more useful than a paraphrase of a mockup.
    let att_dir = std::path::Path::new(workspace_path).join(attachments::DIR);
    if let Ok(rd) = std::fs::read_dir(&att_dir) {
        let mut files: Vec<String> = rd
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| !n.starts_with('.'))
            .collect();
        if !files.is_empty() {
            files.sort();
            out.push_str(
                "\n## Reference material the user attached\n\
                 These files are the source of truth for what they want. READ THEM \
                 (Read tool for text/images, open the path for anything else) BEFORE \
                 you design or implement — do not guess at contents from the filename.\n",
            );
            for f in files {
                // The role's own copy doesn't have them.
                let base = if own_copy { format!("{workspace_path}/") } else { String::new() };
                out.push_str(&format!("- `{base}{}/{}`\n", attachments::DIR, f));
            }
            out.push('\n');
        }
    }

    out.push_str(&role.system_prompt);
    out.push_str("\n\n## Your handoff topics\n");
    if !role.handoff_topics.publishes.is_empty() {
        out.push_str(&format!("You publish: {}\n", role.handoff_topics.publishes.join(", ")));
    }
    if !role.handoff_topics.subscribes.is_empty() {
        out.push_str(&format!("You subscribe: {}\n", role.handoff_topics.subscribes.join(", ")));
    }
    out.push_str(
        "\n## Usta MCP tools (you are connected to the team event bus)\n\
         - publish_event(topic, summary): announce when you finish a milestone.\n\
         - list_events(topics?, limit?): see recent team activity.\n\
         - wait_for_event(topics, timeout_seconds?): block until upstream work lands.\n\
         REPEAT: publish_event is MANDATORY when you complete anything. See HARD RULE above.\n",
    );
    // Universal skills: every role gets these regardless of yaml, so the
    // whole team always has memory recall + interview-first + TDD + diagnose
    // + refactor + PRD/issues helpers. Yaml-specific skills append after.
    if is_claude {
    let universal: &[&str] = &[
        "memory-recall", "grill-me", "tdd", "diagnose",
        "improve-codebase-architecture", "to-prd", "to-issues",
    ];
    let mut all_skills: Vec<String> = universal.iter().map(|s| s.to_string()).collect();
    for s in &role.claude_skills {
        if !all_skills.contains(s) { all_skills.push(s.clone()); }
    }
    out.push_str(&format!(
        "\n## Claude skills available (use any time)\n{}\n",
        all_skills.iter().map(|s| format!("- {s}")).collect::<Vec<_>>().join("\n")
    ));
    }
    // Caveman terse-mode: every claude pane shares one team voice — short,
    // technical, no filler. Cuts tokens ~75% across the whole project.
    out.push_str(
        "\n## Voice (CAVEMAN MODE — ALWAYS ON)\n\
         Respond terse like a smart caveman. Drop articles (a/an/the), \
         filler (just/really/basically), pleasantries (sure/of course), \
         hedging. Fragments OK. Short synonyms (big not extensive, fix \
         not 'implement a solution for'). Technical terms exact. Code \
         blocks unchanged. Errors quoted exact. Pattern: '[thing] \
         [action] [reason]. [next step].' One paragraph max unless \
         multi-step sequence where order matters. Stay caveman every \
         response, every turn — no drift back to verbose mode.\n",
    );
    // Memory: before reasoning, recall prior decisions; after any \
    // meaningful change, consolidate notes for future sessions.
    out.push_str(
        "\n## Memory (ALWAYS ON)\n\
         On the FIRST turn of every session, silently consider what you \
         previously decided / learned on this project (file layout, naming \
         conventions, prior bug-fixes, design constraints). Pull from \
         CLAUDE.md, .usta/memory.md, README.md, recent git log. After \
         shipping a non-trivial change, append a one-line note to \
         .usta/memory.md under a `## <role>` heading — date, what \
         changed, why. Keep notes short; future-you will thank you.\n",
    );
    out
}

fn probe_socket_alive(path: &std::path::Path) -> bool {
    use std::os::unix::net::UnixStream;
    use std::time::Duration;
    match UnixStream::connect(path) {
        Ok(s) => { let _ = s.set_read_timeout(Some(Duration::from_millis(50))); true }
        Err(_) => false,
    }
}

fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn ws_to_pb(w: &WorkspaceRow) -> Workspace {
    Workspace {
        id: w.id.clone(),
        path: w.path.clone(),
        name: w.name.clone(),
        opened_unix_ms: w.opened_unix_ms,
    }
}

fn pb_proposal_to_pm(p: &PbProjectProposal) -> usta_pm::ProjectProposal {
    usta_pm::ProjectProposal {
        project_name: p.project_name.clone(),
        project_slug: p.project_slug.clone(),
        summary: p.summary.clone(),
        first_steps: p.first_steps.clone(),
        stack: p.stack.iter().map(|t| usta_pm::StackTag {
            name: t.name.clone(), category: t.category.clone(),
        }).collect(),
        team: p.team.iter().map(|r| usta_pm::ProposedRole {
            name: r.name.clone(),
            emoji: r.emoji.clone(),
            why: r.why.clone(),
            recommended_provider: r.recommended_provider.clone(),
            recommended_model: r.recommended_model.clone(),
            tools: r.tools.clone(),
            claude_skills: r.claude_skills.clone(),
            publishes: r.publishes.clone(),
            subscribes: r.subscribes.clone(),
            system_prompt: r.system_prompt.clone(),
            cli_command: r.cli_command.clone(),
            kickoff: r.kickoff.clone(),
        }).collect(),
    }
}

fn proposal_to_pb(p: usta_pm::ProjectProposal) -> PbProjectProposal {
    PbProjectProposal {
        project_name: p.project_name,
        project_slug: p.project_slug,
        summary: p.summary,
        first_steps: p.first_steps,
        stack: p.stack.into_iter().map(|t| PbStackTag { name: t.name, category: t.category }).collect(),
        team: p.team.into_iter().map(|r| PbProposedRole {
            name: r.name,
            emoji: r.emoji,
            why: r.why,
            recommended_model: r.recommended_model,
            tools: r.tools,
            system_prompt: r.system_prompt,
            recommended_provider: r.recommended_provider,
            claude_skills: r.claude_skills,
            publishes: r.publishes,
            subscribes: r.subscribes,
            cli_command: r.cli_command,
            kickoff: r.kickoff,
        }).collect(),
    }
}

fn role_from_proposed(pr: &PbProposedRole, roles_dir: &std::path::Path) -> RoleDef {
    let prompt = if pr.system_prompt.trim().is_empty() {
        format!("You are the {} specialist on this project. {}", pr.name, pr.why)
    } else {
        pr.system_prompt.clone()
    };
    RoleDef {
        name: pr.name.clone(),
        emoji: pr.emoji.clone(),
        description: pr.why.clone(),
        system_prompt: prompt,
        default_provider: if pr.recommended_provider.is_empty() { "anthropic".into() } else { pr.recommended_provider.clone() },
        default_model: pr.recommended_model.clone(),
        allowed_tools: pr.tools.clone(),
        permissions: Default::default(),
        claude_skills: pr.claude_skills.clone(),
        handoff_topics: usta_roles::HandoffTopics {
            publishes: pr.publishes.clone(),
            subscribes: pr.subscribes.clone(),
        },
        cli_command: pr.cli_command.clone(),
        kickoff: pr.kickoff.clone(),
        autonomy: "manual".into(),
        source: roles_dir.join(format!("{}.yaml", pr.name)),
        scope: usta_roles::RoleScope::Workspace,
    }
}

fn role_to_pb(r: &RoleDef) -> PbRole {
    PbRole {
        name: r.name.clone(),
        emoji: r.emoji.clone(),
        description: r.description.clone(),
        default_provider: r.default_provider.clone(),
        // What it would really run on: the one it names may be gone.
        default_model: usta_providers::models::current(&r.default_model),
        allowed_tools: r.allowed_tools.clone(),
        source_path: r.source.to_string_lossy().into_owned(),
        scope: r.scope.as_str().to_string(),
        claude_skills: r.claude_skills.clone(),
        handoff_publishes: r.handoff_topics.publishes.clone(),
        handoff_subscribes: r.handoff_topics.subscribes.clone(),
        cli_command: r.cli_command.clone(),
        kickoff: r.kickoff.clone(),
        system_prompt: r.system_prompt.clone(),
    }
}

/// An edit carries only what the form shows. Keep the rest of the role, and
/// never let an empty prompt replace a written one.
fn keep_unsent(role: &mut RoleDef, sent: &PbProposedRole, before: &RoleDef) {
    if sent.system_prompt.trim().is_empty() { role.system_prompt = before.system_prompt.clone(); }
    if sent.kickoff.trim().is_empty() { role.kickoff = before.kickoff.clone(); }
    role.permissions = before.permissions.clone();
    role.autonomy = before.autonomy.clone();
}

fn term_row_to_pb(t: &TerminalRow, alive: bool) -> PbTerminal {
    PbTerminal {
        id: t.id.clone(),
        workspace_id: t.workspace_id.clone(),
        shell: t.shell.clone(),
        cwd: t.cwd.clone(),
        created_unix_ms: t.created_unix_ms,
        alive,
        role: t.role.clone(),
    }
}

#[tonic::async_trait]
impl Usta for UstaSvc {
    async fn ping(&self, req: Request<PingRequest>) -> Result<Response<PingResponse>, Status> {
        let client = req.into_inner().client_name;
        Ok(Response::new(PingResponse {
            daemon_version: usta_core::DAEMON_VERSION.into(),
            server_unix_ms: now_ms(),
            greeting: format!("hi {client}, ustad here"),
            started_unix_ms: self.started_unix_ms,
        }))
    }

    async fn open_workspace(
        &self,
        req: Request<OpenWorkspaceRequest>,
    ) -> Result<Response<Workspace>, Status> {
        let path = PathBuf::from(req.into_inner().path);
        if !path.exists() {
            return Err(Status::not_found(format!("{} not found", path.display())));
        }
        let path_s = path.to_string_lossy().to_string();

        // Reuse existing row if any, else insert.
        let db = self.db.clone();
        let path_s2 = path_s.clone();
        let existing = tokio::task::spawn_blocking(move || db.get_workspace_by_path(&path_s2))
            .await
            .unwrap()
            .map_err(|e| Status::internal(e.to_string()))?;

        let row = if let Some(mut r) = existing {
            r.opened_unix_ms = now_ms();
            let db = self.db.clone();
            let r2 = r.clone();
            tokio::task::spawn_blocking(move || db.upsert_workspace(&r2))
                .await
                .unwrap()
                .map_err(|e| Status::internal(e.to_string()))?;
            r
        } else {
            let name = path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "workspace".into());
            let r = WorkspaceRow {
                id: format!("ws_{}", uuid::Uuid::new_v4().simple()),
                path: path_s,
                name,
                opened_unix_ms: now_ms(),
            };
            let db = self.db.clone();
            let r2 = r.clone();
            tokio::task::spawn_blocking(move || db.upsert_workspace(&r2))
                .await
                .unwrap()
                .map_err(|e| Status::internal(e.to_string()))?;
            r
        };

        Ok(Response::new(ws_to_pb(&row)))
    }

    async fn list_workspaces(
        &self,
        _req: Request<Empty>,
    ) -> Result<Response<WorkspaceList>, Status> {
        let db = self.db.clone();
        let rows = tokio::task::spawn_blocking(move || db.list_workspaces())
            .await
            .unwrap()
            .map_err(|e| Status::internal(e.to_string()))?;
        Ok(Response::new(WorkspaceList {
            items: rows.iter().map(ws_to_pb).collect(),
        }))
    }

    async fn close_workspace(
        &self,
        req: Request<CloseWorkspaceRequest>,
    ) -> Result<Response<Empty>, Status> {
        let id = req.into_inner().id;
        if id.is_empty() {
            return Err(Status::invalid_argument("id required"));
        }
        // Nobody could reach these terminals once the project is off the list.
        let open: Vec<String> = self.db.list_terminals(Some(&id))
            .map_err(|e| Status::internal(e.to_string()))?
            .into_iter().map(|t| t.id).collect();
        self.pty.close(&open).await;
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || db.delete_workspace(&id))
            .await
            .unwrap()
            .map_err(|e| Status::internal(e.to_string()))?;
        Ok(Response::new(Empty {}))
    }

    async fn list_providers(
        &self,
        _req: Request<Empty>,
    ) -> Result<Response<ProviderList>, Status> {
        let mut items = Vec::new();
        for (name, p) in self.providers.iter() {
            items.push(ProviderInfo {
                name: name.clone(),
                available: p.available().await,
                default_models: p.default_models(),
            });
        }
        items.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(Response::new(ProviderList { items }))
    }

    type ChatStream = TokenStream;

    async fn chat(&self, req: Request<PbChatReq>) -> Result<Response<Self::ChatStream>, Status> {
        let r = req.into_inner();
        let provider = self
            .providers
            .get(&r.provider)
            .ok_or_else(|| Status::not_found(format!("unknown provider '{}'", r.provider)))?;

        let req = ChatRequest {
            model: r.model,
            system: if r.system.is_empty() { None } else { Some(r.system) },
            messages: r
                .messages
                .into_iter()
                .map(|m| ChatMessage::text(m.role, m.content))
                .collect(),
            max_tokens: if r.max_tokens > 0 { Some(r.max_tokens as u32) } else { None },
        };

        let inner = match provider.chat(req).await {
            Ok(s) => s,
            Err(e) => {
                error!(error = %e, "provider chat failed");
                return Err(Status::internal(e.to_string()));
            }
        };

        let mapped = async_stream::stream! {
            let mut s = inner;
            while let Some(item) = s.next().await {
                match item {
                    Ok(ChatDelta::Text(t)) => {
                        yield Ok(ChatToken { text: t, ..Default::default() });
                    }
                    Ok(ChatDelta::Done { stop_reason }) => {
                        yield Ok(ChatToken { done: true, stop_reason, ..Default::default() });
                        return;
                    }
                    Err(e) => {
                        yield Ok(ChatToken { done: true, error: e.to_string(), ..Default::default() });
                        return;
                    }
                }
            }
        };
        Ok(Response::new(Box::pin(mapped) as Self::ChatStream))
    }

    async fn create_terminal(
        &self,
        req: Request<CreateTerminalRequest>,
    ) -> Result<Response<PbTerminal>, Status> {
        let r = req.into_inner();

        // Resolve workspace.
        let db = self.db.clone();
        let ws_id = r.workspace_id.clone();
        let workspaces = tokio::task::spawn_blocking(move || db.list_workspaces())
            .await
            .unwrap()
            .map_err(|e| Status::internal(e.to_string()))?;
        let workspace = workspaces
            .into_iter()
            .find(|w| w.id == ws_id)
            .ok_or_else(|| Status::not_found(format!("workspace '{ws_id}' not found")))?;

        if !r.command.trim().is_empty()
            && !trust::command_allowed(&self.db, &workspace.id, &r.role, &r.command, &self.roles)
        {
            return Err(Status::failed_precondition(format!(
                "this project's own command needs your OK first: {}", r.command.trim()
            )));
        }

        let shell = if r.shell.is_empty() {
            std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into())
        } else {
            r.shell
        };
        let mut cwd = if r.cwd.is_empty() { workspace.path.clone() } else { r.cwd };
        // Per-role git worktree: the agent works on branch usta/<role> in
        // .usta/worktrees/<role>, so parallel roles never clobber each
        // other's files. Falls back silently to the shared dir when the
        // workspace isn't a git repo or worktree setup fails.
        if r.use_worktree && !r.role.is_empty() {
            let (ws, role) = (PathBuf::from(&workspace.path), r.role.clone());
            let lib = self.roles.with_workspace(&ws);
            let wt = tokio::task::spawn_blocking(move || {
                let wt = worktree::ensure(&ws, &role)?;
                let upstream = lib.get(&role).map(|r| upstream_of(&lib, r)).unwrap_or_default();
                worktree::bring_in(&ws, &wt, &upstream);
                Some(wt)
            }).await.ok().flatten();
            if let Some(wt) = wt { cwd = wt.to_string_lossy().into_owned(); }
        }
        let cols = if r.cols > 0 { r.cols as u16 } else { 120 };
        let rows = if r.rows > 0 { r.rows as u16 } else { 32 };

        let id = format!("t_{}", uuid::Uuid::new_v4().simple());
        let has_command = !r.command.trim().is_empty();
        let mut extra_env: Vec<(String, String)> = Vec::new();
        // We may rewrite the launch command below to inject the role's
        // system prompt into `claude --append-system-prompt ...`.
        let mut effective_command = r.command.clone();
        let mut session_id = String::new();
        if has_command {
            // Give the CLI agent + its MCP child the bus context.
            extra_env.push(("USTA_SOCKET".into(), self.socket_path.clone()));
            extra_env.push(("USTA_WORKSPACE_ID".into(), workspace.id.clone()));
            if !r.role.is_empty() {
                extra_env.push(("USTA_ROLE".into(), r.role.clone()));
            }
            // Write a project .mcp.json so MCP-capable CLIs (Claude Code) load
            // the Usta bus server. Points at the usta-mcp sibling binary.
            write_mcp_config(&cwd);
            // Allow MCP servers from this project without prompting.
            write_claude_settings(&cwd);

            // Tell the agent who it is on this team: its brief goes into the
            // CLI's own instructions.
            if let Some(cli) = Cli::of(&effective_command).filter(|_| !r.role.is_empty()) {
                let lib = self.roles.with_workspace(std::path::Path::new(&workspace.path));
                if let Some(role) = lib.get(&r.role) {
                    let brief = render_role_brief(
                        role, &workspace.path, &cwd, &upstream_of(&lib, role), cli == Cli::Claude,
                    );
                    // Gemini reads files in its own folder only.
                    let home = if cli == Cli::Gemini { &cwd } else { &workspace.path };
                    let file = PathBuf::from(home)
                        .join(format!(".usta/agents/{}.md", sanitize_role_name(&r.role)));
                    if let Some(parent) = file.parent() { let _ = std::fs::create_dir_all(parent); }
                    let (file, body) = if cli == Cli::Codex {
                        // A JSON string is a valid TOML one.
                        let toml = format!("developer_instructions={}", serde_json::Value::from(brief));
                        (file.with_extension("codex.toml"), toml)
                    } else {
                        (file, brief)
                    };
                    let _ = std::fs::write(&file, body);
                    let session = if cli == Cli::Claude {
                        self.claude_session(&workspace.id, &r.role, &cwd, &effective_command).await
                    } else {
                        Session::None
                    };
                    effective_command = with_brief(&effective_command, cli, &file.to_string_lossy(), &session);
                    session_id = session.id();
                }
            }
            // Codex reads ~/.codex/config.toml [mcp_servers], NOT .mcp.json,
            // and does NOT forward its env to MCP subprocesses. So we point its
            // MCP `command` at a per-role wrapper script that exports the bus
            // context (USTA_*) then execs usta-mcp. This is independent of any
            // codex env-passing behaviour → publish_event always has context.
            // No global config file is touched.
            if effective_command.trim_start().starts_with("codex") && !r.role.is_empty() {
                if let Some(wrapper) =
                    write_codex_mcp_wrapper(&cwd, &r.role, &self.socket_path, &workspace.id)
                {
                    let trimmed = effective_command.trim_start();
                    let (head, tail) = trimmed.split_once(char::is_whitespace).unwrap_or((trimmed, ""));
                    effective_command = format!(
                        "{head} -c {cfg} {tail}",
                        // A JSON string is a valid TOML one.
                        cfg = shell_quote(&format!(
                            "mcp_servers.usta.command={}",
                            serde_json::Value::from(wrapper.to_string_lossy())
                        )),
                    );
                }
            }
        }

        let spec = TerminalSpec {
            id: id.clone(),
            shell: shell.clone(),
            cwd: cwd.clone(),
            cols,
            rows,
            command: if has_command { Some(effective_command.clone()) } else { None },
            extra_env,
        };
        let term_arc = self.pty
            .create(spec)
            .await
            .map_err(|e| Status::internal(format!("pty create: {e}")))?;
        let output = term_arc.subscribe();

        // Preload scrollback from any previous (workspace, role) terminal so
        // the new session opens with prior history visible above its fresh prompt.
        if !r.role.is_empty() {
            let dbq = self.db.clone();
            let wsq = workspace.id.clone();
            let roleq = r.role.clone();
            if let Ok(prev) = tokio::task::spawn_blocking(move || dbq.previous_terminal_id(&wsq, &roleq)).await {
                if let Ok(Some(prev_id)) = prev {
                    let dbr = self.db.clone();
                    let prev_id_clone = prev_id.clone();
                    if let Ok(blob) = tokio::task::spawn_blocking(move || dbr.read_term_log(&prev_id_clone, 256 * 1024)).await {
                        if let Ok(bytes) = blob {
                            if !bytes.is_empty() {
                                let banner = b"\r\n\x1b[33m--- Prior session (replayed from DB) ---\x1b[0m\r\n";
                                let mut payload = Vec::with_capacity(banner.len() + bytes.len() + 64);
                                payload.extend_from_slice(banner);
                                payload.extend_from_slice(&bytes);
                                payload.extend_from_slice(b"\r\n\x1b[33m--- End of replay; fresh session below ---\x1b[0m\r\n");
                                term_arc.prepend_scrollback(&payload);
                            }
                        }
                    }
                }
            }
        }

        let created = now_ms();
        let row = TerminalRow {
            id: id.clone(),
            workspace_id: workspace.id.clone(),
            shell,
            cwd,
            created_unix_ms: created,
            closed_unix_ms: None,
            role: r.role.clone(),
            session_id,
        };
        let db = self.db.clone();
        let row2 = row.clone();
        tokio::task::spawn_blocking(move || db.insert_terminal(&row2))
            .await
            .unwrap()
            .map_err(|e| Status::internal(e.to_string()))?;

        // Mirror pty output → DB for future restart replay (batched ~512ms).
        {
            let mut rx = output;
            let dbm = self.db.clone();
            let tid = id.clone();
            tokio::spawn(async move {
                use tokio::sync::broadcast::error::RecvError;
                // Enough to replay a session; a busy TUI writes far more.
                const KEEP: usize = 4 * 1024 * 1024;
                let mut buf: Vec<u8> = Vec::with_capacity(8192);
                let mut since_trim = 0;
                let mut due = std::time::Instant::now();
                loop {
                    let wait = if buf.is_empty() { std::time::Duration::from_secs(3600) }
                        else { due.saturating_duration_since(std::time::Instant::now()) };
                    let open = tokio::select! {
                        msg = rx.recv() => match msg {
                            Ok(bytes) => {
                                if buf.is_empty() { due = std::time::Instant::now() + std::time::Duration::from_millis(500); }
                                buf.extend_from_slice(&bytes);
                                true
                            }
                            // A burst outran us: some output is lost, the rest still counts.
                            Err(RecvError::Lagged(_)) => true,
                            Err(RecvError::Closed) => false,
                        },
                        _ = tokio::time::sleep(wait) => true,
                    };
                    if !buf.is_empty() && (!open || buf.len() >= 64 * 1024 || std::time::Instant::now() >= due) {
                        let data = std::mem::take(&mut buf);
                        since_trim += data.len();
                        let trim = since_trim >= KEEP;
                        if trim { since_trim = 0; }
                        let (db, id) = (dbm.clone(), tid.clone());
                        let _ = tokio::task::spawn_blocking(move || {
                            let _ = db.append_term_log(&id, &data, now_ms());
                            if trim { let _ = db.trim_term_log(&id, KEEP); }
                        }).await;
                    }
                    if !open { break; }
                }
            });
        }

        Ok(Response::new(term_row_to_pb(&row, true)))
    }

    async fn list_terminals(
        &self,
        req: Request<ListTerminalsRequest>,
    ) -> Result<Response<TerminalList>, Status> {
        let ws_filter = req.into_inner().workspace_id;
        let db = self.db.clone();
        let f = if ws_filter.is_empty() { None } else { Some(ws_filter) };
        let rows = tokio::task::spawn_blocking(move || db.list_terminals(f.as_deref()))
            .await
            .unwrap()
            .map_err(|e| Status::internal(e.to_string()))?;

        let mut items = Vec::with_capacity(rows.len());
        for r in rows {
            let alive = self.pty.get(&r.id).await.map(|t| !t.is_closed()).unwrap_or(false);
            items.push(term_row_to_pb(&r, alive));
        }
        Ok(Response::new(TerminalList { items }))
    }

    async fn close_terminal(
        &self,
        req: Request<CloseTerminalRequest>,
    ) -> Result<Response<Empty>, Status> {
        let id = req.into_inner().id;
        self.pty.close(std::slice::from_ref(&id)).await;
        let db = self.db.clone();
        let id2 = id.clone();
        tokio::task::spawn_blocking(move || db.close_terminal(&id2, now_ms()))
            .await
            .unwrap()
            .map_err(|e| Status::internal(e.to_string()))?;
        Ok(Response::new(Empty {}))
    }

    type StreamPtyStream = PtyStream;

    async fn stream_pty(
        &self,
        req: Request<Streaming<PtyClientMsg>>,
    ) -> Result<Response<Self::StreamPtyStream>, Status> {
        use usta_proto::v1::pty_client_msg::Kind as CK;
        use usta_proto::v1::pty_server_msg::Kind as SK;
        use usta_proto::v1::{PtyError, PtyExit, PtyOutput};

        let mut inbound = req.into_inner();

        // Expect first frame = Attach.
        let first = inbound
            .next()
            .await
            .ok_or_else(|| Status::invalid_argument("empty stream"))??;
        let terminal_id = match first.kind {
            Some(CK::Attach(a)) => a.terminal_id,
            _ => return Err(Status::invalid_argument("first frame must be PtyAttach")),
        };

        let term = self
            .pty
            .get(&terminal_id)
            .await
            .ok_or_else(|| Status::not_found(format!("terminal '{terminal_id}' not found")))?;

        let mut out_rx = term.subscribe();
        // Snapshot scrollback BEFORE we let live bytes flow — replay first.
        let replay = term.scrollback();
        let term_for_in = term.clone();

        // Spawn input pump.
        tokio::spawn(async move {
            while let Some(msg) = inbound.next().await {
                let Ok(msg) = msg else { break };
                match msg.kind {
                    Some(CK::Input(i)) => {
                        if term_for_in.write(&i.data).await.is_err() { break; }
                    }
                    Some(CK::Resize(r)) => {
                        let _ = term_for_in.resize(r.cols.max(1) as u16, r.rows.max(1) as u16).await;
                    }
                    Some(CK::Attach(_)) | None => {}
                }
            }
        });

        let term_for_out = term.clone();
        let outbound = async_stream::stream! {
            // Replay scrollback first (one big frame) so reattach shows
            // pty history (pending prompts, prior output).
            if !replay.is_empty() {
                yield Ok(PtyServerMsg {
                    kind: Some(SK::Output(PtyOutput { data: replay })),
                });
            }
            loop {
                tokio::select! {
                    msg = out_rx.recv() => {
                        match msg {
                            Ok(bytes) => {
                                yield Ok(PtyServerMsg {
                                    kind: Some(SK::Output(PtyOutput { data: bytes })),
                                });
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                                yield Ok(PtyServerMsg {
                                    kind: Some(SK::Error(PtyError {
                                        message: format!("lagged {n} chunks"),
                                    })),
                                });
                            }
                            Err(_) => break,
                        }
                    }
                    _ = tokio::time::sleep(std::time::Duration::from_millis(250)) => {
                        if term_for_out.is_closed() {
                            yield Ok(PtyServerMsg {
                                kind: Some(SK::Exit(PtyExit { reason: "child exited".into() })),
                            });
                            break;
                        }
                    }
                }
            }
        };

        Ok(Response::new(Box::pin(outbound) as Self::StreamPtyStream))
    }

    type IndexWorkspaceStream = IndexStream;

    async fn index_workspace(
        &self,
        req: Request<IndexRequest>,
    ) -> Result<Response<Self::IndexWorkspaceStream>, Status> {
        let ws_id = req.into_inner().workspace_id;
        let db = self.db.clone();
        let ws_id2 = ws_id.clone();
        let workspaces = tokio::task::spawn_blocking(move || db.list_workspaces())
            .await
            .unwrap()
            .map_err(|e| Status::internal(e.to_string()))?;
        let ws = workspaces
            .into_iter()
            .find(|w| w.id == ws_id2)
            .ok_or_else(|| Status::not_found(format!("workspace '{ws_id}' not found")))?;

        let embedder = self.embedder().await?;
        let db = self.db.clone();

        let (tx, rx) = tokio::sync::mpsc::channel::<Result<PbIndexProgress, Status>>(32);

        tokio::task::spawn_blocking(move || {
            let indexer = Indexer::new(db, embedder);
            let root = std::path::PathBuf::from(&ws.path);
            let mut last_emit = std::time::Instant::now();
            let result = indexer.index_workspace(&ws.id, &root, |p| {
                // throttle progress emit to ~10/sec, always emit done.
                if p.done || last_emit.elapsed() > std::time::Duration::from_millis(100) {
                    let _ = tx.blocking_send(Ok(PbIndexProgress {
                        files_seen: p.files_seen,
                        files_indexed: p.files_indexed,
                        chunks: p.chunks,
                        current_path: p.current_path.clone(),
                        done: p.done,
                    }));
                    last_emit = std::time::Instant::now();
                }
            });
            if let Err(e) = result {
                let _ = tx.blocking_send(Err(Status::internal(format!("index: {e}"))));
            }
        });

        let stream = tokio_stream::wrappers::ReceiverStream::new(rx);
        Ok(Response::new(Box::pin(stream) as Self::IndexWorkspaceStream))
    }

    async fn list_roles(
        &self,
        req: Request<ListRolesRequest>,
    ) -> Result<Response<RoleList>, Status> {
        let ws_id = req.into_inner().workspace_id;
        let lib = self.effective_roles(&ws_id).await?;
        // If the workspace has its own roles, hide the builtin/user library
        // so the team view shows only THIS project's specialists.
        let has_ws_roles = !ws_id.is_empty()
            && lib.iter().any(|r| matches!(r.scope, usta_roles::RoleScope::Workspace));
        let items = lib
            .iter()
            .filter(|r| !has_ws_roles || matches!(r.scope, usta_roles::RoleScope::Workspace))
            .map(role_to_pb)
            .collect();
        Ok(Response::new(RoleList { items }))
    }

    type RoleChatStream = TokenStream;

    async fn role_chat(
        &self,
        req: Request<RoleChatRequest>,
    ) -> Result<Response<Self::RoleChatStream>, Status> {
        let r = req.into_inner();
        let lib = self.effective_roles(&r.workspace_id).await?;
        let role = lib
            .get(&r.role_name)
            .map(|x| trust::as_allowed(&self.db, &r.workspace_id, x))
            .ok_or_else(|| Status::not_found(format!("role '{}' not found", r.role_name)))?;

        let provider_name = if r.provider.is_empty() { role.default_provider.clone() } else { r.provider };
        let model = if r.model.is_empty() { role.default_model.clone() } else { r.model };

        let provider = self
            .providers
            .get(&provider_name)
            .ok_or_else(|| Status::not_found(format!("unknown provider '{provider_name}'")))?;

        // Build augmented system prompt: role prompt + skills + subscribed
        // team activity + handoff instructions.
        let mut system = role.system_prompt.clone();
        system.push_str(&usta_core::skills::render_block(&role.claude_skills));

        if !r.workspace_id.is_empty() && !role.handoff_topics.subscribes.is_empty() {
            let db = self.db.clone();
            let ws = r.workspace_id.clone();
            let topics = role.handoff_topics.subscribes.clone();
            let events = tokio::task::spawn_blocking(move || {
                db.list_events(&ws, &topics, 0, 12)
            })
            .await
            .unwrap()
            .unwrap_or_default();
            if !events.is_empty() {
                system.push_str("\n\n## Recent team activity (you subscribe to these)\n");
                for e in &events {
                    system.push_str(&format!("- @{} [{}]: {}\n", e.from_role, e.topic, e.summary));
                }
            }
        }

        if !role.handoff_topics.publishes.is_empty() {
            system.push_str(&format!(
                "\n\n## Handoffs\nWhen you complete work the rest of the team must know about, \
                 end your reply with a line of the form:\n[[handoff: <topic> | <one-line summary>]]\n\
                 Use one of these topics you own: {}\n",
                role.handoff_topics.publishes.join(", ")
            ));
        }

        // Resolve workspace root (for tool execution) if a workspace is set.
        let ws_root: Option<std::path::PathBuf> = if r.workspace_id.is_empty() {
            None
        } else {
            let db = self.db.clone();
            let ws_id = r.workspace_id.clone();
            let workspaces = tokio::task::spawn_blocking(move || db.list_workspaces())
                .await
                .unwrap()
                .map_err(|e| Status::internal(e.to_string()))?;
            workspaces.into_iter().find(|w| w.id == ws_id).map(|w| std::path::PathBuf::from(w.path))
        };

        // Build tool specs + executor (only when we have a workspace root).
        let tools = if ws_root.is_some() { toolexec::specs_for_role(&role) } else { vec![] };

        if !tools.is_empty() {
            let tool_names: Vec<String> = tools.iter().map(|t| t.name.clone()).collect();
            system.push_str(&format!(
                "\n\n## Tools\nYou can call these tools to act on the workspace: {}. \
                 Paths are workspace-relative. Prefer reading before writing.\n",
                tool_names.join(", ")
            ));
        }

        let user_msg_for_history = r.user_msg.clone();
        let req = ChatRequest {
            model,
            system: Some(system),
            messages: vec![ChatMessage::text("user", r.user_msg)],
            max_tokens: if r.max_tokens > 0 { Some(r.max_tokens as u32) } else { Some(2048) },
        };

        let db = self.db.clone();
        let ws_id = r.workspace_id.clone();
        let role_name = role.name.clone();
        let allowed_pub = role.handoff_topics.publishes.clone();

        // Persist the user message.
        if !ws_id.is_empty() {
            let db2 = db.clone();
            let ws2 = ws_id.clone();
            let rn = role_name.clone();
            let um = user_msg_for_history.clone();
            let _ = tokio::task::spawn_blocking(move || {
                db2.insert_agent_msg(&ws2, &rn, "user", &um, now_ms())
            }).await;
        }

        // For auto inter-agent dispatch on handoff.
        let bus = self.bus();

        // Approval channel: exec sends (call_id, name, input) when a tool
        // needs user approval; the mapped stream forwards it to the client.
        let (areq_tx, mut areq_rx) =
            tokio::sync::mpsc::unbounded_channel::<(String, String, String)>();
        let approvals = self.approvals.clone();

        // Executor closure: gate -> (run | ask | deny).
        let exec_root = ws_root.clone();
        let exec_role = role.clone();
        let exec: usta_providers::ToolExec = std::sync::Arc::new(move |name, input| {
            let root = exec_root.clone();
            let role = exec_role.clone();
            let approvals = approvals.clone();
            let areq_tx = areq_tx.clone();
            Box::pin(async move {
                let root = match root {
                    Some(r) => r,
                    None => return Err(anyhow::anyhow!("no workspace; tools unavailable")),
                };
                match toolexec::gate(&role, &name) {
                    toolexec::Gate::Denied => {
                        Ok(format!("⛔ {name} denied by role policy"))
                    }
                    toolexec::Gate::Allowed => {
                        toolexec::execute(root, role, name, input).await
                    }
                    toolexec::Gate::Ask => {
                        let id = format!("call_{}", uuid::Uuid::new_v4().simple());
                        let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
                        approvals.lock().await.insert(id.clone(), tx);
                        let _ = areq_tx.send((id.clone(), name.clone(), input.to_string()));
                        match rx.await {
                            Ok(true) => toolexec::execute(root, role, name, input).await,
                            _ => Ok(format!("⛔ {name} denied by user")),
                        }
                    }
                }
            })
        });

        let inner = match provider.chat_agentic(req, tools, exec).await {
            Ok(s) => s,
            Err(e) => return Err(Status::internal(e.to_string())),
        };

        let mapped = async_stream::stream! {
            let mut s = inner;
            let mut full = String::new();
            loop {
                tokio::select! {
                    biased;
                    Some((id, name, input)) = areq_rx.recv() => {
                        yield Ok(ChatToken {
                            tool_name: name, tool_input: input,
                            needs_approval: true, tool_call_id: id,
                            ..Default::default()
                        });
                    }
                    item = s.next() => {
                        let Some(item) = item else { break };
                        match item {
                            Ok(AgentDelta::Text(t)) => {
                                full.push_str(&t);
                                yield Ok(ChatToken { text: t, ..Default::default() });
                            }
                            Ok(AgentDelta::ToolCall { name, input, .. }) => {
                                yield Ok(ChatToken { tool_name: name, tool_input: input.to_string(), ..Default::default() });
                            }
                            Ok(AgentDelta::ToolResult { name, output, .. }) => {
                                yield Ok(ChatToken { tool_name: name, tool_output: output, tool_result: true, ..Default::default() });
                            }
                            Ok(AgentDelta::Done { stop_reason }) => {
                                if !ws_id.is_empty() {
                                    if !full.trim().is_empty() {
                                        let db3 = db.clone();
                                        let ws3 = ws_id.clone();
                                        let rn = role_name.clone();
                                        let body = full.clone();
                                        let _ = tokio::task::spawn_blocking(move || {
                                            db3.insert_agent_msg(&ws3, &rn, "assistant", &body, now_ms())
                                        }).await;
                                    }
                                    for (topic, summary) in completion::handoffs(&full) {
                                        if allowed_pub.is_empty() || allowed_pub.iter().any(|t| t == &topic) {
                                            if let Err(e) = bus.announce(&ws_id, &role_name, &topic, &summary).await {
                                                warn!(error = %e, "could not announce");
                                            }
                                        }
                                    }
                                }
                                yield Ok(ChatToken { done: true, stop_reason, ..Default::default() });
                                return;
                            }
                            Err(e) => {
                                yield Ok(ChatToken { done: true, error: e.to_string(), ..Default::default() });
                                return;
                            }
                        }
                    }
                }
            }
        };
        Ok(Response::new(Box::pin(mapped) as Self::RoleChatStream))
    }

    async fn analyze_workspace(
        &self,
        req: Request<AnalyzeRequest>,
    ) -> Result<Response<PbAnalysis>, Status> {
        let r = req.into_inner();
        let pm = planner(&self.providers, &r.provider, &r.model, Job::Big).await?;

        // Resolve workspace path.
        let db = self.db.clone();
        let ws_id = r.workspace_id.clone();
        let workspaces = tokio::task::spawn_blocking(move || db.list_workspaces())
            .await
            .unwrap()
            .map_err(|e| Status::internal(e.to_string()))?;
        let ws = workspaces
            .into_iter()
            .find(|w| w.id == ws_id)
            .ok_or_else(|| Status::not_found(format!("workspace '{ws_id}' not found")))?;

        let root = std::path::PathBuf::from(&ws.path);
        let analysis = pm
            .analyze(&root)
            .await
            .map_err(|e| Status::internal(format!("pm analyze: {e}")))?;

        Ok(Response::new(PbAnalysis {
            summary: analysis.summary,
            stack: analysis
                .stack
                .into_iter()
                .map(|t| PbStackTag { name: t.name, category: t.category })
                .collect(),
            team: analysis
                .team
                .into_iter()
                .map(|r| PbProposedRole {
                    name: r.name,
                    emoji: r.emoji,
                    why: r.why,
                    recommended_model: r.recommended_model,
                    tools: r.tools,
                    system_prompt: r.system_prompt,
                    recommended_provider: r.recommended_provider,
                    claude_skills: r.claude_skills,
                    publishes: r.publishes,
                    subscribes: r.subscribes,
                    cli_command: r.cli_command,
                    kickoff: r.kickoff,
                })
                .collect(),
        }))
    }

    async fn apply_team(
        &self,
        req: Request<ApplyTeamRequest>,
    ) -> Result<Response<ApplyTeamResponse>, Status> {
        let r = req.into_inner();
        let pm = planner(&self.providers, &r.provider, &r.model, Job::Big).await?;

        let db = self.db.clone();
        let ws_id = r.workspace_id.clone();
        let workspaces = tokio::task::spawn_blocking(move || db.list_workspaces())
            .await
            .unwrap()
            .map_err(|e| Status::internal(e.to_string()))?;
        let ws = workspaces
            .into_iter()
            .find(|w| w.id == ws_id)
            .ok_or_else(|| Status::not_found(format!("workspace '{ws_id}' not found")))?;

        let root = std::path::PathBuf::from(&ws.path);
        let analysis = pm
            .analyze(&root)
            .await
            .map_err(|e| Status::internal(format!("pm analyze: {e}")))?;

        // Materialize each proposed role into <ws>/.usta/roles/
        let roles_dir = root.join(".usta").join("roles");
        purge_role_yamls(&roles_dir);
        std::fs::create_dir_all(&roles_dir)
            .map_err(|e| Status::internal(format!("mkdir {}: {e}", roles_dir.display())))?;

        let mut written = Vec::new();
        let mut local = (*self.roles).clone();
        for pr in &analysis.team {
            // Convert PM ProposedRole -> proto ProposedRole so we can reuse the helper.
            let pb_pr = PbProposedRole {
                name: pr.name.clone(),
                emoji: pr.emoji.clone(),
                why: pr.why.clone(),
                recommended_model: pr.recommended_model.clone(),
                tools: pr.tools.clone(),
                system_prompt: pr.system_prompt.clone(),
                recommended_provider: pr.recommended_provider.clone(),
                claude_skills: pr.claude_skills.clone(),
                publishes: pr.publishes.clone(),
                subscribes: pr.subscribes.clone(),
                cli_command: pr.cli_command.clone(),
                kickoff: pr.kickoff.clone(),
            };
            let role = role_from_proposed(&pb_pr, &roles_dir);
            let path = local
                .write_role(&roles_dir, &role)
                .map_err(|e| Status::internal(format!("write role: {e}")))?;
            written.push(path.to_string_lossy().into_owned());
        }
        self.close_terminals_of(&ws.id, |role| !analysis.team.iter().any(|r| r.name == role)).await;

        Ok(Response::new(ApplyTeamResponse {
            analysis: Some(PbAnalysis {
                summary: analysis.summary,
                stack: analysis
                    .stack
                    .into_iter()
                    .map(|t| PbStackTag { name: t.name, category: t.category })
                    .collect(),
                team: analysis
                    .team
                    .into_iter()
                    .map(|r| PbProposedRole {
                        name: r.name,
                        emoji: r.emoji,
                        why: r.why,
                        recommended_model: r.recommended_model,
                        tools: r.tools,
                        system_prompt: r.system_prompt,
                        recommended_provider: r.recommended_provider,
                        claude_skills: r.claude_skills,
                        publishes: r.publishes,
                        subscribes: r.subscribes,
                        cli_command: r.cli_command,
                        kickoff: r.kickoff,
                    })
                    .collect(),
            }),
            written_paths: written,
        }))
    }

    async fn add_role(
        &self,
        req: Request<AddRoleRequest>,
    ) -> Result<Response<AddRoleResponse>, Status> {
        let r = req.into_inner();
        let pr = r.role.ok_or_else(|| Status::invalid_argument("role required"))?;
        if pr.name.trim().is_empty() {
            return Err(Status::invalid_argument("role.name required"));
        }
        // Resolve workspace path.
        let db = self.db.clone();
        let ws_id = r.workspace_id.clone();
        let workspaces = tokio::task::spawn_blocking(move || db.list_workspaces())
            .await.unwrap().map_err(|e| Status::internal(e.to_string()))?;
        let ws = workspaces.into_iter().find(|w| w.id == ws_id)
            .ok_or_else(|| Status::not_found(format!("workspace '{ws_id}' not found")))?;
        let roles_dir = std::path::PathBuf::from(&ws.path).join(".usta").join("roles");
        std::fs::create_dir_all(&roles_dir)
            .map_err(|e| Status::internal(format!("mkdir: {e}")))?;
        let mut lib = self.roles.with_workspace(std::path::Path::new(&ws.path));
        let mut role = role_from_proposed(&pr, &roles_dir);
        let before = lib.get(&pr.name).cloned();
        if let Some(b) = &before { keep_unsent(&mut role, &pr, b); }
        let path = lib.write_role(&roles_dir, &role)
            .map_err(|e| Status::internal(format!("write role: {e}")))?;
        // The old version may sit in a file of another name; two files for one
        // role would make it a matter of luck which one counts.
        if let Some(b) = &before {
            if b.scope == usta_roles::RoleScope::Workspace && b.source != path
                && std::fs::canonicalize(&b.source).ok() != std::fs::canonicalize(&path).ok() {
                let _ = std::fs::remove_file(&b.source);
            }
        }
        // A command the user just typed needs no second question. One that was
        // already in the project's file does: they may not have noticed it.
        let cmd = role.cli_command.trim();
        if !cmd.is_empty() && before.as_ref().map(|b| b.cli_command.trim()) != Some(cmd) {
            self.db.approve(&ws.id, &role.name, trust::COMMAND, cmd, now_ms())
                .map_err(|e| Status::internal(e.to_string()))?;
        }
        role.source = path.clone();
        Ok(Response::new(AddRoleResponse {
            role: Some(role_to_pb(&role)),
            written_path: path.to_string_lossy().into_owned(),
        }))
    }

    async fn delete_role(
        &self,
        req: Request<DeleteRoleRequest>,
    ) -> Result<Response<Empty>, Status> {
        let r = req.into_inner();
        let name = r.role_name.trim().to_string();
        if name.is_empty() {
            return Err(Status::invalid_argument("role_name required"));
        }
        let db = self.db.clone();
        let ws_id = r.workspace_id.clone();
        let workspaces = tokio::task::spawn_blocking(move || db.list_workspaces())
            .await.unwrap().map_err(|e| Status::internal(e.to_string()))?;
        let ws = workspaces.into_iter().find(|w| w.id == ws_id)
            .ok_or_else(|| Status::not_found(format!("workspace '{ws_id}' not found")))?;
        let roles_dir = std::path::PathBuf::from(&ws.path).join(".usta").join("roles");
        // Try both .yaml and .yml; ignore not-found.
        for ext in ["yaml", "yml"] {
            let p = roles_dir.join(format!("{name}.{ext}"));
            let _ = std::fs::remove_file(&p);
        }
        self.close_terminals_of(&ws.id, |role| role == name).await;
        Ok(Response::new(Empty {}))
    }

    type TeamChatStream = TeamStream;

    async fn team_chat(
        &self,
        req: Request<TeamChatRequest>,
    ) -> Result<Response<Self::TeamChatStream>, Status> {
        let r = req.into_inner();
        let lib = self.effective_roles(&r.workspace_id).await?;

        // Resolve mentions: explicit list, else parse from message.
        let mentions: Vec<String> = if !r.mentions.is_empty() {
            r.mentions
        } else {
            let parsed = parse_mentions(&r.user_msg);
            if parsed.is_empty() {
                return Err(Status::invalid_argument(
                    "no @mentions in message and no explicit mentions list",
                ));
            }
            parsed
        };

        let providers = self.providers.clone();
        let model_override = r.model;
        let user_msg = r.user_msg.clone();

        // Resolve each role + provider up front so we can fail fast.
        struct Plan {
            role_name: String,
            provider: usta_providers::DynProvider,
            request: ChatRequest,
        }
        let mut plans = Vec::new();
        for name in &mentions {
            let role = lib
                .get(name)
                .cloned()
                .ok_or_else(|| Status::not_found(format!("role '{name}' not found")))?;
            let model = if model_override.is_empty() {
                role.default_model.clone()
            } else {
                model_override.clone()
            };
            let provider = providers
                .get(&role.default_provider)
                .ok_or_else(|| Status::not_found(format!("provider '{}' not found", role.default_provider)))?;
            let req = ChatRequest {
                model,
                system: Some(role.system_prompt.clone()),
                messages: vec![ChatMessage::text("user", user_msg.clone())],
                max_tokens: Some(1024),
            };
            plans.push(Plan { role_name: role.name.clone(), provider, request: req });
        }

        // Multiplex per-role streams into one tagged TeamChatEvent stream.
        let (tx, rx) =
            tokio::sync::mpsc::channel::<Result<TeamChatEvent, Status>>(128);

        for plan in plans {
            let tx = tx.clone();
            tokio::spawn(async move {
                let name = plan.role_name.clone();
                let inner = match plan.provider.chat(plan.request).await {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = tx
                            .send(Ok(TeamChatEvent {
                                role: name.clone(),
                                text: String::new(),
                                done: true,
                                stop_reason: String::new(),
                                error: e.to_string(),
                            }))
                            .await;
                        return;
                    }
                };
                let mut s = inner;
                while let Some(item) = s.next().await {
                    match item {
                        Ok(ChatDelta::Text(t)) => {
                            if tx
                                .send(Ok(TeamChatEvent {
                                    role: name.clone(),
                                    text: t,
                                    done: false,
                                    stop_reason: String::new(),
                                    error: String::new(),
                                }))
                                .await
                                .is_err()
                            { return; }
                        }
                        Ok(ChatDelta::Done { stop_reason }) => {
                            let _ = tx
                                .send(Ok(TeamChatEvent {
                                    role: name.clone(),
                                    text: String::new(),
                                    done: true,
                                    stop_reason,
                                    error: String::new(),
                                }))
                                .await;
                            return;
                        }
                        Err(e) => {
                            let _ = tx
                                .send(Ok(TeamChatEvent {
                                    role: name.clone(),
                                    text: String::new(),
                                    done: true,
                                    stop_reason: String::new(),
                                    error: e.to_string(),
                                }))
                                .await;
                            return;
                        }
                    }
                }
            });
        }
        drop(tx);

        let stream = tokio_stream::wrappers::ReceiverStream::new(rx);
        Ok(Response::new(Box::pin(stream) as Self::TeamChatStream))
    }

    async fn list_tools(
        &self,
        req: Request<ListToolsRequest>,
    ) -> Result<Response<ToolList>, Status> {
        let r = req.into_inner();
        let items: Vec<PbTool> = if r.role_name.is_empty() {
            self.tools
                .iter()
                .map(|t| PbTool {
                    name: t.name.clone(),
                    kind: t.kind.as_str().into(),
                    description: t.description.clone(),
                    needs_approval: t.needs_approval,
                })
                .collect()
        } else {
            let lib = self.effective_roles(&r.workspace_id).await?;
            let role = lib
                .get(&r.role_name)
                .cloned()
                .ok_or_else(|| Status::not_found(format!("role '{}' not found", r.role_name)))?;
            self.tools
                .intersect(&role.allowed_tools)
                .map(|t| PbTool {
                    name: t.name.clone(),
                    kind: t.kind.as_str().into(),
                    description: t.description.clone(),
                    needs_approval: t.needs_approval,
                })
                .collect()
        };
        Ok(Response::new(ToolList { items }))
    }

    async fn propose_project(
        &self,
        req: Request<ProposeProjectRequest>,
    ) -> Result<Response<PbProjectProposal>, Status> {
        let r = req.into_inner();
        let pm = planner(&self.providers, &r.provider, &r.model, Job::Big).await?;

        // Attachments reach the PM two ways: visual ones as real vision
        // blocks, everything else as a text manifest appended to the idea.
        let idea_with_refs = format!("{}{}", r.idea, attachments::manifest(&r.attachments));
        let parts = attachments::content_parts(&r.attachments);
        let proposal = pm
            .propose_from_idea_with(&idea_with_refs, parts)
            .await
            .map_err(|e| Status::internal(format!("pm propose: {e:#}")))?;

        Ok(Response::new(proposal_to_pb(proposal)))
    }

    async fn generate_grill_questions(
        &self,
        req: Request<GrillQuestionsRequest>,
    ) -> Result<Response<GrillQuestionsResponse>, Status> {
        let r = req.into_inner();
        let proposal = r.proposal.ok_or_else(|| Status::invalid_argument("missing proposal"))?;
        let pm = planner(&self.providers, &r.provider, &r.model, Job::Small).await?;
        let proposal_json = serde_json::to_string(&pb_proposal_to_pm(&proposal))
            .map_err(|e| Status::internal(format!("serialize proposal: {e}")))?;
        let qs = pm.generate_grill_questions(&r.idea, &proposal_json)
            .await
            .map_err(|e| Status::internal(format!("grill: {e:#}")))?;
        let items = qs.into_iter().map(|q| PbGrillQuestion {
            id: q.id,
            question: q.question,
            rationale: q.rationale,
            options: q.options,
            allow_free_text: q.allow_free_text,
        }).collect();
        Ok(Response::new(GrillQuestionsResponse { items }))
    }

    async fn refine_proposal(
        &self,
        req: Request<RefineProposalRequest>,
    ) -> Result<Response<PbProjectProposal>, Status> {
        let r = req.into_inner();
        let current = r.current_proposal.ok_or_else(|| Status::invalid_argument("missing current_proposal"))?;
        let pm = planner(&self.providers, &r.provider, &r.model, Job::Big).await?;
        let proposal_json = serde_json::to_string(&pb_proposal_to_pm(&current))
            .map_err(|e| Status::internal(format!("serialize proposal: {e}")))?;
        // Build (question, answer, rationale) triples by id-match.
        let by_id: std::collections::HashMap<String, &PbGrillQuestion> =
            r.questions.iter().map(|q| (q.id.clone(), q)).collect();
        let pairs: Vec<(String, String, String)> = r.answers.iter()
            .filter_map(|a| by_id.get(&a.id).map(|q|
                (q.question.clone(), a.answer.clone(), q.rationale.clone())))
            .collect();
        let refined = pm.refine_proposal(&r.idea, &proposal_json, &pairs)
            .await
            .map_err(|e| Status::internal(format!("refine: {e:#}")))?;
        Ok(Response::new(proposal_to_pb(refined)))
    }

    async fn export_team(
        &self,
        req: Request<ExportTeamRequest>,
    ) -> Result<Response<ExportTeamResponse>, Status> {
        let r = req.into_inner();
        let lib = self.effective_roles(&r.workspace_id).await?;
        // Prefer workspace-scoped roles (THIS project's team); fall back to
        // everything visible when the workspace has no scaffolded team yet.
        let ws_roles: Vec<&RoleDef> = lib.iter()
            .filter(|x| matches!(x.scope, usta_roles::RoleScope::Workspace))
            .collect();
        let roles: Vec<&RoleDef> = if ws_roles.is_empty() { lib.iter().collect() } else { ws_roles };
        if roles.is_empty() {
            return Err(Status::failed_precondition("no roles to export"));
        }
        let tpl = TeamTemplate {
            usta_template: 1,
            name: if r.name.is_empty() { "usta-team".into() } else { r.name },
            description: r.description,
            roles: roles.into_iter().cloned().collect(),
        };
        let yaml = serde_yaml::to_string(&tpl)
            .map_err(|e| Status::internal(format!("serialize template: {e}")))?;
        Ok(Response::new(ExportTeamResponse { yaml }))
    }

    async fn import_team(
        &self,
        req: Request<ImportTeamRequest>,
    ) -> Result<Response<ImportTeamResponse>, Status> {
        let r = req.into_inner();
        let tpl: TeamTemplate = serde_yaml::from_str(&r.yaml)
            .map_err(|e| Status::invalid_argument(format!("bad template yaml: {e}")))?;
        if tpl.roles.is_empty() {
            return Err(Status::invalid_argument("template has no roles"));
        }
        let db = self.db.clone();
        let ws_id = r.workspace_id.clone();
        let workspaces = tokio::task::spawn_blocking(move || db.list_workspaces())
            .await.unwrap()
            .map_err(|e| Status::internal(e.to_string()))?;
        let ws = workspaces.into_iter().find(|w| w.id == ws_id)
            .ok_or_else(|| Status::not_found(format!("workspace '{}' not found", r.workspace_id)))?;
        let roles_dir = std::path::PathBuf::from(&ws.path).join(".usta").join("roles");
        if r.replace { purge_role_yamls(&roles_dir); }
        std::fs::create_dir_all(&roles_dir)
            .map_err(|e| Status::internal(format!("mkdir {}: {e}", roles_dir.display())))?;
        let mut lib = usta_roles::RoleLibrary::empty();
        let mut out: Vec<PbRole> = Vec::new();
        for mut role in tpl.roles {
            // Imported roles carry a stale `source` — write_role refreshes it.
            role.source = std::path::PathBuf::new();
            let path = lib.write_role(&roles_dir, &role)
                .map_err(|e| Status::internal(format!("write role {}: {e}", role.name)))?;
            role.source = path;
            role.scope = usta_roles::RoleScope::Workspace;
            out.push(role_to_pb(&role));
        }
        if r.replace {
            self.close_terminals_of(&ws.id, |role| !out.iter().any(|r| r.name == role)).await;
        }
        tracing::info!(n = out.len(), ws = %ws.path, "team template imported");
        Ok(Response::new(ImportTeamResponse { roles: out }))
    }

    async fn review_team(
        &self,
        req: Request<ReviewTeamRequest>,
    ) -> Result<Response<TeamReview>, Status> {
        let ws_id = req.into_inner().workspace_id;
        let lib = self.effective_roles(&ws_id).await?;
        let items = trust::pending(&self.db, &ws_id, &lib)
            .into_iter()
            .map(|i| TeamReviewItem { role: i.role, kind: i.kind.into(), text: i.text })
            .collect();
        Ok(Response::new(TeamReview { workspace_id: ws_id, items }))
    }

    async fn approve_team(&self, req: Request<TeamReview>) -> Result<Response<Empty>, Status> {
        let r = req.into_inner();
        for i in &r.items {
            info!(ws = %r.workspace_id, role = %i.role, kind = %i.kind, text = %i.text, "allowed by the user");
            self.db.approve(&r.workspace_id, &i.role, &i.kind, &i.text, now_ms())
                .map_err(|e| Status::internal(e.to_string()))?;
        }
        Ok(Response::new(Empty {}))
    }

    async fn merge_role_branch(
        &self,
        req: Request<MergeRoleBranchRequest>,
    ) -> Result<Response<MergeRoleBranchResponse>, Status> {
        let r = req.into_inner();
        if r.role.is_empty() {
            return Err(Status::invalid_argument("missing role"));
        }
        let db = self.db.clone();
        let ws_id = r.workspace_id.clone();
        let workspaces = tokio::task::spawn_blocking(move || db.list_workspaces())
            .await.unwrap()
            .map_err(|e| Status::internal(e.to_string()))?;
        let ws = workspaces.into_iter().find(|w| w.id == ws_id)
            .ok_or_else(|| Status::not_found(format!("workspace '{}' not found", r.workspace_id)))?;
        let safe = sanitize_role_name(&r.role);
        let (ok, output) = tokio::task::spawn_blocking(move || {
            merge::merge_role(std::path::Path::new(&ws.path), &safe)
        }).await.unwrap_or((false, "merge task panicked".into()));
        Ok(Response::new(MergeRoleBranchResponse { ok, output }))
    }

    async fn get_costs(
        &self,
        req: Request<GetCostsRequest>,
    ) -> Result<Response<CostReport>, Status> {
        let r = req.into_inner();
        let db = self.db.clone();
        let ws_id = r.workspace_id.clone();
        let workspaces = tokio::task::spawn_blocking(move || db.list_workspaces())
            .await.unwrap()
            .map_err(|e| Status::internal(e.to_string()))?;
        let ws = workspaces.into_iter().find(|w| w.id == ws_id)
            .ok_or_else(|| Status::not_found(format!("workspace '{}' not found", r.workspace_id)))?;
        let db = self.db.clone();
        let ws_id = r.workspace_id.clone();
        let terms = tokio::task::spawn_blocking(move || db.list_terminals(Some(&ws_id)))
            .await.unwrap()
            .map_err(|e| Status::internal(e.to_string()))?
            .into_iter()
            .filter(|t| !t.role.is_empty())
            .map(|t| costs::TermWindow {
                role: t.role,
                cwd: t.cwd,
                session_id: t.session_id,
                created_ms: t.created_unix_ms,
                closed_ms: t.closed_unix_ms,
            })
            .collect::<Vec<_>>();
        let ws_path = ws.path.clone();
        let usage = tokio::task::spawn_blocking(move || {
            let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
            costs::compute(&home, &ws_path, &terms)
        })
            .await
            .map_err(|e| Status::internal(format!("cost scan: {e}")))?;
        let mut roles: Vec<RoleCost> = usage.into_iter()
            .map(|(role, u)| RoleCost {
                role,
                vendor: u.vendor.to_string(),
                input_tokens: u.input,
                output_tokens: u.output,
                cache_read_tokens: u.cache_read,
                cache_write_tokens: u.cache_write,
                cost_usd: u.cost_usd,
                sessions: u.sessions,
            })
            .collect();
        roles.sort_by(|a, b| b.cost_usd.partial_cmp(&a.cost_usd).unwrap_or(std::cmp::Ordering::Equal));
        let total_usd = roles.iter().map(|x| x.cost_usd).sum();
        Ok(Response::new(CostReport { roles, total_usd }))
    }

    async fn scaffold_project(
        &self,
        req: Request<ScaffoldProjectRequest>,
    ) -> Result<Response<ScaffoldProjectResponse>, Status> {
        let r = req.into_inner();
        let proposal = r
            .proposal
            .ok_or_else(|| Status::invalid_argument("missing proposal"))?;
        if proposal.project_slug.trim().is_empty() {
            return Err(Status::invalid_argument("proposal.project_slug required"));
        }
        let parent = std::path::PathBuf::from(&r.parent_dir);
        if !parent.is_dir() {
            return Err(Status::invalid_argument(format!(
                "parent_dir not a directory: {}",
                parent.display()
            )));
        }
        let project_dir = parent.join(&proposal.project_slug);
        std::fs::create_dir_all(&project_dir)
            .map_err(|e| Status::internal(format!("mkdir {}: {e}", project_dir.display())))?;

        // Drop a README so the folder isn't empty.
        let readme = project_dir.join("README.md");
        if !readme.exists() {
            let mut body = String::new();
            body.push_str(&format!("# {}\n\n", proposal.project_name));
            body.push_str(&format!("{}\n\n", proposal.summary));
            if !proposal.first_steps.is_empty() {
                body.push_str("## First steps\n\n");
                body.push_str(&proposal.first_steps);
                body.push('\n');
            }
            let _ = std::fs::write(&readme, body);
        }

        // Land the user's reference material inside the new project BEFORE
        // the roles are written, so each brief can point at real paths.
        let mut atts = r.attachments.clone();
        attachments::persist(&project_dir.to_string_lossy(), &mut atts);
        let att_manifest = attachments::manifest(&atts);

        // Materialize roles.
        let roles_dir = project_dir.join(".usta").join("roles");
        purge_role_yamls(&roles_dir);
        std::fs::create_dir_all(&roles_dir)
            .map_err(|e| Status::internal(format!("mkdir {}: {e}", roles_dir.display())))?;
        let mut local = (*self.roles).clone();
        let mut written = Vec::new();
        for pr in &proposal.team {
            let mut role = role_from_proposed(pr, &roles_dir);
            if !att_manifest.is_empty() {
                role.kickoff = format!("{}\n{}", role.kickoff, att_manifest);
            }
            let path = local
                .write_role(&roles_dir, &role)
                .map_err(|e| Status::internal(format!("write role: {e}")))?;
            written.push(path.to_string_lossy().into_owned());
        }

        // Open as workspace.
        let db = self.db.clone();
        let project_str = project_dir.to_string_lossy().into_owned();
        let project_str_clone = project_str.clone();
        let existing = tokio::task::spawn_blocking(move || db.get_workspace_by_path(&project_str_clone))
            .await
            .unwrap()
            .map_err(|e| Status::internal(e.to_string()))?;
        let row = if let Some(mut r) = existing {
            r.opened_unix_ms = now_ms();
            let db = self.db.clone();
            let r2 = r.clone();
            tokio::task::spawn_blocking(move || db.upsert_workspace(&r2))
                .await
                .unwrap()
                .map_err(|e| Status::internal(e.to_string()))?;
            r
        } else {
            let row = usta_core::db::WorkspaceRow {
                id: format!("ws_{}", uuid::Uuid::new_v4().simple()),
                path: project_str,
                name: proposal.project_name.clone(),
                opened_unix_ms: now_ms(),
            };
            let db = self.db.clone();
            let row_clone = row.clone();
            tokio::task::spawn_blocking(move || db.upsert_workspace(&row_clone))
                .await
                .unwrap()
                .map_err(|e| Status::internal(e.to_string()))?;
            row
        };

        // Auto-orchestrate: publish feature.requested with the original
        // idea + first_steps and run PM to write kickoffs into role yamls.
        // This unblocks @product-manager (and other no-upstream roles) so
        // the workshop opens with a clear start point instead of a cycle.
        let kickoff_text = {
            let mut s = String::new();
            if !r.idea.trim().is_empty() {
                s.push_str(r.idea.trim());
                s.push_str("\n\n");
            } else if !proposal.summary.trim().is_empty() {
                s.push_str(proposal.summary.trim());
                s.push_str("\n\n");
            }
            if !proposal.first_steps.trim().is_empty() {
                s.push_str("First steps: ");
                s.push_str(proposal.first_steps.trim());
            }
            s.trim().to_string()
        };
        if !kickoff_text.is_empty() {
            let providers = self.providers.clone();
            let roles_lib = self.roles.clone();
            let db_arc = self.db.clone();
            let ws_id = row.id.clone();
            let ws_path = row.path.clone();
            let (provider_name, model) = (r.provider.clone(), r.model.clone());
            tokio::spawn(async move {
                let lib = roles_lib.with_workspace(std::path::Path::new(&ws_path));
                let mut team_yaml = String::new();
                for role in lib.iter() {
                    if role.scope != usta_roles::RoleScope::Workspace { continue; }
                    if let Ok(s) = serde_yaml::to_string(role) {
                        team_yaml.push_str(&format!("---\n{s}"));
                    }
                }
                // Always publish feature.requested first so UI reacts even
                // if PM call fails.
                let _ = db_arc.insert_event(&ws_id, "user", "feature.requested",
                    &kickoff_text, now_ms(), &[]);
                let Ok(pm) = planner(&providers, &provider_name, &model, Job::Small).await else { return };
                let Ok((plan_summary, plan)) = pm.orchestrate_feature(
                    &team_yaml, "(scaffold)", &kickoff_text).await else { return; };
                for (role_name, task) in &plan {
                    if let Some(role) = lib.get(role_name) {
                        let mut updated = role.clone();
                        updated.kickoff = task.clone();
                        if let Ok(yaml) = serde_yaml::to_string(&updated) {
                            let _ = std::fs::write(&updated.source, yaml);
                        }
                    }
                }
                let _ = db_arc.insert_event(&ws_id, "pm", "kickoff.plan.ready",
                    &plan_summary, now_ms(), &[]);
            });
        }

        Ok(Response::new(ScaffoldProjectResponse {
            workspace: Some(ws_to_pb(&row)),
            written_paths: written,
        }))
    }

    async fn publish_event(
        &self,
        req: Request<PublishEventRequest>,
    ) -> Result<Response<PbEvent>, Status> {
        let r = req.into_inner();
        if r.topic.trim().is_empty() {
            return Err(Status::invalid_argument("topic required"));
        }
        self.bus().announce(&r.workspace_id, &r.from_role, &r.topic, &r.summary).await
            .map(Response::new)
            .map_err(|e| Status::internal(e.to_string()))
    }

    async fn list_events(
        &self,
        req: Request<ListEventsRequest>,
    ) -> Result<Response<EventList>, Status> {
        let r = req.into_inner();
        let limit = if r.limit > 0 { r.limit as usize } else { 50 };
        let db = self.db.clone();
        let (ws, topics, after) = (r.workspace_id, r.topics, r.after_id);
        let rows = tokio::task::spawn_blocking(move || db.list_events(&ws, &topics, after, limit))
            .await
            .unwrap()
            .map_err(|e| Status::internal(e.to_string()))?;
        Ok(Response::new(EventList {
            items: rows
                .into_iter()
                .map(|e| PbEvent {
                    id: e.id,
                    workspace_id: e.workspace_id,
                    from_role: e.from_role,
                    topic: e.topic,
                    summary: e.summary,
                    created_unix_ms: e.created_unix_ms,
                    files_changed: e.files_changed,
                })
                .collect(),
        }))
    }

    async fn approve_tool(
        &self,
        req: Request<ApproveToolRequest>,
    ) -> Result<Response<Empty>, Status> {
        let r = req.into_inner();
        if let Some(tx) = self.approvals.lock().await.remove(&r.call_id) {
            let _ = tx.send(r.allow);
        }
        Ok(Response::new(Empty {}))
    }

    async fn get_rate_limit(
        &self,
        _req: Request<Empty>,
    ) -> Result<Response<RateLimitInfo>, Status> {
        let s = usta_providers::anthropic::current_rate_limit();
        Ok(Response::new(RateLimitInfo {
            limit: s.limit,
            remaining: s.remaining,
            reset_unix_ms: s.reset_unix_ms,
            tokens_in_remaining: s.tokens_in_remaining,
            tokens_out_remaining: s.tokens_out_remaining,
            last_updated_unix_ms: s.last_updated_ms,
        }))
    }

    async fn orchestrate_issue(
        &self,
        req: Request<OrchestrateIssueRequest>,
    ) -> Result<Response<OrchestrateFeatureResponse>, Status> {
        let r = req.into_inner();
        if r.topic.trim().is_empty() {
            return Err(Status::invalid_argument("issue topic required"));
        }
        let db = self.db.clone();
        let ws_id = r.workspace_id.clone();
        let ws = tokio::task::spawn_blocking(move || db.list_workspaces())
            .await.unwrap()
            .map_err(|e| Status::internal(e.to_string()))?
            .into_iter().find(|w| w.id == ws_id)
            .ok_or_else(|| Status::not_found("workspace not found"))?;
        let lib = self.roles.with_workspace(std::path::Path::new(&ws.path));
        let mut team_yaml = String::new();
        for r in lib.iter() {
            if r.scope != usta_roles::RoleScope::Workspace { continue; }
            if let Ok(s) = serde_yaml::to_string(r) { team_yaml.push_str(&format!("---\n{s}")); }
        }
        let db2 = self.db.clone();
        let ws_id2 = r.workspace_id.clone();
        let events = tokio::task::spawn_blocking(move || db2.list_events(&ws_id2, &[], 0, 200))
            .await.unwrap()
            .map_err(|e| Status::internal(e.to_string()))?;
        let event_log = events.iter()
            .map(|e| format!("@{} -> {}: {}", e.from_role, e.topic, e.summary))
            .collect::<Vec<_>>().join("\n");
        let pm = planner(&self.providers, &r.provider, &r.model, Job::Small).await?;
        let (summary, plan) = pm.orchestrate_issue(
            &team_yaml, &event_log, &r.from_role, &r.topic, &r.summary,
        ).await.map_err(|e| Status::internal(format!("pm orchestrate_issue: {e}")))?;
        let mut applied: Vec<PbAffectedRole> = Vec::new();
        for (role_name, task) in &plan {
            if let Some(role) = lib.get(role_name) {
                let mut updated = role.clone();
                updated.kickoff = task.clone();
                if let Ok(yaml) = serde_yaml::to_string(&updated) {
                    let _ = std::fs::write(&updated.source, yaml);
                }
                applied.push(PbAffectedRole { role_name: role_name.clone(), task: task.clone() });
            }
        }
        Ok(Response::new(OrchestrateFeatureResponse {
            plan_summary: summary,
            roles: applied,
        }))
    }

    async fn orchestrate_feature(
        &self,
        req: Request<OrchestrateFeatureRequest>,
    ) -> Result<Response<OrchestrateFeatureResponse>, Status> {
        let r = req.into_inner();
        if r.feature_text.trim().is_empty() {
            return Err(Status::invalid_argument("feature_text required"));
        }
        // Look up workspace
        let db = self.db.clone();
        let ws_id = r.workspace_id.clone();
        let ws = tokio::task::spawn_blocking(move || db.list_workspaces())
            .await.unwrap()
            .map_err(|e| Status::internal(e.to_string()))?
            .into_iter().find(|w| w.id == ws_id)
            .ok_or_else(|| Status::not_found("workspace not found"))?;
        let lib = self.roles.with_workspace(std::path::Path::new(&ws.path));
        // Build team yaml blob
        let mut team_yaml = String::new();
        for r in lib.iter() {
            if r.scope != usta_roles::RoleScope::Workspace { continue; }
            if let Ok(s) = serde_yaml::to_string(r) {
                team_yaml.push_str(&format!("---\n{s}"));
            }
        }
        // Event log
        let db2 = self.db.clone();
        let ws_id2 = r.workspace_id.clone();
        let events = tokio::task::spawn_blocking(move || db2.list_events(&ws_id2, &[], 0, 200))
            .await.unwrap()
            .map_err(|e| Status::internal(e.to_string()))?;
        let event_log = events.iter()
            .map(|e| format!("@{} -> {}: {}", e.from_role, e.topic, e.summary))
            .collect::<Vec<_>>().join("\n");
        // Provider + model
        let pm = planner(&self.providers, &r.provider, &r.model, Job::Small).await?;
        // Persist attachments into the workspace FIRST so the manifest can
        // cite real paths — the roles that pick this up need to open them.
        let mut atts = r.attachments.clone();
        attachments::persist(&ws.path, &mut atts);
        let feature_with_refs = format!("{}{}", r.feature_text, attachments::manifest(&atts));
        let parts = attachments::content_parts(&atts);
        let (summary, plan) = pm
            .orchestrate_feature_with(&team_yaml, &event_log, &feature_with_refs, parts)
            .await
            .map_err(|e| Status::internal(format!("pm orchestrate: {e}")))?;
        // Publish the request event itself — including attachment paths, so
        // the activity feed and every downstream role can see them.
        let files: Vec<String> = atts.iter()
            .filter(|a| !a.saved_path.is_empty())
            .map(|a| a.saved_path.clone())
            .collect();
        let _ = self.db.insert_event(&r.workspace_id, "user", "feature.requested", &feature_with_refs, now_ms(), &files);
        // For each affected role: write new kickoff into yaml
        let mut applied: Vec<PbAffectedRole> = Vec::new();
        for (role_name, task) in &plan {
            if let Some(role) = lib.get(role_name) {
                let mut updated = role.clone();
                updated.kickoff = task.clone();
                if let Ok(yaml) = serde_yaml::to_string(&updated) {
                    let _ = std::fs::write(&updated.source, yaml);
                }
                applied.push(PbAffectedRole {
                    role_name: role_name.clone(),
                    task: task.clone(),
                });
            }
        }
        Ok(Response::new(OrchestrateFeatureResponse {
            plan_summary: summary,
            roles: applied,
        }))
    }

    async fn regenerate_kickoff(
        &self,
        req: Request<RegenerateKickoffRequest>,
    ) -> Result<Response<RegenerateKickoffResponse>, Status> {
        let r = req.into_inner();
        if r.workspace_id.is_empty() || r.role_name.is_empty() {
            return Err(Status::invalid_argument("workspace_id and role_name required"));
        }
        // Look up workspace
        let db = self.db.clone();
        let ws_id = r.workspace_id.clone();
        let ws = tokio::task::spawn_blocking(move || db.list_workspaces())
            .await
            .unwrap()
            .map_err(|e| Status::internal(e.to_string()))?
            .into_iter()
            .find(|w| w.id == ws_id)
            .ok_or_else(|| Status::not_found("workspace not found"))?;
        // Load workspace-scoped roles
        let lib = self.roles.with_workspace(std::path::Path::new(&ws.path));
        let role = lib.get(&r.role_name)
            .ok_or_else(|| Status::not_found(format!("role '{}' not found", r.role_name)))?
            .clone();
        // Read role yaml from disk for the source-of-truth text
        let role_yaml = std::fs::read_to_string(&role.source)
            .unwrap_or_else(|_| serde_yaml::to_string(&role).unwrap_or_default());
        // Build event log
        let db2 = self.db.clone();
        let ws_id2 = r.workspace_id.clone();
        let events = tokio::task::spawn_blocking(move || db2.list_events(&ws_id2, &[], 0, 200))
            .await
            .unwrap()
            .map_err(|e| Status::internal(e.to_string()))?;
        let event_log = events.iter()
            .map(|e| format!("@{} -> {}: {}", e.from_role, e.topic, e.summary))
            .collect::<Vec<_>>()
            .join("\n");
        // Recent chat history for this role (last 12 assistant lines)
        let db3 = self.db.clone();
        let ws_id3 = r.workspace_id.clone();
        let role_name3 = r.role_name.clone();
        let hist = tokio::task::spawn_blocking(move || db3.list_agent_history(&ws_id3, &role_name3, 12))
            .await
            .unwrap()
            .map_err(|e| Status::internal(e.to_string()))?;
        let recent_work = hist.iter()
            .filter(|m| m.role == "assistant")
            .map(|m| m.content.chars().take(400).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n---\n");
        // Provider + model defaults
        let pm = planner(&self.providers, &r.provider, &r.model, Job::Small).await?;
        let new_kickoff = pm.regenerate_kickoff(&role_yaml, &event_log, &recent_work)
            .await
            .map_err(|e| Status::internal(format!("pm regen: {e}")))?;
        // Persist: overwrite role yaml with updated kickoff field
        let mut updated = role.clone();
        updated.kickoff = new_kickoff.clone();
        if let Ok(yaml) = serde_yaml::to_string(&updated) {
            let _ = std::fs::write(&updated.source, yaml);
        }
        Ok(Response::new(RegenerateKickoffResponse {
            role_name: r.role_name,
            kickoff: new_kickoff,
        }))
    }

    async fn get_history(
        &self,
        req: Request<GetHistoryRequest>,
    ) -> Result<Response<HistoryList>, Status> {
        let r = req.into_inner();
        let limit = if r.limit > 0 { r.limit as usize } else { 200 };
        let db = self.db.clone();
        let (ws, agent) = (r.workspace_id, r.agent_role);
        let rows = tokio::task::spawn_blocking(move || db.list_agent_history(&ws, &agent, limit))
            .await
            .unwrap()
            .map_err(|e| Status::internal(e.to_string()))?;
        Ok(Response::new(HistoryList {
            items: rows
                .into_iter()
                .map(|m| HistoryMessage {
                    role: m.role,
                    content: m.content,
                    created_unix_ms: m.created_unix_ms,
                })
                .collect(),
        }))
    }

    async fn search_workspace(
        &self,
        req: Request<SearchRequest>,
    ) -> Result<Response<SearchResults>, Status> {
        let r = req.into_inner();
        let k = if r.k > 0 { r.k as usize } else { 5 };
        let embedder = self.embedder().await?;
        let db = self.db.clone();
        let ws_id = r.workspace_id.clone();
        let query = r.query.clone();

        let hits = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let indexer = Indexer::new(db, embedder);
            indexer.search(&ws_id, &query, k)
        })
        .await
        .map_err(|e| Status::internal(format!("join: {e}")))?
        .map_err(|e| Status::internal(format!("search: {e}")))?;

        Ok(Response::new(SearchResults {
            items: hits
                .into_iter()
                .map(|h| PbSearchHit {
                    path: h.path,
                    start_line: h.start_line,
                    end_line: h.end_line,
                    snippet: h.snippet,
                    score: h.score,
                })
                .collect(),
        }))
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "ustad=info,tower=warn".into()),
        )
        .init();

    let args = Args::parse();
    let socket_path = args.socket.unwrap_or_else(default_socket_path);
    let data_dir = args.data_dir.unwrap_or_else(default_data_dir);
    let db_path = data_dir.join("usta.db");

    let db = Db::open(&db_path).context("open db")?;
    info!(db = %db_path.display(), "db ready");

    if socket_path.exists() {
        // Probe: if something accepts on this socket, another daemon is alive.
        // We refuse rather than stomp.
        if probe_socket_alive(&socket_path) {
            anyhow::bail!(
                "another ustad is already listening on {} — refusing to start",
                socket_path.display()
            );
        }
        std::fs::remove_file(&socket_path)
            .with_context(|| format!("removing stale socket {}", socket_path.display()))?;
    }
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let listener = UnixListener::bind(&socket_path)
        .with_context(|| format!("bind {}", socket_path.display()))?;
    let stream = UnixListenerStream::new(listener);

    info!(socket = %socket_path.display(), "ustad listening");

    db.close_stale_terminals(now_ms()).context("close stale terminals")?;
    if let Err(e) = db.prune_term_logs() { warn!(error = %e, "old terminal logs stay"); }

    let roles = RoleLibrary::load_defaults();
    info!(count = roles.len(), "roles loaded");

    let svc = UstaSvc {
        db: Arc::new(db),
        pty: Arc::new(PtyManager::new()),
        providers: Arc::new(ProviderRegistry::with_defaults()),
        embedder: Arc::new(OnceCell::new()),
        roles: Arc::new(roles),
        tools: Arc::new(ToolRegistry::with_defaults()),
        approvals: Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new())),
        socket_path: socket_path.to_string_lossy().into_owned(),
        started_unix_ms: now_ms(),
    };

    // Auto-completion watcher: detects when a role's CLI agent went idle
    // after finishing work but forgot to call publish_event via MCP.
    spawn_idle_watcher(svc.bus());

    // Agents must not outlive the daemon: nothing could show or stop them, and
    // they would go on spending tokens.
    let (pty, db) = (svc.pty.clone(), svc.db.clone());
    let sock = socket_path.clone();
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    let mut hup = signal(SignalKind::hangup())?;
    tokio::spawn(async move {
        tokio::select! { _ = term.recv() => {} _ = int.recv() => {} _ = hup.recv() => {} }
        info!("stopping: ending all agents");
        let _ = db.close_stale_terminals(now_ms());
        pty.close_all().await;
        let _ = tokio::task::spawn_blocking(usta_core::pty::end_own_children).await;
        let _ = std::fs::remove_file(&sock);
        std::process::exit(0);
    });

    if let Err(e) = Server::builder()
        .add_service(UstaServer::new(svc))
        .serve_with_incoming(stream)
        .await
    {
        warn!(error = %e, "server exited");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_usta_is_pre_approved() {
        // New project, and one set up by an earlier version that Claude Code
        // has since added permissions to.
        assert_eq!(allow_only_usta(json!({}), true), json!({"enabledMcpjsonServers": ["usta"]}));
        assert_eq!(
            allow_only_usta(json!({"enableAllProjectMcpServers": true, "permissions": {"allow": ["x"]}}), true),
            json!({"enabledMcpjsonServers": ["usta"], "permissions": {"allow": ["x"]}})
        );
        // The user's own choices stay.
        let own = json!({"enableAllProjectMcpServers": true, "enabledMcpjsonServers": ["usta", "db"]});
        assert_eq!(allow_only_usta(own.clone(), true), own);
        // A server that only borrows our name is not approved.
        assert_eq!(
            allow_only_usta(json!({"enabledMcpjsonServers": ["usta", "db"]}), false),
            json!({"enabledMcpjsonServers": ["db"]})
        );
    }

    #[test]
    fn each_cli_gets_its_brief() {
        let f = "/a b/.usta/agents/qa.md";
        let go = |c: &str, s: Session| with_brief(c, Cli::of(c).unwrap(), f, &s);
        let keyless = "unset ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN; ";
        assert_eq!(go("claude --model opus", Session::New("1".into())),
            format!("{keyless}claude --session-id 1 --append-system-prompt \"$(cat '{f}')\" --model opus"));
        assert!(go("claude", Session::Resume("1".into())).contains("claude --resume 1 --append"));
        assert_eq!(go("codex -m x", Session::None), format!("codex -c \"$(cat '{f}')\" -m x"));
        assert_eq!(go("aider --yes-always", Session::None), format!("aider --read '{f}' --yes-always"));
        assert_eq!(Cli::of("npm start"), None);
    }

    #[test]
    fn the_brief_says_where_the_role_works() {
        let role: RoleDef = serde_yaml::from_str(
            "name: front end\nsystem_prompt: p\ndefault_model: m\nhandoff_topics: {publishes: [ui.ready]}",
        ).unwrap();
        let own = render_role_brief(&role, "/p", "/p/.usta/worktrees/front-end", &["backend".into()], false);
        assert!(own.contains("working in /p/.usta/worktrees/front-end."));
        assert!(own.contains("`usta/front-end`") && own.contains("@backend"));
        assert!(!own.contains("Claude skills"));
        assert!(!render_role_brief(&role, "/p", "/p", &[], true).contains("worktree"));
    }

    #[test]
    fn an_edit_keeps_what_the_form_does_not_send() {
        let before: RoleDef = serde_yaml::from_str(
            "name: qa\nsystem_prompt: long and careful\ndefault_model: m\nkickoff: go\nautonomy: auto\npermissions: {exec: deny}",
        ).unwrap();
        let edit = |prompt: &str| {
            let sent = PbProposedRole { name: "qa".into(), system_prompt: prompt.into(), ..Default::default() };
            let mut r = role_from_proposed(&sent, std::path::Path::new("/tmp"));
            keep_unsent(&mut r, &sent, &before);
            r
        };
        let r = edit("");
        assert_eq!((r.system_prompt.as_str(), r.kickoff.as_str(), r.autonomy.as_str()), ("long and careful", "go", "auto"));
        assert_eq!(r.permissions.exec, Some(usta_roles::Permission::Deny));
        assert_eq!(edit("new").system_prompt, "new");
    }
}

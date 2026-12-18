//! Tokens and cost per role, read from the logs the CLIs keep on this Mac.
//! Nothing goes over the network.
//!
//!   claude:  ~/.claude/projects/<escaped-cwd>/<session>.jsonl, and
//!            <session>/subagents/*.jsonl for the agents it started
//!   codex:   ~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl
//!
//! Whose session it is: the terminal that started it (we choose the session
//! id), else the role whose own copy it ran in, else the role whose terminal
//! was open at the time, else "(shared)".
//!
//! Cost is what the API would charge: an estimate, and on a plan not a bill.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use usta_providers::models::{self, Price};

#[derive(Debug, Default, Clone)]
pub struct RoleUsage {
    pub vendor: &'static str,
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
    pub cost_usd: f64,
    pub sessions: i32,
}

/// A role's terminal, to tell whose session a log is.
#[derive(Default)]
pub struct TermWindow {
    pub role: String,
    pub cwd: String,
    pub session_id: String,
    pub created_ms: i64,
    pub closed_ms: Option<i64>,
}

/// The log of one Claude Code session started in `cwd`. It may not exist.
pub fn claude_session_file(cwd: &str, session_id: &str) -> Option<PathBuf> {
    if session_id.is_empty() { return None; }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    Some(claude_project_dir(&home, Path::new(cwd)).join(format!("{session_id}.jsonl")))
}

/// Where Claude Code keeps the sessions started in `cwd`. It goes by the real
/// path, so links in it are followed first.
fn claude_project_dir(home: &Path, cwd: &Path) -> PathBuf {
    home.join(".claude/projects").join(escape_cwd(&real(cwd).to_string_lossy()))
}

fn real(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// Claude Code's project-dir escaping: every char outside [A-Za-z0-9-]
/// becomes '-'. "/a/b c" → "-a-b-c".
fn escape_cwd(p: &str) -> String {
    p.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
        .collect()
}

pub fn parse_iso_ms(ts: &str) -> Option<i64> {
    // "2026-06-12T13:21:51.123Z" → epoch ms. Cheap manual parse (UTC only).
    let b = ts.as_bytes();
    if b.len() < 19 { return None; }
    let num = |s: &str| s.parse::<i64>().ok();
    let (y, mo, d) = (num(&ts[0..4])?, num(&ts[5..7])?, num(&ts[8..10])?);
    let (h, mi, s) = (num(&ts[11..13])?, num(&ts[14..16])?, num(&ts[17..19])?);
    // days since epoch (civil algorithm)
    let y1 = if mo <= 2 { y - 1 } else { y };
    let era = if y1 >= 0 { y1 } else { y1 - 399 } / 400;
    let yoe = y1 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + h) * 60 + mi) * 60_000 + s * 1000)
}

/// Whose terminal was open when a session started at `start_ms`?
fn attribute(start_ms: i64, terms: &[TermWindow]) -> Option<String> {
    terms
        .iter()
        .filter(|t| {
            let end = t.closed_ms.unwrap_or(i64::MAX).saturating_add(15_000);
            // Session may begin a moment before our DB row lands.
            start_ms >= t.created_ms - 15_000 && start_ms <= end
        })
        .min_by_key(|t| (start_ms - t.created_ms).abs())
        .map(|t| t.role.clone())
}

fn add(map: &mut HashMap<String, RoleUsage>, role: String, u: RoleUsage) {
    let e = map.entry(role).or_insert_with(|| RoleUsage { vendor: u.vendor, ..Default::default() });
    // A role that ran multiple CLIs shows "mixed", not whichever came last.
    if e.vendor != u.vendor { e.vendor = "mixed"; }
    e.input += u.input;
    e.output += u.output;
    e.cache_read += u.cache_read;
    e.cache_write += u.cache_write;
    e.cost_usd += u.cost_usd;
    e.sessions += u.sessions;
}

fn read(path: &Path) -> String {
    std::fs::read(path).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
}

fn jsonl_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    rd.filter_map(|e| e.ok()).map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .collect()
}

/// One answer of Claude, from its `message` object.
fn claude_usage(message: &serde_json::Value) -> RoleUsage {
    let usage = &message["usage"];
    let n = |v: &serde_json::Value| v.as_i64().unwrap_or(0);
    let input = n(&usage["input_tokens"]);
    let output = n(&usage["output_tokens"]);
    let cache_read = n(&usage["cache_read_input_tokens"]);
    let cache_write = n(&usage["cache_creation_input_tokens"]);
    // Kept for an hour costs twice the input price, for five minutes 1.25×.
    let hour = n(&usage["cache_creation"]["ephemeral_1h_input_tokens"]).min(cache_write);
    let Price { input: pi, cached: pc, output: po } =
        models::price(message["model"].as_str().unwrap_or(""), input + cache_read + cache_write);
    let tokens = input as f64 * pi + output as f64 * po + cache_read as f64 * pc
        + (cache_write - hour) as f64 * pi * 1.25 + hour as f64 * pi * 2.0;
    let fast = if usage["speed"] == "fast" { 2.0 } else { 1.0 };
    let searches = n(&usage["server_tool_use"]["web_search_requests"]) as f64 * 0.01;
    RoleUsage {
        vendor: "claude", input, output, cache_read, cache_write,
        cost_usd: tokens * fast / 1e6 + searches,
        sessions: 0,
    }
}

/// The answers in one Claude log, by message id, and when it began. An answer
/// takes a line per block, each repeating the usage so far: the last is whole.
fn claude_messages(path: &Path) -> (Vec<(String, RoleUsage)>, i64) {
    let mut started = None;
    let mut order: Vec<(String, RoleUsage)> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for (i, line) in read(path).lines().enumerate() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        if started.is_none() { started = v["timestamp"].as_str().and_then(parse_iso_ms); }
        let m = &v["message"];
        if !m["usage"].is_object() { continue; }
        let id = m["id"].as_str().map(String::from).unwrap_or_else(|| format!("{}:{i}", path.display()));
        match at.get(&id) {
            Some(&k) => order[k].1 = claude_usage(m),
            None => {
                at.insert(id.clone(), order.len());
                order.push((id, claude_usage(m)));
            }
        }
    }
    (order, started.unwrap_or(0))
}

fn claude(home: &Path, ws: &Path, terms: &[TermWindow], out: &mut HashMap<String, RoleUsage>) {
    let by_session: HashMap<&str, &str> = terms.iter()
        .filter(|t| !t.session_id.is_empty())
        .map(|t| (t.session_id.as_str(), t.role.as_str()))
        .collect();
    // The project itself, then the roles' own copies: those still there, and
    // those only our terminals remember.
    let ws_dir = claude_project_dir(home, ws);
    let mut dirs: HashMap<PathBuf, Option<String>> = HashMap::new();
    for t in terms.iter().filter(|t| !t.cwd.is_empty()) {
        dirs.insert(claude_project_dir(home, Path::new(&t.cwd)), Some(t.role.clone()));
    }
    for e in std::fs::read_dir(ws.join(".usta/worktrees")).into_iter().flatten().flatten() {
        dirs.insert(claude_project_dir(home, &e.path()), Some(e.file_name().to_string_lossy().into_owned()));
    }
    dirs.insert(ws_dir, None);

    let mut logs = Vec::new();
    for (dir, owner) in &dirs {
        for path in jsonl_in(dir) {
            let session = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let (mut messages, started) = claude_messages(&path);
            for sub in jsonl_in(&dir.join(&session).join("subagents")) {
                messages.extend(claude_messages(&sub).0);
            }
            let role = by_session.get(session.as_str()).map(|r| r.to_string())
                .or_else(|| owner.clone())
                .or_else(|| attribute(started, terms))
                .unwrap_or_else(|| "(shared)".into());
            let changed = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
            logs.push((started, changed, role, messages));
        }
    }
    // A resumed session may begin with a copy of the one it goes on from: an
    // answer counts once, for the session that had it first.
    logs.sort_by_key(|l| (l.0, l.1));
    let mut seen = std::collections::HashSet::new();
    for (_, _, role, messages) in logs {
        let mut sum = RoleUsage { vendor: "claude", ..Default::default() };
        for (id, u) in messages {
            if !seen.insert(id) { continue; }
            sum.input += u.input;
            sum.output += u.output;
            sum.cache_read += u.cache_read;
            sum.cache_write += u.cache_write;
            sum.cost_usd += u.cost_usd;
        }
        if sum.input + sum.output + sum.cache_read + sum.cache_write == 0 { continue; }
        sum.sessions = 1;
        add(out, role, sum);
    }
}

/// Where a Codex session ran and when it began, from the top of its log.
fn codex_start(path: &Path) -> Option<(String, i64)> {
    use std::io::BufRead;
    let file = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    for line in file.split(b'\n').take(10).flatten() {
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(&line) else { continue };
        let cwd = [&v["payload"]["cwd"], &v["cwd"]].into_iter().find_map(|c| c.as_str());
        if let Some(cwd) = cwd {
            return Some((cwd.into(), v["timestamp"].as_str().and_then(parse_iso_ms).unwrap_or(0)));
        }
    }
    None
}

/// Sum one Codex log. Its counts are running totals, so each step up is priced
/// by the model in use at the time.
fn codex_usage(text: &str) -> RoleUsage {
    let mut u = RoleUsage { vendor: "codex", sessions: 1, ..Default::default() };
    let mut model = String::new();
    let mut before = (0, 0, 0);
    for line in text.lines() {
        let is_context = line.contains("\"turn_context\"");
        if !is_context && !line.contains("total_token_usage") { continue; }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        if is_context {
            if let Some(m) = v["payload"]["model"].as_str() { model = m.into(); }
            continue;
        }
        let p = &v["payload"];
        let total = if p["info"]["total_token_usage"].is_object() { &p["info"]["total_token_usage"] } else { &p["total_token_usage"] };
        if !total.is_object() { continue; }
        let n = |k: &str| total[k].as_i64().unwrap_or(0);
        let now = (n("input_tokens"), n("cached_input_tokens"), n("output_tokens"));
        // Lower than before: it started counting again.
        if now.0 < before.0 || now.2 < before.2 { before = (0, 0, 0); }
        let (all, cached, output) = (now.0 - before.0, (now.1 - before.1).max(0), now.2 - before.2);
        let input = (all - cached).max(0);
        let price = models::price(if model.is_empty() { "gpt" } else { &model }, all);
        u.input += input;
        u.cache_read += cached;
        u.output += output;
        u.cost_usd += (input as f64 * price.input + cached as f64 * price.cached + output as f64 * price.output) / 1e6;
        before = now;
    }
    u
}

fn codex(home: &Path, ws: &Path, terms: &[TermWindow], out: &mut HashMap<String, RoleUsage>) {
    let ws = real(ws);
    let copies = ws.join(".usta/worktrees");
    let mut todo = vec![home.join(".codex/sessions")];
    let mut looked_at = 0;
    while let Some(dir) = todo.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
        // Folders are dates: the newest is taken first, so the cap below
        // leaves out the oldest.
        entries.sort();
        for p in entries {
            if p.is_dir() { todo.push(p); continue; }
            if !p.extension().is_some_and(|x| x == "jsonl") { continue; }
            looked_at += 1;
            if looked_at > 10_000 { return; }
            let Some((cwd, started)) = codex_start(&p) else { continue };
            let cwd = real(Path::new(&cwd));
            let own = cwd.strip_prefix(&copies).ok()
                .and_then(|rest| rest.components().next())
                .map(|c| c.as_os_str().to_string_lossy().into_owned());
            if own.is_none() && cwd != ws { continue; }
            let u = codex_usage(&read(&p));
            if u.input + u.output + u.cache_read == 0 { continue; }
            add(out, own.or_else(|| attribute(started, terms)).unwrap_or_else(|| "(shared)".into()), u);
        }
    }
}

/// Usage of everything that ran in this workspace, by role.
pub fn compute(home: &Path, ws_path: &str, terms: &[TermWindow]) -> HashMap<String, RoleUsage> {
    let mut out = HashMap::new();
    claude(home, Path::new(ws_path), terms, &mut out);
    codex(home, Path::new(ws_path), terms, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(role: &str, created_ms: i64, closed_ms: Option<i64>) -> TermWindow {
        TermWindow { role: role.into(), created_ms, closed_ms, ..Default::default() }
    }

    /// A home folder and a project in it.
    fn home(name: &str) -> (PathBuf, PathBuf) {
        let h = std::env::temp_dir().join(format!("usta-costs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&h);
        std::fs::create_dir_all(h.join("project/.usta/worktrees/qa")).unwrap();
        let h = h.canonicalize().unwrap();
        (h.clone(), h.join("project"))
    }

    fn write(path: PathBuf, lines: &[String]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, lines.join("\n")).unwrap();
    }

    fn line(id: &str, out: i64) -> String {
        serde_json::json!({
            "timestamp": "2026-12-01T10:00:00Z",
            "message": { "id": id, "model": "claude-opus-5-5", "usage": { "input_tokens": 10, "output_tokens": out } },
        }).to_string()
    }

    #[test]
    fn an_answer_counts_once_with_its_last_numbers() {
        let (h, ws) = home("once");
        let dir = claude_project_dir(&h, &ws);
        write(dir.join("a.jsonl"), &[line("m1", 6), line("m1", 215), line("m2", 5), "broken".into()]);
        // The same session, gone on from in a new file.
        write(dir.join("b.jsonl"), &[line("m1", 215), line("m2", 5)]);
        // And an agent it started.
        write(dir.join("a/subagents/agent-1.jsonl"), &[line("m3", 80)]);
        let all = compute(&h, ws.to_str().unwrap(), &[]);
        let u = &all["(shared)"];
        assert_eq!((u.input, u.output, u.sessions), (30, 300, 1));
        assert!((u.cost_usd - (30.0 * 4.0 + 300.0 * 20.0) / 1e6).abs() < 1e-9);
    }

    #[test]
    fn a_session_goes_to_the_role_that_started_it() {
        let (h, ws) = home("who");
        write(claude_project_dir(&h, &ws).join("s1.jsonl"), &[line("m1", 1)]);
        write(claude_project_dir(&h, &ws.join(".usta/worktrees/qa")).join("s2.jsonl"), &[line("m2", 2)]);
        write(claude_project_dir(&h, &ws.join(".usta/worktrees/gone")).join("s3.jsonl"), &[line("m3", 3)]);
        let at = parse_iso_ms("2026-12-01T10:00:00Z").unwrap();
        let cwd = ws.to_string_lossy().into_owned();
        let terms = [
            TermWindow { session_id: "s1".into(), cwd: cwd.clone(), ..term("backend", at - 900_000, None) },
            // Opened closer to the session, but it isn't this one's.
            TermWindow { cwd: cwd.clone(), ..term("frontend", at, None) },
            TermWindow { cwd: format!("{cwd}/.usta/worktrees/gone"), ..term("docs", 1, Some(2)) },
        ];
        let all = compute(&h, &cwd, &terms);
        assert_eq!(all["backend"].output, 1);
        assert_eq!(all["qa"].output, 2);
        assert_eq!(all["docs"].output, 3);
        assert_eq!(all.len(), 3);
    }

    #[test]
    fn cache_and_speed_have_their_own_prices() {
        let m = |usage: serde_json::Value| claude_usage(&serde_json::json!({ "model": "claude-sonnet-5-5", "usage": usage })).cost_usd;
        let close = |a: f64, b: f64| assert!((a - b).abs() < 1e-9, "{a} is not {b}");
        close(m(serde_json::json!({ "cache_read_input_tokens": 1_000_000 })), 0.10);
        close(m(serde_json::json!({ "cache_creation_input_tokens": 1_000_000 })), 2.50);
        close(m(serde_json::json!({
            "cache_creation_input_tokens": 1_000_000,
            "cache_creation": { "ephemeral_5m_input_tokens": 400_000, "ephemeral_1h_input_tokens": 600_000 }
        })), 3.40);
        close(m(serde_json::json!({ "output_tokens": 1_000_000, "speed": "fast" })), 20.0);
        close(m(serde_json::json!({ "server_tool_use": { "web_search_requests": 3 } })), 0.03);
    }

    #[test]
    fn codex_totals_are_priced_by_the_model_in_use() {
        let (h, ws) = home("codex");
        let model = |m: &str| serde_json::json!({ "type": "turn_context", "payload": { "model": m } }).to_string();
        let total = |i: i64, c: i64, o: i64| serde_json::json!({ "type": "event_msg", "payload": { "type": "token_count", "info": {
            "total_token_usage": { "input_tokens": i, "cached_input_tokens": c, "output_tokens": o } } } }).to_string();
        let meta = |cwd: String| serde_json::json!({ "timestamp": "2026-12-01T10:00:00Z", "type": "session_meta", "payload": { "cwd": cwd } }).to_string();
        let lines = [
            meta(format!("{}/.usta/worktrees/qa", ws.display())),
            model("gpt-6.2-sol"), total(1000, 600, 100), total(1000, 600, 100),
            model("gpt-6.3-astra"), total(1500, 600, 200),
        ];
        write(h.join(".codex/sessions/2026/12/01/rollout-1.jsonl"), &lines);
        // Another project, whose name begins the same.
        write(h.join(".codex/sessions/2026/12/01/rollout-2.jsonl"), &[meta(format!("{}-two", ws.display())), total(9, 0, 9)]);
        let all = compute(&h, ws.to_str().unwrap(), &[]);
        assert_eq!(all.len(), 1);
        let u = &all["qa"];
        assert_eq!((u.input, u.cache_read, u.output), (900, 600, 200));
        let want = (400.0 * 2.0 + 600.0 * 0.10 + 100.0 * 10.0 + 500.0 * 8.0 + 100.0 * 40.0) / 1e6;
        assert!((u.cost_usd - want).abs() < 1e-9);
    }

    #[test]
    fn iso_parse_roundtrip() {
        // 2026-06-12T13:21:51Z
        let ms = parse_iso_ms("2026-06-12T13:21:51.123Z").unwrap();
        assert_eq!(ms % 60_000, 51_000); // seconds land intact
        assert!(ms > 1_700_000_000_000); // after 2023
    }

    #[test]
    fn escape_matches_claude_convention() {
        assert_eq!(
            escape_cwd("/Users/danial/Usta /calculator-test/calc-hub"),
            "-Users-danial-Usta--calculator-test-calc-hub"
        );
    }

    #[test]
    fn attribution_picks_nearest_open_window() {
        let terms = vec![term("frontend", 1_000, Some(50_000)), term("backend", 30_000, None)];
        assert_eq!(attribute(2_000, &terms).unwrap(), "frontend");
        assert_eq!(attribute(31_000, &terms).unwrap(), "backend");
        assert_eq!(attribute(500_000, &terms).unwrap(), "backend"); // only open window
    }
}

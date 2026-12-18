//! Has a role finished? Read from what its agent printed.
//!
//! An agent should call `publish_event` itself. When it forgets, it usually
//! still prints the marker its brief asks for: `[[handoff: topic | summary]]`.
//! Anything weaker than that is only a hint, and is used with care: a wrong
//! "done" starts the next roles on work that isn't there.

use std::collections::HashSet;
use usta_core::db::EventRow;

/// Quiet time before something the agent said outright counts.
const SAID_MS: i64 = 8_000;
/// Quiet time before we read anything into softer signs.
const HINT_MS: i64 = 60_000;
/// An agent often calls `publish_event` and then prints the marker as well.
const SAME_NEWS_MS: i64 = 10 * 60_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub topic: String,
    pub summary: String,
}

/// A marker with the time it was written, from the CLI's own session log.
#[derive(Debug, Clone)]
pub struct Logged {
    pub topic: String,
    pub summary: String,
    pub at_ms: i64,
}

/// Markers already dealt with, per terminal. TUIs draw the same text again and
/// again, and a resumed session prints the old conversation once more.
pub type Seen = HashSet<(String, String)>;

pub struct Check<'a> {
    pub role: &'a str,
    /// Topics the role declares. Nothing else is ever published.
    pub publishes: &'a [String],
    /// Recent output as plain text.
    pub text: &'a str,
    /// The part printed since the last problem was reported.
    pub round_text: &'a str,
    pub logged: &'a [Logged],
    /// The project's recent events, oldest first.
    pub events: &'a [EventRow],
    pub quiet_ms: i64,
    pub now_ms: i64,
}

/// Topics a role has finished, and not announced yet. `worked` tells whether
/// its files changed; it is only asked when the answer matters.
pub fn detect(c: &Check, seen: &mut Seen, worked: impl FnOnce() -> bool) -> Vec<Finding> {
    if c.quiet_ms < SAID_MS || c.publishes.is_empty() { return vec![]; }

    let mut found: Vec<Finding> = Vec::new();
    let mut add = |topic: &str, summary: &str, at: i64, fresh: bool| {
        let Some(topic) = declared(c.publishes, topic) else { return };
        if !fresh || announced_lately(c, topic, at) { return; }
        found.retain(|f| f.topic != topic);
        found.push(Finding { topic: topic.into(), summary: summary.into() });
    };
    for m in c.logged {
        let key = declared(c.publishes, &m.topic).unwrap_or(&m.topic).to_string();
        let fresh = seen.insert((key.clone(), format!("@{}", m.at_ms)));
        seen.insert((key, normal(&m.summary)));
        add(&m.topic, &m.summary, m.at_ms, fresh);
    }
    for (topic, summary) in handoffs(c.text) {
        let key = declared(c.publishes, &topic).unwrap_or(&topic).to_string();
        let fresh = seen.insert((key, normal(&summary)));
        add(&topic, &summary, c.now_ms, fresh);
    }
    if !found.is_empty() { return one_outcome(found); }

    // Softer signs, only for topics still open in this round.
    let round = last_problem_ms(c.events);
    if c.now_ms - c.quiet_ms < round { return vec![]; }
    let open: Vec<&String> = c.publishes.iter()
        .filter(|t| !c.events.iter().any(|e| {
            e.from_role == c.role && e.topic.eq_ignore_ascii_case(t) && e.created_unix_ms >= round
        }))
        .collect();
    let said: Vec<Finding> = c.round_text.lines()
        .filter_map(|l| {
            let l = unbullet(l);
            let topic = said_published(l)
                .or((c.quiet_ms >= HINT_MS).then_some(l))?;
            open.iter().find(|t| t.eq_ignore_ascii_case(topic))
        })
        .map(|t| Finding {
            topic: t.to_string(),
            summary: "announced in the terminal".into(),
        })
        .collect();
    if !said.is_empty() { return one_outcome(said); }

    // "Done", with files to show for it. Only when there is no question which
    // topic that means: never a guess between passing and failing.
    if c.quiet_ms >= HINT_MS && open.len() == 1 && !waits_for_answer(c.round_text)
        && !is_problem(open[0]) && !c.publishes.iter().any(|t| rivals(t, open[0]))
        && says_done(c.round_text) && worked()
    {
        return vec![Finding {
            topic: open[0].clone(),
            summary: format!("[inferred] @{} went quiet after saying it was done", c.role),
        }];
    }
    vec![]
}

/// A topic that reports a problem, so earlier roles have to look again.
pub fn is_problem(topic: &str) -> bool {
    let t = topic.to_lowercase();
    [".failing", ".failed", ".finding", ".rejected", ".rolled_back", ".broken", ".blocked"]
        .iter().any(|s| t.ends_with(s))
}

/// When the current round began: the last problem or new feature request.
pub fn last_problem_ms(events: &[EventRow]) -> i64 {
    events.iter()
        .filter(|e| e.topic == "feature.requested" || is_problem(&e.topic))
        .map(|e| e.created_unix_ms)
        .max().unwrap_or(0)
}

fn announced_lately(c: &Check, topic: &str, at_ms: i64) -> bool {
    c.events.iter().rev()
        .find(|e| e.from_role == c.role && e.topic.eq_ignore_ascii_case(topic))
        .is_some_and(|e| {
            let reopened = c.events.iter().any(|o| {
                o.id > e.id && o.from_role != c.role && o.created_unix_ms <= at_ms
                    && (o.topic == "feature.requested" || is_problem(&o.topic))
            });
            !reopened && (at_ms - e.created_unix_ms).abs() < SAME_NEWS_MS
        })
}

/// `tests.passing` and `tests.failing` can't both be true.
fn rivals(a: &str, b: &str) -> bool {
    let area = |t: &str| t.rsplit_once('.').map(|(a, _)| a.to_lowercase());
    a != b && area(a).is_some() && area(a) == area(b) && is_problem(a) != is_problem(b)
}

/// Of two rival outcomes, keep the one said last.
fn one_outcome(found: Vec<Finding>) -> Vec<Finding> {
    let mut out: Vec<Finding> = Vec::new();
    for f in found {
        out.retain(|o| o.topic != f.topic && !rivals(&o.topic, &f.topic));
        out.push(f);
    }
    out
}

/// The declared topic an agent meant. Agents drop or add a leading part
/// (`ready` or `backend.api.ready` for `api.ready`); fine if only one fits.
pub fn declared<'a>(publishes: &'a [String], said: &str) -> Option<&'a str> {
    let s = said.trim().to_lowercase();
    if s.is_empty() { return None; }
    if let Some(t) = publishes.iter().find(|t| t.to_lowercase() == s) { return Some(t); }
    let mut near = publishes.iter().filter(|t| {
        let t = t.to_lowercase();
        t.ends_with(&format!(".{s}")) || s.ends_with(&format!(".{t}"))
    });
    match (near.next(), near.next()) {
        (Some(t), None) => Some(t),
        _ => None,
    }
}

/// Every `[[handoff: topic | summary]]` in `text`, also when the terminal
/// wrapped it over several lines.
pub fn handoffs(text: &str) -> Vec<(String, String)> {
    const OPEN: &str = "[[handoff:";
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        rest = &rest[start + OPEN.len()..];
        let Some(end) = rest.find("]]") else { break };
        // A marker cut short: carry on with the one that begins inside it.
        if rest[..end].contains(OPEN) { continue; }
        if let Some((topic, summary)) = rest[..end].split_once('|') {
            let summary = summary.split_whitespace().collect::<Vec<_>>().join(" ");
            let topic: String = topic.split_whitespace().collect();
            // `<topic>` is the pattern from the brief, not an announcement.
            if !topic.is_empty() && !summary.is_empty() && !topic.starts_with('<') {
                out.push((topic, summary));
            }
        }
        rest = &rest[end + 2..];
    }
    out
}

/// Markers in a Claude Code session log (one JSON object a line), from
/// `since_ms` on. Exact text and times, where the terminal only has a drawing.
pub fn logged_handoffs(log: &str, since_ms: i64) -> Vec<Logged> {
    let mut out = Vec::new();
    for line in log.lines().filter(|l| l.contains("[[handoff:")) {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        if v["type"] != "assistant" { continue; }
        let Some(at_ms) = v["timestamp"].as_str().and_then(crate::costs::parse_iso_ms) else { continue };
        if at_ms < since_ms { continue; }
        for block in v["message"]["content"].as_array().into_iter().flatten() {
            if block["type"] != "text" { continue; }
            for (topic, summary) in handoffs(block["text"].as_str().unwrap_or("")) {
                out.push(Logged { topic, summary, at_ms });
            }
        }
    }
    out
}

/// Seed `Seen` with markers from before this terminal.
pub fn remember(seen: &mut Seen, publishes: &[String], markers: impl IntoIterator<Item = (String, String)>) {
    for (topic, summary) in markers {
        let topic = declared(publishes, &topic).map(String::from).unwrap_or(topic);
        seen.insert((topic, normal(&summary)));
    }
}

fn normal(s: &str) -> String {
    s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
}

fn unbullet(line: &str) -> &str {
    line.trim_matches(|c: char| c.is_whitespace() || "⏺●•✓✔✅└⎿*->`".contains(c))
}

/// "Event api.ready published" → "api.ready". Not "will be published".
fn said_published(line: &str) -> Option<&str> {
    let mut w = line.split_whitespace();
    let first = w.next()?.trim_matches(':').to_lowercase();
    let second = w.next()?;
    let clean = |s: &'_ str| s.trim_matches(|c: char| "'\"`:,.!".contains(c)).to_string();
    let topic = match first.as_str() {
        "published" if clean(second).eq_ignore_ascii_case("event") => w.next()?,
        "published" => second,
        "event" => {
            let mut next = w.next().map(&clean).unwrap_or_default();
            if clean(second).eq_ignore_ascii_case("published") {
                return Some(line.split_whitespace().nth(2)?.trim_matches(|c: char| "'\"`:,.!".contains(c)));
            }
            while matches!(next.to_lowercase().as_str(), "has" | "been" | "was" | "is") {
                next = w.next().map(&clean).unwrap_or_default();
            }
            if !next.eq_ignore_ascii_case("published") { return None; }
            second
        }
        _ => return None,
    };
    Some(topic.trim_matches(|c: char| "'\"`:,.!".contains(c)))
}

fn says_done(text: &str) -> bool {
    text.lines().rev().filter(|l| !l.trim().is_empty()).take(60).any(|l| {
        let t = l.trim_start();
        let line = unbullet(l).to_lowercase();
        if line.starts_with("files created:") || line.starts_with("files modified:") { return true; }
        t.starts_with(['⏺', '●', '✓', '✔', '✅', '•'])
            && ["done", "all done", "finished", "complete", "task complete"].iter().any(|p| {
                line.strip_prefix(p).is_some_and(|r| matches!(r.chars().next(), None | Some('.' | '!' | ':')))
            })
    })
}

/// Quiet because it asked the user something, not because it finished.
fn waits_for_answer(text: &str) -> bool {
    let last: Vec<&str> = text.lines().rev().filter(|l| !l.trim().is_empty()).take(15).collect();
    last.iter().any(|l| {
        let l = l.to_lowercase();
        l.contains("do you want to") || l.contains("❯ 1.") || l.contains("(y/n)") || l.contains("[y/n]")
            || l.contains("allow command")
    })
}

/// What a terminal's bytes say, without colours and cursor moves. Programs
/// skip over blanks with the cursor, so a move right is a space and a move to
/// another line is a line break.
pub fn plain_text(raw: &[u8]) -> String {
    let raw = String::from_utf8_lossy(raw);
    let mut out = String::with_capacity(raw.len());
    let mut it = raw.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\x1b' => match it.next() {
                Some('[') => {
                    let mut args = String::new();
                    let mut end = None;
                    for c in it.by_ref() {
                        if ('\x40'..='\x7e').contains(&c) { end = Some(c); break; }
                        args.push(c);
                    }
                    match end {
                        Some('C') => {
                            let n = args.parse::<usize>().unwrap_or(1).clamp(1, 200);
                            out.extend(std::iter::repeat(' ').take(n));
                        }
                        Some('G' | '`') => out.push(' '),
                        Some('H' | 'f' | 'A' | 'B' | 'E' | 'F' | 'd') => out.push('\n'),
                        _ => {}
                    }
                }
                // Titles, links and the like: up to BEL or ESC \.
                Some(']' | 'P' | '_' | '^' | 'X') => {
                    while let Some(c) = it.next() {
                        if c == '\x07' { break; }
                        if c == '\x1b' { it.next_if_eq(&'\\'); break; }
                    }
                }
                Some('(' | ')' | '*' | '+' | '#') => { it.next(); }
                _ => {}
            },
            '\r' => {
                if it.peek() != Some(&'\n') { out.push('\n'); }
            }
            '\n' | '\t' => out.push(c),
            '\u{a0}' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn topics(t: &[&str]) -> Vec<String> { t.iter().map(|s| s.to_string()).collect() }

    fn event(id: i64, from: &str, topic: &str, at: i64) -> EventRow {
        EventRow {
            id, workspace_id: "w".into(), from_role: from.into(), topic: topic.into(),
            summary: "s".into(), created_unix_ms: at, files_changed: vec![],
        }
    }

    const NOW: i64 = 100_000_000;

    fn run(publishes: &[&str], text: &str, events: &[EventRow], quiet_ms: i64, seen: &mut Seen, worked: bool) -> Vec<String> {
        let p = topics(publishes);
        detect(&Check {
            role: "backend", publishes: &p, text, round_text: text, logged: &[], events, quiet_ms, now_ms: NOW,
        }, seen, || worked).into_iter().map(|f| f.topic).collect()
    }

    #[test]
    fn reads_a_drawn_marker() {
        // Colours, blanks skipped with the cursor, a wrapped line, a bullet.
        let raw = "\x1b]0;title\x07\x1b[38;5;153m⏺\x1b[1C[[handoff:\x1b[1Capi.ready\x1b[0m | REST endpoints\r\n\x1b[2Cfor Füße done]]\r\n";
        let text = plain_text(raw.as_bytes());
        assert_eq!(handoffs(&text), vec![("api.ready".into(), "REST endpoints for Füße done".into())]);
        assert!(text.starts_with("⏺ [["), "{text}");
    }

    #[test]
    fn the_pattern_in_the_brief_is_no_announcement() {
        assert!(handoffs("[[handoff: <topic> | <one-line summary>]]").is_empty());
        // A marker cut off by the start of the next one.
        assert_eq!(handoffs("[[handoff: a.b | x [[handoff: c.d | y]]"), vec![("c.d".into(), "y".into())]);
    }

    #[test]
    fn a_marker_counts_once_however_often_it_is_drawn() {
        let mut seen = Seen::new();
        let t = "[[handoff: api.ready | done]]";
        assert!(run(&["api.ready"], t, &[], 2_000, &mut seen, false).is_empty(), "still working");
        assert_eq!(run(&["api.ready"], t, &[], 9_000, &mut seen, false), ["api.ready"]);
        // Drawn again after a problem was reported: still the old news.
        let events = [event(1, "backend", "api.ready", NOW - 5), event(2, "qa", "tests.failing", NOW - 1)];
        assert!(run(&["api.ready"], t, &events, 9_000, &mut seen, false).is_empty());
        // The fix is new.
        let t = "[[handoff: api.ready | done]]\n[[handoff: api.ready | login fixed]]";
        assert_eq!(run(&["api.ready"], t, &events, 9_000, &mut seen, false), ["api.ready"]);
    }

    #[test]
    fn old_markers_of_a_resumed_session_are_not_news() {
        let mut seen = Seen::new();
        remember(&mut seen, &topics(&["api.ready"]), [("API.ready".into(), "All done.".into())]);
        assert!(run(&["api.ready"], "[[handoff: api.ready | all done]]", &[], 9_000, &mut seen, true).is_empty());
    }

    #[test]
    fn a_marker_after_publish_event_is_the_same_news() {
        let events = [event(1, "backend", "api.ready", NOW - 20_000)];
        assert!(run(&["api.ready"], "[[handoff: api.ready | x]]", &events, 9_000, &mut Seen::new(), false).is_empty());
    }

    #[test]
    fn publishes_the_declared_name_only() {
        let p = topics(&["api.ready", "db.ready", "docs.written"]);
        assert_eq!(declared(&p, "API.Ready"), Some("api.ready"));
        assert_eq!(declared(&p, "backend.api.ready"), Some("api.ready"));
        assert_eq!(declared(&p, "written"), Some("docs.written"));
        assert_eq!(declared(&p, "ready"), None, "two would fit");
        assert_eq!(declared(&p, "ritten"), None);
        assert_eq!(declared(&p, "deploy.ready"), None);
    }

    #[test]
    fn the_last_of_two_outcomes_wins() {
        let t = "[[handoff: tests.failing | 2 red]]\nfixed\n[[handoff: tests.passing | all green]]";
        assert_eq!(run(&["tests.passing", "tests.failing"], t, &[], 9_000, &mut Seen::new(), false), ["tests.passing"]);
    }

    #[test]
    fn prose_counts_only_when_it_says_so() {
        let one = |t: &str, quiet| run(&["api.ready"], t, &[], quiet, &mut Seen::new(), false);
        assert_eq!(one("⏺ Event api.ready has been published.", 9_000), ["api.ready"]);
        assert_eq!(one("Event published: api.ready", 9_000), ["api.ready"]);
        assert_eq!(one("Published event 'api.ready'", 9_000), ["api.ready"]);
        assert!(one("Event api.ready will be published later", 9_000).is_empty());
        assert!(one("Event api.ready is next. Nothing published yet.", 9_000).is_empty());
        // A bare topic needs a long silence, and the line to itself.
        assert!(one("• api.ready", 9_000).is_empty());
        assert_eq!(one("• api.ready", 61_000), ["api.ready"]);
        assert!(one("Publish api.ready when done", 61_000).is_empty());
    }

    #[test]
    fn never_guesses_an_outcome() {
        let mut s = Seen::new();
        let done = "⏺ Done. Files in place.";
        assert_eq!(run(&["api.ready"], done, &[], 61_000, &mut s, true), ["api.ready"]);
        assert!(run(&["api.ready"], done, &[], 61_000, &mut s, false).is_empty(), "no files changed");
        assert!(run(&["api.ready"], done, &[], 30_000, &mut s, true).is_empty(), "too soon");
        assert!(run(&["tests.passing", "tests.failing"], done, &[], 61_000, &mut s, true).is_empty());
        assert!(run(&["api.ready", "db.ready"], done, &[], 61_000, &mut s, true).is_empty());
        assert!(run(&["api.ready"], "⏺ Done with step 1", &[], 61_000, &mut s, true).is_empty());
        let asks = format!("{done}\nDo you want to create app.py?\n❯ 1. Yes");
        assert!(run(&["api.ready"], &asks, &[], 61_000, &mut s, true).is_empty());
        // Nothing printed since the problem: the old "done" is void.
        let events = [event(1, "qa", "tests.failing", NOW - 5_000)];
        assert!(run(&["api.ready"], done, &events, 61_000, &mut s, true).is_empty());
    }

    #[test]
    fn a_session_log_tells_repeated_words_apart() {
        let line = |ts: &str, kind: &str| serde_json::json!({
            "type": kind, "timestamp": ts,
            "message": {"content": [{"type": "text", "text": "ok\n[[handoff: tests.passing | all pass]]"}]}
        }).to_string();
        let log = [line("2026-12-17T10:00:00.000Z", "assistant"), line("2026-12-17T11:00:00.000Z", "user"),
                   line("2026-12-17T12:00:00.000Z", "assistant")].join("\n");
        let all = logged_handoffs(&log, 0);
        assert_eq!(all.len(), 2, "the user's own text does not count");
        assert_eq!(logged_handoffs(&log, all[1].at_ms).len(), 1);

        let p = topics(&["tests.passing"]);
        let mut seen = Seen::new();
        let mut go = |logged: &[Logged], events: &[EventRow]| detect(&Check {
            role: "qa", publishes: &p, text: "[[handoff: tests.passing | all pass]]", round_text: "",
            logged, events, quiet_ms: 9_000, now_ms: all[1].at_ms,
        }, &mut seen, || false).len();
        assert_eq!(go(&all[..1], &[]), 1);
        let events = [event(1, "qa", "tests.passing", all[0].at_ms)];
        assert_eq!(go(&all[..1], &events), 0);
        assert_eq!(go(&all, &events), 1, "same words, two hours later");
    }
}

//! Pty manager. Each terminal owns a portable_pty Master, a blocking reader
//! thread, and a blocking writer thread, bridged to async via tokio mpsc.

use nix::{sys::signal::{kill, Signal}, unistd::{getsid, Pid}};
use portable_pty::{CommandBuilder, NativePtySystem, PtySize, PtySystem};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc, Mutex};

#[derive(Debug, Clone)]
pub struct TerminalSpec {
    pub id: String,
    pub shell: String,
    pub cwd: String,
    pub cols: u16,
    pub rows: u16,
    /// When set, the pty runs `$shell -lc "<command>"` instead of an
    /// interactive shell (used to launch a CLI agent like `claude`/`aider`).
    pub command: Option<String>,
    /// Extra environment variables (e.g. USTA_* for the MCP bridge).
    pub extra_env: Vec<(String, String)>,
}

/// Output channel: every reader gets each chunk. broadcast so multiple
/// attachers can mirror the same pty (e.g. CLI + future UI).
pub type OutputRx = broadcast::Receiver<Vec<u8>>;

/// Cap of bytes kept in per-terminal scrollback for reattach replay.
const SCROLLBACK_CAP: usize = 256 * 1024;

pub struct Terminal {
    pub spec: TerminalSpec,
    /// Send bytes to write into pty master.
    input_tx: mpsc::Sender<Vec<u8>>,
    /// Subscribers receive output chunks from pty.
    output_tx: broadcast::Sender<Vec<u8>>,
    /// Resize handle.
    master: Arc<Mutex<Box<dyn portable_pty::MasterPty + Send>>>,
    /// Set true when child exits or terminal closed.
    closed: Arc<std::sync::atomic::AtomicBool>,
    /// Last ~256KB of output, replayed on each new attach so reattach
    /// after UI navigation shows history (pending prompts, output etc).
    scrollback: Arc<std::sync::Mutex<Vec<u8>>>,
    /// The process started in this pty. It leads its own session.
    pid: Option<i32>,
    /// Set once that process has been reaped: from then on macOS may give its
    /// pid to a stranger, so it must not be signalled any more.
    reaped: Arc<std::sync::atomic::AtomicBool>,
}

impl Terminal {
    pub fn id(&self) -> &str { &self.spec.id }

    pub async fn write(&self, data: &[u8]) -> anyhow::Result<()> {
        self.input_tx
            .send(data.to_vec())
            .await
            .map_err(|_| anyhow::anyhow!("pty input channel closed"))
    }

    pub fn subscribe(&self) -> OutputRx { self.output_tx.subscribe() }

    /// Snapshot of current scrollback. Caller should send this to a freshly
    /// attached client BEFORE relaying further `subscribe()` chunks.
    pub fn scrollback(&self) -> Vec<u8> {
        self.scrollback.lock().unwrap().clone()
    }

    /// Seed the scrollback with prior session bytes (replay across restarts).
    /// Call before any client attaches. Trims to SCROLLBACK_CAP.
    pub fn prepend_scrollback(&self, data: &[u8]) {
        let mut g = self.scrollback.lock().unwrap();
        let mut new = Vec::with_capacity(data.len() + g.len());
        new.extend_from_slice(data);
        new.extend_from_slice(&g);
        if new.len() > SCROLLBACK_CAP {
            let drop_n = new.len() - SCROLLBACK_CAP;
            new.drain(..drop_n);
        }
        *g = new;
    }

    pub async fn resize(&self, cols: u16, rows: u16) -> anyhow::Result<()> {
        let m = self.master.lock().await;
        m.resize(PtySize { cols, rows, pixel_width: 0, pixel_height: 0 })
            .map_err(|e| anyhow::anyhow!(e))?;
        Ok(())
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(std::sync::atomic::Ordering::Relaxed)
    }
}

pub struct PtyManager {
    terms: Mutex<HashMap<String, Arc<Terminal>>>,
}

impl PtyManager {
    pub fn new() -> Self { Self { terms: Mutex::new(HashMap::new()) } }

    pub async fn create(&self, spec: TerminalSpec) -> anyhow::Result<Arc<Terminal>> {
        let pty_system = NativePtySystem::default();
        let pair = pty_system
            .openpty(PtySize {
                cols: spec.cols.max(1),
                rows: spec.rows.max(1),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| anyhow::anyhow!(e))?;

        let mut cmd = CommandBuilder::new(&spec.shell);
        cmd.cwd(&spec.cwd);
        // Optional: launch a CLI agent via the login shell so PATH/aliases load.
        if let Some(command) = spec.command.as_ref().filter(|c| !c.trim().is_empty()) {
            cmd.arg("-lc");
            cmd.arg(command);
        }
        // pass through a minimal env
        cmd.env("TERM", std::env::var("TERM").unwrap_or_else(|_| "xterm-256color".into()));
        cmd.env("LANG", std::env::var("LANG").unwrap_or_else(|_| "en_US.UTF-8".into()));
        cmd.env("HOME", std::env::var("HOME").unwrap_or_default());
        cmd.env("PATH", std::env::var("PATH").unwrap_or_default());
        for (k, v) in &spec.extra_env {
            cmd.env(k, v);
        }

        let mut child = pair.slave.spawn_command(cmd).map_err(|e| anyhow::anyhow!(e))?;
        let pid = child.process_id().map(|p| p as i32);
        let reaped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // slave is owned by child via fd; we drop ours
        drop(pair.slave);

        let master = pair.master;
        let mut reader = master.try_clone_reader().map_err(|e| anyhow::anyhow!(e))?;
        let mut writer = master.take_writer().map_err(|e| anyhow::anyhow!(e))?;

        let (output_tx, _) = broadcast::channel::<Vec<u8>>(256);
        let (input_tx, mut input_rx) = mpsc::channel::<Vec<u8>>(64);

        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let scrollback = Arc::new(std::sync::Mutex::new(Vec::<u8>::with_capacity(SCROLLBACK_CAP)));

        // Reader thread (blocking).
        let out_tx = output_tx.clone();
        let closed_r = closed.clone();
        let sb = scrollback.clone();
        std::thread::Builder::new()
            .name(format!("pty-read-{}", spec.id))
            .spawn(move || {
                let mut buf = [0u8; 4096];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let chunk = buf[..n].to_vec();
                            // Append to scrollback ring; trim head when over cap.
                            {
                                let mut g = sb.lock().unwrap();
                                g.extend_from_slice(&chunk);
                                let len = g.len();
                                if len > SCROLLBACK_CAP {
                                    let drop_n = len - SCROLLBACK_CAP;
                                    g.drain(..drop_n);
                                }
                            }
                            let _ = out_tx.send(chunk);
                        }
                        Err(_) => break,
                    }
                }
                closed_r.store(true, std::sync::atomic::Ordering::Relaxed);
            })?;

        // Writer thread (blocking, pulls from async channel via blocking_recv).
        let closed_w = closed.clone();
        std::thread::Builder::new()
            .name(format!("pty-write-{}", spec.id))
            .spawn(move || {
                while let Some(data) = input_rx.blocking_recv() {
                    if writer.write_all(&data).is_err() { break; }
                    let _ = writer.flush();
                }
                closed_w.store(true, std::sync::atomic::Ordering::Relaxed);
            })?;

        // Wait-thread: reap child to mark closed.
        let closed_c = closed.clone();
        let reaped_c = reaped.clone();
        std::thread::Builder::new()
            .name(format!("pty-wait-{}", spec.id))
            .spawn(move || {
                let _ = child.wait();
                reaped_c.store(true, std::sync::atomic::Ordering::SeqCst);
                closed_c.store(true, std::sync::atomic::Ordering::Relaxed);
            })?;

        let term = Arc::new(Terminal {
            spec: spec.clone(),
            input_tx,
            output_tx,
            master: Arc::new(Mutex::new(master)),
            closed,
            scrollback,
            pid,
            reaped,
        });
        self.terms.lock().await.insert(spec.id.clone(), term.clone());
        Ok(term)
    }

    pub async fn get(&self, id: &str) -> Option<Arc<Terminal>> {
        self.terms.lock().await.get(id).cloned()
    }

    pub async fn list(&self) -> Vec<Arc<Terminal>> {
        self.terms.lock().await.values().cloned().collect()
    }

    /// Close terminals and end everything that runs in them.
    pub async fn close(&self, ids: &[String]) {
        let gone: Vec<_> = {
            let mut map = self.terms.lock().await;
            ids.iter().filter_map(|id| map.remove(id)).collect()
        };
        let _ = tokio::task::spawn_blocking(move || {
            let roots: Vec<i32> = gone.iter()
                .filter(|t| !t.reaped.load(std::sync::atomic::Ordering::SeqCst))
                .filter_map(|t| t.pid)
                .collect();
            if roots.is_empty() { return; }
            let table = process_table();
            // The whole session too: a command left in the background may no
            // longer have the agent as its parent.
            let mut pids = roots.clone();
            pids.extend(table.iter().map(|(pid, _)| *pid).filter(|p| {
                !roots.contains(p)
                    && getsid(Some(Pid::from_raw(*p))).is_ok_and(|s| roots.contains(&s.as_raw()))
            }));
            add_descendants(&mut pids, &table);
            end_processes(pids);
        }).await;
    }

    pub async fn close_all(&self) {
        let ids: Vec<String> = self.terms.lock().await.keys().cloned().collect();
        self.close(&ids).await;
    }
}

/// (pid, parent pid) of everything running.
fn process_table() -> Vec<(i32, i32)> {
    let Ok(out) = std::process::Command::new("/bin/ps").args(["-axo", "pid=,ppid="]).output() else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace().map(|w| w.parse::<i32>());
            Some((w.next()?.ok()?, w.next()?.ok()?))
        })
        .collect()
}

/// Add the children of `pids`, and theirs. Agents put their own commands in
/// separate process groups, so a signal to the terminal's group misses them.
fn add_descendants(pids: &mut Vec<i32>, table: &[(i32, i32)]) {
    let mut next = 0;
    while next < pids.len() {
        let parent = pids[next];
        for (pid, _) in table.iter().filter(|(_, pp)| *pp == parent) {
            if !pids.contains(pid) { pids.push(*pid); }
        }
        next += 1;
    }
}

/// Ask processes to stop, give them two seconds, then force what is left.
fn end_processes(mut pids: Vec<i32>) {
    let alive = |p: &i32| kill(Pid::from_raw(*p), None).is_ok();
    for p in &pids {
        // An interactive shell ignores TERM but not HUP.
        let _ = kill(Pid::from_raw(*p), Signal::SIGHUP);
        let _ = kill(Pid::from_raw(*p), Signal::SIGTERM);
    }
    for _ in 0..40 {
        pids.retain(alive);
        if pids.is_empty() { return; }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // They may have started more since the list was made. A stopped process
    // can't start another, so stop them until the list no longer grows.
    let mut stopped = 0;
    while stopped < pids.len() {
        for p in &pids[stopped..] {
            let _ = kill(Pid::from_raw(*p), Signal::SIGSTOP);
        }
        stopped = pids.len();
        add_descendants(&mut pids, &process_table());
    }
    for p in pids {
        let _ = kill(Pid::from_raw(p), Signal::SIGKILL);
    }
}

/// End everything this process has started. For the daemon's own exit.
pub fn end_own_children() {
    let me = std::process::id() as i32;
    let mut pids = vec![me];
    add_descendants(&mut pids, &process_table());
    pids.retain(|p| *p != me);
    end_processes(pids);
}

impl Default for PtyManager {
    fn default() -> Self { Self::new() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs(marker: &str) -> bool {
        std::process::Command::new("/usr/bin/pgrep").args(["-f", marker]).output().unwrap().status.success()
    }

    /// An agent that ignores polite signals and starts a command in a session
    /// of its own, `delay` seconds in: closing the terminal must end both.
    async fn close_ends_both(n: u32, delay: f32) {
        let secs = n * 10_000 + std::process::id() % 10_000;
        let (agent, child) = (format!("sleep {secs}1"), format!("sleep {secs}2"));
        let m = PtyManager::new();
        m.create(TerminalSpec {
            id: "t".into(), shell: "/bin/sh".into(), cwd: "/tmp".into(), cols: 80, rows: 24,
            command: Some(format!(
                "trap '' HUP TERM; perl -e 'use POSIX; select undef, undef, undef, {delay}; \
                 fork ? wait : (setsid, exec qw({child}))' & {agent}; true"
            )),
            extra_env: vec![],
        }).await.unwrap();
        // The perl line names the child's command, so `child` matches from the
        // moment perl runs, before it has forked.
        for _ in 0..200 {
            if runs(&agent) && runs(&child) { break; }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(runs(&agent) && runs(&child));
        m.close(&["t".into()]).await;
        assert!(m.get("t").await.is_none());
        for _ in 0..40 {
            if !runs(&agent) && !runs(&child) { break; }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(!runs(&agent), "agent still runs");
        assert!(!runs(&child), "its command still runs");
    }

    #[tokio::test]
    async fn close_ends_the_agent_and_what_it_started() {
        close_ends_both(4, 0.0).await;
    }

    #[tokio::test]
    async fn close_ends_what_starts_while_closing() {
        close_ends_both(5, 1.0).await;
    }
}

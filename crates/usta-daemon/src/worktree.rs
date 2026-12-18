//! Each role's own copy of the project: a git worktree on branch `usta/<role>`.
//!
//! Roles that share a folder overwrite each other; roles that don't can't see
//! each other's work. So what a role finishes is committed on its branch, and
//! brought into the copies of the roles that build on it.

use crate::merge::{self, git, text};
use std::path::{Path, PathBuf};

pub fn dir(ws: &Path, role: &str) -> PathBuf {
    ws.join(".usta/worktrees").join(crate::sanitize_role_name(role))
}

pub fn branch(role: &str) -> String {
    format!("usta/{}", crate::sanitize_role_name(role))
}

/// Create the role's copy, or reuse it. None when the project has no git repo
/// or no commit yet: the role then works in the project folder itself.
pub fn ensure(ws: &Path, role: &str) -> Option<PathBuf> {
    if !ws.join(".git").exists() { return None; }
    let wt = dir(ws, role);
    if wt.join(".git").exists() { return Some(wt); }
    let _ = std::fs::create_dir_all(wt.parent()?);
    crate::append_gitignore_line(ws, ".usta/worktrees/");
    // A folder deleted by hand leaves a record that blocks a new one.
    let _ = git(ws, &["worktree", "prune"]);
    let (b, path) = (branch(role), wt.to_string_lossy().into_owned());
    let out = if exists(ws, &b) {
        git(ws, &["worktree", "add", &path, &b])
    } else {
        git(ws, &["worktree", "add", "-b", &b, &path])
    };
    match out {
        Ok(o) if o.status.success() => Some(wt),
        Ok(o) => {
            tracing::warn!(role, err = %text(&o), "no worktree; using the project folder");
            None
        }
        Err(e) => {
            tracing::warn!(role, err = %e, "no git; using the project folder");
            None
        }
    }
}

fn exists(dir: &Path, branch: &str) -> bool {
    git(dir, &["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}")])
        .is_ok_and(|o| o.status.success())
}

/// Commit what a role has so far, so others can build on it.
pub fn save(wt: &Path, role: &str, topic: &str) {
    if let Err(e) = merge::commit_pending(wt, role, &format!("@{role}: {topic}")) {
        tracing::warn!(role, err = %e, "could not save the role's work");
    }
}

/// Bring the project's current state and the given roles' finished work into
/// the copy at `wt`. What conflicts is left out, whole, and named in the result.
pub fn bring_in(ws: &Path, wt: &Path, roles: &[String]) -> Vec<String> {
    let mut refs: Vec<(String, String)> = Vec::new();
    if let Ok(o) = git(ws, &["rev-parse", "--verify", "-q", "HEAD"]) {
        let head = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if !head.is_empty() { refs.push((head, "the project".into())); }
    }
    refs.extend(roles.iter().map(|r| (branch(r), format!("@{r}"))).filter(|(b, _)| exists(ws, b)));
    let mut left_out = Vec::new();
    for (what, name) in refs {
        if merge::unfinished(wt).is_some() { left_out.push(name); continue; }
        let msg = format!("bring in {name}'s work");
        match git(wt, &["merge", "--no-edit", "-m", &msg, &what]) {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                if merge::unfinished(wt) == Some("merge") { let _ = git(wt, &["merge", "--abort"]); }
                tracing::warn!(dir = %wt.display(), from = %name, err = %text(&o), "work not brought in");
                left_out.push(name);
            }
            Err(_) => left_out.push(name),
        }
    }
    left_out
}

/// Files changed in `root` since `since_ms`, committed or not. At most 40.
pub fn changed_files(root: &Path, since_ms: i64) -> Vec<String> {
    const MAX: usize = 40;
    let recent = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        // Deleted files have no time left to look at.
        .map_or(!p.exists(), |d| d.as_millis() as i64 >= since_ms);
    let mut out: Vec<String> = Vec::new();
    if root.join(".git").exists() {
        let mut push = |f: &str| {
            if !f.is_empty() && out.len() < MAX && !out.iter().any(|o| o == f) { out.push(f.into()); }
        };
        if let Ok(o) = git(root, &["status", "--porcelain", "-z", "--untracked-files=all"]) {
            let list = String::from_utf8_lossy(&o.stdout).into_owned();
            let mut parts = list.split('\0');
            while let Some(p) = parts.next() {
                let (Some(state), Some(file)) = (p.get(..2), p.get(3..)) else { continue };
                // A rename is followed by its old name.
                if state.contains(['R', 'C']) { parts.next(); }
                if recent(&root.join(file)) { push(file); }
            }
        }
        if since_ms > 0 {
            let since = format!("--since={}", since_ms / 1000);
            if let Ok(o) = git(root, &["log", "--no-merges", "--first-parent", &since, "--name-only", "-z", "--pretty=format:"]) {
                for f in String::from_utf8_lossy(&o.stdout).split('\0') { push(f.trim_start_matches('\n')); }
            }
        }
        return out;
    }
    fn walk(dir: &Path, root: &Path, recent: &dyn Fn(&Path) -> bool, out: &mut Vec<String>, depth: u32) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            if out.len() >= MAX { return; }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || name == "node_modules" || name == "target" { continue; }
            let path = entry.path();
            match entry.file_type() {
                Ok(t) if t.is_dir() && depth < 4 => walk(&path, root, recent, out, depth + 1),
                Ok(t) if t.is_file() && recent(&path) => {
                    if let Ok(rel) = path.strip_prefix(root) { out.push(rel.to_string_lossy().into_owned()); }
                }
                _ => {}
            }
        }
    }
    walk(root, root, &recent, &mut out, 0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(dir: &Path, args: &[&str]) { assert!(git(dir, args).unwrap().status.success(), "{args:?}"); }

    fn project() -> PathBuf {
        let d = std::env::temp_dir().join(format!("usta wt {}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&d).unwrap();
        sh(&d, &["init", "-q", "-b", "main"]);
        for (k, v) in [("user.email", "t@example.com"), ("user.name", "t"), ("commit.gpgsign", "false")] {
            sh(&d, &["config", k, v]);
        }
        std::fs::write(d.join("a.txt"), "base\n").unwrap();
        sh(&d, &["add", "-A"]);
        sh(&d, &["commit", "-qm", "base"]);
        d
    }

    #[test]
    fn a_role_gets_what_the_role_before_it_finished() {
        let d = project();
        let (back, front) = (ensure(&d, "backend").unwrap(), ensure(&d, "frontend").unwrap());
        std::fs::write(back.join("api.py"), "api\n").unwrap();
        std::fs::write(back.join(".mcp.json"), "{}").unwrap();
        std::fs::write(front.join("ui.js"), "not committed\n").unwrap();
        save(&back, "backend", "api.ready");
        assert!(bring_in(&d, &front, &["backend".into(), "nobody".into()]).is_empty());
        assert_eq!(std::fs::read_to_string(front.join("api.py")).unwrap(), "api\n");
        assert!(!front.join(".mcp.json").exists());
        assert_eq!(std::fs::read_to_string(front.join("ui.js")).unwrap(), "not committed\n");
        assert!(!d.join("api.py").exists(), "the project itself waits for a merge");
    }

    #[test]
    fn a_conflict_leaves_the_copy_as_it_was() {
        let d = project();
        let (back, front) = (ensure(&d, "backend").unwrap(), ensure(&d, "frontend").unwrap());
        std::fs::write(back.join("a.txt"), "back\n").unwrap();
        std::fs::write(front.join("a.txt"), "front\n").unwrap();
        save(&back, "backend", "x");
        save(&front, "frontend", "y");
        assert_eq!(bring_in(&d, &front, &["backend".into()]), ["@backend"]);
        assert_eq!(merge::unfinished(&front), None);
        assert_eq!(std::fs::read_to_string(front.join("a.txt")).unwrap(), "front\n");
    }

    #[test]
    fn a_copy_deleted_by_hand_comes_back() {
        let d = project();
        let wt = ensure(&d, "qa").unwrap();
        std::fs::remove_dir_all(&wt).unwrap();
        assert_eq!(ensure(&d, "qa"), Some(wt));
    }

    #[test]
    fn lists_recent_changes_in_a_worktree() {
        let d = project();
        let wt = ensure(&d, "qa").unwrap();
        assert!(changed_files(&wt, 0).is_empty());
        std::fs::create_dir(wt.join("new dir")).unwrap();
        std::fs::write(wt.join("new dir/ü.txt"), "x").unwrap();
        assert_eq!(changed_files(&wt, 1), ["new dir/ü.txt", "a.txt"], "a.txt was committed just now");
        assert!(changed_files(&wt, crate::now_ms() + 60_000).is_empty());
    }
}

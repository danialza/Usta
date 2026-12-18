//! Merging a role's branch into the project, without touching work the user
//! has under way.

use std::path::Path;
use std::process::{Command, Output};

pub fn git(dir: &Path, args: &[&str]) -> std::io::Result<Output> {
    Command::new("git").arg("-C").arg(dir).args(args).output()
}

pub fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

/// Something the user started in this checkout and has not finished.
pub fn unfinished(dir: &Path) -> Option<&'static str> {
    [
        ("MERGE_HEAD", "merge"),
        ("rebase-merge", "rebase"),
        ("rebase-apply", "rebase"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
    ]
    .into_iter()
    .find(|(file, _)| {
        git(dir, &["rev-parse", "--git-path", file])
            .ok()
            .filter(|o| o.status.success())
            .map(|o| dir.join(String::from_utf8_lossy(&o.stdout).trim()).exists())
            .unwrap_or(false)
    })
    .map(|(_, what)| what)
}

/// Commit what the role left in its worktree, minus the setup files Usta
/// itself put there: those would collide with the same files in the project.
pub fn commit_pending(wt: &Path, role: &str, message: &str) -> Result<(), String> {
    let run = |args: &[&str]| match git(wt, args) {
        Ok(o) if o.status.success() => Ok(o),
        Ok(o) => Err(text(&o)),
        Err(e) => Err(e.to_string()),
    };
    if let Some(what) = unfinished(wt) {
        return Err(format!("@{role} has a {what} in progress in its own folder. Finish it there first."));
    }
    run(&["add", "-A"])?;
    let added = run(&[
        "diff", "--cached", "--name-only", "--diff-filter=A", "-z", "--",
        ".mcp.json", ".claude/settings.local.json", ".usta/codex-mcp-*.sh", ".usta/agents/*",
    ])?;
    for f in String::from_utf8_lossy(&added.stdout).split('\0').filter(|f| !f.is_empty()) {
        run(&["reset", "-q", "--", f])?;
    }
    // Exit code 1 = there is something to commit.
    if git(wt, &["diff", "--cached", "--quiet"]).map(|o| o.status.success()).unwrap_or(true) {
        return Ok(());
    }
    run(&["commit", "-m", message]).map(|_| ())
}

/// Merge `usta/<role>` into the branch checked out in `ws`. `role` must
/// already be safe for a path. Returns (merged, what to tell the user).
pub fn merge_role(ws: &Path, role: &str) -> (bool, String) {
    if let Some(what) = unfinished(ws) {
        return (false, format!(
            "You have a {what} in progress in this project. Finish or cancel it first, then merge @{role}. Nothing was changed."
        ));
    }
    let wt = ws.join(".usta/worktrees").join(role);
    if wt.join(".git").exists() {
        if let Err(e) = commit_pending(&wt, role, &format!("wip(@{role}): auto-commit before merge")) {
            return (false, format!("Could not save @{role}'s latest work, so nothing was merged.\n{e}"));
        }
    }
    let branch = format!("usta/{role}");
    let msg = format!("merge @{role}'s branch ({branch})");
    match git(ws, &["merge", "--no-ff", &branch, "-m", &msg]) {
        Ok(o) if o.status.success() => (true, text(&o)),
        Ok(o) => {
            // Only ever undo the merge started here.
            if unfinished(ws) == Some("merge") {
                let _ = git(ws, &["merge", "--abort"]);
            }
            (false, text(&o))
        }
        Err(e) => (false, format!("git unavailable: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn sh(dir: &Path, args: &[&str]) -> String {
        let o = git(dir, args).unwrap();
        text(&o)
    }

    /// A project where `usta/qa` changed `a.txt` in its own worktree.
    fn project() -> PathBuf {
        let d = std::env::temp_dir().join(format!("usta-merge-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&d).unwrap();
        sh(&d, &["init", "-q", "-b", "main"]);
        sh(&d, &["config", "user.email", "t@example.com"]);
        sh(&d, &["config", "user.name", "t"]);
        sh(&d, &["config", "commit.gpgsign", "false"]);
        std::fs::write(d.join(".gitignore"), ".usta/worktrees/\n").unwrap();
        std::fs::write(d.join("a.txt"), "base\n").unwrap();
        std::fs::write(d.join("b.txt"), "base\n").unwrap();
        sh(&d, &["add", "-A"]);
        sh(&d, &["commit", "-qm", "base"]);
        sh(&d, &["worktree", "add", "-q", "-b", "usta/qa", ".usta/worktrees/qa"]);
        std::fs::write(d.join(".usta/worktrees/qa/a.txt"), "from qa\n").unwrap();
        d
    }

    fn read(d: &Path, f: &str) -> String { std::fs::read_to_string(d.join(f)).unwrap() }

    #[test]
    fn merges_and_leaves_setup_files_out() {
        let d = project();
        for dir in [d.clone(), d.join(".usta/worktrees/qa")] {
            std::fs::write(dir.join(".mcp.json"), "{}").unwrap();
        }
        let (ok, out) = merge_role(&d, "qa");
        assert!(ok, "{out}");
        assert_eq!(read(&d, "a.txt"), "from qa\n");
        assert!(!sh(&d, &["ls-files"]).contains(".mcp.json"));
    }

    #[test]
    fn keeps_the_users_unfinished_merge() {
        let d = project();
        sh(&d, &["checkout", "-qb", "mine"]);
        std::fs::write(d.join("b.txt"), "mine\n").unwrap();
        sh(&d, &["commit", "-qam", "mine"]);
        sh(&d, &["checkout", "-q", "main"]);
        std::fs::write(d.join("b.txt"), "main\n").unwrap();
        sh(&d, &["commit", "-qam", "main"]);
        sh(&d, &["merge", "mine"]);
        std::fs::write(d.join("b.txt"), "half resolved by hand\n").unwrap();

        let (ok, out) = merge_role(&d, "qa");
        assert!(!ok);
        assert!(out.contains("merge in progress"), "{out}");
        assert_eq!(read(&d, "b.txt"), "half resolved by hand\n");
        assert_eq!(unfinished(&d), Some("merge"));
    }

    #[test]
    fn a_conflict_is_undone_and_other_edits_stay() {
        let d = project();
        std::fs::write(d.join("a.txt"), "main\n").unwrap();
        sh(&d, &["commit", "-qam", "main"]);
        std::fs::write(d.join("b.txt"), "not committed yet\n").unwrap();
        let (ok, _) = merge_role(&d, "qa");
        assert!(!ok);
        assert_eq!(unfinished(&d), None);
        assert_eq!(read(&d, "a.txt"), "main\n");
        assert_eq!(read(&d, "b.txt"), "not committed yet\n");
    }
}

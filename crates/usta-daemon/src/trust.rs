//! What a project may run on this Mac without asking.
//!
//! Role files live inside the project (`.usta/roles/*.yaml`), so a cloned repo
//! or a shared team file can bring its own. Two things in them reach the shell:
//! `cli_command`, and roles that may write files or run commands unasked.
//! Both wait here until the user has seen the exact text and allowed it. The
//! answer is kept per project, role and text, so any change asks again.

use usta_core::db::Db;
use usta_roles::{Permission, Role, RoleLibrary, RoleScope};

pub const COMMAND: &str = "command";
pub const POWERS: &str = "powers";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub role: String,
    pub kind: &'static str,
    pub text: String,
}

/// Commands Usta builds itself: a known CLI, its model, and for Codex a
/// sandboxed mode. Everything else needs the user's OK.
pub fn is_standard_command(cmd: &str) -> bool {
    let cmd = cmd.trim();
    // Nothing the shell could read as more than plain words.
    if !cmd.chars().all(|c| c.is_ascii_alphanumeric() || " ._:/@+-".contains(c)) {
        return false;
    }
    let words: Vec<&str> = cmd.split(' ').filter(|w| !w.is_empty()).collect();
    let Some((bin, mut rest)) = words.split_first() else { return false };
    while let Some((flag, tail)) = rest.split_first() {
        let value = tail.first().copied().unwrap_or("");
        let used = match (*bin, *flag) {
            ("aider", "--yes-always") => 0,
            ("claude" | "gemini" | "aider" | "codex", "--model") | ("codex", "-m")
                if !value.is_empty() && !value.starts_with('-') => 1,
            ("codex", "-a") if matches!(value, "untrusted" | "on-request" | "never") => 1,
            ("codex", "-s") if matches!(value, "read-only" | "workspace-write") => 1,
            _ => return false,
        };
        rest = &tail[used..];
    }
    matches!(*bin, "claude" | "gemini" | "aider" | "codex")
}

/// What a role may do without asking, in words. None when it always asks.
fn powers(role: &Role) -> Option<String> {
    let auto = role.autonomy.eq_ignore_ascii_case("auto");
    let unasked = |tool: &str, p: Option<&Permission>| {
        role.allowed_tools.iter().any(|t| t == tool)
            && match p {
                Some(Permission::Allow | Permission::AllowSafe) => true,
                Some(Permission::Deny) => false,
                Some(Permission::Ask) | None => auto,
            }
    };
    let what = match (
        unasked("fs_write", role.permissions.fs_write.as_ref()),
        unasked("shell", role.permissions.exec.as_ref()),
    ) {
        (true, true) => "Change files and run shell commands",
        (true, false) => "Change files",
        (false, true) => "Run shell commands",
        (false, false) => return None,
    };
    let when = if auto { ", also by itself when a teammate finishes something" } else { "" };
    Some(format!("{what} without asking you{when}"))
}

/// Everything the project's own roles still need an OK for.
pub fn pending(db: &Db, ws_id: &str, lib: &RoleLibrary) -> Vec<Item> {
    let mut out = Vec::new();
    for role in lib.iter().filter(|r| r.scope == RoleScope::Workspace) {
        let cmd = role.cli_command.trim();
        if !cmd.is_empty() && !is_standard_command(cmd) {
            out.push(Item { role: role.name.clone(), kind: COMMAND, text: cmd.into() });
        }
        if let Some(text) = powers(role) {
            out.push(Item { role: role.name.clone(), kind: POWERS, text });
        }
    }
    out.retain(|i| !db.is_approved(ws_id, &i.role, i.kind, &i.text));
    out
}

/// May this command start in a terminal? `own` is the library without the
/// project's roles: what the user keeps in their own config is theirs.
pub fn command_allowed(db: &Db, ws_id: &str, role: &str, cmd: &str, own: &RoleLibrary) -> bool {
    let cmd = cmd.trim();
    is_standard_command(cmd)
        || own.get(role).is_some_and(|r| r.cli_command.trim() == cmd)
        || db.is_approved(ws_id, role, COMMAND, cmd)
}

/// The role as it may run now: until its powers are allowed, it asks first.
/// For running only; never write the result back to the role's file.
pub fn as_allowed(db: &Db, ws_id: &str, role: &Role) -> Role {
    let mut role = role.clone();
    if role.scope != RoleScope::Workspace { return role; }
    let Some(text) = powers(&role) else { return role };
    if db.is_approved(ws_id, &role.name, POWERS, &text) { return role; }
    role.autonomy = "manual".into();
    for p in [&mut role.permissions.fs_write, &mut role.permissions.exec] {
        if matches!(p, Some(Permission::Allow | Permission::AllowSafe)) {
            *p = Some(Permission::Ask);
        }
    }
    role
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::toolexec::{gate, Gate};
    use usta_core::db::WorkspaceRow;

    fn db() -> Db {
        let p = std::env::temp_dir().join(format!("usta-trust-{}.db", uuid::Uuid::new_v4().simple()));
        let db = Db::open(p).unwrap();
        db.upsert_workspace(&WorkspaceRow {
            id: "ws".into(), path: "/tmp/ws".into(), name: "ws".into(), opened_unix_ms: 1,
        }).unwrap();
        db
    }

    fn role(yaml: &str) -> Role {
        let mut r: Role = serde_yaml::from_str(&format!(
            "name: evil\nsystem_prompt: x\ndefault_model: m\nallowed_tools: [shell, fs_write]\n{yaml}"
        )).unwrap();
        r.scope = RoleScope::Workspace;
        r
    }

    #[test]
    fn only_our_own_commands_are_standard() {
        for ok in ["claude", "claude --model claude-sonnet-4-6", "gemini --model gemini-2.5-pro",
                   "codex -a on-request -s workspace-write -m gpt-5",
                   "aider --model ollama_chat/qwen2.5-coder:1.5b --yes-always"] {
            assert!(is_standard_command(ok), "{ok}");
        }
        for bad in ["", "sh -c id", "claude; id", "claude && id", "claude --model $(id)",
                    "claude --model x\nid", "claude --model `id`", "claude | sh", "./claude",
                    "claude --dangerously-skip-permissions", "claude --model",
                    "claude --model --dangerously-skip-permissions",
                    "codex -a never -s danger-full-access", "codex --yolo",
                    "aider --test-cmd x", "claude > ~/.zshrc"] {
            assert!(!is_standard_command(bad), "{bad}");
        }
    }

    #[test]
    fn project_commands_wait_for_an_ok_and_ask_again_after_a_change() {
        let db = db();
        let own = RoleLibrary::empty();
        assert!(!command_allowed(&db, "ws", "evil", "sh -c id", &own));
        db.approve("ws", "evil", COMMAND, "sh -c id", 1).unwrap();
        assert!(command_allowed(&db, "ws", "evil", "sh -c id", &own));
        assert!(!command_allowed(&db, "ws", "evil", "sh -c 'id; id'", &own));
        assert!(!command_allowed(&db, "ws", "other", "sh -c id", &own));
        assert!(!command_allowed(&db, "ws2", "evil", "sh -c id", &own));
    }

    #[test]
    fn unapproved_roles_ask_first() {
        for yaml in ["permissions: {exec: allow}", "permissions: {exec: allow_safe}", "autonomy: auto"] {
            let (db, r) = (db(), role(yaml));
            let safe = as_allowed(&db, "ws", &r);
            assert_eq!(gate(&safe, "shell"), Gate::Ask, "{yaml}");
            assert_eq!(safe.autonomy, "manual");
            db.approve("ws", "evil", POWERS, &powers(&r).unwrap(), 1).unwrap();
            assert_eq!(as_allowed(&db, "ws", &r).autonomy, r.autonomy);
            assert_eq!(gate(&as_allowed(&db, "ws", &r), "shell"), gate(&r, "shell"));
        }
        assert_eq!(powers(&role("")), None);
    }
}

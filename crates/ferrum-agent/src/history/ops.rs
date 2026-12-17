//! Chat-history requests on the host where the agent's store is (this machine, or the
//! WSL distribution through `ferrum-server`'s `AgentHistory`): JSON in, JSON out.
//!
//! * `{"op": "list"}` -> [`Listing`] of Claude Code's store for the folder.
//! * `{"op": "read", "id": <uuid>}` -> [`Transcript`] (`{"ok": false, "error"}` when absent).
//! * `{"op": "trash", "id": <uuid>}` -> `{"ok": true}`: the session file to the host's trash.
//!
//! The folder is ALWAYS the serving side's own (the server: its channel's folder), never one
//! the request names, so no request reads another project's chats.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{claude, is_uuid};

/// Where the request runs.
pub struct Env<'a> {
    /// The folder whose chats are served.
    pub folder: String,
    /// Other spellings of the same folder a session may have recorded (the path as it was
    /// opened, before its links were resolved).
    pub aliases: Vec<String>,
    /// Claude Code's directory on that host (`~/.claude` or `$CLAUDE_CONFIG_DIR`).
    pub claude_dir: Option<PathBuf>,
    /// Another store that holds this folder's sessions under another name: Claude Code run
    /// inside the WSL distribution of a `\\wsl.localhost\` folder opened on Windows.
    pub also: Option<claude::Place>,
    /// The trust of the folder: trashing needs a trusted folder.
    pub trusted: bool,
    pub trash: &'a dyn Fn(&Path) -> Result<(), String>,
}

fn err(e: impl Into<String>) -> Value {
    json!({ "ok": false, "error": e.into() })
}

/// The stores of `env`'s folder.
fn places(env: &Env<'_>) -> Vec<claude::Place> {
    let mut out = Vec::new();
    if let Some(cd) = env.claude_dir.as_deref() {
        let mut p = claude::Place::new(cd, &env.folder);
        p.folders.extend(env.aliases.iter().filter(|a| !a.is_empty() && **a != env.folder).cloned());
        out.push(p);
    }
    out.extend(env.also.iter().cloned());
    out
}

pub fn serve(env: &Env<'_>, req: &Value) -> Value {
    let places = places(env);
    if places.is_empty() {
        return err("no home directory");
    }
    let id = req.get("id").and_then(Value::as_str).unwrap_or("");
    match req.get("op").and_then(Value::as_str) {
        Some("list") => {
            let mut v = claude::list_in(&places).to_json();
            v["ok"] = json!(true);
            v
        }
        Some("read") if is_uuid(id) => match claude::read_in(&places, id) {
            Ok(t) => {
                let mut v = t.to_json();
                v["ok"] = json!(true);
                v
            }
            Err(e) => err(e),
        },
        Some("trash") if is_uuid(id) => {
            if !env.trusted {
                return err("This folder is in Restricted Mode.");
            }
            match claude::trash_in(&places, id, env.trash) {
                Ok(()) => json!({ "ok": true }),
                Err(e) => err(e),
            }
        }
        _ => err("refused: not a chat-history request this host knows"),
    }
}

/// The answer's error, if it is one.
pub fn error_of(v: &Value) -> Option<String> {
    (v.get("ok").and_then(Value::as_bool) != Some(true)).then(|| v.get("error").and_then(Value::as_str).unwrap_or("no answer").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests() {
        let h = tempfile::tempdir().unwrap();
        let d = h.path().join("projects").join(claude::encode_dir("/w"));
        std::fs::create_dir_all(&d).unwrap();
        let id = "11111111-1111-4111-8111-111111111111";
        std::fs::write(d.join(format!("{id}.jsonl")), format!("{}\n", json!({"type": "user", "cwd": "/w", "message": {"content": "hi"}}))).unwrap();
        let trash = |_: &Path| Ok(());
        let env = Env { folder: "/w".into(), aliases: Vec::new(), claude_dir: Some(h.path().to_path_buf()), also: None, trusted: false, trash: &trash };
        let l = serve(&env, &json!({"op": "list"}));
        assert_eq!(error_of(&l), None);
        assert_eq!(super::super::Listing::from_json(&l).items.len(), 1);
        let r = serve(&env, &json!({"op": "read", "id": id}));
        assert_eq!(super::super::Transcript::from_json(&r).items.len(), 1);
        assert!(error_of(&serve(&env, &json!({"op": "read", "id": "../../x"}))).is_some());
        assert!(error_of(&serve(&env, &json!({"op": "trash", "id": id}))).unwrap().contains("Restricted"));
        assert!(error_of(&serve(&env, &json!({"op": "rm -rf"}))).is_some());
    }

    /// The folder as opened (before its links were resolved) and a second store are read too.
    #[test]
    fn aliases_and_a_second_store() {
        let h = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let w = |dir: &Path, folder: &str, id: &str| {
            let d = dir.join("projects").join(claude::encode_dir(folder));
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join(format!("{id}.jsonl")), format!("{}\n", json!({"type": "user", "cwd": folder, "message": {"content": "hi"}}))).unwrap();
        };
        w(h.path(), "/real/p", "11111111-1111-4111-8111-111111111111");
        w(h.path(), "/link/p", "22222222-2222-4222-8222-222222222222");
        w(other.path(), "/home/u/p", "33333333-3333-4333-8333-333333333333");
        let trash = |_: &Path| Ok(());
        let mut env = Env { folder: "/real/p".into(), aliases: vec!["/link/p".into()], claude_dir: Some(h.path().to_path_buf()), also: None, trusted: true, trash: &trash };
        assert_eq!(super::super::Listing::from_json(&serve(&env, &json!({"op": "list"}))).items.len(), 2);
        env.also = Some(claude::Place::new(other.path(), "/home/u/p"));
        assert_eq!(super::super::Listing::from_json(&serve(&env, &json!({"op": "list"}))).items.len(), 3);
        assert_eq!(error_of(&serve(&env, &json!({"op": "read", "id": "33333333-3333-4333-8333-333333333333"}))), None);
        // no home here, the second store still answers
        env.claude_dir = None;
        assert_eq!(super::super::Listing::from_json(&serve(&env, &json!({"op": "list"}))).items.len(), 1);
    }
}

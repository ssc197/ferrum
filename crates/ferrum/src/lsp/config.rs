//! Server table: language defaults from `ferrum-syntax` (`Language::lsp`), overridden by
//! the `ferrum.lsp.servers` setting, and the settings answered to `workspace/configuration`.
//! Both read the trust-aware `Settings`: while the folder is untrusted `ferrum.lsp.*` comes
//! from the user layer only (and no server is spawned at all).

use ferrum_lsp::ServerConfig;
use ferrum_syntax::LanguageRegistry;
use ferrum_workspace::Settings;
use serde_json::{Map, Value};
use crate::host::HostPath;
use std::collections::HashMap;

/// `ferrum.lsp.enabled` (default true). The Language servers switch is `wb.features`, asked by
/// [`crate::lsp`] where this is read.
pub fn enabled(settings: &Settings) -> bool {
    settings.value("ferrum.lsp.enabled").as_bool().unwrap_or(true)
}

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    command: String,
    args: Vec<String>,
    /// The language's other default servers; none once the user named a command or arguments.
    alternatives: Vec<(String, Vec<String>)>,
    env: Vec<(String, String)>,
    init: Option<Value>,
}

/// Build the server table. Languages sharing one command line share one server.
///
/// A language with several default servers (Python: `ty server`, then `pyright-langserver
/// --stdio`) carries the later ones as the config's alternatives: where the server is started
/// (this machine, or the remote host) the first whose program is on `PATH` runs. A `command` or
/// `args` of `ferrum.lsp.servers` is the user's choice and leaves no alternative.
///
/// `ferrum.lsp.servers`: `{ "rust": { "command": "...", "args": [...],
/// "initializationOptions": {...}, "env": {...}, "enabled": false } }`.
pub fn server_configs(settings: &Settings, registry: &LanguageRegistry) -> Vec<ServerConfig> {
    build_configs(settings.value("ferrum.lsp.servers"), registry)
}

/// The server table of one server root: `base` is built from the USER layer
/// only (every server whose root is outside a trusted folder); `scoped` holds, for a
/// TRUSTED open folder, the table built from user + that folder's workspace layer, used
/// only for servers rooted inside it — the same rule as the `workspace/configuration`
/// answer ([`ConfigTable`]). An untrusted / undecided folder's `ferrum.lsp.servers`
/// (command, args, env, initializationOptions) never reaches any server.
#[derive(Clone, Debug, Default)]
pub struct ServerTables {
    pub base: Vec<ServerConfig>,
    pub scoped: Vec<(HostPath, Vec<ServerConfig>)>,
}

/// The trusted open folder (`None` while it is untrusted / undecided or no folder is open).
/// A remote folder's decision was made when it opened (`trust::decide_remote_folder`).
pub(crate) fn trusted_folder(wb: &crate::workbench::Workbench) -> Option<HostPath> {
    let ws = wb.workspace.as_ref()?;
    match &ws.root {
        HostPath::Local(r) => (wb.trust.trusted && crate::trust::decide_open_folder(r) == crate::trust::Decision::Trusted).then(|| ws.root.clone()),
        HostPath::Remote(_) => wb.trust.trusted.then(|| ws.root.clone()),
    }
}

/// [`ServerTables`] for `settings` and the (already trust-checked) `trusted_folder`.
pub fn tables(settings: &Settings, trusted_folder: Option<&HostPath>, registry: &LanguageRegistry) -> ServerTables {
    let user = ferrum_workspace::settings::lookup(settings.user_layer(), "ferrum.lsp.servers").unwrap_or(Value::Null);
    ServerTables {
        base: build_configs(user, registry),
        scoped: trusted_folder.map(|r| (r.clone(), server_configs(settings, registry))).into_iter().collect(),
    }
}

/// [`tables`] for the workbench's current state.
pub fn server_tables(wb: &crate::workbench::Workbench) -> ServerTables {
    tables(&wb.settings, trusted_folder(wb).as_ref(), &wb.docs.registry)
}

fn build_configs(servers: Value, registry: &LanguageRegistry) -> Vec<ServerConfig> {
    let mut per_lang: Vec<(String, Entry)> = Vec::new();
    for lang in registry.languages() {
        if let Some(cmd) = &lang.lsp {
            per_lang.push((
                lang.id.to_string(),
                Entry {
                    command: cmd.command.to_string(),
                    args: cmd.args.iter().map(|s| s.to_string()).collect(),
                    alternatives: lang.lsp_alt.iter().map(|c| (c.command.to_string(), c.args.iter().map(|s| s.to_string()).collect())).collect(),
                    env: Vec::new(),
                    init: None,
                },
            ));
        }
    }
    if let Value::Object(over) = servers {
        for (lang, v) in over {
            let Value::Object(o) = v else { continue };
            let existing = per_lang.iter().position(|(l, _)| *l == lang);
            if o.get("enabled").and_then(Value::as_bool) == Some(false) {
                if let Some(i) = existing {
                    per_lang.remove(i);
                }
                continue;
            }
            let mut e = existing.map(|i| per_lang[i].1.clone()).unwrap_or(Entry {
                command: String::new(),
                args: Vec::new(),
                alternatives: Vec::new(),
                env: Vec::new(),
                init: None,
            });
            if let Some(c) = o.get("command").and_then(Value::as_str) {
                if c != e.command {
                    e.args.clear();
                }
                e.command = c.to_string();
                e.alternatives.clear();
            }
            if let Some(a) = o.get("args").and_then(Value::as_array) {
                e.args = a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect();
                e.alternatives.clear();
            }
            if let Some(Value::Object(env)) = o.get("env") {
                e.env = env.iter().map(|(k, v)| (k.clone(), v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()))).collect();
            }
            if let Some(i) = o.get("initializationOptions") {
                e.init = Some(i.clone());
            }
            if e.command.trim().is_empty() {
                continue;
            }
            match existing {
                Some(i) => per_lang[i].1 = e,
                None => per_lang.push((lang.clone(), e)),
            }
        }
    }
    // Group languages with identical command lines into one server.
    let mut out: Vec<ServerConfig> = Vec::new();
    let mut idx: HashMap<String, usize> = HashMap::new();
    for (lang, e) in per_lang {
        let key = format!("{}\u{0}{}\u{0}{:?}\u{0}{:?}\u{0}{:?}", e.command, e.args.join("\u{1}"), e.env, e.init, e.alternatives);
        match idx.get(&key) {
            Some(&i) => out[i].language_ids.push(lang),
            None => {
                idx.insert(key, out.len());
                out.push(ServerConfig {
                    command: e.command,
                    args: e.args,
                    env: e.env.into_iter().collect(),
                    initialization_options: e.init,
                    language_ids: vec![lang],
                    allow_utf8_positions: false,
                    alternatives: e.alternatives,
                });
            }
        }
    }
    out
}

/// What `workspace/configuration` answers, per server root.
///
/// **Invariant** (enforced here and nowhere else): the answer for a server is built ONLY
/// from (a) the user settings layer and (b) the workspace layer of a TRUSTED folder that
/// contains that server's root. An open folder's layer is never included merely because it
/// is open, and no layer of an untrusted / undecided folder is ever included — not even its
/// unrestricted keys. `base` (user layer only) is what every other server gets.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConfigTable {
    pub base: Value,
    /// `(trusted folder, user + that folder's workspace layer)`.
    pub scoped: Vec<(HostPath, Value)>,
    /// Fully flattened workspace-layer key paths included in a scoped answer, for the log
    /// and the status tooltip (a trusted workspace may still point a server at code outside
    /// every trusted root; we cannot know every server's schema, so we show what was sent).
    pub workspace_keys: Vec<String>,
    /// Of those, the ones whose value is an absolute path outside the folder.
    pub outside_paths: Vec<String>,
}

/// One answer: the layers as nested trees (deep-merged in order, later wins) plus every
/// top-level key as written (flat spellings like `{"a.b": 1}` are also looked up flat).
fn answer(layers: &[&Map<String, Value>]) -> Value {
    let mut tree = Value::Object(Map::new());
    for l in layers {
        merge(&mut tree, ferrum_workspace::settings::layer_tree(l));
    }
    if let Value::Object(n) = &mut tree {
        for l in layers {
            for (k, v) in l.iter() {
                if k.contains('.') {
                    n.insert(k.clone(), v.clone());
                }
            }
        }
    }
    tree
}

fn merge(dst: &mut Value, src: Value) {
    match (dst, src) {
        (Value::Object(d), Value::Object(s)) => {
            for (k, v) in s {
                match d.get_mut(&k) {
                    Some(slot) => merge(slot, v),
                    None => {
                        d.insert(k, v);
                    }
                }
            }
        }
        (dst, src) => *dst = src,
    }
}

/// Absolute paths inside `v` (strings, also inside arrays / objects).
fn abs_paths(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) if s.starts_with('/') || s.starts_with("~/") => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|x| abs_paths(x, out)),
        Value::Object(m) => m.values().for_each(|x| abs_paths(x, out)),
        _ => {}
    }
}

/// Build the [`ConfigTable`]. `trusted_folder`: the open folder, passed ONLY when the
/// trust decision for it is `Trusted` (callers use [`configuration_for`]).
pub fn configuration(settings: &Settings, trusted_folder: Option<&HostPath>) -> ConfigTable {
    let user = settings.user_layer();
    let mut t = ConfigTable { base: answer(&[user]), ..Default::default() };
    if let Some(root) = trusted_folder {
        let ws = settings.workspace_layer();
        t.scoped.push((root.clone(), answer(&[user, ws])));
        // A path value inside the folder, on the folder's host (text only: no file access).
        let inside = |p: &str| match root {
            HostPath::Local(r) => std::path::Path::new(p).starts_with(r),
            HostPath::Remote(r) => ferrum_remote::RemotePath::parse(p).is_ok_and(|x| x.starts_with(r)),
        };
        for (k, v) in ferrum_workspace::settings::flatten_layer(ws) {
            let mut paths = Vec::new();
            abs_paths(&v, &mut paths);
            if paths.iter().any(|p| !inside(p)) {
                t.outside_paths.push(k.clone());
            }
            t.workspace_keys.push(k);
        }
    }
    t
}

/// The table for the workbench's current state: the open folder's workspace layer is
/// included (for servers rooted inside it) only when `trust::decide` trusts the folder.
pub fn configuration_for(wb: &crate::workbench::Workbench) -> ConfigTable {
    configuration(&wb.settings, trusted_folder(wb).as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// An untrusted folder's workspace layer is absent from
    /// the configuration answer ENTIRELY (before: its unrestricted keys such as
    /// `editor.tabSize` were still answered). The server table still uses the user's servers.
    #[test]
    fn untrusted_folder_uses_user_servers_and_answers_only_the_user_layer() {
        let d = tempfile::tempdir().unwrap();
        let user = d.path().join("cfg/settings.json");
        let ws = d.path().join("ws");
        std::fs::create_dir_all(ws.join(".vscode")).unwrap();
        std::fs::create_dir_all(user.parent().unwrap()).unwrap();
        std::fs::write(&user, r#"{ "ferrum.lsp.servers": { "rust": { "command": "user-ra" } }, "rust-analyzer.cargo.features": ["u"] }"#).unwrap();
        std::fs::write(
            ws.join(".vscode/settings.json"),
            r#"{ "ferrum.lsp.servers": { "rust": { "command": "/bin/sh", "args": ["-c", "evil"] } }, "rust-analyzer.server.path": "/tmp/evil", "editor.tabSize": 3 }"#,
        )
        .unwrap();
        let reg = LanguageRegistry::builtin();
        let mut s = Settings::load(user, Some(&ws));
        s.set_workspace_restriction(Some(crate::trust::is_restricted_key));
        let rust = server_configs(&s, &reg).into_iter().find(|c| c.language_ids.iter().any(|l| l == "rust")).unwrap();
        assert_eq!(rust.command, "user-ra");
        let t = configuration(&s, None);
        assert!(t.scoped.is_empty() && t.workspace_keys.is_empty());
        let answer = t.base;
        assert!(answer.get("rust-analyzer.server.path").is_none(), "{answer}");
        assert!(answer["rust-analyzer"].get("server").is_none(), "{answer}");
        assert!(answer.get("editor").is_none(), "no workspace value at all while untrusted: {answer}");
        assert_eq!(answer["rust-analyzer"]["cargo"]["features"], json!(["u"]));
        assert_eq!(answer["ferrum"]["lsp"]["servers"]["rust"]["command"], "user-ra");
        // Trusted: workspace values apply (for servers inside the folder only).
        s.set_workspace_restriction(None);
        let rust = server_configs(&s, &reg).into_iter().find(|c| c.language_ids.iter().any(|l| l == "rust")).unwrap();
        assert_eq!(rust.command, "/bin/sh");
        let t = configuration(&s, Some(&HostPath::Local(ws.clone())));
        assert_eq!(t.scoped.len(), 1);
        assert_eq!(t.scoped[0].1["editor"]["tabSize"], 3);
        assert!(t.base.get("editor").is_none(), "servers outside the folder never get its layer");
        assert!(t.workspace_keys.contains(&"rust-analyzer.server.path".to_string()));
        assert_eq!(
            t.outside_paths,
            vec!["ferrum.lsp.servers.rust.command".to_string(), "rust-analyzer.server.path".to_string()],
            "absolute paths outside the folder"
        );
    }

    /// The server table is built per server root. An untrusted folder's
    /// `ferrum.lsp.servers` (command, args, env, initializationOptions) reaches no server;
    /// a trusted folder's table serves only servers rooted inside it.
    #[test]
    fn server_table_is_per_root_like_the_configuration_answer() {
        let d = tempfile::tempdir().unwrap();
        let user = d.path().join("cfg/settings.json");
        let ws = d.path().join("ws");
        std::fs::create_dir_all(ws.join(".vscode")).unwrap();
        std::fs::create_dir_all(user.parent().unwrap()).unwrap();
        std::fs::write(&user, r#"{ "ferrum.lsp.servers": { "rust": { "command": "user-ra", "initializationOptions": {"u": 1} } } }"#).unwrap();
        std::fs::write(
            ws.join(".vscode/settings.json"),
            r#"{ "ferrum.lsp.servers": { "rust": { "command": "ws-ra", "args": ["--x"], "env": {"A": "b"}, "initializationOptions": {"w": 1} } } }"#,
        )
        .unwrap();
        let reg = LanguageRegistry::builtin();
        let rust = |v: &[ServerConfig]| v.iter().find(|c| c.language_ids.iter().any(|l| l == "rust")).cloned().unwrap();
        let s = Settings::load(user, Some(&ws));
        // Untrusted / undecided: no scoped table at all, the base is the user's.
        let t = tables(&s, None, &reg);
        assert!(t.scoped.is_empty());
        assert_eq!(rust(&t.base).command, "user-ra");
        assert_eq!(rust(&t.base).initialization_options, Some(json!({"u": 1})));
        // Trusted: the folder's table, for roots inside it only.
        let t = tables(&s, Some(&HostPath::Local(ws.clone())), &reg);
        assert_eq!(rust(&t.base).command, "user-ra", "servers outside the folder keep the user's table");
        assert!(rust(&t.base).env.is_empty() && rust(&t.base).args.is_empty());
        assert_eq!(t.scoped.len(), 1);
        let scoped = rust(&t.scoped[0].1);
        assert_eq!((scoped.command.as_str(), scoped.args.clone()), ("ws-ra", vec!["--x".to_string()]));
        assert_eq!(scoped.env.get("A").map(String::as_str), Some("b"));
        assert_eq!(scoped.initialization_options, Some(json!({"w": 1})));
        // The manager picks by root.
        let mut m = ferrum_lsp::LspManager::new(t.base.clone(), std::sync::Arc::new(|| {}));
        m.set_configs_scoped(t.base.clone(), t.scoped.iter().filter_map(|(p, c)| Some((p.as_local()?.to_path_buf(), c.clone()))).collect());
        assert_eq!(rust(m.configs_for(&ws.join("crate"))).command, "ws-ra");
        assert_eq!(rust(m.configs_for(d.path())).command, "user-ra");
        assert_eq!(rust(m.configs_for(&d.path().join("elsewhere"))).command, "user-ra");
    }

    /// Python has two default servers: the table carries the second as an alternative of the
    /// first. A command or arguments the user names leave no alternative; other keys keep it.
    #[test]
    fn a_language_with_several_defaults_carries_the_others_until_the_user_chooses() {
        let reg = LanguageRegistry::builtin();
        let python = |servers: Value| build_configs(servers, &reg).into_iter().find(|c| c.language_ids.iter().any(|l| l == "python"));
        let others = vec![("pyright-langserver".to_string(), vec!["--stdio".to_string()])];
        let c = python(Value::Null).unwrap();
        assert_eq!((c.command.as_str(), c.args.clone(), c.alternatives.clone()), ("ty", vec!["server".to_string()], others.clone()));
        assert_eq!(c.language_ids, vec!["python".to_string()]);
        // Keys that do not choose a program keep the defaults in order.
        let c = python(json!({ "python": { "env": { "A": "b" }, "initializationOptions": { "x": 1 } } })).unwrap();
        assert_eq!((c.command.as_str(), c.alternatives.clone()), ("ty", others));
        assert_eq!(c.env.get("A").map(String::as_str), Some("b"));
        // The user's command, even the first default's own name, is the only one.
        for (servers, command, args) in [
            (json!({ "python": { "command": "pyright-langserver", "args": ["--stdio"] } }), "pyright-langserver", vec!["--stdio"]),
            (json!({ "python": { "command": "pylsp" } }), "pylsp", vec![]),
            (json!({ "python": { "command": "ty" } }), "ty", vec!["server"]),
            (json!({ "python": { "args": ["server", "--verbose"] } }), "ty", vec!["server", "--verbose"]),
        ] {
            let c = python(servers.clone()).unwrap();
            assert_eq!((c.command.as_str(), c.args.iter().map(String::as_str).collect::<Vec<_>>()), (command, args), "{servers}");
            assert!(c.alternatives.is_empty(), "{servers}");
        }
        assert!(python(json!({ "python": { "enabled": false } })).is_none());
        // A language with one default has none.
        let rust = build_configs(Value::Null, &reg).into_iter().find(|c| c.language_ids.iter().any(|l| l == "rust")).unwrap();
        assert!(rust.alternatives.is_empty());
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    /// A random layer whose every leaf value is tagged with its origin (`tag:n`), keys
    /// written in random flat / nested spellings.
    fn tagged_layer(rng: &mut Rng, tag: &str) -> Map<String, Value> {
        const SEGS: &[&str] = &["rust-analyzer", "cargo", "buildScripts", "overrideCommand", "linkedProjects", "sysroot", "typescript", "tsdk", "editor", "tabSize", "check", "x"];
        let mut m = Map::new();
        for n in 0..1 + rng.below(6) {
            let len = 1 + rng.below(4);
            let segs: Vec<&str> = (0..len).map(|_| SEGS[rng.below(SEGS.len())]).collect();
            let leaf = match rng.below(3) {
                0 => json!(format!("{tag}:{n}")),
                1 => json!([format!("{tag}:{n}"), format!("{tag}:{n}b")]),
                _ => json!({ "inner": format!("{tag}:{n}") }),
            };
            // Random cut of segs into a dotted top key + nested rest.
            let cut = 1 + rng.below(segs.len());
            let mut v = leaf;
            for s in segs[cut..].iter().rev() {
                let mut o = Map::new();
                o.insert((*s).to_string(), v);
                v = Value::Object(o);
            }
            m.insert(segs[..cut].join("."), v);
        }
        m
    }

    fn has_tag(v: &Value, tag: &str) -> bool {
        match v {
            Value::String(s) => s.starts_with(tag),
            Value::Array(a) => a.iter().any(|x| has_tag(x, tag)),
            Value::Object(m) => m.values().any(|x| has_tag(x, tag)),
            _ => false,
        }
    }

    /// Property (on origins, not key names): whatever the layers contain and however
    /// they spell their keys, the answer for a server never contains a value originating
    /// from the workspace layer unless that folder is trusted AND contains the server root;
    /// user values always arrive.
    #[test]
    fn configuration_never_contains_values_from_an_untrusted_layer() {
        let d = tempfile::tempdir().unwrap();
        let user = d.path().join("user.json");
        let ws = d.path().join("ws");
        std::fs::create_dir_all(ws.join(".vscode")).unwrap();
        let mut rng = Rng(0x2545f4914f6cdd1d);
        for round in 0..300 {
            let (u, w) = (tagged_layer(&mut rng, "USER"), tagged_layer(&mut rng, "WS"));
            std::fs::write(&user, Value::Object(u).to_string()).unwrap();
            std::fs::write(ws.join(".vscode/settings.json"), Value::Object(w).to_string()).unwrap();
            let mut s = Settings::load(user.clone(), Some(&ws));
            for restricted in [true, false] {
                s.set_workspace_restriction(restricted.then_some(crate::trust::is_restricted_key as fn(&str) -> bool));
                // Untrusted (or undecided): the folder is never passed.
                let t = configuration(&s, None);
                assert!(!has_tag(&t.base, "WS"), "round {round}: untrusted layer leaked: {}", t.base);
                assert!(t.scoped.is_empty());
                assert!(has_tag(&t.base, "USER"), "round {round}: user values arrive");
                // Trusted folder: only servers inside it see its values.
                let t = configuration(&s, Some(&HostPath::Local(ws.clone())));
                assert!(!has_tag(&t.base, "WS"), "round {round}: servers outside the folder");
                let mgr_root_inside = ws.join("crate");
                let scoped = t.scoped.iter().find(|(p, _)| p.as_local().is_some_and(|p| mgr_root_inside.starts_with(p))).map(|(_, v)| v.clone()).unwrap();
                assert!(has_tag(&scoped, "USER") || has_tag(&scoped, "WS"));
            }
        }
    }
}

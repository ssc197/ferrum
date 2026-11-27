//! The operations the Agent Customizations view asks of the agent's host, as JSON requests
//! (one shape for a local window, where they run on a background thread of the editor, and
//! a WSL window, where `ferrum-server` runs them: `AgentCustomize`, protocol 8).
//!
//! Rules held HERE (so the server enforces them too):
//! * Restricted Mode (`trusted == false`): only `scan` (a bounded read); no process, no
//!   write.
//! * CLI commands come from a fixed list ([`Cli`]): `claude mcp add-json/remove`,
//!   `claude plugin list/install/uninstall/enable/disable/update`, `claude plugin
//!   marketplace list/add/remove/update`, `codex mcp add/remove`. Names are checked (no
//!   leading `-`, bounded, no control characters); the program is `claude` / `codex` resolved
//!   by the host's program policy (never inside the folder).
//! * MCP test: only a stdio definition; a bare program name is resolved by the program
//!   policy; a program the definition names by a path inside the folder (or relative to it)
//!   runs only with `allow_in_workspace` (the user confirmed a dialog that names it); the
//!   environment is minimal + the definition's own `env`; cwd = the folder.
//! * Files: private launch files (0600 in a 0700 folder of the user); new / renamed /
//!   copied / trashed customization files only under `~/.claude`, `~/.codex` or the folder's
//!   `.claude` / its instruction files.

use super::{Agent, Homes, Scope, mcptest};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// A CLI command from the fixed list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cli {
    McpAddJson { name: String, scope: Scope },
    McpRemove { name: String, scope: Scope },
    CodexMcpAdd { args: Vec<String> },
    CodexMcpRemove { name: String },
    PluginList,
    PluginInstall { id: String, scope: Scope },
    PluginUninstall { id: String, scope: Scope },
    PluginEnable { id: String, scope: Scope },
    PluginDisable { id: String, scope: Scope },
    PluginUpdate { id: String },
    MarketplaceList,
    MarketplaceAdd { source: String, scope: Scope },
    MarketplaceRemove { name: String },
    MarketplaceUpdate { name: Option<String> },
}

fn ok_word(s: &str, max: usize) -> Result<(), String> {
    if s.is_empty() || s.len() > max || s.starts_with('-') || s.chars().any(|c| c.is_control()) {
        return Err(format!("refused: `{}` is not a valid name here", s.chars().take(60).collect::<String>()));
    }
    Ok(())
}

impl Cli {
    pub fn agent(&self) -> Agent {
        match self {
            Cli::CodexMcpAdd { .. } | Cli::CodexMcpRemove { .. } => Agent::Codex,
            _ => Agent::Claude,
        }
    }

    /// May reach the network (marketplaces, packages): runs only on the user's click, with a
    /// longer timeout.
    pub fn network(&self) -> bool {
        matches!(self, Cli::PluginInstall { .. } | Cli::PluginUpdate { .. } | Cli::MarketplaceAdd { .. } | Cli::MarketplaceUpdate { .. })
    }

    /// The scope whose project path the CLI takes from its working directory.
    fn project_scoped(&self) -> bool {
        let s = match self {
            Cli::McpAddJson { scope, .. } | Cli::McpRemove { scope, .. } | Cli::PluginInstall { scope, .. } | Cli::PluginUninstall { scope, .. } | Cli::PluginEnable { scope, .. } | Cli::PluginDisable { scope, .. } | Cli::MarketplaceAdd { scope, .. } => *scope,
            Cli::PluginList => return true,
            _ => Scope::User,
        };
        s != Scope::User
    }

    /// The argument list (validated).
    pub fn args(&self) -> Result<Vec<String>, String> {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        Ok(match self {
            Cli::McpAddJson { name, scope } => {
                if !super::mcp::valid_name(name) {
                    return Err(format!("refused: `{name}` is not a valid server name"));
                }
                super::mcp::claude_add_json_args(name, *scope)
            }
            Cli::McpRemove { name, scope } => {
                ok_word(name, 64)?;
                super::mcp::claude_remove_args(name, *scope)
            }
            Cli::CodexMcpAdd { args } => {
                // exactly what `mcp::codex_add_args` builds
                if args.len() < 4 || args[0] != "mcp" || args[1] != "add" || !super::mcp::valid_name(&args[2]) || args.iter().any(|a| a.contains('\0')) {
                    return Err("refused: not a `codex mcp add` command".into());
                }
                let rest = &args[3..];
                let ok = match rest.first().map(String::as_str) {
                    Some("--url") => rest.len() == 2 && rest[1].starts_with("http"),
                    _ => {
                        let mut i = 0;
                        while i + 1 < rest.len() && rest[i] == "--env" {
                            i += 2;
                        }
                        rest.get(i).map(String::as_str) == Some("--") && rest.len() > i + 1
                    }
                };
                if !ok {
                    return Err("refused: not a `codex mcp add` command".into());
                }
                args.clone()
            }
            Cli::CodexMcpRemove { name } => {
                ok_word(name, 64)?;
                super::mcp::codex_remove_args(name)
            }
            Cli::PluginList => v(&["plugin", "list", "--json"]),
            Cli::PluginInstall { id, scope } => {
                ok_word(id, 200)?;
                vec!["plugin".into(), "install".into(), id.clone(), "--scope".into(), scope.id().into()]
            }
            Cli::PluginUninstall { id, scope } => {
                ok_word(id, 200)?;
                vec!["plugin".into(), "uninstall".into(), id.clone(), "--scope".into(), scope.id().into()]
            }
            Cli::PluginEnable { id, scope } => {
                ok_word(id, 200)?;
                vec!["plugin".into(), "enable".into(), id.clone(), "--scope".into(), scope.id().into()]
            }
            Cli::PluginDisable { id, scope } => {
                ok_word(id, 200)?;
                vec!["plugin".into(), "disable".into(), id.clone(), "--scope".into(), scope.id().into()]
            }
            Cli::PluginUpdate { id } => {
                ok_word(id, 200)?;
                vec!["plugin".into(), "update".into(), id.clone()]
            }
            Cli::MarketplaceList => v(&["plugin", "marketplace", "list", "--json"]),
            Cli::MarketplaceAdd { source, scope } => {
                ok_word(source, 500)?;
                vec!["plugin".into(), "marketplace".into(), "add".into(), source.clone(), "--scope".into(), scope.id().into()]
            }
            Cli::MarketplaceRemove { name } => {
                ok_word(name, 200)?;
                vec!["plugin".into(), "marketplace".into(), "remove".into(), name.clone()]
            }
            Cli::MarketplaceUpdate { name } => {
                let mut a = v(&["plugin", "marketplace", "update"]);
                if let Some(n) = name {
                    ok_word(n, 200)?;
                    a.push(n.clone());
                }
                a
            }
        })
    }

    pub fn to_json(&self) -> Value {
        match self {
            Cli::McpAddJson { name, scope } => json!({"kind": "mcpAddJson", "name": name, "scope": scope.id()}),
            Cli::McpRemove { name, scope } => json!({"kind": "mcpRemove", "name": name, "scope": scope.id()}),
            Cli::CodexMcpAdd { args } => json!({"kind": "codexMcpAdd", "args": args}),
            Cli::CodexMcpRemove { name } => json!({"kind": "codexMcpRemove", "name": name}),
            Cli::PluginList => json!({"kind": "pluginList"}),
            Cli::PluginInstall { id, scope } => json!({"kind": "pluginInstall", "name": id, "scope": scope.id()}),
            Cli::PluginUninstall { id, scope } => json!({"kind": "pluginUninstall", "name": id, "scope": scope.id()}),
            Cli::PluginEnable { id, scope } => json!({"kind": "pluginEnable", "name": id, "scope": scope.id()}),
            Cli::PluginDisable { id, scope } => json!({"kind": "pluginDisable", "name": id, "scope": scope.id()}),
            Cli::PluginUpdate { id } => json!({"kind": "pluginUpdate", "name": id}),
            Cli::MarketplaceList => json!({"kind": "marketplaceList"}),
            Cli::MarketplaceAdd { source, scope } => json!({"kind": "marketplaceAdd", "name": source, "scope": scope.id()}),
            Cli::MarketplaceRemove { name } => json!({"kind": "marketplaceRemove", "name": name}),
            Cli::MarketplaceUpdate { name } => json!({"kind": "marketplaceUpdate", "name": name}),
        }
    }

    pub fn from_json(v: &Value) -> Option<Cli> {
        let name = || v.get("name").and_then(Value::as_str).map(str::to_string);
        let scope = || v.get("scope").and_then(Value::as_str).and_then(Scope::parse);
        Some(match v.get("kind")?.as_str()? {
            "mcpAddJson" => Cli::McpAddJson { name: name()?, scope: scope()? },
            "mcpRemove" => Cli::McpRemove { name: name()?, scope: scope()? },
            "codexMcpAdd" => Cli::CodexMcpAdd { args: v.get("args")?.as_array()?.iter().filter_map(|a| a.as_str().map(str::to_string)).collect() },
            "codexMcpRemove" => Cli::CodexMcpRemove { name: name()? },
            "pluginList" => Cli::PluginList,
            "pluginInstall" => Cli::PluginInstall { id: name()?, scope: scope()? },
            "pluginUninstall" => Cli::PluginUninstall { id: name()?, scope: scope()? },
            "pluginEnable" => Cli::PluginEnable { id: name()?, scope: scope()? },
            "pluginDisable" => Cli::PluginDisable { id: name()?, scope: scope()? },
            "pluginUpdate" => Cli::PluginUpdate { id: name()? },
            "marketplaceList" => Cli::MarketplaceList,
            "marketplaceAdd" => Cli::MarketplaceAdd { source: name()?, scope: scope()? },
            "marketplaceRemove" => Cli::MarketplaceRemove { name: name()? },
            "marketplaceUpdate" => Cli::MarketplaceUpdate { name: name() },
            _ => return None,
        })
    }
}

/// One request of the view.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Scan,
    Cli { cli: Cli, stdin: Option<String> },
    McpTest { def: Value, allow_in_workspace: bool, timeout_ms: u64 },
    /// A file only this user can read (the `--mcp-config` of a launch): `name` in the
    /// private folder.
    WritePrivate { name: String, text: String },
    RemovePrivate { name: String },
    CreateFile { path: PathBuf, text: String },
    Rename { from: PathBuf, to: PathBuf },
    Copy { from: PathBuf, to: PathBuf },
    Trash { path: PathBuf },
    /// Edit a server the agent's CLI owns (Claude Code User / Local, Codex user): remove
    /// `old` and add `def` as `name` (protocol 9). If the add fails, the old definition is
    /// added back, so a failed edit never loses the server.
    McpReplace { agent: Agent, scope: Scope, old: String, old_def: Value, name: String, def: Value },
    /// The project's instruction document ("Load this project's instructions",
    /// `instructions::claude_project_instructions` of the channel's folder). An older
    /// server does not know it: the instructions are then not loaded (stated).
    ProjectInstructions { local_only: bool },
}

impl Request {
    pub fn to_json(&self) -> Value {
        let p = |x: &Path| x.to_string_lossy().into_owned();
        match self {
            Request::Scan => json!({"op": "scan"}),
            Request::Cli { cli, stdin } => json!({"op": "cli", "cli": cli.to_json(), "stdin": stdin}),
            Request::McpTest { def, allow_in_workspace, timeout_ms } => json!({"op": "mcpTest", "def": def, "allowInWorkspace": allow_in_workspace, "timeoutMs": timeout_ms}),
            Request::WritePrivate { name, text } => json!({"op": "writePrivate", "name": name, "text": text}),
            Request::RemovePrivate { name } => json!({"op": "removePrivate", "name": name}),
            Request::CreateFile { path, text } => json!({"op": "createFile", "path": p(path), "text": text}),
            Request::Rename { from, to } => json!({"op": "rename", "from": p(from), "to": p(to)}),
            Request::Copy { from, to } => json!({"op": "copy", "from": p(from), "to": p(to)}),
            Request::Trash { path } => json!({"op": "trash", "path": p(path)}),
            Request::McpReplace { agent, scope, old, old_def, name, def } => json!({"op": "mcpReplace", "agent": agent.id(), "scope": scope.id(), "old": old, "oldDef": old_def, "name": name, "def": def}),
            Request::ProjectInstructions { local_only } => json!({"op": "projectInstructions", "localOnly": local_only}),
        }
    }

    pub fn from_json(v: &Value) -> Option<Request> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        let pb = |k: &str| s(k).map(PathBuf::from);
        Some(match v.get("op")?.as_str()? {
            "scan" => Request::Scan,
            "cli" => Request::Cli { cli: Cli::from_json(v.get("cli")?)?, stdin: s("stdin") },
            "mcpTest" => Request::McpTest { def: v.get("def")?.clone(), allow_in_workspace: v.get("allowInWorkspace").and_then(Value::as_bool).unwrap_or(false), timeout_ms: v.get("timeoutMs").and_then(Value::as_u64).unwrap_or(30_000) },
            "writePrivate" => Request::WritePrivate { name: s("name")?, text: s("text")? },
            "removePrivate" => Request::RemovePrivate { name: s("name")? },
            "createFile" => Request::CreateFile { path: pb("path")?, text: s("text")? },
            "rename" => Request::Rename { from: pb("from")?, to: pb("to")? },
            "copy" => Request::Copy { from: pb("from")?, to: pb("to")? },
            "trash" => Request::Trash { path: pb("path")? },
            "projectInstructions" => Request::ProjectInstructions { local_only: v.get("localOnly").and_then(Value::as_bool).unwrap_or(false) },
            "mcpReplace" => Request::McpReplace {
                agent: Agent::parse(&s("agent")?)?,
                scope: Scope::parse(&s("scope")?)?,
                old: s("old")?,
                old_def: v.get("oldDef")?.clone(),
                name: s("name")?,
                def: v.get("def")?.clone(),
            },
            _ => return None,
        })
    }

    /// The command line the Output channel shows (`None`: no process).
    pub fn command_line(&self) -> Option<String> {
        match self {
            Request::Cli { cli, .. } => cli.args().ok().map(|a| format!("{} {}", cli.agent().id(), a.iter().map(|x| super::mcp::shell_quote(x)).collect::<Vec<_>>().join(" "))),
            Request::McpTest { def, .. } => Some(super::McpDef { value: def.clone() }.summary()),
            Request::McpReplace { agent: Agent::Claude, scope, old, name, .. } => Some(format!("claude mcp remove {} --scope {s} && claude mcp add-json {} - --scope {s}", super::mcp::shell_quote(old), super::mcp::shell_quote(name), s = scope.id())),
            Request::McpReplace { old, name, .. } => Some(format!("codex mcp remove {} && codex mcp add {} ...", super::mcp::shell_quote(old), super::mcp::shell_quote(name))),
            _ => None,
        }
    }
}

/// Resolves a program by the host's program policy: the argv prefix that runs it (an
/// interpreter of an `env` script first). `Err((refused, why))`.
pub type Resolver<'a> = &'a dyn Fn(&str, &[PathBuf]) -> Result<Vec<OsString>, (bool, String)>;

/// Where requests run.
pub struct Env<'a> {
    pub root: Option<PathBuf>,
    pub trusted: bool,
    pub homes: Option<Homes>,
    pub resolve: Resolver<'a>,
    /// The environment CLIs and MCP tests start from (the user's login environment).
    pub base_env: Vec<(String, String)>,
    /// The folder for private files (created 0700).
    pub private_dir: PathBuf,
    /// Move a path to the trash.
    pub trash: &'a dyn Fn(&Path) -> Result<(), String>,
}

fn refused(why: impl Into<String>) -> Value {
    json!({"ok": false, "error": why.into()})
}

/// Run one request (blocking; never on a UI thread). The answer is JSON:
/// `{"ok": true, ...}` or `{"ok": false, "error": "..."}`.
pub fn serve(env: &Env<'_>, req: &Request) -> Value {
    if !matches!(req, Request::Scan) && !env.trusted {
        return refused("refused: this folder is in Restricted Mode (trust it to change or run agent customizations)");
    }
    match req {
        Request::Scan => json!({"ok": true, "inventory": super::scan(env.root.as_deref(), env.homes.as_ref()).to_json()}),
        Request::Cli { cli, stdin } => run_cli(env, cli, stdin.as_deref()),
        Request::McpTest { def, allow_in_workspace, timeout_ms } => mcp_test(env, def, *allow_in_workspace, Duration::from_millis((*timeout_ms).clamp(1000, 120_000))),
        Request::WritePrivate { name, text } => match write_private(&env.private_dir, name, text) {
            Ok(p) => json!({"ok": true, "path": p.to_string_lossy()}),
            Err(e) => refused(e),
        },
        Request::RemovePrivate { name } => {
            remove_private(&env.private_dir, name);
            json!({"ok": true})
        }
        Request::CreateFile { path, text } => match allowed(env, path).and_then(|p| create_file(&p, text)) {
            Ok(()) => json!({"ok": true, "path": path.to_string_lossy()}),
            Err(e) => refused(e),
        },
        Request::Rename { from, to } => match allowed(env, from).and_then(|f| Ok((f, allowed(env, to)?))).and_then(|(f, t)| {
            if t.exists() {
                return Err(format!("{} already exists", t.display()));
            }
            if let Some(d) = t.parent() {
                std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
            }
            std::fs::rename(&f, &t).map_err(|e| e.to_string())
        }) {
            Ok(()) => json!({"ok": true, "path": to.to_string_lossy()}),
            Err(e) => refused(e),
        },
        Request::Copy { from, to } => match allowed(env, from).and_then(|f| Ok((f, allowed(env, to)?))).and_then(|(f, t)| copy_tree(&f, &t, &mut 0)) {
            Ok(()) => json!({"ok": true, "path": to.to_string_lossy()}),
            Err(e) => refused(e),
        },
        Request::Trash { path } => match allowed(env, path).and_then(|p| (env.trash)(&p)) {
            Ok(()) => json!({"ok": true}),
            Err(e) => refused(e),
        },
        Request::McpReplace { agent, scope, old, old_def, name, def } => mcp_replace(env, *agent, *scope, old, old_def, name, def),
        Request::ProjectInstructions { local_only } => match &env.root {
            Some(r) => json!({"ok": true, "doc": super::instructions::claude_instructions(r, *local_only).to_json()}),
            None => refused("no folder"),
        },
    }
}

/// Lexically clean, absolute, under one of the customization bases.
fn allowed(env: &Env<'_>, p: &Path) -> Result<PathBuf, String> {
    if !p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir)) {
        return Err(format!("refused: {} is not a clean absolute path", p.display()));
    }
    let mut bases: Vec<PathBuf> = Vec::new();
    if let Some(h) = &env.homes {
        bases.push(h.claude_dir.clone());
        bases.push(h.codex_home.clone());
    }
    if let Some(r) = &env.root {
        bases.push(r.join(".claude"));
        bases.push(r.join(".codex"));
        for f in ["CLAUDE.md", "CLAUDE.local.md", "AGENTS.md", ".mcp.json"] {
            if p == r.join(f) {
                return Ok(p.to_path_buf());
            }
        }
    }
    if bases.iter().any(|b| p.starts_with(b) && p != b) {
        // a link on the way out of the base is refused (resolve what exists)
        let mut existing = p.to_path_buf();
        while !existing.exists() {
            if !existing.pop() {
                break;
            }
        }
        if let (Ok(real), Some(b)) = (std::fs::canonicalize(&existing), bases.iter().find(|b| p.starts_with(b)))
            && let Ok(rb) = std::fs::canonicalize(b)
            && !real.starts_with(&rb)
            && b.starts_with(env.root.as_deref().unwrap_or(Path::new("/nonexistent")))
        {
            return Err(format!("refused: {} leads out of {}", p.display(), b.display()));
        }
        return Ok(p.to_path_buf());
    }
    Err(format!("refused: {} is not an agent customization file", p.display()))
}

fn create_file(p: &Path, text: &str) -> Result<(), String> {
    if p.symlink_metadata().is_ok() {
        return Err(format!("{} already exists", p.display()));
    }
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(p).map_err(|e| e.to_string())?;
    std::io::Write::write_all(&mut f, text.as_bytes()).map_err(|e| e.to_string())
}

fn copy_tree(from: &Path, to: &Path, n: &mut usize) -> Result<(), String> {
    *n += 1;
    if *n > 2000 {
        return Err("more than 2000 entries".into());
    }
    if to.symlink_metadata().is_ok() {
        return Err(format!("{} already exists", to.display()));
    }
    let md = std::fs::symlink_metadata(from).map_err(|e| e.to_string())?;
    if md.is_dir() {
        std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
        for e in std::fs::read_dir(from).map_err(|e| e.to_string())?.flatten() {
            copy_tree(&e.path(), &to.join(e.file_name()), n)?;
        }
        Ok(())
    } else if md.is_file() {
        if let Some(d) = to.parent() {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        std::fs::copy(from, to).map(|_| ()).map_err(|e| e.to_string())
    } else {
        Ok(()) // links and special files are not copied
    }
}

/// The user's private folder for launch files: `<base>/ferrum-<uid>` (0700, owned by us).
pub fn private_dir_in(base: &Path) -> PathBuf {
    #[cfg(unix)]
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    #[cfg(not(unix))]
    let uid = 0;
    base.join(format!("ferrum-{uid}"))
}

/// The default private folder: `$XDG_RUNTIME_DIR/ferrum` when set, else
/// `<temp>/ferrum-<uid>`.
pub fn default_private_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| d.is_absolute() && d.is_dir()) {
        Some(d) => d.join("ferrum"),
        None => private_dir_in(&std::env::temp_dir()),
    }
}

/// Write `text` to `<dir>/<name>` readable by this user only. The folder must be ours and
/// not accessible to others (a folder planted by someone else is refused).
pub fn write_private(dir: &Path, name: &str, text: &str) -> Result<PathBuf, String> {
    if name.is_empty() || name.len() > 100 || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) || name.starts_with('.') {
        return Err(format!("refused: `{name}` is not a private file name"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
        let _ = std::fs::DirBuilder::new().mode(0o700).recursive(true).create(dir);
        let md = std::fs::symlink_metadata(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        // SAFETY: geteuid has no preconditions.
        let me = unsafe { libc::geteuid() };
        if !md.is_dir() || md.uid() != me {
            return Err(format!("refused: {} is not a folder of this user", dir.display()));
        }
        if md.mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
        }
        let p = dir.join(name);
        let tmp = dir.join(format!(".{name}.tmp"));
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).map_err(|e| e.to_string())?;
        std::io::Write::write_all(&mut f, text.as_bytes()).map_err(|e| e.to_string())?;
        drop(f);
        std::fs::rename(&tmp, &p).map_err(|e| e.to_string())?;
        Ok(p)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let p = dir.join(name);
        std::fs::write(&p, text).map_err(|e| e.to_string())?;
        Ok(p)
    }
}

/// Remove `<dir>/<name>` (best effort).
pub fn remove_private(dir: &Path, name: &str) {
    if !name.is_empty() && !name.contains(['/', '\\']) && !name.starts_with('.') {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

const CLI_OUTPUT: usize = 256 * 1024;

fn run_cli(env: &Env<'_>, cli: &Cli, stdin: Option<&str>) -> Value {
    let args = match cli.args() {
        Ok(a) => a,
        Err(e) => return refused(e),
    };
    if stdin.is_some() && !matches!(cli, Cli::McpAddJson { .. }) {
        return refused("refused: input only for `mcp add-json -`");
    }
    let roots: Vec<PathBuf> = env.root.iter().cloned().collect();
    let launch = match (env.resolve)(cli.agent().id(), &roots) {
        Ok(l) => l,
        Err((_, why)) => return refused(format!("{} was not found: {why}", cli.agent().name())),
    };
    // the CLI takes the project of a local / project scope from its working directory
    let cwd = match (cli.project_scoped(), &env.root, &env.homes) {
        (true, Some(r), _) => ferrum_platform::cli::Cwd::Folder(r.clone()),
        (_, _, Some(h)) => ferrum_platform::cli::Cwd::Home(h.home.clone()),
        _ => ferrum_platform::cli::Cwd::Home(std::env::temp_dir()),
    };
    let timeout = if cli.network() { Duration::from_secs(300) } else { Duration::from_secs(60) };
    let (code, output) = run(&launch, &args, stdin, cwd, &roots, &env.base_env, timeout);
    json!({"ok": code == Some(0), "code": code, "output": output, "error": if code == Some(0) { String::new() } else if code.is_none() { format!("did not finish within {} s", timeout.as_secs()) } else { format!("exited with code {}", code.unwrap_or(-1)) }})
}

/// Edit a CLI-owned server: remove, then add the new definition; the old one comes back
/// when the add fails. Every command line and its output is in the answer's `output`.
fn mcp_replace(env: &Env<'_>, agent: Agent, scope: Scope, old: &str, old_def: &Value, name: &str, def: &Value) -> Value {
    if !super::mcp::valid_name(name) || !super::mcp::valid_name(old) {
        return refused("refused: not a valid server name");
    }
    if !def.is_object() || !old_def.is_object() {
        return refused("refused: a server definition is a JSON object");
    }
    let add = |n: &str, d: &Value| -> (Cli, Option<String>) {
        match agent {
            Agent::Claude => (Cli::McpAddJson { name: n.to_string(), scope }, Some(d.to_string())),
            Agent::Codex => (Cli::CodexMcpAdd { args: super::mcp::codex_add_args(n, &super::McpDef { value: d.clone() }).unwrap_or_default() }, None),
        }
    };
    let remove = match agent {
        Agent::Claude => Cli::McpRemove { name: old.to_string(), scope },
        Agent::Codex => Cli::CodexMcpRemove { name: old.to_string() },
    };
    let (add_cli, add_in) = add(name, def);
    if let Err(e) = add_cli.args() {
        return refused(e);
    }
    let mut output = String::new();
    let step = |c: &Cli, stdin: Option<&str>, out: &mut String| -> bool {
        let line = Request::Cli { cli: c.clone(), stdin: None }.command_line().unwrap_or_default();
        out.push_str(&format!("$ {line}{}\n", if stdin.is_some() { "   (definition on standard input; not shown)" } else { "" }));
        let a = run_cli(env, c, stdin);
        out.push_str(a.get("output").and_then(Value::as_str).unwrap_or(""));
        if a["ok"] != true {
            out.push_str(&format!("failed: {}\n", a.get("error").and_then(Value::as_str).unwrap_or("")));
        }
        a["ok"] == true
    };
    if !step(&remove, None, &mut output) {
        return json!({"ok": false, "output": output, "error": format!("could not remove {old}; nothing was changed")});
    }
    if step(&add_cli, add_in.as_deref(), &mut output) {
        return json!({"ok": true, "output": output});
    }
    let (back, back_in) = add(old, old_def);
    let restored = step(&back, back_in.as_deref(), &mut output);
    json!({"ok": false, "output": output, "error": if restored { format!("the new definition was refused; {old} was put back as it was") } else { format!("the new definition was refused and {old} could not be put back: add it again") }})
}

/// Run a program to completion (bounded output, timeout, the whole tree killed after it).
pub fn run(launch: &[OsString], args: &[String], stdin: Option<&str>, cwd: ferrum_platform::cli::Cwd, roots: &[PathBuf], env: &[(String, String)], timeout: Duration) -> (Option<i32>, String) {
    use std::io::{Read, Write};
    use std::process::Stdio;
    let Some(program) = ferrum_platform::cli::Program::from_launch(launch) else { return (None, "no program".into()) };
    let prog = program.exec.clone();
    // the shared invocation: exactly `env`, its PATH sanitized (no relative, empty or in-folder entries)
    let path = env.iter().rev().find(|(k, _)| k == "PATH").map(|(_, v)| OsString::from(v)).unwrap_or_default();
    let inv = ferrum_platform::cli::invocation(&program, args, cwd, roots, Some(&path));
    let mut cmd = inv.command_env(true, env.iter().filter(|(k, _)| k != "PATH").map(|(k, v)| (k.as_str(), v.as_str())));
    cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let (mut child, tree) = match ferrum_platform::process::spawn_contained(&mut cmd) {
        Ok(c) => c,
        Err(e) => return (None, format!("could not start {}: {e}", prog.display())),
    };
    if let (Some(text), Some(mut w)) = (stdin, child.stdin.take()) {
        let t = text.to_string();
        std::thread::spawn(move || {
            let _ = w.write_all(t.as_bytes());
        });
    }
    let (mut out, mut err) = (child.stdout.take(), child.stderr.take());
    let t1 = std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(o) = out.as_mut() {
            let _ = o.take(CLI_OUTPUT as u64).read_to_end(&mut b);
            let _ = std::io::copy(o, &mut std::io::sink());
        }
        b
    });
    let t2 = std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(e) = err.as_mut() {
            let _ = e.take(CLI_OUTPUT as u64).read_to_end(&mut b);
            let _ = std::io::copy(e, &mut std::io::sink());
        }
        b
    });
    #[cfg(unix)]
    let pid = child.id();
    let (dtx, drx) = crossbeam_channel::bounded::<Option<i32>>(1);
    let waiter = std::thread::spawn(move || {
        let s = child.wait().ok().and_then(|s| s.code());
        let _ = dtx.send(s);
    });
    let code = match drx.recv_timeout(timeout) {
        Ok(c) => c.or(Some(-1)),
        Err(_) => {
            #[cfg(unix)]
            // SAFETY: kill(2) on the process group the child leads.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
            tree.kill();
            let _ = drx.recv_timeout(Duration::from_secs(5));
            None
        }
    };
    #[cfg(unix)]
    // SAFETY: what the CLI left running in its group goes with it.
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
    let _ = waiter.join();
    let mut text = String::from_utf8_lossy(&t1.join().unwrap_or_default()).into_owned();
    let e = String::from_utf8_lossy(&t2.join().unwrap_or_default()).into_owned();
    if !e.trim().is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&e);
    }
    (code, text)
}

/// `${VAR}` / `${VAR:-default}` from `env`.
pub fn expand(s: &str, env: &[(String, String)]) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("${") {
        out.push_str(&rest[..i]);
        let Some(j) = rest[i..].find('}') else {
            out.push_str(&rest[i..]);
            return out;
        };
        let inner = &rest[i + 2..i + j];
        let (name, default) = match inner.split_once(":-") {
            Some((n, d)) => (n, Some(d)),
            None => (inner, None),
        };
        match env.iter().rev().find(|(k, _)| k == name) {
            Some((_, v)) => out.push_str(v),
            None => out.push_str(default.unwrap_or(&rest[i..i + j + 1])),
        }
        rest = &rest[i + j + 1..];
    }
    out.push_str(rest);
    out
}

/// The minimal environment of an MCP test: from the user's environment only what programs
/// need to run, then the definition's own env (expanded).
pub fn test_env(base: &[(String, String)], def_env: &[(String, String)]) -> Vec<(String, String)> {
    const KEEP: &[&str] = &["PATH", "HOME", "USER", "LOGNAME", "LANG", "LC_ALL", "LC_CTYPE", "TMPDIR", "TEMP", "TMP", "SystemRoot", "SYSTEMROOT", "windir", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "ProgramData", "PATHEXT", "COMSPEC", "XDG_RUNTIME_DIR", "SSL_CERT_FILE", "NODE_EXTRA_CA_CERTS"];
    let mut env: Vec<(String, String)> = base.iter().filter(|(k, _)| KEEP.contains(&k.as_str())).cloned().collect();
    if let Some(p) = env.iter_mut().find(|(k, _)| k == "PATH")
        && let Some(s) = crate::transport::sanitize_path_list(std::ffi::OsStr::new(&p.1))
    {
        p.1 = s.to_string_lossy().into_owned();
    }
    for (k, v) in def_env {
        let v = expand(v, base);
        env.retain(|(e, _)| e != k);
        env.push((k.clone(), v));
    }
    env
}

/// Where the program of a definition comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Program {
    /// A bare name resolved by the program policy.
    Resolved(Vec<OsString>),
    /// A path inside the folder that the definition names (runs only after confirmation).
    InWorkspace(PathBuf),
}

/// Resolve the command of a definition (see the module rules).
pub fn program_of(env: &Env<'_>, command: &str) -> Result<Program, String> {
    let has_sep = command.contains('/') || command.contains('\\');
    if !has_sep {
        let roots: Vec<PathBuf> = env.root.iter().cloned().collect();
        return (env.resolve)(command, &roots).map(Program::Resolved).map_err(|(_, why)| why);
    }
    let p = Path::new(command);
    let p = if p.is_absolute() { p.to_path_buf() } else { env.root.as_ref().ok_or("a relative program needs a folder")?.join(p) };
    let real = std::fs::canonicalize(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    let inside = env.root.as_ref().is_some_and(|r| real.starts_with(std::fs::canonicalize(r).unwrap_or_else(|_| r.clone())) || p.starts_with(r));
    if inside {
        return Ok(Program::InWorkspace(real));
    }
    // an absolute program outside the folder: its `env` interpreter by the same policy
    let roots: Vec<PathBuf> = env.root.iter().cloned().collect();
    let resolve = |n: &str, r: &[PathBuf]| -> Result<PathBuf, String> {
        let l = (env.resolve)(n, r).map_err(|(_, why)| why)?;
        // a launch vector: the interpreter of an interpreter is not run
        if l.len() == 1 { Ok(PathBuf::from(&l[0])) } else { Err(format!("`{n}` is itself a script")) }
    };
    ferrum_platform::cli::Program::of_path(real, &roots, &resolve).map(|p| Program::Resolved(p.launch()))
}

fn mcp_test(env: &Env<'_>, def: &Value, allow_in_workspace: bool, timeout: Duration) -> Value {
    let d = super::McpDef { value: def.clone() };
    if !d.is_stdio() {
        return refused(format!("Ferrum tests stdio servers; this one is {} (the agent connects to it itself; its live status shows whether it works)", d.transport()));
    }
    if let Some(p) = d.problem() {
        return refused(p);
    }
    let Some(root) = env.root.clone() else { return refused("open a folder to test a server") };
    let command = expand(d.command().unwrap_or(""), &env.base_env);
    let launch = match program_of(env, &command) {
        Ok(Program::Resolved(l)) => l,
        Ok(Program::InWorkspace(p)) if allow_in_workspace => vec![p.into_os_string()],
        Ok(Program::InWorkspace(p)) => return json!({"ok": false, "needsConfirm": true, "program": p.to_string_lossy(), "error": format!("The server's program is inside this folder: {}", p.display())}),
        Err(e) => return refused(format!("`{command}` was not started: {e}")),
    };
    let args: Vec<String> = d.args().iter().map(|a| expand(a, &env.base_env)).collect();
    let tenv = test_env(&env.base_env, &d.env());
    let o = mcptest::test_stdio(&launch, &args, &tenv, &root, timeout);
    let mut v = o.to_json();
    v["program"] = json!(launch.iter().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" "));
    v
}

/// Local resolution (this machine): the program policy, then an `env` script's interpreter.
pub fn local_resolve(name: &str, roots: &[PathBuf]) -> Result<Vec<OsString>, (bool, String)> {
    let path = crate::registry::resolve_program(name, roots).map_err(|e| (e.contains("refus") || e.contains("workspace"), e))?;
    crate::registry::launch_of(path, roots, &crate::registry::resolve_program).map(|p| p.launch()).map_err(|e| (true, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_shapes_are_fixed() {
        assert_eq!(Cli::McpAddJson { name: "gh".into(), scope: Scope::Local }.args().unwrap(), vec!["mcp", "add-json", "gh", "-", "--scope", "local"]);
        assert!(Cli::McpAddJson { name: "--evil".into(), scope: Scope::User }.args().is_err());
        assert!(Cli::PluginInstall { id: "-x".into(), scope: Scope::User }.args().is_err());
        assert!(Cli::CodexMcpAdd { args: vec!["mcp".into(), "add".into(), "x".into(), "--dangerously-bypass-approvals-and-sandbox".into()] }.args().is_err());
        assert!(Cli::CodexMcpAdd { args: vec!["mcp".into(), "add".into(), "x".into(), "--env".into(), "A=1".into(), "--".into(), "npx".into()] }.args().is_ok());
        for c in [Cli::PluginList, Cli::MarketplaceUpdate { name: None }, Cli::PluginDisable { id: "a@b".into(), scope: Scope::Project }] {
            assert_eq!(Cli::from_json(&c.to_json()), Some(c));
        }
        let r = Request::Cli { cli: Cli::PluginList, stdin: None };
        assert_eq!(Request::from_json(&r.to_json()), Some(r.clone()));
        assert_eq!(r.command_line().unwrap(), "claude plugin list --json");
    }

    #[test]
    fn restricted_mode_runs_and_writes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let called = std::cell::Cell::new(0);
        let resolve = |_: &str, _: &[PathBuf]| -> Result<Vec<OsString>, (bool, String)> {
            called.set(called.get() + 1);
            Err((false, "no".into()))
        };
        let trash = |_: &Path| -> Result<(), String> { Ok(()) };
        let env = Env { root: Some(d.path().to_path_buf()), trusted: false, homes: None, resolve: &resolve, base_env: vec![], private_dir: d.path().join("p"), trash: &trash };
        for r in [
            Request::Cli { cli: Cli::PluginList, stdin: None },
            Request::McpTest { def: json!({"command": "x"}), allow_in_workspace: true, timeout_ms: 1000 },
            Request::WritePrivate { name: "a".into(), text: "x".into() },
            Request::CreateFile { path: d.path().join(".claude/skills/a/SKILL.md"), text: "x".into() },
        ] {
            let v = serve(&env, &r);
            assert_eq!(v["ok"], false);
            assert!(v["error"].as_str().unwrap().contains("Restricted Mode"));
        }
        assert_eq!(called.get(), 0);
        assert!(!d.path().join("p").exists() && !d.path().join(".claude").exists());
        assert_eq!(serve(&env, &Request::Scan)["ok"], true);
    }

    #[test]
    fn files_only_under_the_customization_folders() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let homes = Homes { home: d.path().join("h"), claude_dir: d.path().join("h/.claude"), claude_json: d.path().join("h/.claude.json"), codex_home: d.path().join("h/.codex") };
        let resolve = |_: &str, _: &[PathBuf]| -> Result<Vec<OsString>, (bool, String)> { Err((false, "no".into())) };
        let trash = |p: &Path| -> Result<(), String> { std::fs::remove_file(p).map_err(|e| e.to_string()) };
        let env = Env { root: Some(root.clone()), trusted: true, homes: Some(homes.clone()), resolve: &resolve, base_env: vec![], private_dir: d.path().join("p"), trash: &trash };
        let ok = serve(&env, &Request::CreateFile { path: homes.claude_dir.join("skills/a/SKILL.md"), text: "x".into() });
        assert_eq!(ok["ok"], true, "{ok}");
        assert_eq!(serve(&env, &Request::CreateFile { path: homes.claude_dir.join("skills/a/SKILL.md"), text: "y".into() })["ok"], false);
        assert_eq!(serve(&env, &Request::CreateFile { path: root.join("src/x.rs"), text: "x".into() })["ok"], false);
        assert_eq!(serve(&env, &Request::CreateFile { path: root.join(".claude/../x"), text: "x".into() })["ok"], false);
        assert_eq!(serve(&env, &Request::CreateFile { path: root.join("CLAUDE.md"), text: "x".into() })["ok"], true);
        let c = serve(&env, &Request::Copy { from: homes.claude_dir.join("skills/a"), to: root.join(".claude/skills/a") });
        assert_eq!(c["ok"], true, "{c}");
        assert!(root.join(".claude/skills/a/SKILL.md").is_file());
        assert_eq!(serve(&env, &Request::Trash { path: root.join(".claude/skills/a/SKILL.md") })["ok"], true);
        let w = serve(&env, &Request::WritePrivate { name: "mcp-1.json".into(), text: "{}".into() });
        assert_eq!(w["ok"], true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let p = PathBuf::from(w["path"].as_str().unwrap());
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(p.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        }
        assert_eq!(serve(&env, &Request::WritePrivate { name: "../x".into(), text: "{}".into() })["ok"], false);
    }

    #[test]
    fn expansion_and_test_env() {
        let base = vec![("HOME".to_string(), "/h".to_string()), ("SECRET_OF_USER".to_string(), "s".to_string()), ("T".to_string(), "tok".to_string()), ("PATH".to_string(), "/usr/bin:.:rel".to_string())];
        assert_eq!(expand("a ${T} ${NOPE:-d} ${NOPE}", &base), "a tok d ${NOPE}");
        let e = test_env(&base, &[("GH".into(), "${T}".into())]);
        assert!(e.contains(&("GH".into(), "tok".into())));
        assert!(e.iter().all(|(k, _)| k != "SECRET_OF_USER"));
        assert_eq!(e.iter().find(|(k, _)| k == "PATH").unwrap().1, "/usr/bin");
    }
}

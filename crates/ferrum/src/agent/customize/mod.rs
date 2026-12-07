//! The Agent Customizations view: what Claude Code and Codex load
//! besides the prompt — MCP servers, skills, plugins, commands, subagents, hooks and
//! instruction files — in every scope, with the state Ferrum computes for its own launch,
//! and every action a developer needs (add a server by paste, test it, turn it on for this
//! project, save it to a scope, new skill / command / subagent, plugins through the CLI,
//! open the exact file and line).
//!
//! Where things run: every request goes to the window's agent host as a
//! `ferrum_agent::customize::ops::Request` on a background thread — this machine, or in a WSL
//! window the Ferrum server inside the distribution (`AgentCustomize`). The UI thread never
//! waits; answers come back through a channel and the waker.
//!
//! Lazy and quiet: nothing is scanned until the view is shown (or a chat starts a Claude
//! process, whose `--mcp-config` is computed from a fresh scan on the bridge's spawn
//! thread); a project file event marks the view dirty and it rescans when visible; no timer.
//!
//! User choices live in the USER settings layer only (`ferrum.agent.mcp`): `enabled` (per
//! folder: project MCP server name -> definition hash) and `disabled` (`agent:scope:name`).
//! A workspace can set neither (`trust::is_restricted_key`).

pub mod controls;
pub mod progress;
pub mod slash;
pub mod view;

use crate::host::HostPath;
use crate::notify::Level;
use crate::quick_input::{QuickItem, open_pick, open_prompt};
use crate::workbench::Workbench;
use crossbeam_channel::{Receiver, Sender, unbounded};
use ferrum_agent::customize::mcp::{self, Draft, McpDef};
use ferrum_agent::customize::mcptest::TestOutcome;
use ferrum_agent::customize::ops::{self, Cli, Request};
use ferrum_agent::customize::{Agent, Homes, Inventory, Item, LaunchCtx, Scope, Section, State, state_of, templates};
use ferrum_gfx::Cx;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const VIEW_ID: &str = "workbench.view.agentCustomizations";
/// Its slot in the activity bar: directly under the Explorer
/// Only the bar's order: the side bar's
/// views keep their registration order (`Workbench::activity_slot_view`).
pub const ACTIVITY_SLOT: usize = 1;
/// Output channel of every CLI command and test the view runs.
pub const OUTPUT: &str = "Agent Customizations";
/// Output channel of plugin and marketplace commands.
pub const PLUGINS_OUTPUT: &str = "Agent Plugins";
/// The user-layer settings key of the user's choices.
pub const SETTING: &str = "ferrum.agent.mcp";

/// Which scopes the view shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Show {
    #[default]
    All,
    Project,
    User,
}

impl Show {
    pub fn name(self) -> &'static str {
        match self {
            Show::All => "All",
            Show::Project => "This project",
            Show::User => "User",
        }
    }
    pub fn admits(self, s: Scope) -> bool {
        match self {
            Show::All => true,
            Show::Project => s != Scope::User,
            Show::User => s == Scope::User,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TestState {
    Running,
    Done(TestOutcome),
    /// The program is inside the folder: asked before it runs.
    Confirm(String),
}

/// The server being added (the form at the top of the view).
#[derive(Clone, Debug, PartialEq)]
pub struct Form {
    pub name: String,
    pub agent: Agent,
    pub def: McpDef,
    /// What was pasted ("command", "URL", "JSON", ...).
    pub kind: String,
    /// Env / header keys whose value is shown.
    pub revealed: BTreeSet<String>,
    pub test: Option<TestState>,
    pub error: Option<String>,
    /// Other servers of the same paste, added after this one.
    pub queue: Vec<Draft>,
    /// Bumped on every change the view must re-read (its inputs).
    pub rev: u64,
    pub saving: bool,
    /// Editing an existing server (its item as scanned): Save writes it back to where it
    /// is defined, keeping every field the form does not show.
    pub editing: Option<Item>,
}

impl Form {
    pub fn from_draft(d: Draft, queue: Vec<Draft>) -> Form {
        Form { name: d.name, agent: Agent::Claude, def: d.def, kind: d.kind.to_string(), revealed: BTreeSet::new(), test: None, error: None, queue, rev: 1, saving: false, editing: None }
    }

    /// The form for editing `it` (an MCP server).
    pub fn edit(it: &Item) -> Option<Form> {
        let def = it.mcp.clone()?;
        let mut f = Form::from_draft(Draft { name: it.name.clone(), def, scope: Some(it.scope), kind: "edit" }, Vec::new());
        f.agent = it.agent;
        f.editing = Some(it.clone());
        Some(f)
    }

    /// The command / URL field.
    pub fn target(&self) -> String {
        if self.def.is_stdio() { self.def.command().unwrap_or("").to_string() } else { self.def.url().unwrap_or("").to_string() }
    }

    pub fn args_text(&self) -> String {
        self.def.args().iter().map(|a| mcp::shell_quote(a)).collect::<Vec<_>>().join(" ")
    }

    /// Change the command / URL (a URL switches to HTTP, anything else to stdio).
    pub fn set_target(&mut self, t: &str) {
        let t = t.trim();
        let url = t.starts_with("http://") || t.starts_with("https://");
        let mut v = self.def.value.as_object().cloned().unwrap_or_default();
        if url {
            if !matches!(v.get("type").and_then(Value::as_str), Some("http" | "sse")) {
                v.insert("type".into(), json!(if t.trim_end_matches('/').ends_with("/sse") { "sse" } else { "http" }));
            }
            v.insert("url".into(), json!(t));
            v.remove("command");
            v.remove("args");
        } else {
            v.insert("type".into(), json!("stdio"));
            v.insert("command".into(), json!(t));
            v.remove("url");
            v.remove("headers");
            v.entry("args").or_insert(json!([]));
        }
        self.def = McpDef { value: Value::Object(v) };
        self.test = None;
    }

    pub fn set_args(&mut self, t: &str) -> Result<(), String> {
        let words = mcp::split_words(t)?;
        if self.def.is_stdio() {
            self.def.value["args"] = json!(words);
            self.test = None;
        }
        Ok(())
    }

    /// `KEY=value` (env for stdio, a header `Name: value` for HTTP).
    pub fn add_var(&mut self, t: &str) -> Result<(), String> {
        let (field, k, v) = if self.def.is_stdio() {
            let (k, v) = t.split_once('=').ok_or("Type KEY=value")?;
            ("env", k.trim(), v)
        } else {
            let (k, v) = t.split_once(':').or_else(|| t.split_once('=')).ok_or("Type Header: value")?;
            ("headers", k.trim(), v.trim())
        };
        if k.is_empty() || k.contains(char::is_whitespace) {
            return Err(format!("`{k}` is not a valid name"));
        }
        if !self.def.value.get(field).is_some_and(Value::is_object) {
            self.def.value[field] = json!({});
        }
        self.def.value[field][k] = json!(v);
        self.test = None;
        Ok(())
    }

    pub fn remove_var(&mut self, k: &str) {
        for f in ["env", "headers"] {
            if let Some(o) = self.def.value.get_mut(f).and_then(Value::as_object_mut) {
                o.remove(k);
            }
        }
        self.test = None;
    }

    /// (key, shown value, is secret) of env / headers.
    pub fn vars(&self) -> Vec<(String, String, bool)> {
        let mut v: Vec<(String, String)> = self.def.env();
        v.extend(self.def.headers());
        v.into_iter()
            .map(|(k, val)| {
                let secret = mcp::is_secret(&k, &val) && !mcp::is_reference(&val);
                let shown = if secret && !self.revealed.contains(&k) { mcp::MASK.to_string() } else { val };
                (k, shown, secret)
            })
            .collect()
    }

    pub fn dump(&self) -> Value {
        json!({
            "name": self.name, "agent": self.agent.id(), "kind": self.kind, "def": self.def.masked(),
            "transport": self.def.transport(), "vars": self.vars().iter().map(|(k, v, s)| json!({"key": k, "value": v, "secret": s})).collect::<Vec<_>>(),
            "test": self.test.as_ref().map(test_dump), "error": self.error, "queued": self.queue.len(), "saving": self.saving,
            "editing": self.editing.as_ref().map(Item::key),
        })
    }
}

fn test_dump(t: &TestState) -> Value {
    match t {
        TestState::Running => json!({"state": "running"}),
        TestState::Confirm(p) => json!({"state": "confirm", "program": p}),
        TestState::Done(o) => {
            let mut v = o.to_json();
            v["state"] = json!(if o.ok { "ok" } else { "failed" });
            v
        }
    }
}

enum Tag {
    Scan,
    Test(String),
    Cli { what: String, channel: &'static str, key: Option<String>, after: After },
    /// A plain request whose answer is reported like a CLI command (`McpReplace`).
    Op { what: String, key: Option<String>, after: After },
    File { what: String, open: Option<PathBuf> },
}

enum After {
    Nothing,
    /// The form's server was saved: the next one of the paste, or close the form.
    FormSaved,
    /// Then run these CLI commands, one after another (Update All).
    Then(Vec<(String, Cli)>),
}

struct Done {
    tag: Tag,
    answer: Value,
}

pub struct Custom {
    pub inv: Option<Inventory>,
    pub error: Option<String>,
    pub scanning: bool,
    /// Something it shows may have changed: rescan when the view is visible.
    pub dirty: bool,
    pub scans: u64,
    tx: Sender<Done>,
    rx: Receiver<Done>,
    /// MCP test results by item key ("form" for the form).
    pub tests: BTreeMap<String, TestState>,
    /// Items with a CLI command on its way: what it does.
    pub busy: BTreeMap<String, String>,
    /// The user's launch choices, shared with the bridge's MCP source.
    pub ctx: Arc<Mutex<LaunchCtx>>,
    pub form: Option<Form>,
    /// CLI commands and tests run (tests, diagnostics).
    pub runs: u64,
    /// CLI commands answered.
    pub cli_done: u64,
    pub show: Show,
    pub filter: String,
    /// Ctrl+F / `/` (or the command) asked for the filter box: the view focuses it.
    pub focus_filter: bool,
    /// `.mcp.json` edits waiting for their document to load.
    pending_edits: Vec<PendingEdit>,
    /// A read-only agent host channel of an untrusted remote folder (scan only).
    untrusted: Option<(u64, ferrum_remote::RemoteAgentHost)>,
    /// Files published to the Problems panel (cleared when fixed).
    published: BTreeSet<PathBuf>,
    /// The user's choices as of the last Claude connection's start (live changes never add
    /// a project server that start did not have).
    pub started: Option<LaunchCtx>,
    /// Live changes sent to running Claude Code processes (tests, diagnostics).
    pub live_sent: u64,
    /// The Routines sections (`crate::routines`).
    pub routines: crate::routines::Routines,
    /// The Vault section (`crate::vault`).
    pub vault: crate::vault::VaultUi,
    /// Feedback of running actions (`progress`).
    pub progress: progress::Progress,
}

struct PendingEdit {
    doc: crate::docs::DocId,
    edit: McpJsonEdit,
}

#[derive(Clone)]
enum McpJsonEdit {
    Add { name: String, def: Value, enable: bool },
    Remove { name: String },
    /// Any text change of a customization file (a hook in a settings file, frontmatter).
    Text { transform: TextFn, what: String, open: bool },
}

/// A text change (`Err`: the file is left as it is and the error is shown).
type TextFn = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

impl Default for Custom {
    fn default() -> Self {
        let (tx, rx) = unbounded();
        Custom {
            inv: None,
            error: None,
            scanning: false,
            dirty: true,
            scans: 0,
            tx,
            rx,
            tests: BTreeMap::new(),
            busy: BTreeMap::new(),
            ctx: Arc::new(Mutex::new(LaunchCtx::default())),
            form: None,
            runs: 0,
            cli_done: 0,
            show: Show::All,
            filter: String::new(),
            focus_filter: false,
            pending_edits: Vec::new(),
            untrusted: None,
            published: BTreeSet::new(),
            started: None,
            live_sent: 0,
            routines: Default::default(),
            vault: Default::default(),
            progress: Default::default(),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ------------------------------------------------------------------ settings

/// The folder as the key of the user's choices (local path, or `<host label>:<path>`).
pub fn root_key(wb: &Workbench) -> Option<String> {
    let ws = wb.workspace.as_ref()?;
    Some(match &ws.root {
        HostPath::Local(_) => super::hostfs::root(wb)?.to_string_lossy().into_owned(),
        HostPath::Remote(r) => remote_root_key(&wb.host.label(), &super::remote::from_remote(r)),
    })
}

/// [`root_key`] from the folder agents work in as [`super::root`] already gave it (`root`): no
/// file-system call, so it can be taken on the UI thread (the hub keeps it per connection).
pub fn root_key_of(wb: &Workbench, root: &std::path::Path) -> Option<String> {
    let ws = wb.workspace.as_ref()?;
    Some(match &ws.root {
        HostPath::Local(_) => root.to_string_lossy().into_owned(),
        HostPath::Remote(_) => remote_root_key(&wb.host.label(), root),
    })
}

/// [`root_key`] of a remote folder: the host's label, `:`, its path (`ferrum_vault`'s
/// `model::folder_key_ok` accepts exactly these forms; a test in `vault` checks it).
pub fn remote_root_key(label: &str, path: &std::path::Path) -> String {
    format!("{label}:{}", path.display())
}

fn setting(wb: &Workbench) -> Value {
    ferrum_workspace::settings::lookup(wb.settings.user_layer(), SETTING).unwrap_or_else(|| json!({}))
}

/// The user's choices for the open folder: `ferrum.agent.mcp` = `{"enabled": {folder:
/// {server: hash}}, "disabled": [key], "userHooks": {slot: hash}, "folders": {folder:
/// {"disabled": [key], "hooks": {slot: hash}, "plugins": {id: bool}, "off": bool}}}`.
pub fn launch_ctx(wb: &Workbench) -> LaunchCtx {
    if wb.workspace.is_some() && wb.trust.scratch {
        // a scratch folder: the safe launch, the user's own (User-scope) items only; no
        // per-folder choice applies and nothing of the folder loads
        let mut ctx = launch_ctx_from(&setting(wb), None, false, true);
        ctx.project_off = true;
        return ctx;
    }
    launch_ctx_from(&setting(wb), root_key(wb).as_deref(), wb.agent.settings.claude_project_settings, wb.workspace.is_none() || wb.is_trusted())
}

/// [`launch_ctx`] from the `ferrum.agent.mcp` value and the folder's key (also the headless
/// routine runs).
pub fn launch_ctx_from(s: &Value, root: Option<&str>, claude_project_settings: bool, trusted: bool) -> LaunchCtx {
    let root = root.map(str::to_string);
    let enabled = root
        .as_ref()
        .and_then(|k| s.get("enabled").and_then(|e| e.get(k)).and_then(Value::as_object).cloned())
        .map(|m| m.into_iter().filter_map(|(n, h)| Some((n, h.as_str()?.to_string()))).collect())
        .unwrap_or_default();
    let strings = |v: Option<&Value>| -> BTreeSet<String> { v.and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default() };
    let map = |v: Option<&Value>| -> BTreeMap<String, String> { v.and_then(Value::as_object).map(|m| m.iter().filter_map(|(k, h)| Some((k.clone(), h.as_str()?.to_string()))).collect()).unwrap_or_default() };
    let folder = root.as_ref().and_then(|k| s.get("folders").and_then(|f| f.get(k))).cloned().unwrap_or(Value::Null);
    let mut hooks = map(s.get("userHooks"));
    hooks.extend(map(folder.get("hooks")));
    LaunchCtx {
        claude_project_settings,
        enabled,
        disabled: strings(s.get("disabled")),
        folder_disabled: strings(folder.get("disabled")),
        hooks,
        plugins: folder.get("plugins").and_then(Value::as_object).map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_bool()?))).collect()).unwrap_or_default(),
        project_off: folder.get("off").and_then(Value::as_bool).unwrap_or(false),
        trusted,
        instructions_off: folder.get("noInstructions").and_then(Value::as_bool).unwrap_or(false),
        project_skills: folder.get("projectSkills").and_then(Value::as_bool).unwrap_or(false),
    }
}

/// Turn "Load this project's skills, commands and subagents" on (after the confirmation,
/// which lists what the project's settings ALSO apply) or off for this folder.
pub fn set_project_skills(wb: &mut Workbench, on: bool, confirmed: bool) {
    if wb.workspace.is_none() || refuse_in_scratch(wb) || !require_trust(wb) {
        return;
    }
    if on && !confirmed {
        let effects = wb.agent.custom.inv.as_ref().map(|i| i.project_settings_effects.clone()).unwrap_or_default();
        let names: Vec<String> = wb.agent.custom.inv.as_ref().map(|i| i.items.iter().filter(|x| x.agent == Agent::Claude && x.scope != Scope::User && matches!(x.section, Section::Skills | Section::Commands | Section::Subagents)).map(|x| x.name.clone()).collect()).unwrap_or_default();
        let cmds = effects.iter().filter(|e| e.starts_with(ferrum_agent::customize::RUNS_A_COMMAND)).count();
        let also = if effects.is_empty() {
            "The project's .claude/settings.json applies nothing else (no permission rules, no environment).".to_string()
        } else {
            // every effect, none cut (the dialog's details list them one per line too)
            format!("This also applies the project's settings (.claude/settings.json), all {} of them{}:\n{}", effects.len(), if cmds > 0 { format!(" ({cmds} would run a command: Ferrum turns those off)") } else { String::new() }, effects.iter().map(|e| format!("\u{2022} {e}")).collect::<Vec<_>>().join("\n"))
        };
        let detail = format!(
            "Claude Code loads a project's skills, commands and subagents only with the project's setting source, so Ferrum starts it with --setting-sources user,project for this folder. Loads: {}.\n\n{also}\n\nStill off: the project's MCP servers (--strict-mcp-config), every hook (--settings disableAllHooks, which overrides the project's settings), .claude/settings.local.json. Each item can still be turned off on its own. Ferrum asks again before the next start when any of these files changes.",
            if names.is_empty() { "none found yet".to_string() } else { names.join(", ") }
        );
        let mut m = crate::modal::Modal::new("Load this project's skills, commands and subagents?", &detail, &["Load Them", "Cancel"], 1, move |wb, _cx, choice| {
            if choice == 0 {
                set_project_skills(wb, true, true);
            }
        });
        if !effects.is_empty() {
            use crate::modal::{DetailRow, Tone};
            let n = effects.len();
            let bullets = vec![
                (format!("The project's settings (.claude/settings.json) apply too: {n} setting{}{}", if n == 1 { "" } else { "s" }, if cmds > 0 { format!(", {cmds} would run a command (Ferrum turns those off)") } else { String::new() }), Tone::Warning),
                (format!("Loads: {}", if names.is_empty() { "none found yet".to_string() } else { names.join(", ") }), Tone::Normal),
                ("Still off: the project's MCP servers, every hook, .claude/settings.local.json".to_string(), Tone::Normal),
            ];
            let mut rows = vec![DetailRow::head(".claude/settings.json \u{2014} every setting it applies", Some(("Applies", Tone::Warning)))];
            for e in &effects {
                rows.push(DetailRow::line(e.clone(), if e.starts_with(ferrum_agent::customize::RUNS_A_COMMAND) { Tone::Danger } else { Tone::Normal }));
            }
            rows.push(DetailRow::para(""));
            rows.push(DetailRow::para(detail.clone()));
            m = m.with_summary(crate::modal::Summary::new(bullets, "Ferrum asks again before the next start when any of these files changes.", rows));
        }
        // the project's settings apply too: a deliberate focus move, Cancel the default
        wb.show_modal(if effects.is_empty() { m } else { m.irreversible(0) });
        return;
    }
    if write_folder(wb, |f| f["projectSkills"] = json!(on)) {
        out(OUTPUT, &format!("{} loading this project's skills, commands and subagents (user setting ferrum.agent.mcp folders.<this folder>.projectSkills = {on}; launch: --setting-sources {})", if on { "Turned on" } else { "Turned off" }, if on { "user,project" } else { "user" }));
        controls::next_start_note(wb, if on { "This project's skills, commands and subagents load from the next start." } else { "This project's skills, commands and subagents no longer load." });
    }
}

/// The project's instructions of a Claude connection ("Load this project's instructions",
/// on by default in a trusted folder): the document is assembled from the files right
/// before each `claude` starts (locally, or by the server on a remote host), so what is
/// passed is what the gate's fresh scan covers. `None`: not loaded.
pub fn instructions_source(wb: &mut Workbench) -> Option<ferrum_agent::bridge::claude::launch::McpSource> {
    let ctx = launch_ctx(wb);
    if !ctx.loads_project_instructions() {
        return None;
    }
    // with the project's setting source loaded Claude Code reads the checked-in files itself
    let local_only = ctx.loads_project_skills();
    let src: ferrum_agent::bridge::claude::launch::McpSource = match host(wb, true) {
        HostKind::Local { root: Some(root), .. } => Arc::new(move || Some(ferrum_agent::customize::instructions::claude_instructions(&root, local_only).text).filter(|t| !t.is_empty())),
        HostKind::Remote(r) => Arc::new(move || {
            // an older server does not know the request: not loaded
            let a = r.customize(&Request::ProjectInstructions { local_only }.to_json().to_string(), Duration::from_secs(30)).ok()?;
            let v: Value = serde_json::from_str(&a).ok()?;
            Some(ferrum_agent::customize::instructions::ProjectDoc::from_json(v.get("doc")?).text).filter(|t| !t.is_empty())
        }),
        _ => return None,
    };
    Some(src)
}

/// Turn "Load this project's instructions" on or off for this folder.
pub fn set_instructions(wb: &mut Workbench, on: bool) {
    if wb.workspace.is_none() || refuse_in_scratch(wb) || !require_trust(wb) {
        return;
    }
    if write_folder(wb, |f| f["noInstructions"] = json!(!on)) {
        out(OUTPUT, &format!("{} loading this project's instructions (CLAUDE.md, .claude/CLAUDE.md, .claude/rules, CLAUDE.local.md) for this folder (user setting ferrum.agent.mcp folders.<this folder>.noInstructions = {}; launch: --append-system-prompt-file <private file>)", if on { "Turned on" } else { "Turned off" }, !on));
        controls::next_start_note(wb, if on { "This project's instructions load from the next start." } else { "This project's instructions no longer load." });
    }
}

fn refresh_ctx(wb: &Workbench) {
    *lock(&wb.agent.custom.ctx) = launch_ctx(wb);
}

fn write_setting(wb: &mut Workbench, f: impl FnOnce(&mut Value)) -> bool {
    let mut s = setting(wb);
    if !s.is_object() {
        s = json!({});
    }
    f(&mut s);
    match wb.settings.set_user(SETTING, s) {
        Ok(()) => {
            refresh_ctx(wb);
            // the folder's "Load this project's skills" closes the local address: its waiting
            // local calls end now
            crate::vault::hub::local_doors_check(wb);
            true
        }
        Err(e) => {
            wb.notify(Level::Error, &format!("Could not save your choice in the user settings: {e}"));
            false
        }
    }
}

/// Change this folder's part of the user's choices (`folders.<folder>`).
pub fn write_folder(wb: &mut Workbench, f: impl FnOnce(&mut Value)) -> bool {
    let Some(k) = root_key(wb) else { return false };
    write_setting(wb, |s| {
        if !s.get("folders").is_some_and(Value::is_object) {
            s["folders"] = json!({});
        }
        if !s["folders"].get(&k).is_some_and(Value::is_object) {
            s["folders"][&k] = json!({});
        }
        f(&mut s["folders"][&k]);
        // an empty folder entry goes
        if s["folders"][&k].as_object().is_some_and(|o| o.values().all(|v| v.is_null() || v == &json!(false) || v.as_array().is_some_and(Vec::is_empty) || v.as_object().is_some_and(serde_json::Map::is_empty)))
            && let Some(o) = s["folders"].as_object_mut()
        {
            o.remove(&k);
        }
    })
}

/// Turn a project MCP server on (bound to `hash`) or off for this folder.
pub fn set_enabled(wb: &mut Workbench, name: &str, hash: Option<&str>) -> bool {
    let Some(k) = root_key(wb) else { return false };
    write_setting(wb, |s| {
        if !s.get("enabled").is_some_and(Value::is_object) {
            s["enabled"] = json!({});
        }
        if !s["enabled"].get(&k).is_some_and(Value::is_object) {
            s["enabled"][&k] = json!({});
        }
        match hash {
            Some(h) => s["enabled"][&k][name] = json!(h),
            None => {
                if let Some(o) = s["enabled"][&k].as_object_mut() {
                    o.remove(name);
                }
            }
        }
    })
}

fn list_set(v: &mut Value, key: &str, on: bool) {
    let mut list: Vec<String> = v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
    list.retain(|x| x != key);
    if on {
        list.push(key.to_string());
    }
    *v = json!(list);
}

/// Turn an item off (`off`) or back on, everywhere (`here == false`) or for this folder.
pub fn set_disabled(wb: &mut Workbench, key: &str, off: bool, here: bool) -> bool {
    if here {
        write_folder(wb, |f| {
            let mut d = f.get("disabled").cloned().unwrap_or(json!([]));
            list_set(&mut d, key, off);
            f["disabled"] = d;
        })
    } else {
        write_setting(wb, |s| {
            let mut d = s.get("disabled").cloned().unwrap_or(json!([]));
            list_set(&mut d, key, off);
            s["disabled"] = d;
        })
    }
}

/// What the project-configuration gate's key gets: ` mcp=<digest>` of the project servers
/// turned on for this folder, and ` sw=<digest>` of every other switch (hooks turned on,
/// items turned off, plugins per folder, the folder's master switch). Empty when none.
pub fn gate_tag(wb: &Workbench) -> String {
    gate_tag_of(&launch_ctx(wb))
}

/// [`gate_tag`] of given choices.
pub fn gate_tag_of(ctx: &LaunchCtx) -> String {
    let mut tag = String::new();
    if !ctx.enabled.is_empty() && !ctx.claude_project_settings {
        let s: Vec<String> = ctx.enabled.iter().map(|(n, h)| format!("{n}={h}")).collect();
        tag = format!(" mcp={}", &ferrum_agent::sha256::hex(&ferrum_agent::sha256::sha256(s.join("\n").as_bytes()))[..16]);
    }
    if !(ctx.disabled.is_empty() && ctx.folder_disabled.is_empty() && ctx.hooks.is_empty() && ctx.plugins.is_empty() && !ctx.project_off) {
        let s = json!({"d": ctx.disabled, "f": ctx.folder_disabled, "h": ctx.hooks, "p": ctx.plugins, "o": ctx.project_off}).to_string();
        tag.push_str(&format!(" sw={}", &ferrum_agent::sha256::hex(&ferrum_agent::sha256::sha256(s.as_bytes()))[..16]));
    }
    // the instruction files' content is in the scan key itself; this says they are LOADED
    if ctx.loads_project_instructions() {
        tag.push_str(" instr=on");
    }
    if ctx.loads_project_skills() {
        tag.push_str(" ps=on");
    }
    tag
}

/// The gate dialog's line about the project's instructions (Claude Code, safe launch).
pub fn instructions_line(wb: &Workbench) -> Option<String> {
    let ctx = launch_ctx(wb);
    if ctx.claude_project_settings || wb.workspace.is_none() {
        return None;
    }
    let names: Vec<String> = match (wb.agent.custom.inv.as_ref(), super::hostfs::root(wb)) {
        (Some(inv), _) => inv.items.iter().filter(|i| i.section == Section::Instructions && i.agent == Agent::Claude && i.scope != Scope::User && !i.name.starts_with('@')).map(|i| i.name.clone()).collect(),
        (None, Some(r)) => ["CLAUDE.md", ".claude/CLAUDE.md", "CLAUDE.local.md", ".claude/rules"].iter().filter(|f| r.join(f).exists()).map(|f| f.to_string()).collect(),
        _ => Vec::new(),
    };
    if names.is_empty() {
        return None;
    }
    Some(if ctx.loads_project_instructions() {
        format!("Loads: {} (instructions) — as text, without this project's settings, hooks or MCP servers.", names.join(", "))
    } else {
        format!("Not loaded: {} (you turned off \"Load this project's instructions\" for this folder).", names.join(", "))
    })
}

/// The gate dialog's line about MCP servers and Ferrum's switches (Claude Code with the
/// safe launch).
pub fn gate_line(wb: &Workbench) -> Option<String> {
    let ctx = launch_ctx(wb);
    if ctx.claude_project_settings {
        return None;
    }
    if ctx.project_off {
        return Some("All project customizations are turned off for this folder: only your own (User) MCP servers, skills and plugins load.".into());
    }
    let on: Vec<&str> = ctx.enabled.keys().map(String::as_str).collect();
    let mut line = if on.is_empty() {
        "MCP servers: your own (User / Local) load; no project MCP server is turned on.".to_string()
    } else {
        format!("Project MCP servers you turned on load: {}. Every other project server stays off.", on.join(", "))
    };
    if ctx.loads_project_skills() {
        // what the project's settings apply is listed from the gate's own fresh scan (the
        // dialog's details), never from this view's (possibly older or missing) scan
        line.push_str(" The project's skills, commands and subagents load (--setting-sources user,project; hooks stay off, MCP strict); the project's settings apply too (listed above).");
        return Some(line);
    }
    let hooks: Vec<&str> = ctx.hooks.keys().filter(|k| !k.starts_with("user:")).map(|k| k.split_once(':').map(|x| x.1).unwrap_or(k)).collect();
    if !hooks.is_empty() {
        line.push_str(&format!(" Project hooks you turned on run: {}.", hooks.join(", ")));
    }
    Some(line)
}

// ------------------------------------------------------------------ the host

enum HostKind {
    Local { root: Option<PathBuf>, trusted: bool },
    Remote(ferrum_remote::RemoteAgentHost),
    Unavailable(String),
}

fn host(wb: &mut Workbench, need_trust: bool) -> HostKind {
    // (a scratch folder: the user's own items may be changed; the folder's never load)
    let trusted = wb.agents_trusted();
    if !super::hostfs::folder_is_remote(wb) {
        return HostKind::Local { root: super::hostfs::root(wb), trusted };
    }
    let Some(conn) = wb.host.conn().cloned() else { return HostKind::Unavailable("The remote host is not connected.".into()) };
    if !conn.server_has(ferrum_remote::version::CAP_AGENT_CUSTOMIZE) {
        return HostKind::Unavailable("The Ferrum server on the remote host is too old for this view. Reconnect to install the server that belongs to this Ferrum.".into());
    }
    if trusted {
        return match super::ensure_remote(wb) {
            Some(r) => HostKind::Remote(r.host.clone()),
            None => HostKind::Unavailable(wb.agent.remote_error.clone().unwrap_or_else(|| "The agent service of the remote host is not available.".into())),
        };
    }
    if need_trust {
        return HostKind::Unavailable("This folder is in Restricted Mode.".into());
    }
    // Restricted Mode: a read-only channel (the server answers scans only)
    let generation = wb.host.generation();
    let root = wb.workspace.as_ref().and_then(|w| w.root.as_remote().cloned());
    if let Some((g, h)) = &wb.agent.custom.untrusted
        && *g == generation
        && Some(h.root()) == root.as_ref()
    {
        return HostKind::Remote(h.clone());
    }
    let Some(root) = root else { return HostKind::Unavailable("no folder".into()) };
    let h = ferrum_remote::RemoteAgentHost::open(&conn, &root, false);
    wb.agent.custom.untrusted = Some((generation, h.clone()));
    HostKind::Remote(h)
}

fn local_env_vars() -> Vec<(String, String)> {
    std::env::vars().collect()
}

fn trash_local(p: &Path) -> Result<(), String> {
    let base = p.parent().map(Path::to_path_buf).unwrap_or_default();
    ferrum_workspace::fsops::apply(&ferrum_workspace::fsops::ResourceOp::Delete { path: p.to_path_buf(), recursive: true, ignore_if_not_exists: true }, &[base]).map(|_| ())
}

/// Run `req` on this machine (blocking).
pub fn serve_local(root: Option<PathBuf>, trusted: bool, req: &Request) -> Value {
    let env = ops::Env {
        root,
        trusted,
        homes: Homes::from_env(),
        resolve: &ops::local_resolve,
        base_env: local_env_vars(),
        private_dir: ops::default_private_dir(),
        trash: &trash_local,
    };
    ops::serve(&env, req)
}

fn timeout_of(req: &Request) -> Duration {
    match req {
        Request::Cli { cli, .. } if cli.network() => Duration::from_secs(320),
        Request::Cli { .. } => Duration::from_secs(80),
        Request::McpTest { timeout_ms, .. } => Duration::from_millis(*timeout_ms + 10_000),
        _ => Duration::from_secs(40),
    }
}

/// Run `req` on the agent host on a background thread; the answer comes back on a wake.
fn submit(wb: &mut Workbench, req: Request, tag: Tag) {
    if crate::features::refused(wb, crate::features::Feature::Agents, "submit") {
        return;
    }
    let tx = wb.agent.custom.tx.clone();
    let waker = wb.waker.clone();
    let need_trust = !matches!(req, Request::Scan);
    if need_trust && !wb.agents_trusted() {
        let _ = tx.send(Done { tag, answer: json!({"ok": false, "error": "This folder is in Restricted Mode: trust it to change or run agent customizations."}) });
        waker();
        return;
    }
    if matches!(req, Request::McpReplace { .. }) && super::hostfs::folder_is_remote(wb) && !wb.host.conn().is_some_and(|c| c.server_has(ferrum_remote::version::CAP_AGENT_CUSTOMIZE_2)) {
        let _ = tx.send(Done { tag, answer: json!({"ok": false, "error": "The Ferrum server on the remote host is too old to edit this server. Reconnect to install the server that belongs to this Ferrum."}) });
        waker();
        return;
    }
    if !matches!(req, Request::Scan) {
        wb.agent.custom.runs += 1;
    }
    let h = host(wb, need_trust);
    let spawned = std::thread::Builder::new().name("ferrum-customize".into()).spawn(move || {
        let answer = match h {
            HostKind::Local { root, trusted } => serve_local(root, trusted, &req),
            HostKind::Remote(r) => match r.customize(&req.to_json().to_string(), timeout_of(&req)) {
                Ok(a) => serde_json::from_str(&a).unwrap_or_else(|e| json!({"ok": false, "error": format!("bad answer: {e}")})),
                Err(e) => json!({"ok": false, "error": e}),
            },
            HostKind::Unavailable(why) => json!({"ok": false, "error": why}),
        };
        let _ = tx.send(Done { tag, answer });
        waker();
    });
    if spawned.is_err() {
        wb.notify(Level::Error, "Could not start a background thread for the agent customizations.");
    }
}

/// The `--mcp-config` source of a Claude connection: a fresh scan on the agent host plus the
/// user's choices, computed on the bridge's spawn thread right before each `claude` starts.
pub fn mcp_source(wb: &mut Workbench) -> Option<ferrum_agent::bridge::claude::launch::McpSource> {
    refresh_ctx(wb);
    // the user's choices as of this connection's start: the same ones the gate's profile
    // was made from (a change applies from the next start, which asks again)
    let now = launch_ctx(wb);
    wb.agent.custom.started = Some(now.clone());
    let ctx = Arc::new(Mutex::new(now));
    let scan = scanner(wb)?;
    Some(Arc::new(move || {
        let inv = scan()?;
        let c = lock(&ctx).clone();
        mcp::claude_launch_config(&inv, &c).map(|v| v.to_string())
    }))
}

/// The `--settings` source of a Claude connection (Ferrum's switches: hooks turned on,
/// skills / commands / subagents turned off, plugins per folder): a fresh scan right before
/// each `claude` starts plus the user's choices as of the connection's start. A failed scan
/// gives the safe value (every hook off).
pub fn settings_source(wb: &mut Workbench) -> Option<ferrum_agent::bridge::claude::launch::McpSource> {
    let ctx = launch_ctx(wb);
    let scan = scanner(wb)?;
    Some(Arc::new(move || {
        Some(match scan() {
            Some(inv) => ferrum_agent::customize::control::claude_launch_settings(&inv, &ctx).to_string(),
            None => r#"{"disableAllHooks":true}"#.to_string(),
        })
    }))
}

type Scanner = Box<dyn Fn() -> Option<Inventory> + Send + Sync>;

fn scanner(wb: &mut Workbench) -> Option<Scanner> {
    let scan: Scanner = match host(wb, true) {
        HostKind::Local { root, .. } => Box::new(move || Some(ferrum_agent::customize::scan(root.as_deref(), Homes::from_env().as_ref()))),
        HostKind::Remote(r) => Box::new(move || {
            let a = r.customize(&Request::Scan.to_json().to_string(), Duration::from_secs(30)).ok()?;
            let v: Value = serde_json::from_str(&a).ok()?;
            Some(Inventory::from_json(v.get("inventory")?))
        }),
        HostKind::Unavailable(_) => return None,
    };
    Some(scan)
}

// ------------------------------------------------------------------ scanning and wakes

/// Scan now (when not scanning already).
pub fn rescan(wb: &mut Workbench) {
    if wb.agent.custom.scanning {
        wb.agent.custom.dirty = true;
        return;
    }
    wb.agent.custom.scanning = true;
    wb.agent.custom.dirty = false;
    wb.agent.custom.scans += 1;
    refresh_ctx(wb);
    // the routines and their runs as other windows and the OS scheduler left them
    crate::routines::load(wb);
    submit(wb, Request::Scan, Tag::Scan);
}

/// The view is on screen.
pub fn visible(wb: &Workbench) -> bool {
    wb.sidebar.visible && wb.sidebar.active_id() == Some(VIEW_ID)
}

/// File-watcher events: a change of a project customization file marks the view dirty.
pub fn fs_events(wb: &mut Workbench, events: &[ferrum_workspace::FsEvent]) {
    if wb.agent.custom.inv.is_none() {
        return;
    }
    let Some(root) = super::hostfs::root(wb) else { return };
    let relevant = events.iter().any(|e| {
        e.path.strip_prefix(&root).ok().is_some_and(|r| {
            let s = r.to_string_lossy();
            s.starts_with(".claude") || s.starts_with(".codex") || s == ".mcp.json" || s.ends_with("CLAUDE.md") || s.ends_with("CLAUDE.local.md") || s == "AGENTS.md"
        })
    });
    if relevant {
        wb.agent.custom.dirty = true;
    }
}

/// Answers of background requests; a dirty view rescans when visible. Returns: redraw.
pub fn on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let mut redraw = crate::routines::on_wake(wb, cx);
    redraw |= progress::tick(wb, cx);
    while let Ok(d) = wb.agent.custom.rx.try_recv() {
        redraw = true;
        done(wb, cx, d);
    }
    if !wb.agent.custom.pending_edits.is_empty() {
        redraw |= apply_pending_edits(wb, cx);
    }
    if wb.agent.custom.dirty && !wb.agent.custom.scanning && visible(wb) {
        rescan(wb);
    }
    redraw
}

fn out(channel: &str, line: &str) {
    crate::output::channel_append(channel, line);
}

fn done(wb: &mut Workbench, cx: &mut Cx, d: Done) {
    let ok = d.answer.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let err = d.answer.get("error").and_then(Value::as_str).unwrap_or("").to_string();
    match d.tag {
        Tag::Scan => {
            wb.agent.custom.scanning = false;
            match d.answer.get("inventory") {
                Some(inv) if ok => {
                    wb.agent.custom.inv = Some(Inventory::from_json(inv));
                    wb.agent.custom.error = None;
                    publish_problems(wb);
                }
                _ => wb.agent.custom.error = Some(if err.is_empty() { "The scan failed.".into() } else { err }),
            }
            if wb.agent.custom.dirty && visible(wb) {
                rescan(wb);
            }
        }
        Tag::Test(key) => {
            let o = TestOutcome::from_json(&d.answer);
            let state = if d.answer.get("needsConfirm").and_then(Value::as_bool) == Some(true) {
                TestState::Confirm(d.answer.get("program").and_then(Value::as_str).unwrap_or("").to_string())
            } else {
                let mut o = o;
                if o.error.is_empty() && !ok {
                    o.error = err.clone();
                }
                out(OUTPUT, &if o.ok { format!("  {} tool(s): {} ({} ms)", o.tools.len(), o.tools.iter().map(|t| t.0.as_str()).collect::<Vec<_>>().join(", "), o.ms) } else { format!("  failed: {}", o.error) });
                if !o.stderr.trim().is_empty() {
                    out(OUTPUT, &format!("  server output:\n{}", o.stderr.lines().map(|l| format!("    {l}")).collect::<Vec<_>>().join("\n")));
                }
                TestState::Done(o)
            };
            if let TestState::Confirm(p) = &state {
                confirm_workspace_program(wb, &key, p.clone());
            }
            if key == "form" {
                if let Some(f) = wb.agent.custom.form.as_mut() {
                    f.test = Some(state);
                }
            } else {
                wb.agent.custom.tests.insert(key, state);
            }
        }
        Tag::Op { what, key, after } => {
            let output = d.answer.get("output").and_then(Value::as_str).unwrap_or("").to_string();
            wb.agent.custom.cli_done += 1;
            if let Some(k) = &key {
                wb.agent.custom.busy.remove(k);
                progress::end(wb, k, ok, &format!("{what} failed: {err}"), &what);
            }
            for l in output.lines() {
                out(OUTPUT, &format!("  {l}"));
            }
            if ok {
                // no toast on success (the row says it, like VS Code's Extensions view)
                out(OUTPUT, "  (done)");
            } else {
                out(OUTPUT, &format!("  failed: {err}"));
                wb.toasts.push_keyed(&format!("customize.op.{what}"), Level::Error, &format!("{what} failed: {err}"), vec![crate::notify::ToastAction::new("Show Output", "agentCustomizations.showOutput", json!({"channel": OUTPUT}))], false);
            }
            if let After::FormSaved = after {
                if let Some(f) = wb.agent.custom.form.as_mut() {
                    f.saving = false;
                }
                if ok {
                    next_form(wb);
                } else if let Some(f) = wb.agent.custom.form.as_mut() {
                    f.error = Some(err);
                }
            }
            rescan(wb);
        }
        Tag::Cli { what, channel, key, after } => {
            wb.agent.custom.cli_done += 1;
            if let Some(k) = &key {
                wb.agent.custom.busy.remove(k);
                progress::end(wb, k, ok, &format!("{what} failed: {err}"), &what);
            }
            let output = d.answer.get("output").and_then(Value::as_str).unwrap_or("");
            for l in output.lines() {
                out(channel, &format!("  {l}"));
            }
            if ok {
                // no toast on success (the row says it, like VS Code's Extensions view)
                out(channel, "  (done)");
            } else {
                out(channel, &format!("  failed: {err}"));
                wb.toasts.push_keyed(
                    &format!("customize.cli.{what}"),
                    Level::Error,
                    &format!("{what} failed: {err}"),
                    vec![crate::notify::ToastAction::new("Show Output", "agentCustomizations.showOutput", json!({"channel": channel}))],
                    false,
                );
            }
            match after {
                After::FormSaved => {
                    if let Some(f) = wb.agent.custom.form.as_mut() {
                        f.saving = false;
                    }
                    if ok {
                        next_form(wb);
                    } else if let Some(f) = wb.agent.custom.form.as_mut() {
                        f.error = Some(err);
                    }
                }
                After::Then(rest) => controls::run_chain(wb, rest),
                After::Nothing => {}
            }
            rescan(wb);
        }
        Tag::File { what, open } => {
            if ok {
                if let Some(p) = open
                    && let Some(hp) = super::hostfs::host_path(wb, &p)
                {
                    wb.open_host_file(cx, &hp, crate::workbench::OpenOptions::default());
                }
            } else {
                wb.notify(Level::Error, &format!("{what}: {err}"));
            }
            rescan(wb);
        }
    }
    cx.request_redraw();
}

/// Frontmatter problems in the Problems panel (local folders; a fixed file is cleared).
fn publish_problems(wb: &mut Workbench) {
    let Some(inv) = wb.agent.custom.inv.clone() else { return };
    let mut now: BTreeMap<PathBuf, Vec<ferrum_lsp::lsp_types::Diagnostic>> = BTreeMap::new();
    for it in inv.items.iter().filter(|i| matches!(i.section, Section::Skills | Section::Commands | Section::Subagents)) {
        for d in &it.diags {
            let line = d.line.saturating_sub(1);
            now.entry(it.file.clone()).or_default().push(ferrum_lsp::lsp_types::Diagnostic {
                range: ferrum_lsp::lsp_types::Range { start: ferrum_lsp::lsp_types::Position { line, character: 0 }, end: ferrum_lsp::lsp_types::Position { line, character: 200 } },
                severity: Some(if d.error { ferrum_lsp::lsp_types::DiagnosticSeverity::ERROR } else { ferrum_lsp::lsp_types::DiagnosticSeverity::WARNING }),
                source: Some("agent customizations".into()),
                message: d.message.clone(),
                ..Default::default()
            });
        }
    }
    let old: Vec<PathBuf> = wb.agent.custom.published.iter().filter(|p| !now.contains_key(*p)).cloned().collect();
    for p in old {
        if let Some(uri) = super::hostfs::host_path(wb, &p).and_then(|hp| crate::lsp::backend::uri_of(&hp)) {
            crate::lsp::diagnostics::publish(wb, &uri, Vec::new(), None);
        }
        wb.agent.custom.published.remove(&p);
    }
    for (p, items) in now {
        if let Some(uri) = super::hostfs::host_path(wb, &p).and_then(|hp| crate::lsp::backend::uri_of(&hp)) {
            crate::lsp::diagnostics::publish(wb, &uri, items, None);
            wb.agent.custom.published.insert(p);
        }
    }
}

// ------------------------------------------------------------------ items and states

/// Does `it` match the filter text `f` (lower case)? Every word must be found in its name,
/// description, what it runs, its source (user / project / local, a plugin's, a
/// marketplace's) or its agent.
pub fn matches_filter(it: &Item, f: &str) -> bool {
    if f.trim().is_empty() {
        return true;
    }
    let plugin = it.file.components().any(|c| c.as_os_str() == "plugins");
    let hay = format!(
        "{}\n{}\n{}\n{} {}{}{}\n{}",
        it.name.to_lowercase(),
        it.description.to_lowercase(),
        it.detail.to_lowercase(),
        it.scope.id(),
        it.scope.name().to_lowercase(),
        if plugin { " plugin" } else { "" },
        if it.marketplace { " marketplace" } else { "" },
        match it.agent {
            Agent::Claude => "claude code",
            Agent::Codex => "codex",
        }
    );
    f.split_whitespace().all(|w| hay.contains(w))
}

/// The items the view shows, in order, with their states.
pub fn rows(wb: &Workbench) -> Vec<(Item, State)> {
    let c = &wb.agent.custom;
    let Some(inv) = &c.inv else { return Vec::new() };
    let ctx = lock(&c.ctx).clone();
    let f = c.filter.to_lowercase();
    let mut v: Vec<(Item, State)> = inv.items.iter().filter(|i| c.show.admits(i.scope)).filter(|i| matches_filter(i, &f)).map(|i| (i.clone(), state_of(inv, i, &ctx))).collect();
    v.sort_by_key(|a| (a.0.section, a.0.scope != Scope::User, a.0.agent, a.0.name.to_lowercase()));
    v
}

/// The items of `section` the Show selector admits, filter or not (the "12 of 57" count).
pub fn section_total(wb: &Workbench, section: Section) -> usize {
    let c = &wb.agent.custom;
    c.inv.as_ref().map(|inv| inv.items.iter().filter(|i| i.section == section && c.show.admits(i.scope)).count()).unwrap_or(0)
}

/// The MCP servers the running agents report: name -> (status, error).
pub fn live(wb: &Workbench, agent: Agent) -> BTreeMap<String, (String, String)> {
    let mut m = BTreeMap::new();
    for c in wb.agent.conns.values() {
        let is = match agent {
            Agent::Claude => c.id.contains("claude"),
            Agent::Codex => c.id.contains("codex"),
        };
        if !is || c.exited.is_some() {
            continue;
        }
        if let Some(rt) = &c.rt {
            for s in rt.sessions() {
                for (n, st, e) in &s.mcp_status {
                    m.insert(n.clone(), (st.clone(), e.clone()));
                }
            }
        }
    }
    m
}

fn item(wb: &Workbench, key: &str) -> Option<Item> {
    wb.agent.custom.inv.as_ref()?.find(key).cloned()
}

fn key_arg(a: &Value) -> String {
    a.get("key").and_then(Value::as_str).unwrap_or("").to_string()
}

fn with_item(wb: &mut Workbench, a: &Value, f: impl FnOnce(&mut Workbench, Item)) {
    let k = key_arg(a);
    match item(wb, &k) {
        Some(it) => f(wb, it),
        None => wb.notify(Level::Warning, &format!("No agent customization `{k}` (refresh the view)")),
    }
}

/// A per-project switch in a scratch folder: refused (a scratch folder has no project
/// customizations; its launch is always the safe launch with the user's own items).
fn refuse_in_scratch(wb: &mut Workbench) -> bool {
    if wb.workspace.is_some() && wb.trust.scratch {
        wb.notify(Level::Info, "A scratch folder has no project customizations: only your own (User) items load there.");
        return true;
    }
    false
}

fn require_trust(wb: &mut Workbench) -> bool {
    if wb.workspace.is_some() && !wb.agents_trusted() {
        wb.notify(Level::Warning, "This folder is in Restricted Mode: its agent customizations are shown read-only. Trust the folder to change or run them.");
        return false;
    }
    true
}

// ------------------------------------------------------------------ actions

/// Turn a project MCP server on for this folder: bound to its exact definition.
pub fn turn_on(wb: &mut Workbench, it: &Item) {
    if controls::reserved_row(wb, it) {
        return;
    }
    if !require_trust(wb) || (it.scope != Scope::User && refuse_in_scratch(wb)) {
        return;
    }
    if it.section != Section::Mcp {
        return controls::switch(wb, it, true, true);
    }
    let Some(def) = &it.mcp else { return };
    if it.agent != Agent::Claude || it.scope != Scope::Project {
        return wb.notify(Level::Info, "Only a project's own MCP servers are turned on per project.");
    }
    if set_enabled(wb, &it.name, Some(&def.hash())) {
        out(OUTPUT, &format!("Turned on `{}` for this project (definition {}: {})", it.name, &def.hash()[..12], def.summary()));
        wb.notify(Level::Info, &format!("{} is on for this project. Claude Code loads it from its next start (Ferrum asks to confirm the folder's configuration again; a running chat keeps its servers until you stop it).", it.name));
    }
}

pub fn turn_off(wb: &mut Workbench, it: &Item) {
    if it.section != Section::Mcp {
        return controls::switch(wb, it, false, true);
    }
    if set_enabled(wb, &it.name, None) {
        out(OUTPUT, &format!("Turned off `{}` for this project (user setting ferrum.agent.mcp)", it.name));
        controls::apply_live(wb, controls::Live::Mcp);
    }
}

fn test_item(wb: &mut Workbench, key: &str, def: &McpDef, allow: bool) {
    if !require_trust(wb) {
        return;
    }
    out(OUTPUT, &format!("$ {}   (MCP test: initialize + tools/list, 30 s; environment: minimal + the server's own)", masked_command(def)));
    if key == "form" {
        if let Some(f) = wb.agent.custom.form.as_mut() {
            f.test = Some(TestState::Running);
        }
    } else {
        wb.agent.custom.tests.insert(key.to_string(), TestState::Running);
    }
    submit(wb, Request::McpTest { def: def.value.clone(), allow_in_workspace: allow, timeout_ms: 30_000 }, Tag::Test(key.to_string()));
}

/// The command line as the Output channel shows it (secret-looking words masked).
fn masked_command(def: &McpDef) -> String {
    if !def.is_stdio() {
        return def.url().unwrap_or("").to_string();
    }
    let mut w = vec![def.command().unwrap_or("").to_string()];
    w.extend(def.args().into_iter().map(|a| if mcp::looks_random(&a) { mcp::MASK.to_string() } else { a }));
    w.iter().map(|a| mcp::shell_quote(a)).collect::<Vec<_>>().join(" ")
}

fn confirm_workspace_program(wb: &mut Workbench, key: &str, program: String) {
    let key = key.to_string();
    let detail = format!(
        "{program}\n\nThis program is inside the folder you opened: it comes with the repository, not from your system. Testing the server runs it with your user's permissions. Run it only if you trust this repository."
    );
    let p2 = program.clone();
    let m = crate::modal::Modal::new("The MCP server's program is inside this folder.", &detail, &["Run It", "Cancel"], 1, move |wb, _cx, choice| {
        if choice != 0 {
            out(OUTPUT, &format!("  not started: {p2} (inside the folder; you chose Cancel)"));
            if key == "form" {
                if let Some(f) = wb.agent.custom.form.as_mut() {
                    f.test = None;
                }
            } else {
                wb.agent.custom.tests.remove(&key);
            }
            return;
        }
        let def = if key == "form" { wb.agent.custom.form.as_ref().map(|f| f.def.clone()) } else { item(wb, &key).and_then(|i| i.mcp) };
        if let Some(d) = def {
            test_item(wb, &key, &d, true);
        }
    });
    let m = match wb.workspace.as_ref() {
        Some(ws) => m.for_folder(ws.root.clone()),
        None => m,
    };
    wb.show_modal(m);
}

/// Open the file of an item at its line; `~/.claude.json` read-only.
pub fn open_item(wb: &mut Workbench, cx: &mut Cx, it: &Item) {
    let Some(hp) = super::hostfs::host_path(wb, &it.file) else { return };
    let goto = (it.line > 0).then_some((it.line, 1));
    wb.open_host_file(cx, &hp, crate::workbench::OpenOptions { goto, ..Default::default() });
    if it.cli_owned {
        if let Some(d) = wb.docs.by_host_path(&hp)
            && let Some(doc) = wb.docs.get_mut(d)
        {
            doc.read_only = Some("Edited by Claude Code — use the Agent Customizations view's actions to change it".into());
        }
        wb.toasts.push_keyed(
            "customize.cliOwned",
            Level::Info,
            &format!("{} is written by {} itself, so Ferrum opened it read-only (editing it while the CLI runs can lose changes). Use the Agent Customizations view to add, remove or turn servers off.", it.file.display(), it.agent.name()),
            vec![],
            false,
        );
    }
}

fn cli(wb: &mut Workbench, what: &str, c: Cli, stdin: Option<String>, key: Option<String>, after: After) {
    if !require_trust(wb) {
        return;
    }
    let channel = if matches!(c, Cli::McpAddJson { .. } | Cli::McpRemove { .. } | Cli::CodexMcpAdd { .. } | Cli::CodexMcpRemove { .. }) { OUTPUT } else { PLUGINS_OUTPUT };
    let line = Request::Cli { cli: c.clone(), stdin: None }.command_line().unwrap_or_default();
    let line = if let Cli::CodexMcpAdd { args } = &c { masked_args(args, &line) } else { line };
    out(channel, &format!("$ {line}{}", if stdin.is_some() { "   (definition on standard input; not shown)" } else { "" }));
    if let Some(k) = &key {
        wb.agent.custom.busy.insert(k.clone(), what.to_string());
        progress::begin(wb, k, what);
    }
    submit(wb, Request::Cli { cli: c, stdin }, Tag::Cli { what: what.to_string(), channel, key, after });
}

/// `codex mcp add` carries env on its command line: the Output channel masks secrets.
fn masked_args(args: &[String], _line: &str) -> String {
    let shown: Vec<String> = args
        .iter()
        .map(|a| match a.split_once('=') {
            Some((k, v)) if mcp::is_secret(k, v) => format!("{k}={}", mcp::MASK),
            _ => a.clone(),
        })
        .collect();
    format!("codex {}", shown.iter().map(|a| mcp::shell_quote(a)).collect::<Vec<_>>().join(" "))
}

/// Remove a server from where it is defined.
pub fn remove_mcp(wb: &mut Workbench, it: &Item) {
    if !require_trust(wb) {
        return;
    }
    match (it.agent, it.scope) {
        (Agent::Claude, Scope::Project) => {
            edit_mcp_json(wb, McpJsonEdit::Remove { name: it.name.clone() });
            set_enabled(wb, &it.name, None);
        }
        (Agent::Claude, s) => cli(wb, &format!("Remove {}", it.name), Cli::McpRemove { name: it.name.clone(), scope: s }, None, Some(it.key()), After::Nothing),
        (Agent::Codex, Scope::User) => cli(wb, &format!("Remove {}", it.name), Cli::CodexMcpRemove { name: it.name.clone() }, None, Some(it.key()), After::Nothing),
        (Agent::Codex, _) => wb.notify(Level::Info, "Codex has no command for a project's .codex/config.toml: open it and remove the [mcp_servers] table."),
    }
}

/// Edit `.mcp.json` through the document pipeline (open it, change the text, save it): the
/// change shows up like any other edit (undo, git).
fn edit_mcp_json(wb: &mut Workbench, edit: McpJsonEdit) {
    let Some(root) = super::hostfs::root(wb) else { return };
    let path = root.join(".mcp.json");
    let Some(hp) = super::hostfs::host_path(wb, &path) else { return };
    let exists = wb.agent.custom.inv.as_ref().is_some_and(|i| i.items.iter().any(|x| x.file == path)) || matches!(&hp, HostPath::Local(p) if p.is_file());
    if !exists {
        if let McpJsonEdit::Add { name, def, enable } = &edit {
            // a new file: created with the server in it, then opened
            let text = mcp::mcp_json_with(None, name, def).unwrap_or_default();
            out(OUTPUT, &format!("Creating {} with `{name}`", path.display()));
            if *enable {
                set_enabled(wb, name, Some(&McpDef { value: def.clone() }.hash()));
            }
            submit(wb, Request::CreateFile { path: path.clone(), text }, Tag::File { what: "Create .mcp.json".into(), open: Some(path) });
            next_form(wb);
        }
        return;
    }
    let doc = wb.docs.by_host_path(&hp).unwrap_or_else(|| match &hp {
        HostPath::Local(p) => wb.docs.open(p),
        HostPath::Remote(r) => wb.docs.open_remote(r),
    });
    wb.agent.custom.pending_edits.push(PendingEdit { doc, edit });
    // `on_wake` applies it once the document is loaded
    (wb.waker)();
}

fn apply_pending_edits(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let pending = std::mem::take(&mut wb.agent.custom.pending_edits);
    let mut changed = false;
    for p in pending {
        let Some(d) = wb.docs.get(p.doc) else { continue };
        if !d.is_ready() {
            wb.agent.custom.pending_edits.push(p);
            continue;
        }
        let text = d.buffer.text();
        let version = d.buffer.version();
        let len = text.len();
        let new = match &p.edit {
            McpJsonEdit::Add { name, def, .. } => mcp::mcp_json_with(Some(&text), name, def),
            McpJsonEdit::Remove { name } => mcp::mcp_json_without(&text, name),
            McpJsonEdit::Text { transform, .. } => transform(&text),
        };
        let d_path = d.path().map(Path::to_path_buf);
        let fname = d_path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| ".mcp.json".into());
        let new = match new {
            Ok(n) => n,
            Err(e) => {
                wb.notify(Level::Error, &format!("{fname} was not changed: {e}"));
                continue;
            }
        };
        if new == text {
            continue;
        }
        // one edit for the changed middle (the rest of the file is untouched)
        let pre = text.bytes().zip(new.bytes()).take_while(|(a, b)| a == b).count();
        let pre = (0..=pre).rev().find(|i| text.is_char_boundary(*i) && new.is_char_boundary(*i)).unwrap_or(0);
        let suf = text[pre..].bytes().rev().zip(new[pre..].bytes().rev()).take_while(|(a, b)| a == b).count();
        let suf = (0..=suf).rev().find(|s| text.is_char_boundary(len - s) && new.is_char_boundary(new.len() - s)).unwrap_or(0);
        let edits = vec![(pre..len - suf, new[pre..new.len() - suf].to_string())];
        match wb.apply_edits(p.doc, &edits, crate::docs::bus::EditOrigin::Command, Some(version), crate::workbench::UndoGroup::Separate) {
            Ok(_) => {
                wb.save_doc(cx, p.doc, crate::docs::lane::SaveKind::Manual);
                changed = true;
                match &p.edit {
                    McpJsonEdit::Add { name, def, enable } => {
                        out(OUTPUT, &format!("Added `{name}` to .mcp.json (through the editor: undo and source control see it)"));
                        if *enable {
                            set_enabled(wb, name, Some(&McpDef { value: def.clone() }.hash()));
                        }
                        wb.notify(Level::Info, &format!("Added {name} to .mcp.json{}.", if *enable { " and turned it on for this project" } else { "" }));
                        next_form(wb);
                    }
                    McpJsonEdit::Remove { name } => {
                        out(OUTPUT, &format!("Removed `{name}` from .mcp.json"));
                        wb.notify(Level::Info, &format!("Removed {name} from .mcp.json."));
                    }
                    McpJsonEdit::Text { what, open, .. } => {
                        let path = d_path.clone().unwrap_or_default();
                        out(OUTPUT, &format!("{what}: {} (through the editor: undo and source control see it)", path.display()));
                        wb.notify(Level::Info, &format!("{what}: done."));
                        if *open {
                            wb.open_doc(cx, p.doc, crate::workbench::OpenOptions::default());
                        }
                    }
                }
                wb.agent.custom.dirty = true;
            }
            Err(e) => wb.notify(Level::Error, &format!("{fname} was not changed: {e}")),
        }
    }
    changed
}

/// Change a customization file through the editor (opened, one edit, saved: undo and
/// Source Control see it); a file that does not exist yet is created with the result of
/// `transform("")`.
fn edit_file(wb: &mut Workbench, path: PathBuf, what: &str, open: bool, transform: TextFn) {
    let Some(hp) = super::hostfs::host_path(wb, &path) else { return wb.notify(Level::Error, &format!("{what}: {} is not reachable", path.display())) };
    let exists = wb.docs.by_host_path(&hp).is_some() || wb.agent.custom.inv.as_ref().is_some_and(|i| i.items.iter().any(|x| x.file == path)) || matches!(&hp, HostPath::Local(p) if p.is_file());
    if !exists {
        match transform("") {
            Ok(text) => {
                out(OUTPUT, &format!("{what}: creating {}", path.display()));
                submit(wb, Request::CreateFile { path: path.clone(), text }, Tag::File { what: what.to_string(), open: open.then_some(path) });
            }
            Err(e) => wb.notify(Level::Error, &format!("{what}: {e}")),
        }
        return;
    }
    let doc = wb.docs.by_host_path(&hp).unwrap_or_else(|| match &hp {
        HostPath::Local(p) => wb.docs.open(p),
        HostPath::Remote(r) => wb.docs.open_remote(r),
    });
    wb.agent.custom.pending_edits.push(PendingEdit { doc, edit: McpJsonEdit::Text { transform, what: what.to_string(), open } });
    (wb.waker)();
}

// ------------------------------------------------------------------ the Add Server flow

/// "MCP: Add Server..." (VS Code's `workbench.mcp.addConfiguration`).
pub fn add_server(wb: &mut Workbench, cx: &mut Cx, args: &Value) {
    if let Some(t) = args.get("paste").and_then(Value::as_str) {
        return start_form(wb, cx, t);
    }
    let items = vec![
        QuickItem { label: "Paste command or JSON".into(), description: "a command line, a URL, `claude mcp add ...` or an mcpServers JSON".into(), id: "paste".into(), ..Default::default() },
        QuickItem { label: "Command (stdio)".into(), description: "run a local program that speaks MCP on stdin / stdout".into(), id: "stdio".into(), ..Default::default() },
        QuickItem { label: "HTTP / SSE URL".into(), description: "connect to a remote server".into(), id: "http".into(), ..Default::default() },
        QuickItem { label: "From a package (npx / uvx / docker)".into(), description: "an npm or PyPI package, or a Docker image".into(), id: "package".into(), ..Default::default() },
    ];
    open_pick(wb, "Choose the type of MCP server to add", items, |wb, _cx, it| match it.id.as_str() {
        "paste" => open_prompt(wb, "Paste a command line, a URL, a `claude mcp add` line or JSON", "", None, |wb, cx, t| start_form(wb, cx, &t)),
        "stdio" => open_prompt(wb, "Command to run (for example: npx -y @modelcontextprotocol/server-github)", "", None, |wb, cx, t| start_form(wb, cx, &t)),
        "http" => open_prompt(wb, "Server URL (for example: https://mcp.example.com/mcp)", "https://", None, |wb, cx, t| start_form(wb, cx, &t)),
        _ => {
            let kinds = ["npx -y", "uvx", "docker run -i --rm"].iter().map(|k| QuickItem { label: k.to_string(), id: k.to_string(), description: match *k { "uvx" => "PyPI package".into(), "npx -y" => "npm package".into(), _ => "Docker image".into() }, ..Default::default() }).collect();
            open_pick(wb, "Package manager", kinds, |wb, _cx, k| {
                let pre = k.id.clone();
                open_prompt(wb, &format!("Package or image name ({pre} <name>)"), "", None, move |wb, cx, t| {
                    if !t.trim().is_empty() {
                        start_form(wb, cx, &format!("{pre} {}", t.trim()));
                    }
                });
            });
        }
    });
}

fn start_form(wb: &mut Workbench, cx: &mut Cx, text: &str) {
    match mcp::parse_paste(text) {
        Ok(mut v) if !v.is_empty() => {
            let first = v.remove(0);
            let f = Form::from_draft(first, v);
            // one form at a time: the template form closes first (asking if it changed)
            crate::vault::forms::close_then(wb, cx, move |wb, cx| {
                wb.agent.custom.form = Some(f);
                show_view(wb, cx);
            });
        }
        Ok(_) => {}
        Err(e) => wb.notify(Level::Warning, &format!("Could not read that as an MCP server: {e}")),
    }
}

/// The next server of the same paste, or close the form.
fn next_form(wb: &mut Workbench) {
    let next = wb.agent.custom.form.as_mut().and_then(|f| (!f.queue.is_empty()).then(|| f.queue.remove(0)).map(|d| (d, std::mem::take(&mut f.queue))));
    wb.agent.custom.form = next.map(|(d, q)| Form::from_draft(d, q));
}

/// The colour of the Agent Customizations activity-bar icon, active or not: the theme key
/// `ferrum.activityBar.agentForeground`, else the agents' colour (participant 4, Brass in
/// Forge: the agent avatar's) where it reads at least 3:1 on the frame, else the normal
/// activity-bar foreground. Never Rust.
pub fn agent_accent(th: &crate::theme::UiTheme) -> ferrum_gfx::Color {
    let brass = th.participants[3];
    let fallback = if crate::theme::contrast(brass, th.frame_bg) >= 3.0 { brass } else { th.activity_fg };
    th.get("ferrum.activityBar.agentForeground", fallback)
}

/// The activity-bar tooltip of the view.
pub const TOOLTIP: &str = "Agent Customizations \u{2014} skills, MCP, plugins, hooks, routines";

/// What in Agent Customizations needs the user, from state Ferrum already has (nothing is
/// polled or computed in the background): an MCP server whose test failed, a plugin with a
/// newer version known, a routine whose last run failed. The activity bar shows its badge dot
/// while this is `Some`; the text is the tooltip's second line.
pub fn needs_attention(wb: &Workbench) -> Option<String> {
    let c = &wb.agent.custom;
    let mut why: Vec<String> = Vec::new();
    let failed = c.tests.values().filter(|t| matches!(t, TestState::Done(o) if !o.ok)).count();
    if failed > 0 {
        why.push(format!("{failed} MCP server test{} failed", if failed == 1 { "" } else { "s" }));
    }
    let updates = c.inv.as_ref().map(|inv| inv.items.iter().filter(|i| i.section == Section::Plugins && !i.marketplace && i.extra.get("latest").and_then(Value::as_str).is_some()).count()).unwrap_or(0);
    if updates > 0 {
        why.push(format!("{updates} plugin update{} available", if updates == 1 { "" } else { "s" }));
    }
    let r = &c.routines;
    let failed_routines = r.list.iter().filter(|x| r.runs.get(&x.id).and_then(|v| v.last()).is_some_and(|l| l.status == ferrum_agent::routines::store::RunStatus::Failed)).count();
    if failed_routines > 0 {
        why.push(format!("{failed_routines} routine{} failed", if failed_routines == 1 { "" } else { "s" }));
    }
    (!why.is_empty()).then(|| why.join(", "))
}

pub fn show_view(wb: &mut Workbench, cx: &mut Cx) {
    if let Some(i) = wb.sidebar.index_of(VIEW_ID) {
        wb.sidebar.active = i;
        wb.sidebar.visible = true;
        wb.focus_sidebar(cx);
    }
    if wb.agent.custom.inv.is_none() || wb.agent.custom.dirty {
        rescan(wb);
    }
}

/// Save the form's server. `scope` / `secrets` from the arguments, else asked.
pub fn save_form(wb: &mut Workbench, cx: &mut Cx, args: &Value) {
    let Some(f) = wb.agent.custom.form.clone() else { return };
    if !require_trust(wb) {
        return;
    }
    if !mcp::valid_name(&f.name) {
        if let Some(f) = wb.agent.custom.form.as_mut() {
            f.error = Some("Use letters, digits, - _ . for the name (at most 64).".into());
        }
        return;
    }
    if let Some(p) = f.def.problem() {
        if let Some(f) = wb.agent.custom.form.as_mut() {
            f.error = Some(format!("The definition cannot work: {p}"));
        }
        return;
    }
    let scope = f.editing.as_ref().map(|i| i.scope).or_else(|| args.get("scope").and_then(Value::as_str).and_then(Scope::parse));
    let Some(scope) = scope else {
        let mut items = vec![QuickItem { label: "Only me (User)".into(), description: format!("{} · every project", if f.agent == Agent::Claude { "~/.claude.json" } else { "~/.codex/config.toml" }), id: "user".into(), ..Default::default() }];
        if f.agent == Agent::Claude && wb.workspace.is_some() {
            items.push(QuickItem { label: "This project, just me (Local)".into(), description: "~/.claude.json · this folder only, not in the repository".into(), id: "local".into(), ..Default::default() });
            items.push(QuickItem { label: "Team (Project, .mcp.json)".into(), description: ".mcp.json · committed with the repository".into(), id: "project".into(), ..Default::default() });
        }
        let a = args.clone();
        open_pick(wb, &format!("Save {} to", f.name), items, move |wb, cx, it| {
            let mut a = a;
            a["scope"] = json!(it.id);
            save_form(wb, cx, &a);
        });
        return;
    };
    let secrets = f.def.literal_secrets();
    if scope == Scope::Project && !secrets.is_empty() && args.get("secrets").is_none() {
        let names: Vec<String> = secrets.iter().map(|s| s.1.clone()).collect();
        let detail = format!(
            "{} {} look like secrets. .mcp.json is shared with everyone who clones the repository.\n\nRecommended: .mcp.json gets a reference (${{{}}}) for your team, and the value is saved for you only (a Local server of the same name, which Claude Code prefers in this folder).",
            names.join(", "),
            if names.len() == 1 { "looks" } else { "look" },
            names[0]
        );
        let a = args.clone();
        let m = crate::modal::Modal::new("This server's settings contain a secret.", &detail, &["Use a Reference, Keep the Value for Me", "Save Only for Me (Local)", "Write the Secret into .mcp.json", "Cancel"], 3, move |wb, cx, choice| {
            let how = match choice {
                0 => "reference",
                1 => "local",
                2 => "literal",
                _ => return,
            };
            let mut a = a;
            a["secrets"] = json!(how);
            save_form(wb, cx, &a);
        })
        .safe(0)
        .safe(1);
        wb.show_modal(m);
        return;
    }
    if let Some(f) = wb.agent.custom.form.as_mut() {
        f.saving = true;
        f.error = None;
    }
    let how = args.get("secrets").and_then(Value::as_str).unwrap_or("");
    if let Some(old) = f.editing.clone() {
        return controls::save_edit(wb, &f, &old, how);
    }
    let label = format!("Add {}", f.name);
    match (f.agent, scope, how) {
        (Agent::Codex, _, _) => match mcp::codex_add_args(&f.name, &f.def) {
            Ok(a) => cli(wb, &label, Cli::CodexMcpAdd { args: a }, None, None, After::FormSaved),
            Err(e) => {
                if let Some(f) = wb.agent.custom.form.as_mut() {
                    f.saving = false;
                    f.error = Some(e);
                }
            }
        },
        (Agent::Claude, Scope::Project, "local") | (Agent::Claude, Scope::Local, _) => {
            cli(wb, &label, Cli::McpAddJson { name: f.name.clone(), scope: Scope::Local }, Some(f.def.value.to_string()), None, After::FormSaved)
        }
        (Agent::Claude, Scope::User, _) => cli(wb, &label, Cli::McpAddJson { name: f.name.clone(), scope: Scope::User }, Some(f.def.value.to_string()), None, After::FormSaved),
        (Agent::Claude, Scope::Project, how) => {
            let (def, taken) = if how == "reference" { f.def.with_references(&f.name) } else { (f.def.clone(), Vec::new()) };
            if !taken.is_empty() {
                // the value for me only: a Local server of the same name (Claude Code prefers it here)
                out(OUTPUT, &format!("Keeping {} for you only (a Local server of the same name)", taken.iter().map(|t| t.0.as_str()).collect::<Vec<_>>().join(", ")));
                cli(wb, &format!("Save the secret of {} for you only", f.name), Cli::McpAddJson { name: f.name.clone(), scope: Scope::Local }, Some(f.def.value.to_string()), None, After::Nothing);
            }
            if how == "literal" {
                out(OUTPUT, &format!("Writing a literal secret into .mcp.json for `{}` (you chose it)", f.name));
            }
            edit_mcp_json(wb, McpJsonEdit::Add { name: f.name.clone(), def: def.value, enable: true });
            if let Some(f) = wb.agent.custom.form.as_mut() {
                f.saving = false;
            }
        }
    }
    let _ = cx;
}

// ------------------------------------------------------------------ files

fn new_file(wb: &mut Workbench, section: Section, args: &Value) {
    if !require_trust(wb) {
        return;
    }
    let scope = args.get("scope").and_then(Value::as_str).and_then(Scope::parse);
    let what = match section {
        Section::Skills => "Skill",
        Section::Commands => "Command",
        _ => "Subagent",
    };
    let Some(scope) = scope else {
        let mut items = vec![QuickItem { label: "User".into(), description: "~/.claude · every project".into(), id: "user".into(), ..Default::default() }];
        if wb.workspace.is_some() {
            items.push(QuickItem { label: "Project".into(), description: ".claude · this repository".into(), id: "project".into(), ..Default::default() });
        }
        let a = args.clone();
        open_pick(wb, &format!("Where should the new {} go?", what.to_lowercase()), items, move |wb, _cx, it| {
            let mut a = a;
            a["scope"] = json!(it.id);
            new_file(wb, section, &a);
        });
        return;
    };
    let Some(name) = args.get("name").and_then(Value::as_str).map(str::to_string) else {
        let a = args.clone();
        open_prompt(wb, &format!("{what} name (lowercase letters, digits and hyphens)"), "", None, move |wb, _cx, t| {
            let mut a = a;
            a["name"] = json!(t.trim());
            new_file(wb, section, &a);
        });
        return;
    };
    if !templates::valid_name(&name) {
        return wb.notify(Level::Warning, &format!("`{name}` is not a valid name: use lowercase letters, digits and hyphens (at most 64)."));
    }
    let Some(desc) = args.get("description").and_then(Value::as_str).map(str::to_string) else {
        let a = args.clone();
        open_prompt(wb, &format!("Description: when should Claude use {name}?"), "", None, move |wb, _cx, t| {
            let mut a = a;
            a["description"] = json!(t.trim());
            new_file(wb, section, &a);
        });
        return;
    };
    let Some(homes) = wb.agent.custom.inv.as_ref().and_then(|i| i.homes.clone()).or_else(|| (!super::hostfs::folder_is_remote(wb)).then(Homes::from_env).flatten()) else {
        return wb.notify(Level::Warning, "Ferrum does not know the agent's home folder yet: open the Agent Customizations view first.");
    };
    let root = super::hostfs::root(wb);
    let Some(base) = templates::base_for(scope, &homes.claude_dir, root.as_deref()) else { return };
    let Some(path) = templates::path_for(section, &base, &name) else { return };
    submit(wb, Request::CreateFile { path: path.clone(), text: templates::text_for(section, &name, &desc) }, Tag::File { what: format!("New {what}"), open: Some(path) });
}

fn item_root(it: &Item) -> PathBuf {
    // a skill is its folder
    if it.section == Section::Skills { it.file.parent().map(Path::to_path_buf).unwrap_or_else(|| it.file.clone()) } else { it.file.clone() }
}

fn rename_item(wb: &mut Workbench, it: &Item, args: &Value) {
    if !require_trust(wb) {
        return;
    }
    let Some(new) = args.get("name").and_then(Value::as_str).map(str::to_string) else {
        let it2 = it.clone();
        let cur = it.file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let cur = if it.section == Section::Skills { item_root(it).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default() } else { cur };
        open_prompt(wb, "New name", &cur.clone(), Some(0..cur.len()), move |wb, _cx, t| rename_item(wb, &it2, &json!({"name": t.trim()})));
        return;
    };
    if !templates::valid_name(&new) {
        return wb.notify(Level::Warning, &format!("`{new}` is not a valid name."));
    }
    let from = item_root(it);
    let to = if it.section == Section::Skills { from.with_file_name(&new) } else { from.with_file_name(format!("{new}.md")) };
    submit(wb, Request::Rename { from, to }, Tag::File { what: format!("Rename {}", it.name), open: None });
}

fn delete_item(wb: &mut Workbench, it: &Item, args: &Value) {
    if !require_trust(wb) {
        return;
    }
    let path = item_root(it);
    if args.get("confirmed").and_then(Value::as_bool) != Some(true) {
        let it2 = it.clone();
        let m = crate::modal::Modal::new(&format!("Delete {} '{}'?", it.section.title().trim_end_matches('s').to_lowercase(), it.name), &format!("{} is moved to the trash.", path.display()), &["Move to Trash", "Cancel"], 1, move |wb, _cx, c| {
            if c == 0 {
                delete_item(wb, &it2, &json!({"confirmed": true}));
            }
        });
        wb.show_modal(m);
        return;
    }
    submit(wb, Request::Trash { path }, Tag::File { what: format!("Delete {}", it.name), open: None });
}

fn copy_item(wb: &mut Workbench, it: &Item, to_scope: Scope) {
    if !require_trust(wb) {
        return;
    }
    let Some(homes) = wb.agent.custom.inv.as_ref().and_then(|i| i.homes.clone()) else { return };
    let root = super::hostfs::root(wb);
    let Some(base) = templates::base_for(to_scope, &homes.claude_dir, root.as_deref()) else { return };
    let from = item_root(it);
    let sub = match it.section {
        Section::Skills => "skills",
        Section::Commands => "commands",
        _ => "agents",
    };
    let Some(name) = from.file_name() else { return };
    let to = base.join(sub).join(name);
    let open = if it.section == Section::Skills { to.join("SKILL.md") } else { to.clone() };
    submit(wb, Request::Copy { from, to }, Tag::File { what: format!("Copy {} to {}", it.name, to_scope.name()), open: Some(open) });
}

fn create_claude_md(wb: &mut Workbench) {
    if !require_trust(wb) {
        return;
    }
    let Some(root) = super::hostfs::root(wb) else { return };
    let p = root.join("CLAUDE.md");
    submit(wb, Request::CreateFile { path: p.clone(), text: templates::claude_md().to_string() }, Tag::File { what: "Create CLAUDE.md".into(), open: Some(p) });
}

// ------------------------------------------------------------------ plugins

fn plugin_scope(it: &Item) -> Scope {
    it.scope
}

fn install_plugin(wb: &mut Workbench, args: &Value) {
    if !require_trust(wb) {
        return;
    }
    let Some(id) = args.get("name").and_then(Value::as_str).map(str::to_string) else {
        let a = args.clone();
        open_prompt(wb, "Plugin to install: name or name@marketplace (downloads it from the marketplace)", "", None, move |wb, _cx, t| {
            let mut a = a;
            a["name"] = json!(t.trim());
            install_plugin(wb, &a);
        });
        return;
    };
    let Some(scope) = args.get("scope").and_then(Value::as_str).and_then(Scope::parse) else {
        let a = args.clone();
        let items = vec![
            QuickItem { label: "User".into(), description: "for you, in every project".into(), id: "user".into(), ..Default::default() },
            QuickItem { label: "Project".into(), description: "declared in .claude/settings.json for the team".into(), id: "project".into(), ..Default::default() },
            QuickItem { label: "Local".into(), description: "this project, just you".into(), id: "local".into(), ..Default::default() },
        ];
        open_pick(wb, &format!("Install {id} for"), items, move |wb, _cx, it| {
            let mut a = a;
            a["scope"] = json!(it.id);
            install_plugin(wb, &a);
        });
        return;
    };
    crate::output::show_named(wb, PLUGINS_OUTPUT);
    cli(wb, &format!("Install plugin {id}"), Cli::PluginInstall { id: id.clone(), scope }, None, Some(format!("plugin:{id}")), After::Nothing);
}

fn add_marketplace(wb: &mut Workbench, args: &Value) {
    if !require_trust(wb) {
        return;
    }
    let Some(src) = args.get("source").and_then(Value::as_str).map(str::to_string) else {
        let items = vec![
            QuickItem { label: "anthropics/claude-plugins-official".into(), description: "Anthropic's official marketplace (GitHub)".into(), id: "anthropics/claude-plugins-official".into(), ..Default::default() },
            QuickItem { label: "Enter a GitHub repository, URL or path...".into(), id: "".into(), ..Default::default() },
        ];
        open_pick(wb, "Add a plugin marketplace", items, |wb, _cx, it| {
            if it.id.is_empty() {
                open_prompt(wb, "Marketplace: owner/repo, a git or https URL, or a path", "", None, |wb, _cx, t| add_marketplace(wb, &json!({"source": t.trim()})));
            } else {
                add_marketplace(wb, &json!({"source": it.id}));
            }
        });
        return;
    };
    crate::output::show_named(wb, PLUGINS_OUTPUT);
    cli(wb, &format!("Add marketplace {src}"), Cli::MarketplaceAdd { source: src, scope: Scope::User }, None, None, After::Nothing);
}

// ------------------------------------------------------------------ commands

/// Register the view and its commands.
pub fn install(wb: &mut Workbench) {
    wb.register_sidebar_view(Box::new(view::CustomView::new()));
    crate::routines::install(wb);
    use crate::commands::Command;
    let c = &mut wb.commands;
    c.register(Command::new(VIEW_ID, "Show Agent Customizations", |wb, cx, _| show_view(wb, cx)).category("View"));
    c.register(Command::new("workbench.mcp.addConfiguration", "MCP: Add Server...", add_server).category("MCP"));
    c.register(Command::new("agentCustomizations.refresh", "Refresh", |wb, _cx, _| rescan(wb)).category("Agent Customizations"));
    c.register(
        Command::new("agentCustomizations.show", "Show...", |wb, _cx, a| {
            let set = |wb: &mut Workbench, s: &str| {
                wb.agent.custom.show = match s {
                    "project" => Show::Project,
                    "user" => Show::User,
                    _ => Show::All,
                }
            };
            if let Some(s) = a.get("scope").and_then(Value::as_str) {
                return set(wb, s);
            }
            let items = [("all", "All"), ("project", "This project"), ("user", "User")].iter().map(|(id, l)| QuickItem { label: l.to_string(), id: id.to_string(), ..Default::default() }).collect();
            open_pick(wb, "Show customizations of", items, move |wb, _cx, it| set(wb, &it.id));
        })
        .category("Agent Customizations"),
    );
    c.register(Command::new("agentCustomizations.filter", "Filter", |wb, _cx, a| wb.agent.custom.filter = a.get("text").and_then(Value::as_str).unwrap_or("").to_string()).category("Agent Customizations"));
    c.register(Command::new("agentCustomizations.focusFilter", "Focus Filter", |wb, _cx, _| wb.agent.custom.focus_filter = true).category("Agent Customizations"));
    c.register(
        Command::new("agentCustomizations.turnOffShown", "Turn Off All Shown...", |wb, _cx, a| controls::set_shown(wb, false, a.get("confirmed").and_then(Value::as_bool) == Some(true))).category("Agent Customizations"),
    );
    c.register(
        Command::new("agentCustomizations.turnOnShown", "Turn On All Shown...", |wb, _cx, a| controls::set_shown(wb, true, a.get("confirmed").and_then(Value::as_bool) == Some(true))).category("Agent Customizations"),
    );
    c.register(Command::new("agentCustomizations.turnOn", "Turn On for This Project", |wb, _cx, a| with_item(wb, a, |wb, it| turn_on(wb, &it))).category("Agent Customizations"));
    c.register(Command::new("agentCustomizations.turnOff", "Turn Off for This Project", |wb, _cx, a| with_item(wb, a, |wb, it| turn_off(wb, &it))).category("Agent Customizations"));
    c.register(Command::new("agentCustomizations.disable", "Disable", |wb, _cx, a| with_item(wb, a, |wb, it| controls::switch(wb, &it, false, false))).category("Agent Customizations"));
    c.register(Command::new("agentCustomizations.enable", "Enable", |wb, _cx, a| with_item(wb, a, |wb, it| controls::switch(wb, &it, true, false))).category("Agent Customizations"));
    controls::install(wb);
    let c = &mut wb.commands;
    c.register(
        Command::new("agentCustomizations.test", "Test Server", |wb, _cx, a| {
            let k = key_arg(a);
            if k == "form" {
                if let Some(d) = wb.agent.custom.form.as_ref().map(|f| f.def.clone()) {
                    test_item(wb, "form", &d, false);
                }
                return;
            }
            with_item(wb, a, |wb, it| {
                if let Some(d) = &it.mcp {
                    test_item(wb, &it.key(), d, false);
                }
            })
        })
        .category("Agent Customizations"),
    );
    c.register(Command::new("agentCustomizations.open", "Open Configuration", |wb, cx, a| with_item(wb, a, |wb, it| open_item(wb, cx, &it))).category("Agent Customizations"));
    c.register(
        Command::new("agentCustomizations.remove", "Remove", |wb, _cx, a| {
            with_item(wb, a, |wb, it| match it.section {
                Section::Mcp => remove_mcp(wb, &it),
                Section::Plugins if it.marketplace => cli(wb, &format!("Remove marketplace {}", it.name), Cli::MarketplaceRemove { name: it.name.clone() }, None, Some(it.key()), After::Nothing),
                Section::Plugins => cli(wb, &format!("Uninstall {}", it.name), Cli::PluginUninstall { id: it.name.clone(), scope: plugin_scope(&it) }, None, Some(it.key()), After::Nothing),
                _ => delete_item(wb, &it, a),
            })
        })
        .category("Agent Customizations"),
    );
    c.register(
        Command::new("agentCustomizations.update", "Update", |wb, _cx, a| {
            with_item(wb, a, |wb, it| {
                crate::output::show_named(wb, PLUGINS_OUTPUT);
                if it.marketplace {
                    cli(wb, &format!("Update marketplace {}", it.name), Cli::MarketplaceUpdate { name: Some(it.name.clone()) }, None, Some(it.key()), After::Nothing)
                } else {
                    cli(wb, &format!("Update {}", it.name), Cli::PluginUpdate { id: it.name.clone() }, None, Some(it.key()), After::Nothing)
                }
            })
        })
        .category("Agent Customizations"),
    );
    c.register(Command::new("agentCustomizations.rename", "Rename...", |wb, _cx, a| with_item(wb, a, |wb, it| rename_item(wb, &it, a))).category("Agent Customizations"));
    c.register(Command::new("agentCustomizations.delete", "Delete", |wb, _cx, a| with_item(wb, a, |wb, it| delete_item(wb, &it, a))).category("Agent Customizations"));
    c.register(Command::new("agentCustomizations.copyToUser", "Copy to User", |wb, _cx, a| with_item(wb, a, |wb, it| copy_item(wb, &it, Scope::User))).category("Agent Customizations"));
    c.register(Command::new("agentCustomizations.copyToProject", "Copy to Project", |wb, _cx, a| with_item(wb, a, |wb, it| copy_item(wb, &it, Scope::Project))).category("Agent Customizations"));
    c.register(Command::new("agentCustomizations.newSkill", "New Skill...", |wb, _cx, a| new_file(wb, Section::Skills, a)).category("Agent Customizations"));
    c.register(Command::new("agentCustomizations.newCommand", "New Command...", |wb, _cx, a| new_file(wb, Section::Commands, a)).category("Agent Customizations"));
    c.register(Command::new("agentCustomizations.newSubagent", "New Subagent...", |wb, _cx, a| new_file(wb, Section::Subagents, a)).category("Agent Customizations"));
    c.register(Command::new("agentCustomizations.createClaudeMd", "Create CLAUDE.md", |wb, _cx, _| create_claude_md(wb)).category("Agent Customizations"));
    c.register(Command::new("agentCustomizations.installPlugin", "Install Plugin...", |wb, _cx, a| install_plugin(wb, a)).category("Agent Customizations"));
    c.register(Command::new("agentCustomizations.addMarketplace", "Add Marketplace...", |wb, _cx, a| add_marketplace(wb, a)).category("Agent Customizations"));
    c.register(
        Command::new("agentCustomizations.showOutput", "Show Output", |wb, _cx, a| {
            let ch = a.get("channel").and_then(Value::as_str).unwrap_or(OUTPUT).to_string();
            crate::output::show_named(wb, &ch);
        })
        .category("Agent Customizations"),
    );
    c.register(Command::new("agentCustomizations.form.save", "Save Server", save_form).category("MCP"));
    c.register(
        Command::new("agentCustomizations.test.select", "Select Item (test)", |wb, _cx, a| {
            let k = key_arg(a);
            crate::workbench::views::with_sidebar_of::<view::CustomView, _>(wb, VIEW_ID, |v, _| v.select(&k));
        })
        .test_only(),
    );
    c.register(
        Command::new("agentCustomizations.form.cancel", "Cancel", |wb, _cx, _| {
            wb.agent.custom.form = None;
        })
        .category("MCP"),
    );
    c.register(
        Command::new("agentCustomizations.form.set", "Edit Server", |wb, _cx, a| {
            let Some(f) = wb.agent.custom.form.as_mut() else { return };
            if let Some(n) = a.get("name").and_then(Value::as_str) {
                f.name = n.to_string();
            }
            if let Some(ag) = a.get("agent").and_then(Value::as_str).and_then(Agent::parse) {
                f.agent = ag;
            }
            if let Some(t) = a.get("target").and_then(Value::as_str) {
                f.set_target(t);
            }
            let mut err = None;
            if let Some(t) = a.get("args").and_then(Value::as_str) {
                err = f.set_args(t).err();
            }
            if let Some(t) = a.get("addVar").and_then(Value::as_str) {
                err = f.add_var(t).err();
            }
            if let Some(k) = a.get("removeVar").and_then(Value::as_str) {
                f.remove_var(k);
            }
            if let Some(k) = a.get("reveal").and_then(Value::as_str)
                && !f.revealed.remove(k)
            {
                f.revealed.insert(k.to_string());
            }
            f.error = err;
            f.rev += 1;
        })
        .category("MCP"),
    );
}

/// Dump for scripted tests (`/agent/customize`).
pub fn dump(wb: &Workbench) -> Value {
    let c = &wb.agent.custom;
    let live_c = live(wb, Agent::Claude);
    let items: Vec<Value> = rows(wb)
        .into_iter()
        .map(|(i, s)| {
            json!({
                "key": i.key(), "section": i.section.id(), "agent": i.agent.id(), "scope": i.scope.id(), "name": i.name,
                "description": i.description, "detail": i.detail, "state": s.id(), "reason": s.reason(), "line": i.line,
                "file": i.file.to_string_lossy(), "diags": i.diags.len(), "cliOwned": i.cli_owned,
                "test": c.tests.get(&i.key()).map(test_dump), "busy": c.busy.get(&i.key()), "on": s.is_on(),
                "update": ferrum_agent::customize::control::plugin_update(&i),
                "live": (i.section == Section::Mcp && i.agent == Agent::Claude).then(|| live_c.get(&i.name).map(|x| x.0.clone())).flatten(),
            })
        })
        .collect();
    let x = lock(&c.ctx).clone();
    let ctx = json!({"enabled": x.enabled, "disabled": x.disabled, "folderDisabled": x.folder_disabled, "hooks": x.hooks, "plugins": x.plugins, "projectOff": x.project_off, "trusted": x.trusted, "projectSettings": x.claude_project_settings, "instructionsOff": x.instructions_off, "loadsInstructions": x.loads_project_instructions(), "loadsProjectSkills": x.loads_project_skills()});
    let launch = c.inv.as_ref().map(|i| ferrum_agent::customize::control::claude_launch_settings(i, &x));
    json!({
        "scanned": c.inv.is_some(), "scanning": c.scanning, "scans": c.scans, "error": c.error, "items": items,
        "problems": c.inv.as_ref().map(|i| i.problems.iter().map(|(p, w)| json!([p.to_string_lossy(), w])).collect::<Vec<_>>()),
        "form": c.form.as_ref().map(Form::dump), "runs": c.runs, "cliDone": c.cli_done, "show": c.show.name(), "filter": c.filter,
        "counts": Section::ALL.iter().map(|sec| (sec.title().to_string(), json!([rows(wb).iter().filter(|(i, _)| i.section == *sec).count(), section_total(wb, *sec)]))).collect::<serde_json::Map<String, Value>>(),
        "visible": visible(wb), "ctx": ctx, "launchSettings": launch, "liveSent": c.live_sent, "gateTag": gate_tag(wb),
        "pendingEdits": c.pending_edits.len(), "routines": crate::routines::dump(wb), "progress": progress::dump(wb), "vaultLink": wb.sidebar.index_of(crate::vault::sidebar::VIEW_ID).is_some(),
    })
}

/// Test entry (`workbench.test.featureEntry`): the request thread's starter, called directly.
pub(crate) fn entry_probe(wb: &mut Workbench) {
    submit(wb, Request::Scan, Tag::Scan);
}

#[cfg(test)]
mod accent_tests {
    use crate::theme::{UiTheme, contrast, list_themes, load_theme};

    /// The agent accent of the activity bar reads at least 3:1 on the frame in every theme
    /// Ferrum ships (and in a theme without the key), is Brass in Forge and never Rust.
    #[test]
    fn the_agent_accent_reads_on_every_frame_and_is_not_rust() {
        for e in list_themes().into_iter().filter(|e| e.path.is_none()) {
            let th = UiTheme::new(load_theme(&e.name));
            let c = super::agent_accent(&th);
            let k = contrast(c, th.frame_bg);
            assert!(k >= 3.0, "{}: {k:.2}:1", e.name);
            assert_ne!(c.to_u8(), ferrum_gfx::Color::rgb(0xB7410E).to_u8(), "{}: never Rust", e.name);
            assert_ne!(c.to_u8(), th.accent_mark.to_u8(), "{}: not the caret's Ember", e.name);
        }
        let forge = UiTheme::new(load_theme("Ferrum Forge"));
        assert_eq!(super::agent_accent(&forge).to_u8(), ferrum_gfx::Color::rgb(0xE2B86B).to_u8(), "Brass, the agent avatar's colour");
        // a theme without the key or the participant colours: still at least 3:1
        let plain = UiTheme::new(ferrum_syntax::Theme::from_json_str(r##"{"name": "P", "type": "light", "colors": {"titleBar.activeBackground": "#fafafa", "activityBar.foreground": "#333333"}}"##).expect("theme"));
        assert!(contrast(super::agent_accent(&plain), plain.frame_bg) >= 3.0);
    }
}

//! Agent customizations: what Claude Code and Codex load besides the prompt (MCP servers,
//! skills, plugins, slash commands, subagents, hooks, instruction files), found in every
//! scope (User, Local, Project), with a STATE computed by Ferrum for the launch Ferrum uses.
//!
//! * [`scan`]: a bounded read of the known files (nothing executed, no link followed out of
//!   the project folder) into an [`Inventory`].
//! * [`state_of`]: Active / Off (with the exact reason) / Disabled by you / Error / May load,
//!   from the inventory and the user's launch choices ([`LaunchCtx`]).
//! * [`mcp`]: MCP server definitions: the definition hash an enable decision is bound to,
//!   the `--mcp-config` document of a Claude launch, secrets, the paste parser, the CLI
//!   argument builders.
//! * [`mcptest`]: the MCP stdio handshake (`initialize` + `tools/list`) with a timeout.
//! * [`frontmatter`]: YAML frontmatter of skills / commands / subagents with diagnostics.
//! * [`ops`]: the operations the view asks of the agent's host (scan, CLI commands from a
//!   fixed list, MCP test, private launch files, user-scope files) as JSON requests: run
//!   here for a local window and by `ferrum-server` for a WSL window.
//! * [`templates`]: new skill / command / subagent files.

pub mod control;
pub mod frontmatter;
pub mod instructions;
pub mod mcp;
pub mod mcptest;
pub mod ops;
pub mod templates;
mod toml;

use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub use mcp::McpDef;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Agent {
    Claude,
    Codex,
}

impl Agent {
    pub fn id(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Agent::Claude => "Claude Code",
            Agent::Codex => "Codex",
        }
    }
    pub fn parse(s: &str) -> Option<Agent> {
        match s {
            "claude" => Some(Agent::Claude),
            "codex" => Some(Agent::Codex),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Scope {
    User,
    /// This project, just me (Claude Code: `~/.claude.json` under the project's path,
    /// `.claude/settings.local.json`, `CLAUDE.local.md`).
    Local,
    /// The repository's own files (shared with the team).
    Project,
}

impl Scope {
    pub fn id(self) -> &'static str {
        match self {
            Scope::User => "user",
            Scope::Local => "local",
            Scope::Project => "project",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Scope::User => "User",
            Scope::Local => "Local",
            Scope::Project => "Project",
        }
    }
    pub fn parse(s: &str) -> Option<Scope> {
        match s {
            "user" => Some(Scope::User),
            "local" => Some(Scope::Local),
            "project" => Some(Scope::Project),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Section {
    Mcp,
    Skills,
    Plugins,
    Commands,
    Subagents,
    Hooks,
    Instructions,
}

impl Section {
    pub const ALL: [Section; 7] = [Section::Mcp, Section::Skills, Section::Plugins, Section::Commands, Section::Subagents, Section::Hooks, Section::Instructions];
    pub fn id(self) -> &'static str {
        match self {
            Section::Mcp => "mcp",
            Section::Skills => "skills",
            Section::Plugins => "plugins",
            Section::Commands => "commands",
            Section::Subagents => "subagents",
            Section::Hooks => "hooks",
            Section::Instructions => "instructions",
        }
    }
    pub fn title(self) -> &'static str {
        match self {
            Section::Mcp => "MCP Servers",
            Section::Skills => "Skills",
            Section::Plugins => "Plugins",
            Section::Commands => "Commands",
            Section::Subagents => "Subagents",
            Section::Hooks => "Hooks",
            Section::Instructions => "Instructions",
        }
    }
    pub fn parse(s: &str) -> Option<Section> {
        Section::ALL.into_iter().find(|x| x.id() == s)
    }
}

/// A problem in an item's file (shown in the Problems panel too).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diag {
    /// 1-based line (0: the file).
    pub line: u32,
    pub message: String,
    /// An error (else a warning).
    pub error: bool,
}

/// One customization in one scope.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub section: Section,
    pub agent: Agent,
    pub scope: Scope,
    pub name: String,
    pub description: String,
    /// The file that defines it (absolute, the host's spelling).
    pub file: PathBuf,
    /// 1-based line of the definition (0: unknown / the whole file).
    pub line: u32,
    /// What it runs / where it points (an MCP command line or URL, a hook's command, a
    /// plugin's version); never a secret value.
    pub detail: String,
    /// MCP servers: the definition.
    pub mcp: Option<McpDef>,
    /// Problems found in its file.
    pub diags: Vec<Diag>,
    /// Owned by the agent CLI itself (`~/.claude.json`): open read-only, change it through
    /// the view's actions.
    pub cli_owned: bool,
    /// Plugins: enabled in the agent's own settings (`enabledPlugins`). Codex MCP servers:
    /// `enabled = false` in its config. `None`: not applicable.
    pub agent_enabled: Option<bool>,
    /// Plugins: a marketplace entry (not an installed plugin).
    pub marketplace: bool,
    /// More facts by section (JSON object, `Null` when none): hooks `{event, matcher, hook,
    /// group, index, hash}`; plugins `{manifest, version, latest, contributes}`.
    pub extra: Value,
}

impl Item {
    fn new(section: Section, agent: Agent, scope: Scope, name: impl Into<String>, file: PathBuf) -> Item {
        Item { section, agent, scope, name: name.into(), description: String::new(), file, line: 0, detail: String::new(), mcp: None, diags: Vec::new(), cli_owned: false, agent_enabled: None, marketplace: false, extra: Value::Null }
    }

    /// Stable identity in the view (agent, scope, section, name).
    pub fn key(&self) -> String {
        format!("{}:{}:{}:{}", self.agent.id(), self.scope.id(), self.section.id(), self.name)
    }

    pub fn to_json(&self) -> Value {
        json!({
            "section": self.section.id(), "agent": self.agent.id(), "scope": self.scope.id(), "name": self.name,
            "description": self.description, "file": self.file.to_string_lossy(), "line": self.line, "detail": self.detail,
            "mcp": self.mcp.as_ref().map(|d| d.value.clone()),
            "diags": self.diags.iter().map(|d| json!({"line": d.line, "message": d.message, "error": d.error})).collect::<Vec<_>>(),
            "cliOwned": self.cli_owned, "agentEnabled": self.agent_enabled, "marketplace": self.marketplace,
            "extra": self.extra,
        })
    }

    pub fn from_json(v: &Value) -> Option<Item> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let mut it = Item::new(Section::parse(&s("section"))?, Agent::parse(&s("agent"))?, Scope::parse(&s("scope"))?, s("name"), PathBuf::from(s("file")));
        it.description = s("description");
        it.line = v.get("line").and_then(Value::as_u64).unwrap_or(0) as u32;
        it.detail = s("detail");
        it.mcp = v.get("mcp").filter(|m| m.is_object()).map(|m| McpDef { value: m.clone() });
        it.diags = v
            .get("diags")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|d| Diag { line: d.get("line").and_then(Value::as_u64).unwrap_or(0) as u32, message: d.get("message").and_then(Value::as_str).unwrap_or("").to_string(), error: d.get("error").and_then(Value::as_bool).unwrap_or(false) }).collect())
            .unwrap_or_default();
        it.cli_owned = v.get("cliOwned").and_then(Value::as_bool).unwrap_or(false);
        it.agent_enabled = v.get("agentEnabled").and_then(Value::as_bool);
        it.marketplace = v.get("marketplace").and_then(Value::as_bool).unwrap_or(false);
        it.extra = v.get("extra").filter(|e| e.is_object()).cloned().unwrap_or(Value::Null);
        Some(it)
    }
}

/// Where the agents keep their user configuration on the agent's host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Homes {
    pub home: PathBuf,
    /// `~/.claude` or `$CLAUDE_CONFIG_DIR`.
    pub claude_dir: PathBuf,
    /// `~/.claude.json` or `$CLAUDE_CONFIG_DIR/.claude.json`.
    pub claude_json: PathBuf,
    /// `~/.codex` or `$CODEX_HOME`.
    pub codex_home: PathBuf,
}

impl Homes {
    /// From the environment of this process (`lookup` reads a variable).
    pub fn from_vars(lookup: &dyn Fn(&str) -> Option<String>) -> Option<Homes> {
        let home = PathBuf::from(lookup(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).filter(|h| !h.is_empty())?);
        let cfg = lookup("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()).map(PathBuf::from);
        let (claude_dir, claude_json) = match cfg {
            Some(d) => (d.clone(), d.join(".claude.json")),
            None => (home.join(".claude"), home.join(".claude.json")),
        };
        let codex_home = lookup("CODEX_HOME").filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(|| home.join(".codex"));
        Some(Homes { home, claude_dir, claude_json, codex_home })
    }

    pub fn from_env() -> Option<Homes> {
        Homes::from_vars(&|k| std::env::var(k).ok())
    }

    pub fn to_json(&self) -> Value {
        json!({"home": self.home.to_string_lossy(), "claudeDir": self.claude_dir.to_string_lossy(), "claudeJson": self.claude_json.to_string_lossy(), "codexHome": self.codex_home.to_string_lossy()})
    }

    pub fn from_json(v: &Value) -> Option<Homes> {
        let p = |k: &str| v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(PathBuf::from);
        Some(Homes { home: p("home")?, claude_dir: p("claudeDir")?, claude_json: p("claudeJson")?, codex_home: p("codexHome")? })
    }
}

/// Everything found, plus what could not be read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inventory {
    pub items: Vec<Item>,
    /// Files that could not be read or parsed (path, why): shown as errors in the view.
    pub problems: Vec<(PathBuf, String)>,
    pub root: Option<PathBuf>,
    pub homes: Option<Homes>,
    /// Codex trusts the project (its `[projects."<root>"] trust_level = "trusted"`).
    pub codex_trusts_project: Option<bool>,
    /// Claude Code's own `skillOverrides` of the user's `~/.claude/settings.json` (name ->
    /// "on" / "name-only" / "user-invocable-only" / "off").
    pub skill_overrides: BTreeMap<String, String>,
    /// What the project's `.claude/settings.json` would ALSO apply when its setting source is
    /// loaded for the skills (hooks excluded: they stay off): "allows Bash(npm test)", "sets
    /// env FOO", "sets model". Shown in the confirmation.
    pub project_settings_effects: Vec<String>,
    /// The command-helper keys the project's `.claude/settings.json` sets that Ferrum's
    /// `--settings` (the flag layer, above the project's) sets back ([`FLAG_NEUTRALISED`]).
    pub project_helper_keys: Vec<String>,
    /// The user's own values of those keys (`~/.claude/settings.json`): what the flag layer
    /// sets them to (empty when the user sets none).
    pub user_helpers: BTreeMap<String, Value>,
    /// Plugins the project's settings enable (`enabledPlugins`).
    pub project_plugins: Vec<String>,
    /// Plugins the user's own settings enable.
    pub user_plugins: Vec<String>,
}

/// Settings keys that make Claude Code run a command (claude 2.1.332: its own list of
/// helper keys, plus the status line and file suggestion commands).
pub const COMMAND_KEYS: &[&str] = &["apiKeyHelper", "awsAuthRefresh", "awsCredentialExport", "gcpAuthRefresh", "otelHeadersHelper", "proxyAuthHelper", "processWrapper", "statusLine", "subagentStatusLine", "fileSuggestion"];
/// Of those, the ones Ferrum's `--settings` sets back to the user's own value (or empty):
/// the flag layer overrides the project's (claude 2.1.332 orders the sources user < project
/// < local < flag < policy) and an empty helper is "not set".
pub const FLAG_NEUTRALISED: &[&str] = &["apiKeyHelper", "awsAuthRefresh", "awsCredentialExport", "gcpAuthRefresh", "otelHeadersHelper", "proxyAuthHelper", "processWrapper"];
/// Of those, the ones `disableAllHooks` (always in Ferrum's `--settings` while the project's
/// source is loaded) keeps out: claude 2.1.332 then takes the status lines and the file
/// suggestion command from managed (policy) settings only.
pub const HOOKS_OFF_NEUTRALISED: &[&str] = &["statusLine", "subagentStatusLine", "fileSuggestion"];

/// Characters of one effect's value in the list (then "… (N more characters)").
const EFFECT_CHARS: usize = 400;

fn effect_value(x: &str) -> String {
    let n = x.chars().count();
    if n <= EFFECT_CHARS { x.to_string() } else { format!("{}\u{2026} ({} more characters)", x.chars().take(EFFECT_CHARS).collect::<String>(), n - EFFECT_CHARS) }
}

/// The prefix of an effect that makes Claude Code run a command (the dialogs show it in the
/// danger colour).
pub const RUNS_A_COMMAND: &str = "runs a command: ";

/// What a project settings file applies besides hooks (bounded, values of secret-looking
/// env names masked).
pub fn settings_effects(v: &Value) -> Vec<String> {
    // every key, every rule (the file itself is bounded): never cut silently; one value
    // longer than 400 characters says how much it does not show
    let mut out = Vec::new();
    let Some(o) = v.as_object() else { return out };
    let reveal = |s: &str| crate::policy::reveal(s);
    for (k, x) in o.iter() {
        let k = reveal(k);
        match k.as_str() {
            "hooks" | "$schema" => {}
            "permissions" => {
                for (kind, verb) in [("allow", "allows"), ("ask", "asks before"), ("deny", "denies")] {
                    for r in x.get(kind).and_then(Value::as_array).into_iter().flatten() {
                        out.push(format!("{verb} {}", effect_value(&reveal(r.as_str().unwrap_or(&r.to_string())))));
                    }
                }
                for (pk, pv) in x.as_object().into_iter().flatten().filter(|(pk, _)| !["allow", "ask", "deny"].contains(&pk.as_str())) {
                    out.push(format!("sets permissions.{} = {}", reveal(pk), effect_value(&reveal(&pv.to_string()))));
                }
            }
            "env" => {
                for (ek, ev) in x.as_object().into_iter().flatten() {
                    let val = ev.as_str().map(str::to_string).unwrap_or_else(|| ev.to_string());
                    let shown = if mcp::is_secret(ek, &val) { "\u{2022}\u{2022}\u{2022}\u{2022}".to_string() } else { effect_value(&reveal(&val)) };
                    out.push(format!("sets env {}={shown}", reveal(ek)));
                }
            }
            "enabledPlugins" => {
                for (pk, pv) in x.as_object().into_iter().flatten() {
                    // (Claude Code: any value but null / false is "on")
                    if !(pv.is_null() || *pv == Value::Bool(false)) {
                        out.push(format!("enables the plugin {} \u{2014} turned off by Ferrum (enabledPlugins false in its --settings): its skills, hooks and MCP servers do not load", reveal(pk)));
                    } else {
                        out.push(format!("sets enabledPlugins.{} = {}", reveal(pk), effect_value(&reveal(&pv.to_string()))));
                    }
                }
            }
            other if COMMAND_KEYS.contains(&other) => {
                let how = if FLAG_NEUTRALISED.contains(&other) {
                    "turned off by Ferrum: its --settings sets this key to your own value (or empty), which overrides the project's"
                } else {
                    "turned off by Ferrum: with every hook off (disableAllHooks in its --settings) Claude Code takes this command from managed settings only"
                };
                out.push(format!("{RUNS_A_COMMAND}sets {other} = {} \u{2014} {how}", effect_value(&reveal(&x.to_string()))));
            }
            other => out.push(format!("sets {other} = {}", effect_value(&reveal(&x.to_string())))),
        }
    }
    out
}

impl Inventory {
    pub fn to_json(&self) -> Value {
        json!({
            "items": self.items.iter().map(Item::to_json).collect::<Vec<_>>(),
            "problems": self.problems.iter().map(|(p, w)| json!([p.to_string_lossy(), w])).collect::<Vec<_>>(),
            "root": self.root.as_ref().map(|r| r.to_string_lossy().into_owned()),
            "homes": self.homes.as_ref().map(Homes::to_json),
            "codexTrustsProject": self.codex_trusts_project,
            "skillOverrides": self.skill_overrides,
            "projectSettingsEffects": self.project_settings_effects,
            "projectHelperKeys": self.project_helper_keys,
            "userHelpers": self.user_helpers,
            "projectPlugins": self.project_plugins,
            "userPlugins": self.user_plugins,
        })
    }

    pub fn from_json(v: &Value) -> Inventory {
        Inventory {
            items: v.get("items").and_then(Value::as_array).map(|a| a.iter().filter_map(Item::from_json).collect()).unwrap_or_default(),
            problems: v
                .get("problems")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|p| Some((PathBuf::from(p.get(0)?.as_str()?), p.get(1)?.as_str()?.to_string()))).collect())
                .unwrap_or_default(),
            root: v.get("root").and_then(Value::as_str).map(PathBuf::from),
            homes: v.get("homes").and_then(Homes::from_json),
            codex_trusts_project: v.get("codexTrustsProject").and_then(Value::as_bool),
            skill_overrides: v.get("skillOverrides").and_then(Value::as_object).map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect()).unwrap_or_default(),
            project_settings_effects: v.get("projectSettingsEffects").and_then(Value::as_array).map(|a| a.iter().take(100_000).filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
            project_helper_keys: strs(v.get("projectHelperKeys")).into_iter().filter(|k| FLAG_NEUTRALISED.contains(&k.as_str())).collect(),
            user_helpers: v.get("userHelpers").and_then(Value::as_object).map(|m| m.iter().filter(|(k, _)| FLAG_NEUTRALISED.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default(),
            project_plugins: strs(v.get("projectPlugins")),
            user_plugins: strs(v.get("userPlugins")),
        }
    }

    pub fn find(&self, key: &str) -> Option<&Item> {
        self.items.iter().find(|i| i.key() == key)
    }
}

// ------------------------------------------------------------------------------- state

/// The user's launch choices that decide what loads (all from the USER settings layer;
/// a workspace can set none of them).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchCtx {
    /// `ferrum.agent.claude.projectSettings`: Claude Code loads the project's own settings,
    /// `.mcp.json` and hooks itself (Ferrum's safe launch off).
    pub claude_project_settings: bool,
    /// Project MCP servers the user turned on for THIS folder: name -> definition hash.
    pub enabled: BTreeMap<String, String>,
    /// Items the user turned off everywhere: MCP servers as `agent:scope:name`
    /// ([`disable_key`]), everything else by [`Item::key`].
    pub disabled: BTreeSet<String>,
    /// Items the user turned off for THIS folder only (same keys).
    pub folder_disabled: BTreeSet<String>,
    /// Hooks the user turned on: [`control::hook_slot`] -> definition hash (user hooks
    /// everywhere, project / local hooks for this folder).
    pub hooks: BTreeMap<String, String>,
    /// Plugins turned on (`true`) or off (`false`) for THIS folder by Ferrum
    /// (`enabledPlugins` of the launch's `--settings`).
    pub plugins: BTreeMap<String, bool>,
    /// "Turn Off All Project Customizations" for this folder: no Project / Local item loads.
    pub project_off: bool,
    /// The folder is trusted (Restricted Mode: nothing loads, nothing runs).
    pub trusted: bool,
    /// "Load this project's instructions" turned OFF for this folder (default: on in a
    /// trusted folder; `folders.<folder>.noInstructions`).
    pub instructions_off: bool,
    /// "Load this project's skills, commands and subagents" turned ON for this folder
    /// (default off: it loads the project's setting source; `folders.<folder>.projectSkills`).
    pub project_skills: bool,
}

impl LaunchCtx {
    /// Ferrum launches Claude Code with `--setting-sources user,project` (strict MCP, hooks
    /// off at the flag level) so the project's skills, commands and subagents load.
    pub fn loads_project_skills(&self) -> bool {
        self.trusted && !self.claude_project_settings && !self.project_off && self.project_skills
    }

    /// Ferrum passes the project's CLAUDE.md / rules / CLAUDE.local.md to Claude Code (the
    /// safe launch keeps them out otherwise; with project settings on, Claude Code reads
    /// them itself).
    pub fn loads_project_instructions(&self) -> bool {
        self.trusted && !self.claude_project_settings && !self.project_off && !self.instructions_off
    }
}

/// Off: the user turned the folder's "Load this project's instructions" off.
pub const OFF_INSTRUCTIONS: &str = "You turned off \"Load this project's instructions\" for this folder: Ferrum's safe launch keeps the project's CLAUDE.md, .claude/CLAUDE.md, .claude/rules and CLAUDE.local.md out (Claude Code reads them only with the project setting source).";
/// Off: an import Ferrum does not load (outside the folder).
pub const OFF_IMPORT_OUTSIDE: &str = "Imported from outside the folder: Ferrum loads only imports inside the folder (Claude Code itself asks before it loads such imports).";

/// What Ferrum computed for one item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Loads with the current launch settings.
    Active,
    /// Does not load: the reason, in the user's words.
    Off(String),
    /// The user turned it off (everywhere, or for this folder: the reason says which).
    Disabled(String),
    /// Invalid configuration, missing file, failed test.
    Error(String),
    /// May load: Ferrum cannot tell (not verified).
    Maybe(String),
}

impl State {
    pub fn label(&self) -> &'static str {
        match self {
            State::Active => "Active",
            State::Off(_) => "Off",
            State::Disabled(_) => "Disabled by you",
            State::Error(_) => "Error",
            State::Maybe(_) => "May load",
        }
    }
    pub fn reason(&self) -> &str {
        match self {
            State::Off(r) | State::Error(r) | State::Maybe(r) | State::Disabled(r) => r,
            State::Active => "",
        }
    }
    pub fn id(&self) -> &'static str {
        match self {
            State::Active => "active",
            State::Off(_) => "off",
            State::Disabled(_) => "disabled",
            State::Error(_) => "error",
            State::Maybe(_) => "maybe",
        }
    }
    /// The inline switch shows ON.
    pub fn is_on(&self) -> bool {
        matches!(self, State::Active | State::Maybe(_))
    }
}

/// The MCP server name Ferrum's own tools use in a Claude Code launch; a user or repository
/// server of exactly this name (case-sensitive) never reaches the launch document.
pub const RESERVED_MCP_NAME: &str = "ferrum";
/// Off because the name is Ferrum's own.
pub const OFF_RESERVED: &str = "The name ferrum is reserved for Ferrum's own tools.";
/// Off because the name is the editor tools' server's.
pub const OFF_RESERVED_EDITOR: &str = "The name ferrum_editor is reserved for Ferrum's own tools.";
/// The reserved name's reason when Ferrum's safe launch is not in force (project settings on):
/// Claude Code loads its own servers then, and Ferrum attaches nothing.
pub const OFF_RESERVED_UNMANAGED: &str = "Claude Code loads this server itself. Ferrum's own tools are not attached.";

/// `ferrum`, every `ferrum__...` name and the editor tools' server `ferrum_editor` (exact,
/// case-sensitive): Ferrum's tool names split on the first `__`, so `ferrum__x` would read as
/// the server `ferrum`.
pub fn is_reserved_mcp_name(name: &str) -> bool {
    name == RESERVED_MCP_NAME || name.starts_with("ferrum__") || name == crate::editor_tools::SERVER_NAME
}
/// Off because Ferrum's safe launch keeps project MCP servers out.
pub const OFF_PROJECT_MCP: &str = "Project MCP servers are not loaded with Ferrum's safe launch. Turn it on for this project to load exactly this server.";
/// Off because the definition changed after the user turned it on.
pub const OFF_CHANGED: &str = "Changed since you enabled it: the definition in the repository is not the one you turned on. Review it and turn it on again.";
pub const OFF_RESTRICTED: &str = "This folder is in Restricted Mode: agents do not run here. Trust this folder to use it.";
pub const OFF_HOOKS: &str = "Off: Ferrum starts Claude Code with every hook off (--settings {\"disableAllHooks\":true}) until you turn hooks on here. Ferrum never runs them from this view.";
pub const OFF_PROJECT_SETTINGS: &str = "Project settings are not loaded with Ferrum's safe launch (--setting-sources user). Turn on ferrum.agent.claude.projectSettings to load them.";
/// Verified in Claude Code 2.1.332 (its code loads the project's `.claude/skills`,
/// `.claude/commands`, `.claude/agents` only when the `projectSettings` source is on).
pub const OFF_PROJECT_DIRS: &str = "Not loaded: Claude Code reads the project's .claude/skills, commands and agents only with the project setting source, which Ferrum's safe launch leaves out (checked in Claude Code 2.1.332). Turn on \"Load this project's skills, commands and subagents\" at the top of this view to load them.";
/// Hooks stay off while the project's setting source is loaded for its skills.
pub const OFF_HOOKS_PROJECT_SOURCE: &str = "Off while \"Load this project's skills, commands and subagents\" is on: the project's setting source is loaded then, so Ferrum keeps every hook off (--settings disableAllHooks) to keep the project's own hooks from running.";
/// Verified the same way for `CLAUDE.md`, `.claude/CLAUDE.md`, `.claude/rules`, `CLAUDE.local.md`.
pub const OFF_PROJECT_MEMORY: &str = "Not loaded with Ferrum's safe launch: Claude Code reads the project's CLAUDE.md, .claude/CLAUDE.md, .claude/rules and CLAUDE.local.md only with the project / local setting sources, which --setting-sources user leaves out (checked in Claude Code 2.1.332).";
pub const OFF_PROJECT_ALL: &str = "All project customizations are turned off for this folder (Agent Customizations: Turn Off All Project Customizations).";
pub const DISABLED_HERE: &str = "You turned it off for this project.";
pub const DISABLED_ALL: &str = "You turned it off in Ferrum (every folder).";

/// The disabled-list key of an item (MCP servers keep their short key).
pub fn disable_key(i: &Item) -> String {
    if i.section == Section::Mcp { format!("{}:{}:{}", i.agent.id(), i.scope.id(), i.name) } else { i.key() }
}

/// Turned off by the user: `Some(reason)`.
pub fn disabled_by_user(item: &Item, ctx: &LaunchCtx) -> Option<&'static str> {
    let k = disable_key(item);
    if ctx.folder_disabled.contains(&k) {
        Some(DISABLED_HERE)
    } else if ctx.disabled.contains(&k) {
        Some(DISABLED_ALL)
    } else {
        None
    }
}

/// Claude Code's precedence for servers of the same name: Local over Project over User.
fn claude_rank(s: Scope) -> u8 {
    match s {
        Scope::Local => 3,
        Scope::Project => 2,
        Scope::User => 1,
    }
}

/// The state of `item` in `inv` for the launch `ctx`.
pub fn state_of(inv: &Inventory, item: &Item, ctx: &LaunchCtx) -> State {
    if item.agent == Agent::Claude && item.section == Section::Mcp && is_reserved_mcp_name(&item.name) {
        let own = if item.name == crate::editor_tools::SERVER_NAME { OFF_RESERVED_EDITOR } else { OFF_RESERVED };
        return State::Off((if ctx.claude_project_settings { OFF_RESERVED_UNMANAGED } else { own }).into());
    }
    if let Some(e) = item.diags.iter().find(|d| d.error) {
        return State::Error(if e.line > 0 { format!("line {}: {}", e.line, e.message) } else { e.message.clone() });
    }
    let project_side = item.scope != Scope::User;
    if !ctx.trusted && project_side {
        return State::Off(OFF_RESTRICTED.into());
    }
    if ctx.project_off && project_side && item.agent == Agent::Claude && !item.marketplace {
        return State::Off(OFF_PROJECT_ALL.into());
    }
    match (item.agent, item.section) {
        (Agent::Claude, Section::Mcp) => {
            let Some(def) = &item.mcp else { return State::Error("no definition".into()) };
            if let Some(e) = def.problem() {
                return State::Error(e);
            }
            // a server of the same name in a higher scope wins (Claude Code's own rule)
            if let Some(w) = inv.items.iter().find(|o| o.agent == Agent::Claude && o.section == Section::Mcp && o.name == item.name && claude_rank(o.scope) > claude_rank(item.scope)) {
                let winner_on = !(w.scope == Scope::Project && !ctx.claude_project_settings && ctx.enabled.get(&w.name).is_none_or(|h| w.mcp.as_ref().is_none_or(|d| &d.hash() != h)))
                    && disabled_by_user(w, ctx).is_none()
                    && !(ctx.project_off && w.scope != Scope::User);
                if winner_on {
                    return State::Off(format!("The {} server of the same name is used instead.", w.scope.name()));
                }
            }
            if let Some(r) = disabled_by_user(item, ctx) {
                return State::Disabled(r.into());
            }
            match item.scope {
                Scope::User | Scope::Local => State::Active,
                Scope::Project if ctx.claude_project_settings => State::Active,
                Scope::Project => match ctx.enabled.get(&item.name) {
                    Some(h) if *h == def.hash() => State::Active,
                    Some(_) => State::Off(OFF_CHANGED.into()),
                    None => State::Off(OFF_PROJECT_MCP.into()),
                },
            }
        }
        (Agent::Codex, Section::Mcp) => {
            if let Some(e) = item.mcp.as_ref().and_then(McpDef::problem) {
                return State::Error(e);
            }
            if item.agent_enabled == Some(false) {
                return State::Off("Turned off in the Codex configuration (enabled = false).".into());
            }
            match item.scope {
                Scope::User => State::Active,
                _ => match inv.codex_trusts_project {
                    Some(true) => State::Active,
                    _ => State::Off("Codex loads a project's .codex/config.toml only when you trust the project in Codex itself; Ferrum passes no overrides.".into()),
                },
            }
        }
        (Agent::Claude, Section::Hooks) if ctx.loads_project_skills() => State::Off(OFF_HOOKS_PROJECT_SOURCE.into()),
        (_, Section::Hooks) => control::hook_state(inv, item, ctx),
        (_, Section::Plugins) => {
            if item.marketplace {
                return State::Active;
            }
            match ctx.plugins.get(&item.name) {
                Some(false) => return State::Disabled(DISABLED_HERE.into()),
                Some(true) => return State::Active,
                None => {}
            }
            if item.agent_enabled == Some(false) {
                return State::Off("Disabled in Claude Code (enabledPlugins). Enable it, or enable it for this project only.".into());
            }
            if item.scope == Scope::User || ctx.claude_project_settings {
                State::Active
            } else {
                State::Off(format!("{OFF_PROJECT_SETTINGS} Or enable it for this project only."))
            }
        }
        (Agent::Claude, Section::Skills | Section::Commands | Section::Subagents) => {
            if let Some(r) = disabled_by_user(item, ctx) {
                return State::Disabled(r.into());
            }
            if item.scope != Scope::User && !ctx.claude_project_settings && !ctx.loads_project_skills() {
                return State::Off(if ctx.project_off { OFF_PROJECT_ALL } else { OFF_PROJECT_DIRS }.into());
            }
            if item.section != Section::Subagents && inv.skill_overrides.get(&item.name).is_some_and(|v| v == "off") {
                return State::Off("Turned off in Claude Code itself (skillOverrides in ~/.claude/settings.json; /skills changes it).".into());
            }
            State::Active
        }
        (Agent::Claude, Section::Instructions) => {
            if item.scope == Scope::User || ctx.claude_project_settings {
                State::Active
            } else if !ctx.trusted {
                State::Off(OFF_RESTRICTED.into())
            } else if ctx.project_off {
                State::Off(OFF_PROJECT_ALL.into())
            } else if ctx.instructions_off {
                State::Disabled(OFF_INSTRUCTIONS.into())
            } else if inv.root.as_ref().is_some_and(|r| !item.file.starts_with(r)) {
                State::Off(OFF_IMPORT_OUTSIDE.into())
            } else if item.diags.iter().any(|d| d.message.contains("does not exist")) {
                State::Error(item.diags.first().map(|d| d.message.clone()).unwrap_or_default())
            } else {
                // loaded by Ferrum (instructions only; settings, hooks, MCP servers stay off)
                State::Active
            }
        }
        _ => State::Active,
    }
}

// -------------------------------------------------------------------------------- scan

/// Read bounds.
pub const MAX_FILE: u64 = 1 << 20;
/// `~/.claude.json` holds history too: a larger bound.
pub const MAX_CLAUDE_JSON: u64 = 32 << 20;
const MAX_DIR: usize = 500;

fn read_bounded(p: &Path, max: u64, follow: bool) -> Result<Option<String>, String> {
    let md = if follow { std::fs::metadata(p) } else { std::fs::symlink_metadata(p) };
    let md = match md {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    if md.file_type().is_symlink() {
        return Err("a link (not followed inside the project)".into());
    }
    if !md.is_file() {
        return Err("not a regular file".into());
    }
    if md.len() > max {
        return Err(format!("larger than {} KiB", max >> 10));
    }
    std::fs::read_to_string(p).map(Some).map_err(|e| e.to_string())
}

/// Directory entries (bounded, sorted); links followed only when `follow`.
fn list_dir(d: &Path, follow: bool) -> Vec<(String, PathBuf, bool)> {
    let Ok(rd) = std::fs::read_dir(d) else { return Vec::new() };
    let mut v: Vec<(String, PathBuf, bool)> = rd
        .flatten()
        .take(MAX_DIR)
        .filter_map(|e| {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            let md = if follow { std::fs::metadata(&p).ok()? } else { std::fs::symlink_metadata(&p).ok()? };
            if md.file_type().is_symlink() {
                return None;
            }
            Some((name, p, md.is_dir()))
        })
        .collect();
    v.sort();
    v
}

/// The 1-based line of the first `"name"` key after `after` (byte offset) in `text`.
pub fn json_key_line(text: &str, path: &[&str]) -> u32 {
    let mut at = 0usize;
    for k in path {
        let pat = serde_json::to_string(k).unwrap_or_default();
        let mut from = at;
        let found = loop {
            let Some(i) = text[from..].find(&pat) else { break None };
            let j = from + i + pat.len();
            if text[j..].trim_start().starts_with(':') {
                break Some(from + i);
            }
            from = j;
        };
        match found {
            Some(i) => at = i,
            None => return 0,
        }
    }
    crate::util::line_of(text, at) as u32 + 1
}

/// Scan everything for `root` (None: no folder) with the user configuration in `homes`.
/// Bounded, never executes anything; inside the project no link is followed.
pub fn scan(root: Option<&Path>, homes: Option<&Homes>) -> Inventory {
    let mut inv = Inventory { root: root.map(Path::to_path_buf), homes: homes.cloned(), ..Default::default() };
    if let Some(h) = homes {
        scan_claude_json(&mut inv, h, root);
        scan_claude_dir(&mut inv, &h.claude_dir, Scope::User, true);
        scan_claude_settings(&mut inv, &h.claude_dir.join("settings.json"), Scope::User, true);
        scan_instructions(&mut inv, &h.claude_dir.join("CLAUDE.md"), Agent::Claude, Scope::User, true);
        scan_plugins(&mut inv, h, root);
        scan_codex_toml(&mut inv, &h.codex_home.join("config.toml"), Scope::User, true);
        scan_instructions(&mut inv, &h.codex_home.join("AGENTS.md"), Agent::Codex, Scope::User, true);
        if let Some(r) = root {
            inv.codex_trusts_project = codex_trusts(&h.codex_home, r);
        }
    }
    if let Some(r) = root {
        scan_mcp_json(&mut inv, &r.join(".mcp.json"));
        scan_claude_dir(&mut inv, &r.join(".claude"), Scope::Project, false);
        scan_claude_settings(&mut inv, &r.join(".claude/settings.json"), Scope::Project, false);
        scan_claude_settings(&mut inv, &r.join(".claude/settings.local.json"), Scope::Local, false);
        for (f, s) in [("CLAUDE.md", Scope::Project), (".claude/CLAUDE.md", Scope::Project), ("CLAUDE.local.md", Scope::Local)] {
            scan_instructions(&mut inv, &r.join(f), Agent::Claude, s, false);
        }
        let rd = r.join(".claude/rules");
        if std::fs::symlink_metadata(&rd).is_ok_and(|m| m.is_dir()) {
            let mut rules = Vec::new();
            instructions::rule_files(&rd, 0, &mut rules);
            for p in rules {
                scan_instructions(&mut inv, &p, Agent::Claude, Scope::Project, false);
            }
        }
        scan_instructions(&mut inv, &r.join("AGENTS.md"), Agent::Codex, Scope::Project, false);
        scan_codex_toml(&mut inv, &r.join(".codex/config.toml"), Scope::Project, false);
    }
    inv
}

fn problem(inv: &mut Inventory, p: &Path, why: impl Into<String>) {
    inv.problems.push((p.to_path_buf(), why.into()));
}

fn mcp_items(inv: &mut Inventory, servers: &serde_json::Map<String, Value>, scope: Scope, file: &Path, text: &str, key_path: &[&str], cli_owned: bool) {
    for (name, def) in servers.iter().take(200) {
        let mut it = Item::new(Section::Mcp, Agent::Claude, scope, name.clone(), file.to_path_buf());
        let mut kp: Vec<&str> = key_path.to_vec();
        kp.push(name);
        it.line = json_key_line(text, &kp);
        it.cli_owned = cli_owned;
        let d = McpDef { value: def.clone() };
        it.detail = d.summary();
        it.description = d.transport().to_string();
        it.mcp = Some(d);
        inv.items.push(it);
    }
}

fn scan_claude_json(inv: &mut Inventory, h: &Homes, root: Option<&Path>) {
    let p = &h.claude_json;
    let text = match read_bounded(p, MAX_CLAUDE_JSON, true) {
        Ok(Some(t)) => t,
        Ok(None) => return,
        Err(e) => return problem(inv, p, e),
    };
    let v: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => return problem(inv, p, format!("not valid JSON: {e}")),
    };
    if let Some(m) = v.get("mcpServers").and_then(Value::as_object) {
        mcp_items(inv, m, Scope::User, p, &text, &["mcpServers"], true);
    }
    if let Some(r) = root {
        let key = r.to_string_lossy();
        if let Some(m) = v.get("projects").and_then(|x| x.get(key.as_ref())).and_then(|x| x.get("mcpServers")).and_then(Value::as_object) {
            mcp_items(inv, m, Scope::Local, p, &text, &["projects", key.as_ref(), "mcpServers"], true);
        }
    }
}

fn scan_mcp_json(inv: &mut Inventory, p: &Path) {
    let text = match read_bounded(p, MAX_FILE, false) {
        Ok(Some(t)) => t,
        Ok(None) => return,
        Err(e) => return problem(inv, p, e),
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(v) => match v.get("mcpServers").and_then(Value::as_object) {
            Some(m) => mcp_items(inv, m, Scope::Project, p, &text, &["mcpServers"], false),
            None => problem(inv, p, "no \"mcpServers\" object"),
        },
        Err(e) => problem(inv, p, format!("not valid JSON: {e}")),
    }
}

fn md_item(inv: &mut Inventory, section: Section, scope: Scope, name: String, file: &Path, follow: bool) {
    let mut it = Item::new(section, Agent::Claude, scope, name, file.to_path_buf());
    match read_bounded(file, MAX_FILE, follow) {
        Ok(Some(t)) => {
            let fm = frontmatter::parse(&t);
            let required: &[&str] = match section {
                Section::Skills | Section::Subagents => &["name", "description"],
                _ => &[],
            };
            it.diags = fm.diagnostics(required);
            if let Some(n) = fm.get("name").filter(|n| !n.is_empty() && section != Section::Commands) {
                it.name = n.to_string();
            }
            it.description = fm.get("description").map(str::to_string).unwrap_or_else(|| fm.first_line().to_string());
            if section == Section::Subagents
                && let Some(m) = fm.get("model")
            {
                it.detail = format!("model: {m}");
            }
            if section == Section::Commands
                && let Some(a) = fm.get("argument-hint")
            {
                it.detail = a.to_string();
            }
        }
        Ok(None) => it.diags.push(Diag { line: 0, message: "file not found".into(), error: true }),
        Err(e) => it.diags.push(Diag { line: 0, message: e, error: true }),
    }
    inv.items.push(it);
}

fn scan_claude_dir(inv: &mut Inventory, dir: &Path, scope: Scope, follow: bool) {
    // skills/<name>/SKILL.md
    for (name, p, is_dir) in list_dir(&dir.join("skills"), follow) {
        if is_dir {
            md_item(inv, Section::Skills, scope, name, &p.join("SKILL.md"), follow);
        }
    }
    // commands/**/*.md (one level of namespaces)
    for (name, p, is_dir) in list_dir(&dir.join("commands"), follow) {
        if is_dir {
            for (n2, p2, d2) in list_dir(&p, follow) {
                if !d2 && let Some(stem) = n2.strip_suffix(".md") {
                    md_item(inv, Section::Commands, scope, format!("{name}:{stem}"), &p2, follow);
                }
            }
        } else if let Some(stem) = name.strip_suffix(".md") {
            md_item(inv, Section::Commands, scope, stem.to_string(), &p, follow);
        }
    }
    for (name, p, is_dir) in list_dir(&dir.join("agents"), follow) {
        if !is_dir && let Some(stem) = name.strip_suffix(".md") {
            md_item(inv, Section::Subagents, scope, stem.to_string(), &p, follow);
        }
    }
}

/// A plugin id as Claude Code compares them (claude 2.1.332, `Kt`): NFC, lower-case.
pub fn plugin_key(id: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    id.nfc().collect::<String>().to_lowercase()
}

fn scan_claude_settings(inv: &mut Inventory, p: &Path, scope: Scope, follow: bool) {
    let text = match read_bounded(p, MAX_FILE, follow) {
        Ok(Some(t)) => t,
        Ok(None) => return,
        Err(e) => return problem(inv, p, e),
    };
    let v: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => return problem(inv, p, format!("not valid JSON: {e}")),
    };
    if scope == Scope::User
        && let Some(o) = v.get("skillOverrides").and_then(Value::as_object)
    {
        inv.skill_overrides = o.iter().take(500).filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect();
    }
    // Claude Code counts any value other than undefined / null / false as
    // "on". The project's keys: EVERY key it lists (whatever its value) — each is forced off
    // in the flag layer unless the user's own settings enable that plugin.
    let keys = |v: &Value, all: bool| -> Vec<String> {
        v.get("enabledPlugins").and_then(Value::as_object).map(|m| m.iter().filter(|(_, on)| all || !(on.is_null() || **on == Value::Bool(false))).map(|(k, _)| k.clone()).take(500).collect()).unwrap_or_default()
    };
    if scope == Scope::Project {
        inv.project_settings_effects = settings_effects(&v);
        inv.project_helper_keys = FLAG_NEUTRALISED.iter().filter(|k| v.get(**k).is_some()).map(|k| k.to_string()).collect();
        inv.project_plugins = keys(&v, true);
    }
    if scope == Scope::User {
        inv.user_helpers = FLAG_NEUTRALISED.iter().filter_map(|k| Some((k.to_string(), v.get(*k)?.clone()))).collect();
        inv.user_plugins = keys(&v, false);
    }
    let Some(hooks) = v.get("hooks").and_then(Value::as_object) else { return };
    let mut seen: BTreeMap<String, u32> = BTreeMap::new();
    for (event, groups) in hooks {
        for (gi, g) in groups.as_array().into_iter().flatten().take(50).enumerate() {
            let matcher = g.get("matcher").and_then(Value::as_str).unwrap_or("");
            for (hi, h) in g.get("hooks").and_then(Value::as_array).into_iter().flatten().take(50).enumerate() {
                let base = if matcher.is_empty() { event.clone() } else { format!("{event} ({matcher})") };
                // several hooks of one event / matcher: numbered (a stable name per position)
                let n = seen.entry(base.clone()).or_insert(0);
                *n += 1;
                let name = if *n == 1 { base } else { format!("{base} #{n}") };
                let mut it = Item::new(Section::Hooks, Agent::Claude, scope, name, p.to_path_buf());
                it.detail = h.get("command").and_then(Value::as_str).or_else(|| h.get("prompt").and_then(Value::as_str)).unwrap_or("").chars().take(300).collect();
                it.description = h.get("type").and_then(Value::as_str).unwrap_or("command").to_string();
                it.line = json_key_line(&text, &["hooks", event]);
                it.extra = json!({"event": event, "matcher": matcher, "hook": h, "group": gi, "index": hi, "hash": control::hook_hash(event, matcher, h)});
                inv.items.push(it);
            }
        }
    }
}

fn scan_instructions(inv: &mut Inventory, p: &Path, agent: Agent, scope: Scope, follow: bool) {
    let text = match read_bounded(p, MAX_FILE, follow) {
        Ok(Some(t)) => t,
        Ok(None) => return,
        Err(e) => return problem(inv, p, e),
    };
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut it = Item::new(Section::Instructions, agent, scope, name.clone(), p.to_path_buf());
    it.description = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").trim_start_matches('#').trim().chars().take(120).collect();
    let dir = p.parent().unwrap_or(Path::new("/"));
    let mut imports = Vec::new();
    let mut fence = false;
    for (n, l) in text.lines().enumerate() {
        if l.trim_start().starts_with("```") {
            fence = !fence;
            continue;
        }
        if fence {
            continue;
        }
        for w in l.split_whitespace() {
            if let Some(rest) = w.strip_prefix('@').filter(|r| !r.is_empty() && (r.contains('/') || r.contains('.')) && !r.contains('@')) {
                let target = if let Some(t) = rest.strip_prefix("~/") {
                    inv.homes.as_ref().map(|h| h.home.join(t)).unwrap_or_else(|| PathBuf::from(rest))
                } else if Path::new(rest).is_absolute() {
                    PathBuf::from(rest)
                } else {
                    dir.join(rest)
                };
                imports.push((n as u32 + 1, rest.to_string(), target));
            }
        }
    }
    inv.items.push(it);
    for (line, spelled, target) in imports.into_iter().take(64) {
        let mut imp = Item::new(Section::Instructions, agent, scope, format!("@{spelled}"), target.clone());
        imp.description = format!("imported by {name} (line {line})");
        if !target.is_file() {
            imp.diags.push(Diag { line: 0, message: format!("{name} line {line} imports @{spelled}, which does not exist"), error: false });
        }
        inv.items.push(imp);
    }
}

fn scan_plugins(inv: &mut Inventory, h: &Homes, root: Option<&Path>) {
    let p = h.claude_dir.join("plugins/installed_plugins.json");
    let installed = match read_bounded(&p, MAX_FILE * 4, true) {
        Ok(Some(t)) => match serde_json::from_str::<Value>(&t) {
            Ok(v) => v,
            Err(e) => return problem(inv, &p, format!("not valid JSON: {e}")),
        },
        Ok(None) => Value::Null,
        Err(e) => return problem(inv, &p, e),
    };
    let enabled_in = |f: &Path| -> BTreeMap<String, bool> {
        read_bounded(f, MAX_FILE, true)
            .ok()
            .flatten()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v.get("enabledPlugins").and_then(Value::as_object).map(|m| m.iter().map(|(k, v)| (k.clone(), !(v.is_null() || *v == Value::Bool(false)))).collect()))
            .unwrap_or_default()
    };
    let user_on = enabled_in(&h.claude_dir.join("settings.json"));
    let project_on = root.map(|r| enabled_in(&r.join(".claude/settings.json"))).unwrap_or_default();
    let local_on = root.map(|r| enabled_in(&r.join(".claude/settings.local.json"))).unwrap_or_default();
    let root_s = root.map(|r| r.to_string_lossy().into_owned());
    if let Some(m) = installed.get("plugins").and_then(Value::as_object) {
        for (id, installs) in m.iter().take(500) {
            for ins in installs.as_array().into_iter().flatten().take(20) {
                let scope = match ins.get("scope").and_then(Value::as_str).unwrap_or("user") {
                    "project" => Scope::Project,
                    "local" => Scope::Local,
                    _ => Scope::User,
                };
                if scope != Scope::User && ins.get("projectPath").and_then(Value::as_str) != root_s.as_deref() {
                    continue;
                }
                let mut it = Item::new(Section::Plugins, Agent::Claude, scope, id.clone(), p.clone());
                it.cli_owned = true;
                it.detail = ins.get("version").and_then(Value::as_str).map(|v| format!("version {}", v.chars().take(40).collect::<String>())).unwrap_or_default();
                it.description = id.split_once('@').map(|(_, mk)| format!("from {mk}")).unwrap_or_default();
                let on = match scope {
                    Scope::User => user_on.get(id),
                    Scope::Project => project_on.get(id),
                    Scope::Local => local_on.get(id),
                };
                it.agent_enabled = Some(on.copied().unwrap_or(false));
                if let Some(path) = ins.get("installPath").and_then(Value::as_str) {
                    it.file = PathBuf::from(path);
                }
                it.extra = control::plugin_facts(h, id, ins, &it.file);
                if let Some(d) = it.extra.pointer("/manifest/description").and_then(Value::as_str).filter(|d| !d.is_empty()) {
                    it.description = d.chars().take(200).collect();
                }
                inv.items.push(it);
            }
        }
    }
    let mk = h.claude_dir.join("plugins/known_marketplaces.json");
    if let Ok(Some(t)) = read_bounded(&mk, MAX_FILE, true)
        && let Ok(v) = serde_json::from_str::<Value>(&t)
        && let Some(m) = v.as_object()
    {
        for (name, e) in m.iter().take(200) {
            let mut it = Item::new(Section::Plugins, Agent::Claude, Scope::User, name.clone(), mk.clone());
            it.marketplace = true;
            it.cli_owned = true;
            let src = e.get("source").cloned().unwrap_or(Value::Null);
            it.detail = src.get("repo").or_else(|| src.get("url")).or_else(|| src.get("path")).and_then(Value::as_str).unwrap_or("").to_string();
            it.description = "marketplace".into();
            inv.items.push(it);
        }
    }
}

fn scan_codex_toml(inv: &mut Inventory, p: &Path, scope: Scope, follow: bool) {
    let text = match read_bounded(p, MAX_FILE, follow) {
        Ok(Some(t)) => t,
        Ok(None) => return,
        Err(e) => return problem(inv, p, e),
    };
    let doc = match toml::parse(&text) {
        Ok(d) => d,
        Err(e) => return problem(inv, p, e),
    };
    for (name, (line, def)) in toml::mcp_servers(&doc).into_iter().take(200) {
        let mut it = Item::new(Section::Mcp, Agent::Codex, scope, name, p.to_path_buf());
        it.line = line;
        it.agent_enabled = def.get("enabled").and_then(Value::as_bool);
        let d = McpDef::from_codex(&def);
        it.detail = d.summary();
        it.description = d.transport().to_string();
        it.mcp = Some(d);
        inv.items.push(it);
    }
}

/// Does Codex trust `root` (`[projects."<root>"] trust_level = "trusted"` in its config)?
pub fn codex_trusts(codex_home: &Path, root: &Path) -> Option<bool> {
    let text = read_bounded(&codex_home.join("config.toml"), MAX_FILE, true).ok()??;
    let doc = toml::parse(&text).ok()?;
    let key = root.to_string_lossy();
    Some(doc.get("projects").and_then(|p| p.get(key.as_ref())).and_then(|p| p.get("trust_level")).and_then(Value::as_str) == Some("trusted"))
}

#[cfg(test)]
mod tests;

fn strs(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array).map(|a| a.iter().take(500).filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

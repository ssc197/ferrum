//! The agent registry: every agent Ferrum can host is a declarative [`AgentEntry`]: how to
//! find and launch it (an absolute program resolved outside every workspace folder, fixed
//! argv, never a shell), the adapter version it needs, how the user signs in (with the
//! agent's OWN command: Ferrum never sees or stores a credential), and its quirks.
//! Everything agent-specific lives here; sessions, policy, activity and review are
//! agent-neutral.
//!
//! Built in:
//! * **Claude Code** through the bridge built into Ferrum ([`crate::bridge::claude`]): the
//!   user's own, unmodified `claude` in its stream-JSON mode with the user's own sign-in,
//!   one process per session; no Node.js, no adapter. The Node adapter
//!   `@agentclientprotocol/claude-agent-acp` remains as a hidden fallback
//!   ([`claude_code_adapter`], user setting `ferrum.agent.claude.transport: "acp-adapter"`).
//! * **Codex**: the user's own `codex` (its ChatGPT / API-key login) as `codex app-server`
//!   through Ferrum's built-in bridge ([`crate::bridge::codex`]; no Node.js). The Node
//!   adapter `@agentclientprotocol/codex-acp` remains as a hidden fallback
//!   ([`codex_acp_adapter`], user setting `ferrum.agent.codex.transport: "acp-adapter"`).
//!
//! User-defined agents come from the USER settings key `agent.customAgents` only (never a
//! workspace: a repository must not be able to choose what program the editor launches).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ferrum_platform::program::ResolveError;
use serde_json::Value;

use crate::protocol::AgentInit;
use crate::transport::{EnvSpec, SpawnSpec, SpawnTarget};

/// How to tell whether the user is signed in, without touching credentials: run the
/// agent CLI's own status command and read ONE boolean out of its output. The output is
/// discarded (it can contain account names).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatusParse {
    /// stdout is JSON with this boolean field (`claude auth status --json` -> `loggedIn`).
    JsonBool(String),
    /// Exit code 0 and stdout / stderr contains this text (`codex login status` ->
    /// "Logged in").
    ExitZeroContains(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusProbe {
    /// Bare name (PATH search outside the workspace) or absolute path.
    pub program: String,
    pub args: Vec<String>,
    pub parse: StatusParse,
}

/// An environment variable set to the resolved absolute path of a program (when found).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvProgram {
    pub var: String,
    pub program: String,
}

/// Agent-specific behaviour the rest of the crate must not hard-code.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Quirks {
    /// Session mode that asks before every change (selected after `session/new`).
    pub preferred_mode: Option<String>,
    /// Modes that act without asking (shown with a warning if the user picks one).
    pub unattended_modes: Vec<String>,
    /// Modes for inline-edit sessions, most restrictive first (see
    /// `RuntimeConfig::restrictive_modes`). Empty: the preferred mode.
    pub restrictive_modes: Vec<String>,
    /// Calls `fs/read_text_file` / `fs/write_text_file` (the editor is in the path of file
    /// access). False for Claude Code and Codex today: they read and write files with
    /// their own tools and report diffs.
    pub uses_client_fs: bool,
    /// Calls `terminal/*` (the editor runs the commands). False for both built-ins: they
    /// run commands themselves (in Codex's case inside its own sandbox).
    pub uses_client_terminal: bool,
    /// Can be asked to stop before each tool via permission requests in the preferred
    /// mode (run control by gating answers).
    pub asks_before_tools: bool,
    /// Free-form notes shown in the agent picker / docs.
    pub notes: Vec<String>,
}

/// One registry entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentEntry {
    pub id: String,
    pub display_name: String,
    /// Programs to try in order (bare names are searched in PATH; never inside a
    /// workspace folder).
    pub programs: Vec<String>,
    pub args: Vec<String>,
    pub env_programs: Vec<EnvProgram>,
    /// Extra fixed environment.
    pub env: Vec<(String, String)>,
    /// Lowest adapter version (`agentInfo.version`) known to work.
    pub min_version: Option<(u32, u32, u32)>,
    pub install_hint: String,
    pub sign_in: Option<StatusProbe>,
    pub sign_in_hint: String,
    pub quirks: Quirks,
    pub builtin: bool,
    /// How Ferrum talks to it.
    pub kind: AgentKind,
}

/// How an agent is reached.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum AgentKind {
    /// It speaks ACP over stdio itself (`programs` / `args`).
    #[default]
    Acp,
    /// Its native interface through a bridge built into Ferrum (`crate::bridge`): `program`
    /// (a bare name searched like `programs`, or an absolute path) is the user's own CLI.
    Native { bridge: crate::bridge::BridgeKind, program: String },
}

/// The built-in entries.
pub fn builtin() -> Vec<AgentEntry> {
    let exe = |n: &str| if cfg!(windows) { format!("{n}.exe") } else { n.to_string() };
    vec![
        claude_code_native(),
        AgentEntry {
            id: "codex".into(),
            display_name: "Codex".into(),
            programs: vec![exe("codex")],
            args: vec![],
            env_programs: vec![],
            env: vec![],
            // the bridge checks the CLI version itself (`bridge::codex::TESTED_MIN..=TESTED_MAX`)
            min_version: None,
            install_hint: "Codex was not found. Install Codex CLI and run `codex login`.".into(),
            sign_in: Some(StatusProbe {
                program: exe("codex"),
                args: vec!["login".into(), "status".into()],
                parse: StatusParse::ExitZeroContains("Logged in".into()),
            }),
            sign_in_hint: "Sign in with Codex itself: run `codex login` in a terminal. Ferrum uses that login; it never sees your credentials.".into(),
            quirks: Quirks {
                preferred_mode: Some("ask".into()),
                unattended_modes: vec!["auto-edit".into(), "auto-sandboxed".into()],
                restrictive_modes: vec!["read-only".into()],
                uses_client_fs: false,
                uses_client_terminal: false,
                asks_before_tools: true,
                notes: vec![
                    "Runs the user's own `codex app-server` through Ferrum's built-in bridge (no Node.js, no adapter).".into(),
                    "Edits files and runs commands itself inside its own sandbox; in mode \"ask\" (the default) it asks before every edit and every command it does not know to be read-only; \"auto-edit\" edits the workspace without asking; \"auto-sandboxed\" never asks (inside the workspace sandbox, no network). Ferrum never offers full access.".into(),
                ],
            },
            builtin: true,
            kind: AgentKind::Native { bridge: crate::bridge::BridgeKind::Codex, program: exe("codex") },
        },
    ]
}

fn exe(n: &str) -> String {
    if cfg!(windows) { format!("{n}.exe") } else { n.to_string() }
}

/// Claude Code through the bridge built into Ferrum ([`crate::bridge::claude`]): the
/// user's own, unmodified `claude` (stream-JSON mode) with the user's own sign-in.
pub fn claude_code_native() -> AgentEntry {
    AgentEntry {
        id: "claude-code".into(),
        display_name: "Claude Code".into(),
        programs: vec![exe("claude")],
        args: vec![],
        env_programs: vec![],
        env: vec![],
        // The bridge reports Ferrum's own version: nothing to compare.
        min_version: None,
        install_hint: "Claude Code was not found. Install Claude Code and sign in.".into(),
        sign_in: Some(StatusProbe {
            program: exe("claude"),
            args: vec!["auth".into(), "status".into(), "--json".into()],
            parse: StatusParse::JsonBool("loggedIn".into()),
        }),
        sign_in_hint: "Sign in with Claude Code itself: run `claude` in a terminal and use /login (or `claude auth login`). Ferrum uses that login; it never sees your credentials.".into(),
        quirks: Quirks {
            preferred_mode: Some("default".into()),
            // the offered modes that act without asking about some actions (bypassPermissions
            // and dontAsk are never offered by the bridge)
            unattended_modes: vec!["acceptEdits".into(), "auto".into()],
            restrictive_modes: vec!["plan".into(), "default".into()],
            uses_client_fs: false,
            uses_client_terminal: false,
            asks_before_tools: true,
            notes: vec![
                "Ferrum runs Claude Code (your own `claude`, with your own sign-in). Claude Code edits files and runs commands itself; in mode Manual it asks before edits and commands, except what your own Claude Code user settings pre-approve.".into(),
                "Modes offered: Manual, Auto-edit (edits without asking), Auto (Claude Code's auto mode, after a one-time confirmation), Plan (read-only). Bypass permissions is not offered.".into(),
                "The folder's .claude/settings*.json and .mcp.json, and hooks, are not loaded unless you set `ferrum.agent.claude.projectSettings` to true in your user settings.".into(),
            ],
        },
        builtin: true,
        kind: AgentKind::Native { bridge: crate::bridge::BridgeKind::Claude, program: exe("claude") },
    }
}

/// The former route to Claude Code: the Node adapter `@agentclientprotocol/claude-agent-acp`
/// (hidden fallback, USER setting `ferrum.agent.claude.transport: "acp-adapter"`).
pub fn claude_code_adapter() -> AgentEntry {
    AgentEntry {
        id: "claude-code".into(),
        display_name: "Claude Code".into(),
        programs: vec![exe("claude-agent-acp")],
        args: vec![],
        env_programs: vec![EnvProgram { var: "CLAUDE_CODE_EXECUTABLE".into(), program: exe("claude") }],
        env: vec![],
        min_version: Some((0, 100, 0)),
        install_hint: "Install the Claude Code ACP adapter: `npm install -g @agentclientprotocol/claude-agent-acp` (Node.js 22 or later), \
            or put the standalone `claude-agent-acp` from github.com/agentclientprotocol/claude-agent-acp/releases on PATH. \
            Claude Code itself (`claude`) must be installed."
            .into(),
        sign_in: Some(StatusProbe {
            program: exe("claude"),
            args: vec!["auth".into(), "status".into(), "--json".into()],
            parse: StatusParse::JsonBool("loggedIn".into()),
        }),
        sign_in_hint: "Sign in with Claude Code itself: run `claude` in a terminal and use /login (or `claude auth login`). Ferrum uses that login; it never sees your credentials.".into(),
        quirks: Quirks {
            preferred_mode: Some("default".into()),
            unattended_modes: vec!["acceptEdits".into(), "auto".into(), "bypassPermissions".into()],
            restrictive_modes: vec!["plan".into(), "default".into()],
            uses_client_fs: false,
            uses_client_terminal: false,
            asks_before_tools: true,
            notes: vec![
                "Edits files and runs commands itself; in mode \"default\" (Manual) it asks before edits and commands, except what its settings (the user's or the project's) pre-approve or run as hooks.".into(),
                "Its default mode when started is \"auto\" (it decides itself): Ferrum switches the session to \"default\".".into(),
            ],
        },
        builtin: true,
        kind: AgentKind::Acp,
    }
}

/// Apply `ferrum.agent.claude.transport` (user layer): `"acp-adapter"` swaps the built-in
/// bridge entry for [`claude_code_adapter`]; anything else keeps the bridge.
pub fn with_claude_transport(mut entries: Vec<AgentEntry>, transport: Option<&str>) -> Vec<AgentEntry> {
    if transport == Some("acp-adapter")
        && let Some(e) = entries.iter_mut().find(|e| e.id == "claude-code" && e.builtin)
    {
        *e = claude_code_adapter();
    }
    entries
}

/// The Codex entry through the Node ACP adapter `@agentclientprotocol/codex-acp` (the
/// hidden user setting `ferrum.agent.codex.transport: "acp-adapter"`; the default is the
/// built-in bridge).
pub fn codex_acp_adapter() -> AgentEntry {
    let exe = |n: &str| if cfg!(windows) { format!("{n}.exe") } else { n.to_string() };
    AgentEntry {
        id: "codex".into(),
        display_name: "Codex".into(),
        programs: vec![exe("codex-acp")],
        args: vec![],
        env_programs: vec![EnvProgram { var: "CODEX_PATH".into(), program: exe("codex") }],
        env: vec![],
        min_version: Some((2, 0, 0)),
        install_hint: "Install the Codex ACP adapter: `npm install -g @agentclientprotocol/codex-acp` (Node.js 22 or later). Codex itself (`codex`) must be installed.".into(),
        sign_in: Some(StatusProbe {
            program: exe("codex"),
            args: vec!["login".into(), "status".into()],
            parse: StatusParse::ExitZeroContains("Logged in".into()),
        }),
        sign_in_hint: "Sign in with Codex itself: run `codex login` in a terminal. Ferrum uses that login; it never sees your credentials.".into(),
        quirks: Quirks {
            preferred_mode: Some("read-only".into()),
            unattended_modes: vec!["agent".into(), "agent-full-access".into(), "workspace-write".into()],
            restrictive_modes: vec!["read-only".into()],
            uses_client_fs: false,
            uses_client_terminal: false,
            asks_before_tools: true,
            notes: vec![
                "Edits files and runs commands itself inside its own sandbox; in mode \"read-only\" it reads and runs read-only commands without asking and its sandbox keeps it from editing; escalations ask.".into(),
                "Its default mode when started is \"agent\" (auto review): Ferrum switches the session to \"read-only\".".into(),
            ],
        },
        builtin: true,
        kind: AgentKind::Acp,
    }
}

/// Apply `ferrum.agent.codex.transport` (user layer): `"acp-adapter"` swaps the built-in
/// bridge entry for [`codex_acp_adapter`]; anything else keeps the bridge.
pub fn with_codex_transport(mut entries: Vec<AgentEntry>, transport: Option<&str>) -> Vec<AgentEntry> {
    if transport == Some("acp-adapter")
        && let Some(e) = entries.iter_mut().find(|e| e.id == "codex" && e.builtin)
    {
        *e = codex_acp_adapter();
    }
    entries
}

/// What Ferrum asks of an agent at launch to limit the project's own configuration.
/// Agent-neutral; each registry entry maps what its launch
/// interface VERIFIABLY supports ([`launch_limits_mapping`]); unmapped items are listed as
/// such and covered by the project-configuration warning shown before the first start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchLimits {
    /// Read settings from the user's own configuration only (not the project's / local).
    pub user_settings_only: bool,
    /// Run no hooks (commands configured to run on agent events).
    pub no_hooks: bool,
    /// Built-in tools to switch off, by the agent's own tool names.
    pub disabled_tools: Vec<String>,
    /// Start every session in the most restrictive mode the agent offers (inline edits) /
    /// the mode that asks before changes (chat).
    pub restrictive_mode: bool,
    /// With `user_settings_only`: ALSO load the project's setting source (Claude Code:
    /// `--setting-sources user,project`) so its `.claude/skills`, commands and agents load
    /// under their own names ("Load this project's skills, commands and subagents", per
    /// folder); `--strict-mcp-config` and the flag-level `disableAllHooks` stay.
    pub project_source: bool,
}

impl Default for LaunchLimits {
    fn default() -> Self {
        LaunchLimits { user_settings_only: true, no_hooks: true, disabled_tools: Vec::new(), restrictive_mode: true, project_source: false }
    }
}

/// How one limit is applied for an agent: `Some(how)` when mapped, `None` with the reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LimitMapping {
    pub limit: &'static str,
    pub mapped: Option<String>,
    pub why: String,
}

/// The mapping of [`LaunchLimits`] for `entry` (shown in the docs and the warning). Nothing is
/// guessed: the ACP adapters in use (`claude-agent-acp`, `codex-acp`) have no verified argv /
/// environment switch for setting sources, hooks or tool disables (Claude's adapter takes
/// such options only through `session/new` `_meta`, which Ferrum does not use: the native
/// bridges of the next work item replace the adapters).
pub fn launch_limits_mapping(entry: &AgentEntry) -> Vec<LimitMapping> {
    if let AgentKind::Native { bridge: crate::bridge::BridgeKind::Claude, .. } = entry.kind {
        let how = |limit: &'static str, mapped: &str| LimitMapping {
            limit,
            mapped: Some(mapped.to_string()),
            why: "a launch argument of the user's `claude`, checked in its `--help` at start (a missing one is shown as a note)".into(),
        };
        return vec![
            how("settings from the user only", "`--setting-sources user` and `--strict-mcp-config` (the folder's .claude/settings*.json and .mcp.json are not loaded); USER setting `ferrum.agent.claude.projectSettings: true` turns both off"),
            how("no hooks", "`--settings {\"disableAllHooks\":true}`"),
            how("disabled tools", "`--disallowedTools <names>`"),
            LimitMapping {
                limit: "restrictive mode",
                mapped: Some("every session starts in `--permission-mode manual` (Manual); inline edits are switched to `plan`; `auto` only when the user chose Auto (its spawn request says so); `bypassPermissions` / `dontAsk` are never passed".into()),
                why: "launch argument + the control request set_permission_mode (verified live with claude 2.1.329)".into(),
            },
        ];
    }
    let adapter = match entry.id.as_str() {
        "claude-code" => "claude-agent-acp",
        "codex" if matches!(entry.kind, AgentKind::Native { .. }) => "the built-in Codex bridge (codex app-server)",
        "codex" => "codex-acp",
        _ => "this agent",
    };
    let unmapped = |limit: &'static str| LimitMapping {
        limit,
        mapped: None,
        why: format!("not mapped: {adapter} has no verified launch argument or environment variable for it"),
    };
    let modes = if entry.quirks.restrictive_modes.is_empty() { entry.quirks.preferred_mode.iter().cloned().collect::<Vec<_>>() } else { entry.quirks.restrictive_modes.clone() };
    vec![
        unmapped("settings from the user only"),
        unmapped("no hooks"),
        unmapped("disabled tools"),
        LimitMapping {
            limit: "restrictive mode",
            mapped: (!modes.is_empty() || entry.quirks.preferred_mode.is_some()).then(|| {
                format!(
                    "session/set_mode after session/new: chat `{}`, inline edits the first offered of `{}` (refused when none can be set)",
                    entry.quirks.preferred_mode.clone().unwrap_or_else(|| "-".into()),
                    modes.join("`, `")
                )
            }),
            why: "ACP session/set_mode (verified with the fake agent and, for chat, the real adapters)".into(),
        },
    ]
}

/// Why a custom agent was skipped for its name (the app tells the user about these).
pub const CUSTOM_RESERVED_REASON: &str = "its name is a built-in agent's name or looks like one, or says it is official, built in or Ferrum's";
/// Why a custom agent was skipped for a reserved name that is not a built-in
/// agent's (nor a look-alike of one): it starts with a built-in agent's name, names Ferrum, or
/// says it is official or built in.
pub const CUSTOM_RESERVED_OTHER_REASON: &str = "its name is reserved: it starts with a built-in agent's name, names Ferrum, or says it is official or built in";

/// A custom agent's id: at most this many bytes (the longest agent id there is: a terminal agent's
/// is `term:` and at most `terminal_agent::ID_MAX` bytes, a built-in's is shorter).
pub const CUSTOM_ID_MAX: usize = 64;

/// A custom agent's name: at most this many characters.
pub const CUSTOM_NAME_MAX: usize = 200;

/// The log line for a custom agent that is not added: its id (revealed; ids are not secret)
/// and why, never its command, arguments or environment.
fn skipped_note(id: &str, why: &str) -> String {
    format!("The custom agent with the id {} is skipped: {why}.", crate::policy::reveal(id))
}

/// Merge USER-settings entries (`agent.customAgents`: a list of objects with `id`,
/// `name`, `command`, `args`, `env`, `preferredMode`, `usesClientFs`,
/// `usesClientTerminal`). An entry with a built-in id overrides only the command / args /
/// env of that entry. Malformed entries are skipped.
pub fn with_user_agents(entries: Vec<AgentEntry>, user_settings: &Value) -> Vec<AgentEntry> {
    with_user_agents_noted(entries, user_settings).0
}

/// [`with_user_agents`], and the custom agents it did not add because of their id or name:
/// (id, why), never the command, arguments or environment. The id is as the settings hold it
/// (the caller reveals or quotes it where it is shown). The app lists
/// them beside the rejected terminal agents (a user whose custom agent's name was allowed
/// before must be told why it is gone).
pub fn with_user_agents_noted(mut entries: Vec<AgentEntry>, user_settings: &Value) -> (Vec<AgentEntry>, Vec<(String, String)>) {
    let mut skipped = Vec::new();
    let list = user_settings.get("agent.customAgents").or_else(|| user_settings.get("agent").and_then(|a| a.get("customAgents")));
    let Some(list) = list.and_then(Value::as_array) else { return (entries, skipped) };
    for v in list.iter().take(64) {
        let Some(id) = v.get("id").and_then(Value::as_str).filter(|s| !s.is_empty() && s.len() <= CUSTOM_ID_MAX) else { continue };
        if crate::terminal_agent::is_terminal_id(id) {
            // the two kinds of user-defined agent never share an id
            let why = format!("ids starting with \"{}\" belong to terminal agents", crate::terminal_agent::ID_PREFIX);
            log::warn!("{}", skipped_note(id, &why));
            skipped.push((id.to_string(), why));
            continue;
        }
        let command = v.get("command").and_then(Value::as_str).map(str::to_string);
        let args: Option<Vec<String>> = v.get("args").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect());
        let env: Vec<(String, String)> = v
            .get("env")
            .and_then(Value::as_object)
            .map(|o| o.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect())
            .unwrap_or_default();
        if let Some(e) = entries.iter_mut().find(|e| e.id == id) {
            if let Some(c) = command {
                if let AgentKind::Native { program, .. } = &mut e.kind {
                    // the user's command IS the CLI to ask about the sign-in too
                    if let Some(p) = e.sign_in.as_mut().filter(|p| p.program == *program) {
                        p.program = c.clone();
                    }
                    *program = c.clone();
                }
                e.programs = vec![c];
            }
            if let Some(a) = args {
                e.args = a;
            }
            e.env.extend(env);
            continue;
        }
        let Some(command) = command else { continue };
        let display_name = v.get("name").and_then(Value::as_str).unwrap_or(id);
        // bounded before any normalisation (the name is compared character by character)
        if display_name.len() > CUSTOM_NAME_MAX * 4 || display_name.chars().count() > CUSTOM_NAME_MAX {
            let why = format!("its name is longer than {CUSTOM_NAME_MAX} characters");
            log::warn!("{}", skipped_note(id, &why));
            skipped.push((id.to_string(), why));
            continue;
        }
        let builtin_names: Vec<String> = entries.iter().filter(|e| e.builtin).map(|e| e.display_name.clone()).collect();
        if !crate::terminal_agent::passes_for_reserved(display_name, &builtin_names, false) {
            // a built-in's name or a look-alike of one, or another reserved name
            let why = if builtin_names.iter().any(|b| crate::terminal_agent::confusable(display_name, b)) { CUSTOM_RESERVED_REASON } else { CUSTOM_RESERVED_OTHER_REASON };
            log::warn!("{}", skipped_note(id, why));
            skipped.push((id.to_string(), why.to_string()));
            continue;
        }

        entries.push(AgentEntry {
            id: id.into(),
            display_name: display_name.into(),
            programs: vec![command],
            args: args.unwrap_or_default(),
            env_programs: vec![],
            env,
            min_version: None,
            install_hint: "Check the `command` of this agent in your user settings (`agent.customAgents`).".into(),
            sign_in: None,
            sign_in_hint: "Sign in with the agent's own command.".into(),
            quirks: Quirks {
                preferred_mode: v.get("preferredMode").and_then(Value::as_str).map(str::to_string),
                uses_client_fs: v.get("usesClientFs").and_then(Value::as_bool).unwrap_or(true),
                uses_client_terminal: v.get("usesClientTerminal").and_then(Value::as_bool).unwrap_or(true),
                ..Default::default()
            },
            builtin: false,
            kind: AgentKind::Acp,
        });
    }
    (entries, skipped)
}

/// How the user sets a built-in agent up, in the agent's own words: the arguments of its
/// OWN sign-in command (run by the user in a terminal: Ferrum never sees what is typed
/// there), and the vendor's install command and page. Read from the CLIs' help
/// (`claude auth --help`: "login  Sign in to your Anthropic account"; `codex login --help`:
/// "Manage login") and the vendors' install pages; nothing here is run automatically.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setup {
    /// Arguments after the agent's program: `claude auth login`, `codex login`.
    pub sign_in_args: &'static [&'static str],
    /// The same as text, for display and copying.
    pub sign_in_command: &'static str,
    /// Arguments of the agent's own update command: `claude update`, `codex update`.
    pub update_args: &'static [&'static str],
    pub install_command: &'static str,
    pub install_url: &'static str,
}

/// The setup facts of a built-in agent on THIS machine (`None` for user-defined agents).
pub fn setup(id: &str) -> Option<Setup> {
    setup_for(id, cfg!(windows))
}

/// The setup facts of a built-in agent for the machine the agent runs on: `windows` is
/// whether THAT host is Windows (a WSL window of the Windows editor: the distribution, a
/// Linux host, so the Linux install command).
pub fn setup_for(id: &str, windows: bool) -> Option<Setup> {
    match id {
        "claude-code" => Some(Setup {
            sign_in_args: &["auth", "login"],
            sign_in_command: "claude auth login",
            update_args: &["update"],
            install_command: if windows { "irm https://claude.ai/install.ps1 | iex" } else { "curl -fsSL https://claude.ai/install.sh | bash" },
            install_url: "https://code.claude.com/docs/en/setup",
        }),
        "codex" => Some(Setup { sign_in_args: &["login"], sign_in_command: "codex login", update_args: &["update"], install_command: "npm install -g @openai/codex", install_url: "https://github.com/openai/codex" }),
        _ => None,
    }
}

/// A program resolver: (command, workspace roots) -> absolute path.
pub type ResolveFn = dyn Fn(&str, &[PathBuf]) -> Result<PathBuf, String>;

/// Resolve a program to an absolute path OUTSIDE every workspace folder, with the
/// platform program-resolution policy (`ferrum_platform::program`): absolute PATH entries
/// only, never the current directory, no script hosts / implicit batch files on Windows.
pub fn resolve_program(command: &str, workspace_roots: &[PathBuf]) -> Result<PathBuf, String> {
    #[cfg(unix)]
    {
        ferrum_platform::program::resolve_unix_here(command, workspace_roots).map_err(|e| e.to_string())
    }
    #[cfg(not(unix))]
    {
        ferrum_platform::program::resolve_here(command, None, workspace_roots).map_err(|e| e.to_string())
    }
}

/// PATH search for commands an agent asks the editor to run (`terminal/create`): same
/// rules, no forbidden roots (a project's own scripts are named by path, and the prompt
/// says when the program lies inside the workspace).
pub fn resolve_on_path(command: &str) -> Result<PathBuf, String> {
    resolve_program(command, &[])
}

/// Is it installed?
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Installed {
    Yes { program: PathBuf },
    No { hint: String },
    /// Found, but refused by the resolution policy (e.g. it lies inside the workspace).
    Refused { reason: String },
}

/// Is the user signed in (as the agent's own CLI reports)?
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignedIn {
    Yes,
    No { hint: String },
    Unknown { why: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Detection {
    pub installed: Installed,
    pub signed_in: SignedIn,
}

/// Runs a status probe (tests use a fake). Returns (exit code, stdout + stderr), output
/// capped; `None` when it could not run or timed out.
pub trait ProbeRunner {
    fn run(&self, program: &Path, args: &[String], timeout: Duration) -> Option<(i32, String)>;

    /// Identity of the binary at `program` on the runner's host (length, modification
    /// time): part of the key of probe caches. Must not block on a remote host (a remote
    /// runner answers from what the host reported when it resolved the program).
    fn stamp(&self, program: &Path) -> Option<(u64, std::time::SystemTime)> {
        std::fs::metadata(program).ok().and_then(|m| Some((m.len(), m.modified().ok()?)))
    }

    /// Names the runner's host in cache keys (empty: this machine).
    fn host_key(&self) -> String {
        String::new()
    }
}

impl std::fmt::Debug for dyn ProbeRunner + Send + Sync {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ProbeRunner({:?})", self.host_key())
    }
}

impl std::fmt::Debug for dyn crate::hostops::Spawner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Spawner({:?})", self.host_label())
    }
}

/// The real runner: a child with null stdin, a deadline, output capped at 64 KiB. Blocks:
/// call it from a background job, never on the UI thread.
pub struct StdRunner;

impl ProbeRunner for StdRunner {
    fn run(&self, program: &Path, args: &[String], timeout: Duration) -> Option<(i32, String)> {
        run_probe(program, args, timeout, &[], &neutral_dir())
    }
}

/// Run one probe: a child with null stdin, a deadline, output capped at 64 KiB per stream,
/// in `cwd` (a neutral directory, never a workspace), with `env` on top of this process's
/// environment and a `PATH` without relative or empty entries. Blocking.
pub fn run_probe(program: &Path, args: &[String], timeout: Duration, env: &[(String, String)], cwd: &Path) -> Option<(i32, String)> {
    {
        use std::io::Read;
        use ferrum_platform::cli;
        use std::process::Stdio;
        // The shared invocation (`ferrum_platform::cli`): the program as resolved (an `env`
        // script's interpreter already applied by the caller), a sanitized PATH, the given
        // neutral working directory (agent CLIs read project configuration from their cwd,
        // and a probe must never be the repository's).
        let path = env.iter().rev().find(|(k, _)| k == "PATH").map(|(_, v)| std::ffi::OsString::from(v));
        let inv = cli::invocation(&cli::Program { exec: program.to_path_buf(), pre: Vec::new() }, args, cli::Cwd::Home(cwd.to_path_buf()), &[], path.as_deref());
        let mut cmd = inv.command_env(false, env.iter().filter(|(k, _)| k != "PATH").map(|(k, v)| (k.as_str(), v.as_str())));
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let (mut child, tree) = ferrum_platform::process::spawn_contained(&mut cmd).ok()?;
        let mut out = child.stdout.take()?;
        let mut err = child.stderr.take()?;
        let t1 = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = (&mut out).take(64 * 1024).read_to_end(&mut b);
            b
        });
        let t2 = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = (&mut err).take(64 * 1024).read_to_end(&mut b);
            b
        });
        let deadline = std::time::Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break Some(s),
                Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
                _ => {
                    tree.kill();
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        };
        let mut text = String::from_utf8_lossy(&t1.join().ok()?).into_owned();
        text.push('\n');
        text.push_str(&String::from_utf8_lossy(&t2.join().ok()?));
        Some((status?.code().unwrap_or(-1), text))
    }
}

/// The working directory of probes: home, else the temp folder (never a workspace).
pub fn neutral_dir() -> PathBuf {
    ferrum_platform::cli::neutral_dir()
}

/// A script started by an interpreter through `#!/usr/bin/env <name>` (npm installs the
/// adapters and `claude` / `codex` that way): the interpreter is resolved with Ferrum's own
/// program policy (absolute PATH entries only, never inside a workspace) and run explicitly
/// as `<interpreter> [args] <script>`, instead of letting `env` search `PATH`. Returns
/// `Ok(None)` for anything else (a binary, an absolute interpreter the kernel runs).
pub fn resolve_interpreter(script: &Path, workspace_roots: &[PathBuf], resolve: &ResolveFn) -> Result<Option<(PathBuf, Vec<String>)>, String> {
    let Some((name, rest)) = ferrum_platform::cli::env_interpreter(script) else { return Ok(None) };
    let real = resolve(&name, workspace_roots).map_err(|e| format!("the interpreter `{name}` of {}: {e}", script.display()))?;
    Ok(Some((real, rest)))
}

/// The program as Ferrum runs it (`ferrum_platform::cli::Program`): `program` (already
/// resolved by `resolve`'s policy) and, for an `env` script, its interpreter resolved by the
/// same policy.
pub fn launch_of(program: PathBuf, workspace_roots: &[PathBuf], resolve: &ResolveFn) -> Result<ferrum_platform::cli::Program, String> {
    ferrum_platform::cli::Program::of_path(program, workspace_roots, &|n: &str, r: &[PathBuf]| resolve(n, r))
}

/// `command` (a bare name or an absolute path) resolved by this machine's program policy,
/// with its `env` interpreter: the start of every CLI invocation on this machine
/// (`ferrum_platform::cli`).
pub fn local_launch(command: &str, workspace_roots: &[PathBuf]) -> Result<ferrum_platform::cli::Program, String> {
    launch_of(resolve_program(command, workspace_roots)?, workspace_roots, &resolve_program)
}

/// Why a terminal agent's command is refused when it is a batch file that is not an npm shim.
pub const NOT_A_SHIM: &str = "Batch files other than npm shims cannot be terminal agents.";

/// A program resolver of terminal agents: `(command, workspace roots, batch_by_name)` -> an
/// absolute path, with the policy's own verdict (`NotFound` / `Refused`). `batch_by_name`: a
/// bare name may resolve to a batch file (Windows: `gemini` to `gemini.cmd`), which
/// [`launch_terminal`] then accepts only as an npm shim.
pub type TermResolveFn<'a> = dyn Fn(&str, &[PathBuf], bool) -> Result<PathBuf, ResolveError> + 'a;

/// This machine's program policy as a [`TermResolveFn`] (Unix has no batch files).
pub fn resolve_terminal(command: &str, workspace_roots: &[PathBuf], batch_by_name: bool) -> Result<PathBuf, ResolveError> {
    #[cfg(unix)]
    {
        let _ = batch_by_name;
        ferrum_platform::program::resolve_unix_here(command, workspace_roots)
    }
    #[cfg(not(unix))]
    {
        match batch_by_name {
            true => ferrum_platform::program::resolve_here_batch_by_name(command, workspace_roots),
            false => ferrum_platform::program::resolve_here(command, None, workspace_roots),
        }
    }
}

/// What a terminal agent whose `command` is not there says.
pub fn not_found_text(command: &str) -> String {
    let shown = crate::policy::reveal(command);
    match command.contains(['/', '\\']) {
        true => format!("{shown} does not exist."),
        false => format!("{shown} was not found on your PATH."),
    }
}

/// The real program of a terminal agent: `command`
/// resolved by `resolve` (the policy: never inside `roots`, never through a relative `PATH`
/// entry; a bare name may name an npm shim), then run as what it is: a binary as itself; an
/// `env` script as its interpreter and the script; a Windows npm shim as its interpreter and
/// the shim's script. Every interpreter is resolved by the same policy, strictly (never a
/// batch file). Any other `.bat` / `.cmd` is refused ([`NOT_A_SHIM`]): nothing of a terminal
/// agent ever runs through `cmd.exe`. The error keeps the policy's verdict: `NotFound` when
/// the program or its interpreter is not there, `Refused` for everything else.
pub fn launch_terminal(command: &str, roots: &[PathBuf], resolve: &TermResolveFn<'_>) -> Result<ferrum_platform::cli::Program, ResolveError> {
    let path = resolve(command, roots, true).map_err(|e| match e {
        // the fixed sentence ("gemini was not found on your PATH.")
        ResolveError::NotFound(_) => ResolveError::NotFound(not_found_text(command)),
        refused => refused,
    })?;
    // the verdict of the last interpreter lookup (`of_path` reports text)
    let refused = std::cell::Cell::new(None::<bool>);
    let strict = |n: &str, r: &[PathBuf]| {
        resolve(n, r, false).map_err(|e| {
            refused.set(Some(matches!(e, ResolveError::Refused(_))));
            e.to_string()
        })
    };
    let program = ferrum_platform::cli::Program::of_path(path, roots, &strict).map_err(|m| match refused.get() {
        Some(false) => ResolveError::NotFound(m),
        // refused by the policy, or a shim that cannot run as written (its script is missing,
        // it starts another batch file)
        _ => ResolveError::Refused(m),
    })?;
    // `of_path` keeps a batch file that is not a shim as the program itself (cmd.exe would run it)
    if ferrum_platform::program::is_batch(&program.exec.to_string_lossy()) {
        return Err(ResolveError::Refused(NOT_A_SHIM.to_string()));
    }
    Ok(program)
}

/// Detect an agent: installed (and where), signed in. Never reads credential files and
/// never keeps the status command's output.
pub fn detect(
    entry: &AgentEntry,
    workspace_roots: &[PathBuf],
    resolve: &ResolveFn,
    runner: &dyn ProbeRunner,
) -> Detection {
    let mut refused = None;
    let mut program = None;
    let candidates = match &entry.kind {
        AgentKind::Native { program, .. } => std::slice::from_ref(program),
        AgentKind::Acp => &entry.programs[..],
    };
    for p in candidates {
        match resolve(p, workspace_roots) {
            Ok(path) => {
                program = Some(path);
                break;
            }
            Err(e) if e.contains("refus") || e.contains("workspace") => refused = Some(e),
            Err(_) => {}
        }
    }
    let installed = match (program, refused) {
        (Some(p), _) => Installed::Yes { program: p },
        (None, Some(r)) => Installed::Refused { reason: r },
        (None, None) => Installed::No { hint: entry.install_hint.clone() },
    };
    let signed_in = match (&installed, &entry.sign_in) {
        (Installed::Yes { .. }, Some(probe)) => match resolve(&probe.program, workspace_roots) {
            Err(_) => SignedIn::No { hint: format!("`{}` was not found. {}", probe.program, entry.sign_in_hint) },
            Ok(prog) => match launch_of(prog, workspace_roots, resolve).map(|l| {
                let l = l.with_fixed(&probe.args);
                (l.exec, l.pre.iter().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<String>>())
            }) {
                Err(why) => SignedIn::Unknown { why },
                Ok((prog, args)) => match runner.run(&prog, &args, Duration::from_secs(15)) {
                None => SignedIn::Unknown { why: format!("`{}` did not answer", probe.program) },
                Some((code, out)) => match parse_status(&probe.parse, code, &out) {
                    Some(true) => SignedIn::Yes,
                    Some(false) => SignedIn::No { hint: entry.sign_in_hint.clone() },
                    None => SignedIn::Unknown { why: "the sign-in status could not be read".into() },
                },
                },
            },
        },
        (Installed::Yes { .. }, None) => SignedIn::Unknown { why: "this agent has no sign-in check".into() },
        _ => SignedIn::Unknown { why: "not installed".into() },
    };
    Detection { installed, signed_in }
}

/// The names of the built-in agents' programs (what a host searches by itself; anything
/// else is a user-defined command).
pub const BUILTIN_PROGRAMS: &[&str] = &["claude", "codex", "claude-agent-acp", "codex-acp"];

/// `command` as the agent's host knows it: a built-in program name (without the `.exe` of
/// a Windows editor when the host is not Windows) or a user-defined command.
pub fn program_ref(command: &str, host_exe_suffix: bool) -> crate::hostops::ProgramRef {
    let bare = command.strip_suffix(".exe").unwrap_or(command);
    if BUILTIN_PROGRAMS.contains(&bare) {
        let name = if host_exe_suffix { format!("{bare}.exe") } else { bare.to_string() };
        return crate::hostops::ProgramRef { name, user_defined: false };
    }
    crate::hostops::ProgramRef { name: command.to_string(), user_defined: true }
}

/// [`detect`] on the agent's host (this machine or a remote one): the host resolves the
/// program with its own policy and runs the status command there, in a neutral directory.
/// Also returns what the host found (the program's identity).
pub fn detect_on(entry: &AgentEntry, workspace_roots: &[PathBuf], host: &dyn crate::hostops::ProgramHost) -> (Detection, Option<crate::hostops::Resolved>) {
    let mut refused = None;
    let mut found = None;
    let candidates = match &entry.kind {
        AgentKind::Native { program, .. } => std::slice::from_ref(program),
        AgentKind::Acp => &entry.programs[..],
    };
    for p in candidates {
        match host.resolve(&program_ref(p, host.exe_suffix()), workspace_roots) {
            Ok(r) => {
                found = Some(r);
                break;
            }
            Err(e) if e.contains("refus") || e.contains("workspace") => refused = Some(e),
            Err(_) => {}
        }
    }
    let installed = match (&found, refused) {
        (Some(r), _) => Installed::Yes { program: r.path.clone() },
        (None, Some(r)) => Installed::Refused { reason: r },
        (None, None) => Installed::No { hint: entry.install_hint.clone() },
    };
    let signed_in = match (&installed, &entry.sign_in) {
        (Installed::Yes { .. }, Some(probe)) => {
            let pref = program_ref(&probe.program, host.exe_suffix());
            match host.resolve(&pref, workspace_roots) {
                Err(_) => SignedIn::No { hint: format!("`{}` was not found. {}", probe.program, entry.sign_in_hint) },
                Ok(prog) => match host.probe(&pref, &prog.path, workspace_roots, &probe.args, Duration::from_secs(15)) {
                    None => SignedIn::Unknown { why: format!("`{}` did not answer", probe.program) },
                    Some((code, out)) => match parse_status(&probe.parse, code, &out) {
                        Some(true) => SignedIn::Yes,
                        Some(false) => SignedIn::No { hint: entry.sign_in_hint.clone() },
                        None => SignedIn::Unknown { why: "the sign-in status could not be read".into() },
                    },
                },
            }
        }
        (Installed::Yes { .. }, None) => SignedIn::Unknown { why: "this agent has no sign-in check".into() },
        _ => SignedIn::Unknown { why: "not installed".into() },
    };
    (Detection { installed, signed_in }, found)
}

/// The spawn spec of an entry whose process runs on a remote host: the program is named
/// by the path the HOST reported (the host resolves it again itself at the spawn and
/// applies an `env` interpreter there), the entry's fixed args and environment; programs
/// for environment variables ([`AgentEntry::env_programs`]) are resolved by the host.
pub fn spawn_spec_remote(entry: &AgentEntry, program: PathBuf, cwd: &Path, host: &str) -> SpawnSpec {
    SpawnSpec {
        program,
        args: entry.args.iter().map(OsString::from).collect(),
        env: EnvSpec { inherit: true, set: entry.env.iter().map(|(k, v)| (k.into(), v.into())).collect(), remove: vec![] },
        cwd: cwd.to_path_buf(),
        target: SpawnTarget::Remote { host: host.to_string() },
        reaper: None,
        chosen_modes: Vec::new(),
    }
}

/// Extract the one boolean (`None` = could not tell).
pub fn parse_status(parse: &StatusParse, code: i32, out: &str) -> Option<bool> {
    match parse {
        StatusParse::JsonBool(field) => {
            let start = out.find('{')?;
            let end = out.rfind('}')?;
            let v: Value = serde_json::from_str(out.get(start..=end)?).ok()?;
            v.get(field)?.as_bool()
        }
        StatusParse::ExitZeroContains(text) => {
            let low = out.to_lowercase();
            if code == 0 && low.contains(&text.to_lowercase()) {
                Some(true)
            } else if low.contains("not logged in") || code != 0 {
                Some(false)
            } else {
                None
            }
        }
    }
}

/// The spawn spec for an installed entry: the resolved program, fixed args, the user's
/// environment plus the entry's program variables (resolved outside the workspace too).
pub fn spawn_spec(
    entry: &AgentEntry,
    program: PathBuf,
    cwd: &Path,
    workspace_roots: &[PathBuf],
    resolve: &ResolveFn,
) -> Result<SpawnSpec, String> {
    let mut set: Vec<(OsString, OsString)> = Vec::new();
    for ep in &entry.env_programs {
        if let Ok(p) = resolve(&ep.program, workspace_roots) {
            set.push((ep.var.clone().into(), p.into_os_string()));
        }
    }
    for (k, v) in &entry.env {
        set.push((k.into(), v.into()));
    }
    // `#!/usr/bin/env node` scripts: run the interpreter Ferrum resolved, explicitly; the
    // entry's fixed args after the script (`ferrum_platform::cli`).
    let l = launch_of(program, workspace_roots, resolve)?.with_fixed(&entry.args);
    let (program, args) = (l.exec, l.pre);
    Ok(SpawnSpec { program, args, env: EnvSpec { inherit: true, set, remove: vec![] }, cwd: cwd.to_path_buf(), target: SpawnTarget::Local, reaper: None, chosen_modes: Vec::new() })
}

/// Check the adapter version the agent reported (self-reported: compatibility only,
/// never a security decision).
pub fn check_version(entry: &AgentEntry, init: &AgentInit) -> Result<(), String> {
    let Some(min) = entry.min_version else { return Ok(()) };
    let Some(v) = init.version.as_deref() else { return Ok(()) };
    let parts: Vec<u32> = v.split(|c: char| !c.is_ascii_digit()).filter(|s| !s.is_empty()).take(3).filter_map(|s| s.parse().ok()).collect();
    let got = (parts.first().copied().unwrap_or(0), parts.get(1).copied().unwrap_or(0), parts.get(2).copied().unwrap_or(0));
    if got < min {
        return Err(format!(
            "{} adapter {v} is older than {}.{}.{}, the oldest version Ferrum was tested with. Update it.",
            entry.display_name, min.0, min.1, min.2
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeRunner(i32, &'static str);
    impl ProbeRunner for FakeRunner {
        fn run(&self, _: &Path, _: &[String], _: Duration) -> Option<(i32, String)> {
            Some((self.0, self.1.into()))
        }
    }

    fn resolver(found: &'static [&'static str]) -> impl Fn(&str, &[PathBuf]) -> Result<PathBuf, String> {
        move |name, _| if found.contains(&name) { Ok(PathBuf::from(format!("/opt/bin/{name}"))) } else { Err(format!("`{name}` was not found in PATH")) }
    }

    #[test]
    fn detects_installed_and_signed_in_without_keeping_output() {
        let reg = builtin();
        let claude = reg.iter().find(|e| e.id == "claude-code").unwrap();
        assert!(matches!(claude.kind, AgentKind::Native { bridge: crate::bridge::BridgeKind::Claude, .. }), "Claude Code is native by default");
        let d = detect(claude, &[], &resolver(&["claude"]), &FakeRunner(0, r#"{"loggedIn": true, "email": "x@y"}"#));
        assert_eq!(d.installed, Installed::Yes { program: "/opt/bin/claude".into() });
        assert_eq!(d.signed_in, SignedIn::Yes);
        let d = detect(claude, &[], &resolver(&["claude"]), &FakeRunner(1, r#"{"loggedIn": false}"#));
        assert!(matches!(d.signed_in, SignedIn::No { .. }));
        let d = detect(claude, &[], &resolver(&[]), &FakeRunner(0, ""));
        assert_eq!(d.installed, Installed::No { hint: "Claude Code was not found. Install Claude Code and sign in.".into() });
        assert!(!claude.install_hint.contains("npm") && !claude.install_hint.contains("Node"));
        let fb = with_claude_transport(builtin(), Some("acp-adapter"));
        assert_eq!(fb.iter().find(|e| e.id == "claude-code").unwrap().kind, AgentKind::Acp);
        assert_eq!(with_claude_transport(builtin(), Some("native")), builtin());
        let codex = reg.iter().find(|e| e.id == "codex").unwrap();
        let d = detect(codex, &[], &resolver(&["codex-acp", "codex"]), &FakeRunner(0, "Logged in using ChatGPT"));
        assert_eq!(d.signed_in, SignedIn::Yes);
        let d = detect(codex, &[], &resolver(&["codex-acp", "codex"]), &FakeRunner(1, "Not logged in"));
        assert!(matches!(d.signed_in, SignedIn::No { .. }));
    }

    #[test]
    fn spawn_spec_points_the_adapter_at_the_users_cli() {
        let claude = &claude_code_adapter();
        let s = spawn_spec(claude, "/opt/bin/claude-agent-acp".into(), Path::new("/w"), &[], &resolver(&["claude"])).unwrap();
        assert!(s.env.inherit);
        assert_eq!(s.env.set, vec![(OsString::from("CLAUDE_CODE_EXECUTABLE"), OsString::from("/opt/bin/claude"))]);
        assert!(s.args.is_empty());
    }

    #[test]
    fn user_agents_from_user_settings() {
        let v = serde_json::json!({"agent.customAgents": [
            {"id": "my", "name": "Mine", "command": "/opt/my-agent", "args": ["--acp"]},
            {"id": "codex", "command": "/opt/codex-acp"},
            {"name": "no id"}
        ]});
        let r = with_user_agents(builtin(), &v);
        assert_eq!(r.len(), 3);
        assert_eq!(r.iter().find(|e| e.id == "codex").unwrap().programs, vec!["/opt/codex-acp".to_string()]);
        let mine = r.iter().find(|e| e.id == "my").unwrap();
        assert!(!mine.builtin && mine.quirks.uses_client_fs);
    }

    /// Terminal agents own the `term:` ids: a custom ACP agent cannot take one.
    #[test]
    fn a_custom_acp_id_starting_with_term_is_skipped() {
        let v = serde_json::json!({"agent.customAgents": [
            {"id": "term:gemini", "name": "Gemini", "command": "/opt/gemini"},
            {"id": "term:", "name": "Empty", "command": "/opt/x"},
            {"id": "gemini", "name": "Gemini", "command": "/opt/gemini"}
        ]});
        let r = with_user_agents(builtin(), &v);
        assert!(!r.iter().any(|e| e.id.starts_with("term:")), "{:?}", r.iter().map(|e| &e.id).collect::<Vec<_>>());
        assert!(r.iter().any(|e| e.id == "gemini"));
        assert_eq!(r.len(), builtin().len() + 1);
    }

    /// A custom ACP agent's name may hold any script, so against the reserved names a
    /// character outside ASCII matches any one character.
    #[test]
    fn a_custom_acp_agent_cannot_take_a_builtin_name() {
        for name in ["Claude Code", "claude code", "\u{0421}laude Code", "Codex", "CODEX", "C0dex", "Claude", "Ferrum", "Cl\u{0430}ude C\u{043E}de",
            "Claude\u{200B} Code"]
        {
            let v = serde_json::json!({"agent.customAgents": [{"id": "mine", "name": name, "command": "/opt/mine"}]});
            let r = with_user_agents(builtin(), &v);
            assert!(!r.iter().any(|e| e.id == "mine"), "{name:?} was added");
        }
        // no name: the id is the name
        let r = with_user_agents(builtin(), &serde_json::json!({"agent.customAgents": [{"id": "claude", "command": "/opt/c"}]}));
        assert!(!r.iter().any(|e| e.id == "claude"));
        for name in ["Claude Proxy", "Gemini", "\u{65e5}\u{672c}\u{8a9e}", "Mine"] {
            let v = serde_json::json!({"agent.customAgents": [{"id": "mine", "name": name, "command": "/opt/mine"}]});
            let r = with_user_agents(builtin(), &v);
            assert!(r.iter().any(|e| e.id == "mine" && e.display_name == name), "{name:?} was skipped");
        }
        // the built-in ids keep their own names when the user points them at a program
        let r = with_user_agents(builtin(), &serde_json::json!({"agent.customAgents": [{"id": "codex", "name": "Codex", "command": "/opt/codex"}]}));
        assert_eq!(r.len(), builtin().len());
        assert_eq!(r.iter().find(|e| e.id == "codex").unwrap().programs, vec!["/opt/codex".to_string()]);
        assert!(crate::terminal_agent::passes_for_reserved("Claude Proxy", &[], false)); // The vendor-words flag
        assert!(!crate::terminal_agent::passes_for_reserved("\u{0421}laude Code", &[], false)); // The vendor-words flag
        assert!(!crate::terminal_agent::passes_for_reserved("Gemini", &["Gemini".to_string()], false)); // The vendor-words flag
    }

    /// Custom ACP names are compared by
    /// what they look like, not by wildcard; ordinary names in any script stay; a later agent
    /// that looks like an earlier one is skipped, and the log line names its id.
    #[test]
    fn custom_acp_names_are_compared_by_look_and_with_each_other() {
        let added = |name: &str| {
            let v = serde_json::json!({"agent.customAgents": [{"id": "mine", "name": name, "command": "/opt/mine"}]});
            with_user_agents(builtin(), &v).iter().any(|e| e.id == "mine")
        };
        for name in ["\u{0410}\u{0433}\u{0435}\u{043D}\u{0442}", "\u{0410}\u{0441}\u{0441}\u{0438}\u{0441}\u{0442}\u{0435}\u{043D}\u{0442}",
            "\u{041F}\u{043E}\u{043C}\u{043E}\u{0449}\u{043D}\u{0438}\u{043A}", "\u{65E5}\u{672C}\u{8A9E}\u{30A8}\u{30FC}\u{30B8}\u{30A7}\u{30F3}\u{30C8}",
            "\u{52A9}\u{624B}\u{4EE3}\u{7406}\u{4EBA}\u{5DE5}", "Gemini \u{65E5}\u{672C}\u{8A9E}\u{7248}", "Claude (work)", "Codex (work)"]
        {
            assert!(added(name), "{name:?} was skipped");
        }
        for name in ["\u{0421}l\u{0430}ude \u{0421}\u{043E}de", "\u{FF23}\u{FF4F}\u{FF44}\u{FF45}\u{FF58}", "Co\u{200D}dex", "Claucle Cocle", "(odex",
            "Ferrurn", "Claude Code 2", "Cl\u{00E1}ude Code"]
        {
            assert!(!added(name), "{name:?} was added");
        }
        for (first, later) in [("Work Agent", "Vvork Agent"), ("Gemini", "G\u{0435}mini"), ("Fake Agent", "fake agent")] {
            let v = serde_json::json!({"agent.customAgents": [
                {"id": "a", "name": first, "command": "/opt/a"}, {"id": "b", "name": later, "command": "/opt/b"}]});
            let r = with_user_agents(builtin(), &v);
            assert!(r.iter().any(|e| e.id == "a") && r.iter().any(|e| e.id == "b"), "{later:?} beside {first:?}");
        }
        let note = skipped_note("ev\u{1b}il", "its name is taken");
        assert!(note.contains("ev\\u{001b}il") && !note.contains('\u{1b}'), "{note}");
    }

    /// Look-alike letters of more scripts, and ASCII marks that only a custom
    /// agent's name can hold.
    #[test]
    fn custom_acp_look_alikes_of_more_scripts_are_refused() {
        let added = |name: &str| {
            let v = serde_json::json!({"agent.customAgents": [{"id": "mine", "name": name, "command": "/opt/mine"}]});
            with_user_agents(builtin(), &v).iter().any(|e| e.id == "mine")
        };
        for name in ["\u{1D04}laude \u{1D04}ode", "\u{1D04}odex", "Cla\u{1D1C}de Code", "\u{13DF}laude Code", "\u{13DF}odex", "C\u{0585}dex",
            "Cla\u{057D}de Code", "C\u{2C9F}dex", "\u{2CA5}odex", "Cl\u{0251}ude Code", "C\u{01C0}aude Code", "C\u{0131}aude Code",
            "C\u{0269}aude Code", "C\u{0142}aude Code", "C\u{00F8}dex", "Co\u{0111}ex", "C\u{0AE6}dex", "C\u{0966}dex", "\u{1F1E8}odex",
            "C|aude Code", "C!aude Code", "Cl@ude Code"]
        {
            assert!(!added(name), "{name:?} was added");
        }
        for name in ["OpenAI Agent", "Anthropic proxy", "Bot @ Work"] {
            assert!(added(name), "{name:?} was skipped");
        }
    }

    /// A custom agent's name over 200 characters is skipped before any
    /// normalisation.
    #[test]
    fn a_custom_agent_name_over_200_characters_is_skipped() {
        let added = |name: &str| {
            let v = serde_json::json!({"agent.customAgents": [{"id": "mine", "name": name, "command": "/opt/mine"}]});
            with_user_agents(builtin(), &v).iter().any(|e| e.id == "mine")
        };
        assert!(added(&"a".repeat(200)));
        assert!(!added(&"a".repeat(201)));
        assert!(!added(&"\u{00E9}".repeat(2_000_000)));
    }

    #[test]
    fn env_interpreters_are_resolved_by_ferrums_policy_and_path_is_sanitized() {
        let dir = std::env::temp_dir().join(format!("ferrum-interp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("claude");
        std::fs::write(&script, "#!/usr/bin/env -S node --no-warnings\nconsole.log(1)\n").unwrap();
        let r = resolve_interpreter(&script, &[], &resolver(&["node"])).unwrap();
        assert_eq!(r, Some((PathBuf::from("/opt/bin/node"), vec!["--no-warnings".to_string()])));
        // the policy refuses the interpreter: the script is not run at all
        assert!(resolve_interpreter(&script, &[], &resolver(&[])).is_err());
        std::fs::write(&script, "#!/bin/sh\necho\n").unwrap();
        assert_eq!(resolve_interpreter(&script, &[], &resolver(&[])).unwrap(), None, "absolute interpreters are the kernel's");
        let spec = spawn_spec(&builtin()[0], script.clone(), Path::new("/w"), &[], &resolver(&["claude"])).unwrap();
        assert_eq!(spec.program, script);
        std::fs::write(&script, "#!/usr/bin/env node\n").unwrap();
        let spec = spawn_spec(&builtin()[0], script.clone(), Path::new("/w"), &[], &resolver(&["claude", "node"])).unwrap();
        assert_eq!(spec.program, PathBuf::from("/opt/bin/node"));
        assert_eq!(spec.args, vec![OsString::from(&script)]);
        assert!(spawn_spec(&builtin()[0], script.clone(), Path::new("/w"), &[], &resolver(&["claude"])).is_err(), "no interpreter: refused");
        let _ = std::fs::remove_dir_all(&dir);
        #[cfg(unix)]
        assert_eq!(
            crate::transport::sanitize_path_list(std::ffi::OsStr::new("node_modules/.bin::/usr/bin:.:/bin:rel")),
            Some(OsString::from("/usr/bin:/bin"))
        );
    }

    #[test]
    fn codex_is_native_by_default_and_the_adapter_is_a_fallback() {
        let reg = builtin();
        let codex = reg.iter().find(|e| e.id == "codex").unwrap();
        assert!(matches!(&codex.kind, AgentKind::Native { bridge: crate::bridge::BridgeKind::Codex, program } if program.starts_with("codex")));
        assert!(!codex.install_hint.contains("npm"));
        assert_eq!(codex.quirks.preferred_mode.as_deref(), Some("ask"));
        // detection resolves the native program, nothing else
        let d = detect(codex, &[], &resolver(&["codex"]), &FakeRunner(0, "Logged in using ChatGPT"));
        assert_eq!(d.installed, Installed::Yes { program: "/opt/bin/codex".into() });
        let d = detect(codex, &[], &resolver(&["codex-acp"]), &FakeRunner(0, ""));
        assert!(matches!(d.installed, Installed::No { hint } if hint == "Codex was not found. Install Codex CLI and run `codex login`."));
        let fb = with_codex_transport(builtin(), Some("acp-adapter"));
        let c = fb.iter().find(|e| e.id == "codex").unwrap();
        assert_eq!(c.kind, AgentKind::Acp);
        assert!(c.programs[0].starts_with("codex-acp"));
        assert_eq!(with_codex_transport(builtin(), Some("native")), builtin());
        assert_eq!(with_codex_transport(builtin(), Some("bogus")), builtin());
        // a user command for the built-in id points the bridge at that program
        let r = with_user_agents(builtin(), &serde_json::json!({"agent.customAgents": [{"id": "codex", "command": "/opt/my/codex"}]}));
        assert!(matches!(&r.iter().find(|e| e.id == "codex").unwrap().kind, AgentKind::Native { program, .. } if program == "/opt/my/codex"));
    }

    // ---- terminal agents: `launch_terminal`

    /// The system's interpreter in the fake file system (it exists nowhere on disk).
    #[cfg(unix)]
    const SYS_NODE: &str = "/opt/node/bin/node";

    /// A temporary world: `bin` (programs outside every folder), `npm` (a global npm folder),
    /// `ws` (the opened folder).
    #[cfg(unix)]
    struct World {
        _dir: tempfile::TempDir,
        bin: PathBuf,
        npm: PathBuf,
        ws: PathBuf,
    }

    #[cfg(unix)]
    fn world() -> World {
        let d = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(d.path()).unwrap();
        let (bin, npm, ws) = (base.join("bin"), base.join("npm"), base.join("ws"));
        for p in [&bin, &npm, &ws] {
            std::fs::create_dir_all(p).unwrap();
        }
        World { _dir: d, bin, npm, ws }
    }

    /// The program policy (`ferrum_platform::program::resolve_unix`: absolute `PATH` entries in
    /// order, a first match through a relative entry refused, nothing inside `roots`) over
    /// `path`, with `cwds` as the directories a relative entry resolves against. A file counts
    /// with or without a Windows program extension, as `PATHEXT` would make it; [`SYS_NODE`]
    /// exists.
    #[cfg(unix)]
    fn policy(path: String, cwds: Vec<String>) -> impl Fn(&str, &[PathBuf], bool) -> Result<PathBuf, ResolveError> { // Typed verdicts
        move |name: &str, roots: &[PathBuf], _batch_by_name: bool| { // Unix has no batch files
            let is_exec = |p: &str| p == SYS_NODE || ["", ".exe", ".cmd", ".bat", ".com"].iter().any(|e| Path::new(&format!("{p}{e}")).is_file());
            let roots: Vec<String> = roots.iter().map(|r| r.to_string_lossy().into_owned()).collect();
            ferrum_platform::program::resolve_unix(name, Some(&path), &cwds, &roots, &is_exec).map(PathBuf::from) // Typed verdicts
        }
    }

    fn file(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn shim_text(name: &str) -> String {
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../ferrum-platform/testdata/npm-shims").join(name)).unwrap()
    }

    /// `gemini.cmd` in the npm shim form (`cmd-shim`'s text for codex, pointed at gemini's
    /// script), and that script.
    #[cfg(unix)]
    fn gemini_shim(w: &World) -> (PathBuf, PathBuf) {
        let text = shim_text("codex.cmd").replace(r"node_modules\@openai\codex\bin\codex.js", r"node_modules\@google\gemini-cli\dist\index.js");
        assert!(text.contains("gemini-cli"), "the fixture changed");
        let shim = w.npm.join("gemini.cmd");
        file(&shim, &text);
        let script = w.npm.join("node_modules/@google/gemini-cli/dist/index.js");
        file(&script, "#!/usr/bin/env node\n");
        (shim, script)
    }

    #[cfg(unix)] // Unix rules on real files
    #[test]
    fn a_binary_launches_as_itself() {
        let w = world();
        file(&w.bin.join("gemini"), "\x7fELF");
        let p = launch_terminal("gemini", std::slice::from_ref(&w.ws), &policy(format!("{}", w.bin.display()), vec![])).unwrap();
        assert_eq!(p, ferrum_platform::cli::Program { exec: w.bin.join("gemini"), pre: vec![] });
    }

    #[cfg(unix)] // Unix rules on real files
    #[test]
    fn an_env_script_launches_as_interpreter_and_script() {
        let w = world();
        let script = w.bin.join("aider");
        file(&script, "#!/usr/bin/env -S node --no-warnings\nconsole.log(1)\n");
        let p = launch_terminal("aider", std::slice::from_ref(&w.ws), &policy(format!("{}:/opt/node/bin", w.bin.display()), vec![])).unwrap();
        assert_eq!(p.exec, PathBuf::from(SYS_NODE));
        assert_eq!(p.pre, vec![OsString::from("--no-warnings"), script.into_os_string()]);
    }

    /// A `PATH` holding "." and "node_modules/.bin", both with a `node` in the folder the
    /// program would start in: the policy's node runs, or (when such an entry comes first)
    /// nothing does.
    #[cfg(unix)] // Unix rules on real files
    #[test]
    fn a_relative_path_entry_never_supplies_the_interpreter() {
        let w = world();
        let script = w.bin.join("aider");
        file(&script, "#!/usr/bin/env node\n");
        file(&w.ws.join("node"), "planted");
        file(&w.ws.join("node_modules/.bin/node"), "planted");
        let cwds = vec![w.ws.to_string_lossy().into_owned()];
        let path = format!("{}:/opt/node/bin:.:node_modules/.bin", w.bin.display());
        let p = launch_terminal(&script.to_string_lossy(), &[], &policy(path, cwds.clone())).unwrap();
        assert_eq!(p.exec, PathBuf::from(SYS_NODE));
        for first in [".", "node_modules/.bin"] {
            let path = format!("{}:{first}:/opt/node/bin", w.bin.display());
            let r = launch_terminal(&script.to_string_lossy(), &[], &policy(path, cwds.clone()));
            assert!(matches!(&r, Err(ResolveError::Refused(e)) if e.contains("interpreter `node`") && e.contains("relative")), "{first}: {r:?}"); // Typed verdicts
        }
    }

    #[cfg(unix)] // Unix rules on real files
    #[test]
    fn the_interpreter_is_never_taken_from_inside_the_folder() {
        let w = world();
        let script = w.bin.join("aider");
        file(&script, "#!/usr/bin/env node\n");
        file(&w.ws.join("node"), "planted");
        let roots = std::slice::from_ref(&w.ws);
        let r = launch_terminal(&script.to_string_lossy(), roots, &policy(format!("{}:{}:/opt/node/bin", w.bin.display(), w.ws.display()), vec![]));
        assert!(matches!(&r, Err(ResolveError::Refused(e)) if e.contains("interpreter `node`") && e.contains("workspace")), "{r:?}"); // Typed verdicts
        let p = launch_terminal(&script.to_string_lossy(), roots, &policy(format!("{}:/opt/node/bin:{}", w.bin.display(), w.ws.display()), vec![])).unwrap();
        assert_eq!(p.exec, PathBuf::from(SYS_NODE));
        // the program itself inside the folder is refused like its interpreter
        file(&w.ws.join("tool"), "\x7fELF");
        let r = launch_terminal(&w.ws.join("tool").to_string_lossy(), roots, &policy("/opt/node/bin".into(), vec![]));
        assert!(matches!(&r, Err(ResolveError::Refused(e)) if e.contains("workspace")), "{r:?}"); // Typed verdicts
    }

    #[cfg(unix)] // Unix rules on real files
    #[test]
    fn an_npm_shim_launches_as_node_and_its_script() {
        let w = world();
        let (shim, script) = gemini_shim(&w);
        let p = launch_terminal(&shim.to_string_lossy(), std::slice::from_ref(&w.ws), &policy("/opt/node/bin".into(), vec![])).unwrap();
        assert_eq!(p, ferrum_platform::cli::Program { exec: PathBuf::from(SYS_NODE), pre: vec![script.into_os_string()] });
    }

    /// `node.cmd`, `node.exe`, `node.bat` and `node.com` in the opened folder's root: the shim
    /// runs the policy's node, or nothing when the folder comes first in `PATH`.
    #[cfg(unix)] // Unix rules on real files
    #[test]
    fn a_node_cmd_in_the_folder_is_never_chosen_for_a_shim() {
        let w = world();
        let (shim, script) = gemini_shim(&w);
        for n in ["node.cmd", "node.exe", "node.bat", "node.com"] {
            file(&w.ws.join(n), "planted");
        }
        let roots = std::slice::from_ref(&w.ws);
        let cwds = vec![w.ws.to_string_lossy().into_owned()];
        let p = launch_terminal(&shim.to_string_lossy(), roots, &policy(format!("/opt/node/bin:.:{}", w.ws.display()), cwds.clone())).unwrap();
        assert_eq!(p, ferrum_platform::cli::Program { exec: PathBuf::from(SYS_NODE), pre: vec![script.into_os_string()] });
        for path in [".:/opt/node/bin".to_string(), format!("{}:/opt/node/bin", w.ws.display())] {
            let r = launch_terminal(&shim.to_string_lossy(), roots, &policy(path.clone(), cwds.clone()));
            assert!(matches!(&r, Err(ResolveError::Refused(e)) if e.contains("interpreter `node`")), "{path}: {r:?}"); // Typed verdicts
        }
    }

    #[cfg(unix)] // Unix rules on real files
    #[test]
    fn a_batch_file_that_is_not_a_shim_is_refused() {
        let w = world();
        file(&w.npm.join("npm.cmd"), &shim_text("npm.cmd"));
        file(&w.npm.join("run.bat"), "@ECHO off\r\nnode x.js %*\r\n");
        for f in ["npm.cmd", "run.bat"] {
            let r = launch_terminal(&w.npm.join(f).to_string_lossy(), std::slice::from_ref(&w.ws), &policy("/opt/node/bin".into(), vec![]));
            assert_eq!(r, Err(ResolveError::Refused(NOT_A_SHIM.to_string())), "{f}"); // Typed verdicts
        }
    }

    // ---- the same launch on the Windows rules (`program::resolve` / `resolve_batch_by_name`,
    // `PATHEXT`), on every platform

    /// A world whose Windows paths under `C:\t\` are real files in a temporary folder (so
    /// `of_path` reads the shims); `C:\node\node.exe` exists nowhere on disk.
    struct WinWorld {
        _dir: tempfile::TempDir,
        base: PathBuf,
    }

    const WIN_NODE: &str = r"C:\node\node.exe";
    const WIN_BASE: &str = r"C:\t\";

    impl WinWorld {
        fn new() -> WinWorld {
            let d = tempfile::tempdir().unwrap();
            let base = ferrum_platform::paths::canonicalize(d.path()).unwrap();
            WinWorld { _dir: d, base }
        }

        /// The real file of a `C:\t\...` path.
        fn real(&self, v: &str) -> Option<PathBuf> {
            let rest = v.get(..WIN_BASE.len()).filter(|h| h.eq_ignore_ascii_case(WIN_BASE)).map(|_| &v[WIN_BASE.len()..])?;
            let mut p = self.base.clone();
            p.extend(rest.split('\\').filter(|c| !c.is_empty() && *c != "."));
            Some(p)
        }

        fn file(&self, v: &str, text: &str) -> PathBuf {
            let p = self.real(v).unwrap();
            file(&p, text);
            p
        }

        /// The Windows policy over `path` (`;`-separated), `PATHEXT` `.COM;.EXE;.BAT;.CMD`,
        /// `cwds` for relative entries, the opened folder `C:\t\ws` forbidden.
        fn policy<'a>(&'a self, path: &'a str, cwds: &'a [String]) -> impl Fn(&str, &[PathBuf], bool) -> Result<PathBuf, ResolveError> + 'a {
            move |name: &str, _roots: &[PathBuf], batch_by_name: bool| {
                let roots = vec![r"C:\t\ws".to_string()];
                let q = ferrum_platform::program::Query { command: name, path_env: Some(path), pathext: Some(".COM;.EXE;.BAT;.CMD"), cwds, forbidden_roots: &roots };
                let is_file = |v: &str| v.eq_ignore_ascii_case(WIN_NODE) || self.real(v).is_some_and(|p| p.is_file());
                let found = match batch_by_name {
                    true => ferrum_platform::program::resolve_batch_by_name(&q, &is_file)?,
                    false => ferrum_platform::program::resolve(&q, &is_file)?,
                };
                Ok(self.real(&found).unwrap_or_else(|| PathBuf::from(found)))
            }
        }

        /// `C:\t\npm\gemini.cmd` in the npm shim form, and its script (real path).
        fn gemini(&self) -> PathBuf {
            let text = shim_text("codex.cmd").replace(r"node_modules\@openai\codex\bin\codex.js", r"node_modules\@google\gemini-cli\dist\index.js");
            self.file(r"C:\t\npm\gemini.cmd", &text);
            self.file(r"C:\t\npm\node_modules\@google\gemini-cli\dist\index.js", "#!/usr/bin/env node\n")
        }
    }

    /// "a bare name that resolves to a shim is accepted": `gemini` finds
    /// `gemini.cmd` in `PATH` and runs as the policy's node and the shim's script.
    #[test]
    fn a_bare_name_of_an_npm_shim_launches_as_node_and_its_script_on_windows_rules() {
        let w = WinWorld::new();
        let script = w.gemini();
        let want = ferrum_platform::cli::Program { exec: PathBuf::from(WIN_NODE), pre: vec![script.into_os_string()] };
        let path = r"C:\Windows;C:\t\npm;C:\node";
        for command in ["gemini", "gemini.cmd", r"C:\t\npm\gemini.cmd"] {
            assert_eq!(launch_terminal(command, &[], &w.policy(path, &[])), Ok(want.clone()), "{command}");
        }
        // the interpreter itself is never a batch file: a `node.cmd` earlier in PATH refuses
        w.file(r"C:\t\other\node.cmd", "@ECHO off\r\n");
        let r = launch_terminal("gemini", &[], &w.policy(r"C:\t\npm;C:\t\other;C:\node", &[]));
        assert!(matches!(&r, Err(ResolveError::Refused(e)) if e.contains("interpreter `node`")), "{r:?}");
        // not there: not found, never refused
        assert!(matches!(launch_terminal("opencode", &[], &w.policy(path, &[])), Err(ResolveError::NotFound(_))));
    }

    /// `node.cmd`, `node.exe`, `node.bat` and `node.com` in the opened folder's root, on the
    /// Windows rules: the shim runs the policy's node, or nothing when the folder (or the
    /// current directory) comes first.
    #[test]
    fn a_node_cmd_in_the_folder_is_never_chosen_for_a_shim_on_windows_rules() {
        let w = WinWorld::new();
        let script = w.gemini();
        for n in ["node.cmd", "node.exe", "node.bat", "node.com"] {
            w.file(&format!(r"C:\t\ws\{n}"), "planted");
        }
        let cwds = vec![r"C:\t\ws".to_string()];
        let p = launch_terminal("gemini", &[], &w.policy(r"C:\t\npm;C:\node;.;C:\t\ws", &cwds)).unwrap();
        assert_eq!(p, ferrum_platform::cli::Program { exec: PathBuf::from(WIN_NODE), pre: vec![script.into_os_string()] });
        for path in [r"C:\t\npm;.;C:\node", r"C:\t\npm;C:\t\ws;C:\node"] {
            let r = launch_terminal("gemini", &[], &w.policy(path, &cwds));
            assert!(matches!(&r, Err(ResolveError::Refused(e)) if e.contains("interpreter `node`")), "{path}: {r:?}");
        }
    }

    /// A bare name that finds a batch file that is not a shim (npm's own `npm.cmd`): refused.
    #[test]
    fn a_batch_file_that_is_not_a_shim_is_refused_on_windows_rules() {
        let w = WinWorld::new();
        w.file(r"C:\t\npm\npm.cmd", &shim_text("npm.cmd"));
        w.file(r"C:\t\x\run.bat", "@ECHO off\r\nnode x.js %*\r\n");
        let refused = Err(ResolveError::Refused(NOT_A_SHIM.to_string()));
        assert_eq!(launch_terminal("npm", &[], &w.policy(r"C:\t\npm;C:\node", &[])), refused);
        assert_eq!(launch_terminal("run", &[], &w.policy(r"C:\t\x;C:\node", &[])), refused);
        assert_eq!(launch_terminal(r"C:\t\x\run.bat", &[], &w.policy(r"C:\node", &[])), refused);
    }

    #[test]
    fn version_check() {
        let reg = builtin();
        let mut init = AgentInit { version: Some("0.109.0".into()), ..Default::default() };
        let adapter = claude_code_adapter();
        assert!(check_version(&adapter, &init).is_ok());
        init.version = Some("0.20.1".into());
        assert!(check_version(&adapter, &init).is_err());
        assert!(check_version(&reg[0], &init).is_ok(), "the native bridge has no adapter version");
    }
}

//! How Ferrum launches the user's own, unmodified `claude`: feature detection from
//! `claude --help` (never by version number), the permission modes Ferrum offers, the
//! launch limits (as data), and the exact argv.
//!
//! Safety rules enforced here (tested):
//! * the permission mode is one of Plan / Ask (manual) / Auto-edit (acceptEdits) / Auto
//!   (`auto`, only as the user's own choice, and then the launch's `chosen_modes` says so);
//!   `bypassPermissions`, `dontAsk` and every dangerous-skip flag are never passed and
//!   cannot be selected;
//! * `--bare` is never passed (it ignores the user's own sign-in);
//! * no environment variable is set here (in particular never `ANTHROPIC_API_KEY`); the
//!   process inherits the user's environment and uses Claude Code's own login. The one
//!   variable a launch may carry is added by the bridge after this plan: a chat's Vault
//!   address (`FERRUM_VAULT_URL`, [`super::vault_env`]).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::LaunchSpec;
pub use crate::registry::LaunchLimits;

/// A permission mode Ferrum offers for Claude Code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Read-only planning (`plan`).
    Plan,
    /// Asks before every edit and command (`manual`, spelled `default` by older CLIs).
    Ask,
    /// Edits files without asking, asks before commands (`acceptEdits`).
    AutoEdit,
    /// Claude Code's own `auto` mode: its safety check approves what it judges safe and
    /// asks (`can_use_tool`) about the rest. Only ever the USER's choice (picked, or the
    /// user's default mode): the bridge never enters it by itself, and the CLI reporting it
    /// without that choice is the unattended case (DANGER, back to Ask).
    Auto,
}

impl Mode {
    /// In the picker's order.
    pub const ALL: [Mode; 4] = [Mode::Ask, Mode::AutoEdit, Mode::Auto, Mode::Plan];

    /// The ACP mode id (also the control-protocol value).
    pub fn id(self) -> &'static str {
        match self {
            Mode::Plan => "plan",
            Mode::Ask => "default",
            Mode::AutoEdit => "acceptEdits",
            Mode::Auto => "auto",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::Plan => "Plan",
            // shown as "Manual"; the id stays `default`
            Mode::Ask => "Manual",
            Mode::AutoEdit => "Auto-edit",
            Mode::Auto => "Auto",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Mode::Plan => "Reads and plans; changes nothing.",
            Mode::Ask => "Asks before every edit and every command.",
            Mode::AutoEdit => "Edits files without asking; still asks before commands.",
            Mode::Auto => "Claude Code's auto mode: its safety check approves what it judges safe and asks you about the rest.",
        }
    }

    /// Parse an ACP / control-protocol / CLI mode value. `bypassPermissions`, `dontAsk`
    /// and unknown values are refused; `auto` parses (whether it was CHOSEN is the
    /// bridge's question, see `ClaudeBridge::cli_reports_mode`).
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "plan" => Some(Mode::Plan),
            "default" | "manual" => Some(Mode::Ask),
            "acceptEdits" => Some(Mode::AutoEdit),
            "auto" => Some(Mode::Auto),
            _ => None,
        }
    }

    /// Acts without asking about at least some actions (the status item's warning colour).
    pub fn unattended(self) -> bool {
        matches!(self, Mode::AutoEdit | Mode::Auto)
    }
}

/// Mode values and flags that must never reach the CLI: one list for the bridges and the
/// server (`crate::launchguard`).
pub use crate::launchguard::{FORBIDDEN_FLAGS, FORBIDDEN_MODES};

/// Placeholder after `--mcp-config` in a launch plan: the seam replaces it with the path of
/// a private file holding [`McpCell`]'s document, or drops both words.
pub const MCP_CONFIG_SLOT: &str = "\u{0}ferrum-mcp-config";

/// The `--mcp-config` document of new `claude` processes (`{"mcpServers": {...}}`), set by
/// the app from the user's choices (`customize::mcp::claude_launch_config`) and read at
/// every spawn. Empty: no MCP server (with `--strict-mcp-config`). The app sets a SOURCE:
/// called on the bridge's spawn thread right before each `claude` starts (it may scan the
/// configuration again, blocking is fine there), so what is passed is computed from the
/// files as they are at that moment.
#[derive(Clone, Default)]
pub struct McpCell(pub std::sync::Arc<std::sync::Mutex<Option<McpSource>>>);

/// Computes the `--mcp-config` document (`None`: no server).
pub type McpSource = std::sync::Arc<dyn Fn() -> Option<String> + Send + Sync>;

impl McpCell {
    /// A fixed document (tests).
    pub fn set(&self, json: Option<String>) {
        self.set_source(json.map(|j| std::sync::Arc::new(move || Some(j.clone())) as McpSource));
    }
    pub fn set_source(&self, s: Option<McpSource>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = s;
    }
    /// The document now (runs the source; never on a UI thread).
    pub fn get(&self) -> Option<String> {
        let s = self.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        s.and_then(|f| f())
    }
}

impl std::fmt::Debug for McpCell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "McpCell({})", if self.0.lock().map(|g| g.is_some()).unwrap_or(false) { "source" } else { "none" })
    }
}

impl PartialEq for McpCell {
    fn eq(&self, o: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &o.0)
    }
}
impl Eq for McpCell {}

/// What the installed CLI supports, read from `claude --help` (and `claude auth --help`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliFeatures {
    /// The spelling of the asking mode `--permission-mode` accepts (`manual` or `default`).
    pub ask_mode_value: String,
    /// `--permission-mode` lists `"auto"` (Claude Code's auto mode).
    pub auto_mode: bool,
    pub setting_sources: bool,
    pub strict_mcp_config: bool,
    pub disallowed_tools: bool,
    pub include_partial_messages: bool,
    /// `--forward-subagent-text`: a subagent's text and thinking are part of the stream too
    /// (without it only its tool calls are).
    pub forward_subagent_text: bool,
    pub permission_prompts: bool,
    pub append_system_prompt: bool,
    /// `--append-system-prompt-file <file>`: hidden in `--help` (defined with `.hideHelp()`
    /// in 2.1.332) but named by the `--bare` description ("--append-system-prompt[-file]");
    /// how Ferrum passes the project's instructions (a private file, never the command line).
    pub append_system_prompt_file: bool,
    pub add_dir: bool,
    pub settings: bool,
    /// `--mcp-config` (the MCP servers Ferrum passes with the safe launch).
    pub mcp_config: bool,
    pub model: bool,
    /// `claude auth login` exists.
    pub auth_login: bool,
    /// Read from real help text (false = assumed defaults).
    pub detected: bool,
    /// `claude --version` (e.g. `2.1.329`), when it could be read.
    pub version: Option<String>,
    /// Why the help text cannot settle whether an option is missing (it was cut at the read
    /// bound, or names the option only where Ferrum's definition rule does not look).
    pub help_uncertain: Option<String>,
}

/// The help text is read up to this many bytes (the probe's bound).
pub const HELP_READ_CAP: usize = 64 * 1024;

/// Claude Code versions this bridge was tested with (inclusive): 2.1.329 verified live.
/// Outside: one visible notice per connection; what the bridge depends on is checked by
/// capability ([`CliFeatures`]), not by number.
pub const TESTED_MIN: (u32, u32, u32) = (2, 1, 329);
pub const TESTED_MAX: (u32, u32, u32) = (2, 1, u32::MAX);

/// `2.1.329 (Claude Code)` -> `2.1.329`.
pub fn version_from_output(out: &str) -> Option<String> {
    let first = out.split_whitespace().next()?;
    crate::bridge::codex::parse_version(first)?;
    Some(first.chars().take(40).collect())
}

/// Is `v` inside [`TESTED_MIN`]..=[`TESTED_MAX`]?
pub fn version_tested(v: &str) -> bool {
    crate::bridge::codex::parse_version(v).is_some_and(|x| x >= TESTED_MIN && x <= TESTED_MAX)
}

/// The launch limits this CLI cannot apply, by flag (empty: all apply).
pub fn missing_limit_flags(features: &CliFeatures, limits: &LaunchLimits) -> Vec<&'static str> {
    let mut m = Vec::new();
    if !features.detected {
        return vec!["--setting-sources", "--strict-mcp-config", "--settings"]
            .into_iter()
            .filter(|f| (*f != "--settings" && limits.user_settings_only) || (*f == "--settings" && limits.no_hooks))
            .collect();
    }
    if limits.user_settings_only {
        if !features.setting_sources {
            m.push("--setting-sources");
        }
        if !features.strict_mcp_config {
            m.push("--strict-mcp-config");
        }
    }
    if limits.no_hooks && !features.settings {
        m.push("--settings");
    }
    m
}

/// `Some(message)` when Ferrum must NOT start this CLI: a launch limit Ferrum promises
/// (project settings, the project's MCP servers and hooks off) cannot be applied. The
/// message names the version, what is missing and the two choices.
pub fn limits_refusal(features: &CliFeatures, limits: &LaunchLimits) -> Option<String> {
    let missing = missing_limit_flags(features, limits);
    if missing.is_empty() {
        return None;
    }
    let version = features.version.as_deref().map(|v| format!("Claude Code {v}")).unwrap_or_else(|| "The installed Claude Code".into());
    let flags = missing.iter().map(|f| format!("`{f}`")).collect::<Vec<_>>().join(", ");
    let what = if let Some(why) = features.help_uncertain.as_deref().filter(|_| features.detected) {
        format!("Ferrum could not verify that {} offers {flags} ({why}; run `claude --help` to check)", version.replace("The installed", "the installed"))
    } else if features.detected {
        format!("{version} does not offer {flags}")
    } else {
        format!("Ferrum could not read `claude --help`, so it cannot tell whether {} offers {flags}", version.replace("The installed", "the installed"))
    };
    Some(format!(
        "{what}, which Ferrum needs to keep this folder's own settings, hooks and MCP servers (.claude/settings*.json, .mcp.json) from loading. Ferrum did not start it. Either: Update Claude Code (`claude update`), or turn on the user setting `ferrum.agent.claude.projectSettings` to run Claude Code with the project's settings, hooks and MCP servers."
    ))
}

impl Default for CliFeatures {
    /// Assumed when the help text could not be read: the flags of Claude Code 2.1.329.
    fn default() -> Self {
        CliFeatures {
            ask_mode_value: "default".into(),
            // not read: not offered (a launch in `auto` would fail on a CLI without it)
            auto_mode: false,
            setting_sources: true,
            strict_mcp_config: true,
            disallowed_tools: true,
            include_partial_messages: true,
            // not read: not assumed (an unknown option would fail the launch)
            forward_subagent_text: false,
            permission_prompts: false,
            append_system_prompt: true,
            // not read: not assumed (the project's instructions are then not loaded, stated)
            append_system_prompt_file: false,
            add_dir: true,
            settings: true,
            mcp_config: true,
            model: true,
            auth_login: true,
            detected: false,
            version: None,
            help_uncertain: None,
        }
    }
}

impl CliFeatures {
    /// Parse `claude --help` (and optionally `claude auth --help`) output.
    pub fn from_help(help: &str, auth_help: Option<&str>) -> CliFeatures {
        // An option counts only where it is DEFINED: a line starting with options, at most
        // slightly indented (`  -x, --flag <v>   description`), not a mention in another
        // option's prose (continuation lines are indented to the description column).
        let has = |flag: &str| {
            help.lines().any(|l| {
                let head = l.trim_start();
                if !head.starts_with('-') || l.len() - head.len() > 4 {
                    return false;
                }
                let spec = head.split("  ").next().unwrap_or("");
                spec.split([',', ' ', '=']).any(|t| t == flag)
            })
        };
        // The permission-mode choices: `(choices: "acceptEdits", "auto", ..., "manual", ...)`.
        let choices = help.find("--permission-mode").map(|i| {
            let rest = &help[i..];
            let end = rest.find(')').unwrap_or(rest.len().min(600));
            rest[..end].to_string()
        });
        let ask_mode_value = match &choices {
            Some(c) if c.contains("\"manual\"") => "manual",
            _ => "default",
        }
        .to_string();
        let auth_login = match auth_help {
            Some(a) => a.lines().any(|l| l.trim_start().starts_with("login")),
            None => help.lines().any(|l| l.trim_start().starts_with("auth ")),
        };
        CliFeatures {
            ask_mode_value,
            auto_mode: choices.as_deref().is_some_and(|c| c.contains("\"auto\"")),
            setting_sources: has("--setting-sources"),
            strict_mcp_config: has("--strict-mcp-config"),
            disallowed_tools: has("--disallowedTools") || has("--disallowed-tools"),
            include_partial_messages: has("--include-partial-messages"),
            forward_subagent_text: has("--forward-subagent-text"),
            permission_prompts: has("--permission-prompts"),
            append_system_prompt: has("--append-system-prompt"),
            append_system_prompt_file: has("--append-system-prompt-file") || help.contains("--append-system-prompt-file") || help.contains("--append-system-prompt[-file]"),
            add_dir: has("--add-dir"),
            settings: has("--settings"),
            mcp_config: has("--mcp-config"),
            model: has("--model"),
            auth_login,
            detected: true,
            version: None,
            help_uncertain: {
                // a limit option missing by the definition rule but present in the text, or
                // a text cut at the read bound: "could not verify", not "does not offer"
                let named_only = ["--setting-sources", "--strict-mcp-config", "--settings"].iter().find(|f| !has(f) && help.contains(**f));
                if let Some(f) = named_only {
                    Some(format!("its help names `{f}` only where Ferrum does not read option definitions (indented more than 4 columns)"))
                } else if help.len() >= HELP_READ_CAP {
                    Some(format!("its help text is longer than the {} KiB Ferrum reads", HELP_READ_CAP >> 10))
                } else {
                    None
                }
            },
        }
    }
}

/// The modes Ferrum offers for Claude Code: Ask, Auto-edit, Auto (where the installed CLI
/// lists `auto`), Plan. Never `bypassPermissions` or `dontAsk`.
pub fn offered_modes(features: &CliFeatures) -> Vec<Mode> {
    Mode::ALL.into_iter().filter(|m| *m != Mode::Auto || features.auto_mode).collect()
}

/// What one launch is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchFor<'a> {
    pub session_id: &'a str,
    /// Continue an existing conversation (`--resume`) instead of starting it.
    pub resume: bool,
    pub mode: Mode,
    pub model: Option<&'a str>,
    pub cwd: &'a Path,
    pub add_dirs: &'a [PathBuf],
    pub append_system_prompt: Option<&'a str>,
}

/// The launch: the spec and the notes the UI should show (limits this CLI cannot apply).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchPlan {
    pub spec: LaunchSpec,
    pub notes: Vec<String>,
}

pub fn plan_launch(program: &Path, features: &CliFeatures, limits: &LaunchLimits, l: &LaunchFor<'_>) -> LaunchPlan {
    let mut a: Vec<String> = vec![
        "-p".into(),
        "--output-format".into(),
        "stream-json".into(),
        "--input-format".into(),
        "stream-json".into(),
        "--verbose".into(),
        // Permission questions come to the host over the control protocol.
        "--permission-prompt-tool".into(),
        "stdio".into(),
    ];
    let mut notes = Vec::new();
    if features.permission_prompts {
        a.extend(["--permission-prompts".into(), "host".into()]);
    }
    if features.include_partial_messages {
        a.push("--include-partial-messages".into());
    }
    if features.forward_subagent_text {
        a.push("--forward-subagent-text".into());
    }
    let mode = l.mode;
    let mode_value = match mode {
        Mode::Ask => features.ask_mode_value.clone(),
        m => m.id().to_string(),
    };
    a.extend(["--permission-mode".into(), mode_value]);
    if l.resume {
        a.extend(["--resume".into(), l.session_id.into()]);
    } else {
        a.extend(["--session-id".into(), l.session_id.into()]);
    }
    // `LaunchLimits` (registry): project settings and the project's MCP servers are
    // loaded only when the user turned `user_settings_only` off in USER settings.
    if !limits.user_settings_only {
        if features.setting_sources {
            a.extend(["--setting-sources".into(), "user,project,local".into()]);
        }
    } else {
        if features.setting_sources {
            // the project source only for its skills / commands / agents (the user's per-folder
            // choice); MCP stays strict and hooks off at the flag level (flag settings override
            // project settings: Claude Code orders sources user < project < local < flag < policy)
            a.extend(["--setting-sources".into(), if limits.project_source { "user,project" } else { "user" }.into()]);
        } else {
            notes.push(
                "This Claude Code version cannot be told to skip project settings: the repository's .claude/settings.json (allow rules, hooks, environment) is loaded."
                    .into(),
            );
        }
        if features.strict_mcp_config {
            a.push("--strict-mcp-config".into());
            // the servers the user's choices make Active (the seam fills the slot with a
            // private file, or removes it when there are none)
            if features.mcp_config {
                a.extend(["--mcp-config".into(), MCP_CONFIG_SLOT.into()]);
            }
        } else {
            notes.push("This Claude Code version cannot be told to skip the repository's .mcp.json: its MCP servers may start.".into());
        }
    }
    if limits.no_hooks {
        if features.settings {
            a.extend(["--settings".into(), r#"{"disableAllHooks":true}"#.into()]);
        } else {
            notes.push("This Claude Code version cannot be told to run no hooks: your own hooks still run.".into());
        }
    }
    let tools: Vec<&str> = limits.disabled_tools.iter().map(String::as_str).filter(|t| !t.is_empty() && t.len() <= 200).collect();
    if !tools.is_empty() {
        if features.disallowed_tools {
            a.push("--disallowedTools".into());
            a.push(tools.join(","));
        } else {
            notes.push(format!("This Claude Code version cannot switch tools off: {} stay available.", tools.join(", ")));
        }
    }
    // `--flag=value` so a value can never be read as a flag.
    if let Some(m) = l.model.filter(|m| features.model && !m.is_empty() && *m != "default" && m.len() <= 200) {
        a.push(format!("--model={m}"));
    }
    if !l.add_dirs.is_empty() && features.add_dir {
        a.push("--add-dir".into());
        a.extend(l.add_dirs.iter().map(|d| d.to_string_lossy().into_owned()));
    }
    if let Some(s) = l.append_system_prompt.filter(|s| features.append_system_prompt && !s.is_empty()) {
        a.push(format!("--append-system-prompt={s}"));
    }
    // Belt and braces: nothing forbidden ever leaves this function; `auto` only as the
    // session's own mode (the user's choice), and then the spawn request says so.
    a.retain(|x| !FORBIDDEN_FLAGS.contains(&x.as_str()));
    let chosen_modes: Vec<String> = if mode == Mode::Auto { vec![Mode::Auto.id().to_string()] } else { Vec::new() };
    debug_assert!(crate::launchguard::forbidden_in_with(&a, &chosen_modes).is_none());
    LaunchPlan {
        spec: LaunchSpec { program: program.to_path_buf(), args: a.into_iter().map(OsString::from).collect(), env: Vec::new(), cwd: Some(l.cwd.to_path_buf()), chosen_modes },
        notes,
    }
}

/// The sign-in instruction (Claude Code's own login; Ferrum never handles credentials).
pub fn sign_in_hint(features: &CliFeatures) -> String {
    if features.auth_login {
        "Claude Code is not signed in. Sign in with Claude Code itself: run `claude` in a terminal and use /login (or run `claude auth login`), then try again. Ferrum uses that sign-in; it never sees your credentials.".into()
    } else {
        "Claude Code is not signed in. Sign in with Claude Code itself: run `claude` in a terminal and use /login, then try again. Ferrum uses that sign-in; it never sees your credentials.".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELP: &str = r#"Options:
  --add-dir <directories...>            More directories Claude can access
  --allow-dangerously-skip-permissions  Enable bypassing all permission checks
  --append-system-prompt <prompt>       Add text to the end of the default
  --bare                                Minimal mode
  --dangerously-skip-permissions        Bypass all permission checks.
  --disallowedTools, --disallowed-tools <tools...>
  --include-partial-messages            Include partial message chunks as they
  --mcp-config <configs...>             Load MCP servers from JSON files or
  --model <model>                       Model for the current session. Use an
  --permission-mode <mode>              Permission mode to use for the session
                                        (choices: "acceptEdits", "auto",
                                        "bypassPermissions", "manual",
                                        "dontAsk", "plan")
  --permission-prompts <target>         Who answers permission prompts with
  --session-id <uuid>                   Use a specific session ID for the
  --setting-sources <sources>           Comma-separated list of setting sources
  --settings <file-or-json>             Settings file or JSON string to load
  --strict-mcp-config                   Only use MCP servers from --mcp-config,
Commands:
  auth                                  Manage authentication
"#;

    fn args(p: &LaunchPlan) -> Vec<String> {
        p.spec.args.iter().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    fn lf<'a>(mode: Mode, cwd: &'a Path) -> LaunchFor<'a> {
        LaunchFor { session_id: "11111111-2222-4333-8444-555555555555", resume: false, mode, model: None, cwd, add_dirs: &[], append_system_prompt: None }
    }

    #[test]
    fn features_from_the_installed_help() {
        let f = CliFeatures::from_help(HELP, None);
        assert_eq!(f.ask_mode_value, "manual");
        assert!(f.setting_sources && f.strict_mcp_config && f.disallowed_tools && f.include_partial_messages && f.permission_prompts);
        assert!(f.auth_login && f.detected);
        // an older CLI: no manual spelling, no setting sources, no strict MCP
        let old = "--permission-mode <mode> (choices: \"acceptEdits\", \"bypassPermissions\", \"default\", \"plan\")\n--mcp-config <x>\n";
        let f = CliFeatures::from_help(old, Some("Commands:\n  logout\n  status\n"));
        assert_eq!(f.ask_mode_value, "default");
        assert!(!f.setting_sources && !f.strict_mcp_config && !f.auth_login);
        // `--settings` must not be found inside `--setting-sources`
        let f = CliFeatures::from_help("--setting-sources <s>\n", None);
        assert!(f.setting_sources && !f.settings);
        // a mention in another option's prose is not a definition (the real 2.1.329 help
        // names --settings and --strict-mcp-config in continuation lines)
        let prose = "  --bare      Minimal mode, skips:\n                                        --settings, --agents, --plugin-dir.\n                                        --strict-mcp-config to skip MCP servers\n  --other x\n";
        let f = CliFeatures::from_help(prose, None);
        assert!(!f.settings && !f.strict_mcp_config, "{f:?}");
        assert_eq!(version_from_output("2.1.329 (Claude Code)\n").as_deref(), Some("2.1.329"));
        assert!(version_tested("2.1.329") && version_tested("2.1.400") && !version_tested("2.0.9") && !version_tested("3.0.0"));
    }

    /// A help text that names a limit option only deep in prose (indented more than the
    /// definition rule allows) or is cut at the read bound says "could not verify", not
    /// "does not offer".
    #[test]
    fn unverifiable_help_says_could_not_verify() {
        let deep = "Options:\n        --setting-sources <s>   Comma-separated list\n  --strict-mcp-config   x\n  --settings <f>   x\n  --output-format <f>\n";
        let f = CliFeatures::from_help(deep, None);
        let r = limits_refusal(&f, &LaunchLimits::default()).unwrap();
        assert!(r.contains("could not verify") && r.contains("--setting-sources") && r.contains("claude --help"), "{r}");
        let mut big = String::from("Options:\n  --output-format <f>\n");
        while big.len() < HELP_READ_CAP {
            big.push_str("  --other-option   filler text for a very long help\n");
        }
        let r = limits_refusal(&CliFeatures::from_help(&big, None), &LaunchLimits::default()).unwrap();
        assert!(r.contains("could not verify") && r.contains("64 KiB"), "{r}");
        let r = limits_refusal(&CliFeatures::from_help("Options:\n  --output-format <f>\n", None), &LaunchLimits::default()).unwrap();
        assert!(r.contains("does not offer"), "{r}");
    }

    /// `raw_member` reads nesting only to a bound.
    #[test]
    fn raw_member_depth_is_bounded() {
        let deep = format!("{{\"a\":{}1{}}}", "[".repeat(super::super::raw::MAX_DEPTH + 10), "]".repeat(super::super::raw::MAX_DEPTH + 10));
        assert_eq!(super::super::raw::raw_member(&deep, &["a"]), None);
        let ok = format!("{{\"a\":{}1{}}}", "[".repeat(10), "]".repeat(10));
        assert!(super::super::raw::raw_member(&ok, &["a"]).is_some());
    }

    #[test]
    fn missing_limit_flags_refuse_the_launch() {
        let f = CliFeatures::from_help(HELP, None);
        assert_eq!(limits_refusal(&f, &LaunchLimits::default()), None);
        let mut old = CliFeatures::from_help("--permission-mode <m>\n--settings x\n", None);
        old.version = Some("2.0.1".into());
        let m = limits_refusal(&old, &LaunchLimits::default()).expect("refused");
        assert!(m.contains("Claude Code 2.0.1") && m.contains("`--setting-sources`, `--strict-mcp-config`") && !m.contains("`--settings`"), "{m}");
        assert!(m.contains("Update Claude Code") && m.contains("ferrum.agent.claude.projectSettings"), "{m}");
        // with project settings on, only the hooks limit is required
        let open = LaunchLimits { user_settings_only: false, ..Default::default() };
        assert_eq!(limits_refusal(&old, &open), None);
        let nothing = CliFeatures::from_help("--permission-mode <m>\n", None);
        assert!(limits_refusal(&nothing, &open).unwrap().contains("`--settings`"));
        // assumed (not read) features never count as support
        let assumed = CliFeatures::default();
        assert!(limits_refusal(&assumed, &LaunchLimits::default()).unwrap().contains("could not read `claude --help`"));
        assert_eq!(limits_refusal(&assumed, &LaunchLimits { user_settings_only: false, no_hooks: false, ..Default::default() }), None);
    }

    #[test]
    fn exact_launch_arguments_with_project_settings_off() {
        let f = CliFeatures::from_help(HELP, None);
        let p = plan_launch(Path::new("/opt/claude"), &f, &LaunchLimits::default(), &lf(Mode::Ask, Path::new("/w")));
        assert_eq!(
            args(&p),
            [
                "-p", "--output-format", "stream-json", "--input-format", "stream-json", "--verbose", "--permission-prompt-tool", "stdio",
                "--permission-prompts", "host", "--include-partial-messages", "--permission-mode", "manual", "--session-id",
                "11111111-2222-4333-8444-555555555555", "--setting-sources", "user", "--strict-mcp-config", "--mcp-config", MCP_CONFIG_SLOT, "--settings",
                "{\"disableAllHooks\":true}"
            ]
        );
        assert!(p.notes.is_empty());
        assert!(p.spec.env.is_empty(), "no environment is set (never ANTHROPIC_API_KEY)");
        assert_eq!(p.spec.cwd.as_deref(), Some(Path::new("/w")));
    }

    /// `--forward-subagent-text` is passed exactly when the help defines it, right after
    /// `--include-partial-messages`; nothing else of the launch changes.
    #[test]
    fn subagent_text_is_forwarded_when_the_help_lists_the_flag() {
        let without = CliFeatures::from_help(HELP, None);
        assert!(!without.forward_subagent_text);
        assert!(!CliFeatures::default().forward_subagent_text, "not read: not assumed");
        let help = HELP.replace("  --include-partial-messages", "  --forward-subagent-text               Forward subagent text and thinking\n  --include-partial-messages");
        let with = CliFeatures::from_help(&help, None);
        assert!(with.forward_subagent_text);
        let l = lf(Mode::Ask, Path::new("/w"));
        let plain = args(&plan_launch(Path::new("/opt/claude"), &without, &LaunchLimits::default(), &l));
        let fwd = args(&plan_launch(Path::new("/opt/claude"), &with, &LaunchLimits::default(), &l));
        assert!(!plain.iter().any(|a| a == "--forward-subagent-text"));
        let at = fwd.iter().position(|a| a == "--forward-subagent-text").expect("passed");
        assert_eq!(fwd[at - 1], "--include-partial-messages");
        let mut rest = fwd.clone();
        rest.remove(at);
        assert_eq!(rest, plain, "the only difference");
        // a mention in prose is not a definition
        let prose = format!("{HELP}                                        see --forward-subagent-text\n");
        assert!(!CliFeatures::from_help(&prose, None).forward_subagent_text);
    }

    #[test]
    fn limits_and_degradation_are_visible() {
        let f = CliFeatures::from_help("--permission-mode <m> (choices: \"default\", \"plan\")\n", None);
        let limits = LaunchLimits { disabled_tools: vec!["WebFetch".into()], ..Default::default() };
        let p = plan_launch(Path::new("/c"), &f, &limits, &lf(Mode::Ask, Path::new("/w")));
        let a = args(&p);
        assert!(a.contains(&"default".to_string()));
        assert!(!a.contains(&"--setting-sources".to_string()));
        assert_eq!(p.notes.len(), 4, "{:?}", p.notes);
        let f = CliFeatures::from_help(HELP, None);
        let limits = LaunchLimits { user_settings_only: false, disabled_tools: vec!["WebFetch".into(), "Bash".into()], ..Default::default() };
        let p = plan_launch(Path::new("/c"), &f, &limits, &LaunchFor { resume: true, model: Some("haiku"), ..lf(Mode::AutoEdit, Path::new("/w")) });
        let a = args(&p).join(" ");
        assert!(a.contains("--setting-sources user,project,local"));
        assert!(!a.contains("--strict-mcp-config"));
        assert!(a.contains("--settings {\"disableAllHooks\":true}"));
        assert!(a.contains("--disallowedTools WebFetch,Bash"));
        assert!(a.contains("--resume 1111"));
        assert!(a.contains("--model=haiku"));
        assert!(a.contains("--permission-mode acceptEdits"));
    }

    #[test]
    fn never_an_unattended_mode_or_skip_flag() {
        for m in ["bypassPermissions", "dontAsk", "", "nonsense"] {
            assert_eq!(Mode::parse(m), None);
        }
        assert_eq!(Mode::parse("auto"), Some(Mode::Auto));
        let f = CliFeatures::from_help(HELP, None);
        assert!(f.auto_mode);
        let open = LaunchLimits { user_settings_only: false, no_hooks: false, ..Default::default() };
        for limits in [LaunchLimits::default(), open] {
            for mode in Mode::ALL {
                let p = plan_launch(Path::new("/c"), &f, &limits, &LaunchFor { model: Some("--dangerously-skip-permissions"), ..lf(mode, Path::new("/w")) });
                for a in args(&p) {
                    assert!(!FORBIDDEN_FLAGS.contains(&a.as_str()), "{a}");
                    // `auto` only for the Auto mode, and then the launch says it was chosen
                    assert!(!FORBIDDEN_MODES.contains(&a.as_str()) || (mode == Mode::Auto && a == "auto"), "{a}");
                }
                assert_eq!(p.spec.chosen_modes.is_empty(), mode != Mode::Auto);
                assert_eq!(crate::launchguard::forbidden_in_with(&args(&p), &p.spec.chosen_modes), None);
                if mode == Mode::Auto {
                    assert!(crate::launchguard::forbidden_in(&args(&p)).is_some(), "without the choice the server refuses it");
                }
            }
        }
        assert_eq!(offered_modes(&f), [Mode::Ask, Mode::AutoEdit, Mode::Auto, Mode::Plan]);
        // a CLI whose help lists no `auto` (or help not read): Auto is not offered
        let old = CliFeatures::from_help("--permission-mode <m> (choices: \"acceptEdits\", \"default\", \"plan\")\n", None);
        assert_eq!(offered_modes(&old), [Mode::Ask, Mode::AutoEdit, Mode::Plan]);
        assert_eq!(offered_modes(&CliFeatures::default()), [Mode::Ask, Mode::AutoEdit, Mode::Plan]);
    }
}

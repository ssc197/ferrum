//! How Ferrum launches the user's own, unmodified `claude`: feature detection from
//! `claude --help` (never by version number), the permission modes Ferrum offers, the
//! launch limits (as data), and the exact argv.
//!
//! Safety rules enforced here (tested):
//! * the permission mode is one of Plan / Ask (manual) / Auto-edit (acceptEdits); the
//!   unattended modes (`bypassPermissions`, `dontAsk`, `auto`) and every
//!   dangerous-skip flag are never passed and cannot be selected;
//! * `--bare` is never passed (it ignores the user's own sign-in);
//! * no environment variable is set (in particular never `ANTHROPIC_API_KEY`); the
//!   process inherits the user's environment and uses Claude Code's own login.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::seam_local::LaunchSpec;

/// A permission mode Ferrum offers for Claude Code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Read-only planning (`plan`).
    Plan,
    /// Asks before every edit and command (`manual`, spelled `default` by older CLIs).
    Ask,
    /// Edits files without asking, asks before commands (`acceptEdits`).
    AutoEdit,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::Ask, Mode::AutoEdit, Mode::Plan];

    /// The ACP mode id (also the control-protocol value).
    pub fn id(self) -> &'static str {
        match self {
            Mode::Plan => "plan",
            Mode::Ask => "default",
            Mode::AutoEdit => "acceptEdits",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::Plan => "Plan",
            Mode::Ask => "Ask",
            Mode::AutoEdit => "Auto-edit",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Mode::Plan => "Read-only planning: Claude Code looks around and proposes a plan, it changes nothing.",
            Mode::Ask => "Asks before every edit and every command.",
            Mode::AutoEdit => "Edits files WITHOUT asking you; still asks before commands.",
        }
    }

    /// Parse an ACP / control-protocol / CLI mode value. Unattended modes are refused.
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "plan" => Some(Mode::Plan),
            "default" | "manual" => Some(Mode::Ask),
            "acceptEdits" => Some(Mode::AutoEdit),
            _ => None,
        }
    }
}

/// Mode values that must never reach the CLI.
pub const FORBIDDEN_MODES: [&str; 3] = ["bypassPermissions", "dontAsk", "auto"];
/// Flags that must never reach the CLI.
pub const FORBIDDEN_FLAGS: [&str; 3] = ["--dangerously-skip-permissions", "--allow-dangerously-skip-permissions", "--bare"];

/// What the installed CLI supports, read from `claude --help` (and `claude auth --help`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliFeatures {
    /// The spelling of the asking mode `--permission-mode` accepts (`manual` or `default`).
    pub ask_mode_value: String,
    pub setting_sources: bool,
    pub strict_mcp_config: bool,
    pub disallowed_tools: bool,
    pub include_partial_messages: bool,
    pub permission_prompts: bool,
    pub append_system_prompt: bool,
    pub add_dir: bool,
    pub settings: bool,
    pub model: bool,
    /// `claude auth login` exists.
    pub auth_login: bool,
    /// Read from real help text (false = assumed defaults).
    pub detected: bool,
}

impl Default for CliFeatures {
    /// Assumed when the help text could not be read: the flags of Claude Code 2.1.329.
    fn default() -> Self {
        CliFeatures {
            ask_mode_value: "default".into(),
            setting_sources: true,
            strict_mcp_config: true,
            disallowed_tools: true,
            include_partial_messages: true,
            permission_prompts: false,
            append_system_prompt: true,
            add_dir: true,
            settings: true,
            model: true,
            auth_login: true,
            detected: false,
        }
    }
}

impl CliFeatures {
    /// Parse `claude --help` (and optionally `claude auth --help`) output.
    pub fn from_help(help: &str, auth_help: Option<&str>) -> CliFeatures {
        let has = |flag: &str| {
            help.match_indices(flag).any(|(i, _)| {
                let after = help[i + flag.len()..].chars().next();
                !matches!(after, Some(c) if c.is_ascii_alphanumeric() || c == '-')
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
            setting_sources: has("--setting-sources"),
            strict_mcp_config: has("--strict-mcp-config"),
            disallowed_tools: has("--disallowedTools") || has("--disallowed-tools"),
            include_partial_messages: has("--include-partial-messages"),
            permission_prompts: has("--permission-prompts"),
            append_system_prompt: has("--append-system-prompt"),
            add_dir: has("--add-dir"),
            settings: has("--settings"),
            model: has("--model"),
            auth_login,
            detected: true,
        }
    }
}

/// Launch limits, as data (mirror of the runtime's coming `LaunchLimits`). The default
/// is the safe one for repositories the user did not write: project settings OFF.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct LaunchLimits {
    /// Load the repository's `.claude/settings*.json` (allow rules, hooks, env) and
    /// `.mcp.json`. Off by default; turned on only by a USER-layer setting.
    pub project_settings: bool,
    /// Run no hooks at all (also the user's own).
    pub disable_hooks: bool,
    /// Built-in tools to switch off (`--disallowedTools`).
    pub disallowed_tools: Vec<String>,
    /// Restrictive: only Plan and Ask are offered, hooks are disabled.
    pub restrictive: bool,
}

impl LaunchLimits {
    /// The modes offered under these limits.
    pub fn modes(&self) -> Vec<Mode> {
        if self.restrictive { vec![Mode::Ask, Mode::Plan] } else { Mode::ALL.to_vec() }
    }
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
    let mode = if limits.modes().contains(&l.mode) { l.mode } else { Mode::Ask };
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
    if limits.project_settings {
        if features.setting_sources {
            a.extend(["--setting-sources".into(), "user,project,local".into()]);
        }
    } else {
        if features.setting_sources {
            a.extend(["--setting-sources".into(), "user".into()]);
        } else {
            notes.push(
                "This Claude Code version cannot be told to skip project settings: the repository's .claude/settings.json (allow rules, hooks, environment) is loaded."
                    .into(),
            );
        }
        if features.strict_mcp_config {
            a.push("--strict-mcp-config".into());
        } else {
            notes.push("This Claude Code version cannot be told to skip the repository's .mcp.json: its MCP servers may start.".into());
        }
    }
    if limits.disable_hooks || limits.restrictive {
        if features.settings {
            a.extend(["--settings".into(), r#"{"disableAllHooks":true}"#.into()]);
        } else {
            notes.push("This Claude Code version cannot be told to run no hooks: your own hooks still run.".into());
        }
    }
    let tools: Vec<&str> = limits.disallowed_tools.iter().map(String::as_str).filter(|t| !t.is_empty() && t.len() <= 200).collect();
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
    // Belt and braces: nothing forbidden ever leaves this function.
    a.retain(|x| !FORBIDDEN_FLAGS.contains(&x.as_str()));
    debug_assert!(!a.iter().any(|x| FORBIDDEN_MODES.contains(&x.as_str())));
    LaunchPlan {
        spec: LaunchSpec { program: program.to_path_buf(), args: a.into_iter().map(OsString::from).collect(), env: Vec::new(), cwd: Some(l.cwd.to_path_buf()) },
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
                "11111111-2222-4333-8444-555555555555", "--setting-sources", "user", "--strict-mcp-config"
            ]
        );
        assert!(p.notes.is_empty());
        assert!(p.spec.env.is_empty(), "no environment is set (never ANTHROPIC_API_KEY)");
        assert_eq!(p.spec.cwd.as_deref(), Some(Path::new("/w")));
    }

    #[test]
    fn limits_and_degradation_are_visible() {
        let f = CliFeatures::from_help("--permission-mode <m> (choices: \"default\", \"plan\")\n", None);
        let limits = LaunchLimits { disable_hooks: true, disallowed_tools: vec!["WebFetch".into()], ..Default::default() };
        let p = plan_launch(Path::new("/c"), &f, &limits, &lf(Mode::Ask, Path::new("/w")));
        let a = args(&p);
        assert!(a.contains(&"default".to_string()));
        assert!(!a.contains(&"--setting-sources".to_string()));
        assert_eq!(p.notes.len(), 4, "{:?}", p.notes);
        let f = CliFeatures::from_help(HELP, None);
        let limits = LaunchLimits { project_settings: true, disable_hooks: true, disallowed_tools: vec!["WebFetch".into(), "Bash".into()], ..Default::default() };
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
        for m in ["bypassPermissions", "dontAsk", "auto", "", "nonsense"] {
            assert_eq!(Mode::parse(m), None);
        }
        let f = CliFeatures::from_help(HELP, None);
        let restrictive = LaunchLimits { restrictive: true, ..Default::default() };
        for limits in [LaunchLimits::default(), restrictive.clone()] {
            for mode in Mode::ALL {
                let p = plan_launch(Path::new("/c"), &f, &limits, &LaunchFor { model: Some("--dangerously-skip-permissions"), ..lf(mode, Path::new("/w")) });
                for a in args(&p) {
                    assert!(!FORBIDDEN_FLAGS.contains(&a.as_str()) && !FORBIDDEN_MODES.contains(&a.as_str()), "{a}");
                }
            }
        }
        // restrictive: Auto-edit is not offered and falls back to Ask
        let p = plan_launch(Path::new("/c"), &f, &restrictive, &lf(Mode::AutoEdit, Path::new("/w")));
        assert!(args(&p).join(" ").contains("--permission-mode manual"));
    }
}

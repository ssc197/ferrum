//! What never reaches an agent process, in ONE place: the bridges build their launches
//! without it, and `ferrum-server` refuses a spawn request that contains it
//!
//! * Permission flags that switch the agent's own approvals off.
//! * Environment variables: an agent process gets only the variables of [`ENV_ALLOWED`]
//!   from the request (the bridges set none of their own; the ACP adapters get the path of
//!   the CLI they wrap, resolved by the host); everything else the request names is dropped,
//!   loader and interpreter start-up variables ([`is_injection_var`]) first of all.

/// Flags that must never reach an agent CLI (Claude Code, Codex).
pub const FORBIDDEN_FLAGS: [&str; 5] = ["--dangerously-skip-permissions", "--allow-dangerously-skip-permissions", "--bare", "--dangerously-bypass-approvals-and-sandbox", "--yolo"];

/// Permission-mode / sandbox values that must never reach an agent CLI.
pub const FORBIDDEN_MODES: [&str; 4] = ["bypassPermissions", "dontAsk", "auto", "danger-full-access"];

/// Options whose value is a permission mode / sandbox / approval policy.
const MODE_OPTIONS: [&str; 6] = ["--permission-mode", "--sandbox", "-s", "--ask-for-approval", "-a", "--approval-mode"];

/// Why an argument list may not be passed to an agent (`None`: it may): a forbidden flag
/// anywhere (also as `--flag=value`), or a forbidden mode as the value of a mode option
/// (`--permission-mode bypassPermissions`, `--permission-mode=dontAsk`, `-s danger-full-access`).
pub fn forbidden_in<S: AsRef<str>>(args: &[S]) -> Option<String> {
    for (i, a) in args.iter().map(AsRef::as_ref).enumerate() {
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) => (n, Some(v)),
            None => (a, None),
        };
        if FORBIDDEN_FLAGS.contains(&name) {
            return Some(a.to_string());
        }
        if MODE_OPTIONS.contains(&name) {
            let value = inline.or_else(|| args.get(i + 1).map(AsRef::as_ref)).unwrap_or("");
            if FORBIDDEN_MODES.contains(&value) {
                return Some(format!("{name} {value}"));
            }
        }
    }
    None
}

/// The environment variables a spawn request may set for an agent process.
pub const ENV_ALLOWED: &[&str] = &["CLAUDE_CODE_EXECUTABLE", "CODEX_PATH"];

/// A variable that makes a loader, a runtime or a shell run code of its own choosing
/// (`LD_PRELOAD`, `DYLD_INSERT_LIBRARIES`, `NODE_OPTIONS`, `PYTHONSTARTUP`, `BASH_ENV`, …).
pub fn is_injection_var(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    n.starts_with("LD_")
        || n.starts_with("DYLD_")
        || n.starts_with("NODE_")
        || n.starts_with("PYTHON")
        || n.starts_with("PERL")
        || n.starts_with("RUBY")
        || n.starts_with("GIT_")
        || n.starts_with("NPM_CONFIG")
        || matches!(n.as_str(), "BASH_ENV" | "ENV" | "ZDOTDIR" | "PROMPT_COMMAND" | "SHELLOPTS" | "BASHOPTS" | "IFS" | "PATH" | "HOME" | "JAVA_TOOL_OPTIONS" | "_JAVA_OPTIONS" | "DOTNET_STARTUP_HOOKS" | "LUA_INIT" | "TCLLIBPATH" | "PS4" | "EDITOR" | "VISUAL" | "PAGER" | "BROWSER")
}

/// May a spawn request set `name`? Only the allow-listed ones, never an injection variable.
pub fn env_allowed(name: &str) -> bool {
    ENV_ALLOWED.contains(&name) && !is_injection_var(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forbidden_arguments_and_variables() {
        for a in [&["--dangerously-skip-permissions"][..], &["--allow-dangerously-skip-permissions"], &["-p", "--bare"], &["--yolo"], &["--dangerously-bypass-approvals-and-sandbox"], &["--permission-mode=bypassPermissions"], &["--permission-mode", "dontAsk"], &["--permission-mode", "auto"], &["--sandbox=danger-full-access"], &["-s", "danger-full-access"], &["--bare=1"]] {
            assert!(forbidden_in(a).is_some(), "{a:?}");
        }
        for a in [&["-p", "--permission-mode=default"][..], &["--permission-mode", "manual"], &["--setting-sources", "user"], &["app-server"], &["--model=sonnet"], &["--color", "auto"], &["auto"]] {
            assert!(forbidden_in(a).is_none(), "{a:?}");
        }
        for v in ["LD_PRELOAD", "ld_library_path", "DYLD_INSERT_LIBRARIES", "NODE_OPTIONS", "PYTHONSTARTUP", "PYTHONPATH", "BASH_ENV", "ENV", "PERL5OPT", "RUBYOPT", "GIT_SSH_COMMAND", "JAVA_TOOL_OPTIONS", "PATH"] {
            assert!(is_injection_var(v) && !env_allowed(v), "{v}");
        }
        assert!(env_allowed("CLAUDE_CODE_EXECUTABLE") && env_allowed("CODEX_PATH"));
        assert!(!env_allowed("FOO") && !env_allowed("ANTHROPIC_BASE_URL"));
    }
}

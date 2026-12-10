//! What never reaches an agent process, in ONE place: the bridges build their launches
//! without it, and `ferrum-server` refuses a spawn request that contains it (the server does not take the client's word for it).
//!
//! * Permission flags that switch the agent's own approvals off.
//! * Environment variables: an agent process gets only the variables of [`ENV_ALLOWED`]
//!   from the request (the bridges set none of their own but the Claude bridge's Vault
//!   address, [`VAULT_URL_VAR`], which a remote spawn passes only in its exact shape for the
//!   host's own relay port ([`env_allowed_value`]); the ACP adapters get
//!   the path of the CLI they wrap, resolved by the host); everything else the request names
//!   is dropped, loader and interpreter start-up variables ([`is_injection_var`]) first of
//!   all. The Vault address is never inherited ([`crate::transport::vault_env_of`]) and its
//!   shape is defined once ([`vault_url_port`]).

/// Flags that must never reach an agent CLI (Claude Code, Codex).
pub const FORBIDDEN_FLAGS: [&str; 5] = ["--dangerously-skip-permissions", "--allow-dangerously-skip-permissions", "--bare", "--dangerously-bypass-approvals-and-sandbox", "--yolo"];

/// Permission-mode / sandbox values that must never reach an agent CLI.
pub const FORBIDDEN_MODES: [&str; 4] = ["bypassPermissions", "dontAsk", "auto", "danger-full-access"];

/// Forbidden modes the USER may choose (Claude Code's `auto`, picked in the mode picker or
/// set as the user's default mode): allowed only when the spawn request says the user chose
/// it ([`forbidden_in_with`]). `bypassPermissions`, `dontAsk` and `danger-full-access` are
/// never allowed, whatever the request says.
pub const USER_CHOOSABLE_MODES: [&str; 1] = ["auto"];

/// Options whose value is a permission mode / sandbox / approval policy.
const MODE_OPTIONS: [&str; 6] = ["--permission-mode", "--sandbox", "-s", "--ask-for-approval", "-a", "--approval-mode"];

/// Why an argument list may not be passed to an agent (`None`: it may): a forbidden flag
/// anywhere (also as `--flag=value`), or a forbidden mode as the value of a mode option
/// (`--permission-mode bypassPermissions`, `--permission-mode=dontAsk`, `-s danger-full-access`).
pub fn forbidden_in<S: AsRef<str>>(args: &[S]) -> Option<String> {
    forbidden_in_with(args, &[] as &[&str])
}

/// [`forbidden_in`], except that a mode of [`USER_CHOOSABLE_MODES`] named in `chosen` (the
/// modes the user chose, carried by the spawn request) may be the value of a mode option.
pub fn forbidden_in_with<S: AsRef<str>, C: AsRef<str>>(args: &[S], chosen: &[C]) -> Option<String> {
    let chosen_ok = |v: &str| USER_CHOOSABLE_MODES.contains(&v) && chosen.iter().any(|c| c.as_ref() == v);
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
            if FORBIDDEN_MODES.contains(&value) && !chosen_ok(value) {
                return Some(format!("{name} {value}"));
            }
        }
    }
    None
}

/// The environment variables a spawn request may set for an agent process.
pub const ENV_ALLOWED: &[&str] = &["CLAUDE_CODE_EXECUTABLE", "CODEX_PATH"];

/// The variable that gives an agent process the address of Ferrum's local Vault endpoint:
/// an address and a per-chat token, never a key. Never inherited:
/// an agent process has it only when its launch sets it, in the shape [`vault_url_port`]
/// accepts.
pub const VAULT_URL_VAR: &str = "FERRUM_VAULT_URL";

/// Is `name` the Vault address variable? (ASCII case ignored: Windows variable names are.)
pub fn is_vault_url_var(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|n| n.eq_ignore_ascii_case(VAULT_URL_VAR))
}

/// The one definition of the Vault address's shape: `Some(port)` exactly for
/// `http://127.0.0.1:<port>/k/<token>`, `<port>` 1 to 5 digits in `1..=65535`, `<token>` 43
/// characters of `[A-Za-z0-9_-]` (256 bits in base64url), and nothing after it (no slash,
/// query or fragment). Every other value: `None`.
pub fn vault_url_port(value: &str) -> Option<u16> {
    let rest = value.strip_prefix("http://127.0.0.1:")?;
    let (port, token) = rest.split_once("/k/")?;
    if port.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) || port.starts_with('0') {
        return None;
    }
    let port: u16 = port.parse().ok()?;
    let token_ok = token.len() == 43 && token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    (port != 0 && token_ok).then_some(port)
}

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

/// May a spawn request set `name` to `value`, for a host whose Vault relay listens on
/// `relay_port` (`None`: it does not listen)? [`VAULT_URL_VAR`] (exactly that name) only by
/// its value's shape ([`vault_url_port`]) and only when its port is `relay_port`: a remote
/// host's server passes its OWN relay listener's port, never one the request names
/// (any other spelling of the name, or any other value, is dropped).
/// Every other name as [`env_allowed`].
pub fn env_allowed_value(name: &str, value: &str, relay_port: Option<u16>) -> bool {
    if is_vault_url_var(name.as_ref()) {
        return name == VAULT_URL_VAR && relay_port.is_some() && vault_url_port(value) == relay_port;
    }
    env_allowed(name)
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
        // the user's choice of `auto` lets `auto` pass, nothing else
        let auto: &[&str] = &["auto"];
        assert!(forbidden_in_with(&["--permission-mode", "auto"], auto).is_none());
        assert!(forbidden_in_with(&["--permission-mode=auto"], auto).is_none());
        for a in [&["--permission-mode", "bypassPermissions"][..], &["--permission-mode", "dontAsk"], &["--dangerously-skip-permissions"], &["-s", "danger-full-access"]] {
            assert!(forbidden_in_with(a, auto).is_some(), "{a:?}");
            assert!(forbidden_in_with(a, &["bypassPermissions", "dontAsk", "danger-full-access"]).is_some(), "{a:?}");
        }
        for v in ["LD_PRELOAD", "ld_library_path", "DYLD_INSERT_LIBRARIES", "NODE_OPTIONS", "PYTHONSTARTUP", "PYTHONPATH", "BASH_ENV", "ENV", "PERL5OPT", "RUBYOPT", "GIT_SSH_COMMAND", "JAVA_TOOL_OPTIONS", "PATH"] {
            assert!(is_injection_var(v) && !env_allowed(v), "{v}");
        }
        assert!(env_allowed("CLAUDE_CODE_EXECUTABLE") && env_allowed("CODEX_PATH"));
        assert!(!env_allowed("FOO") && !env_allowed("ANTHROPIC_BASE_URL"));
    }

    /// A 43-character base64url token (all of its characters' classes).
    const T43: &str = "Az09-_bcdefghijklmnopqrstuvwxyzABCDEFGHIJKL";

    #[test]
    fn the_address_shape_is_exact() {
        assert_eq!(T43.len(), 43);
        let t42 = &T43[..42];
        let t44 = format!("{T43}M");
        assert_eq!(vault_url_port(&format!("http://127.0.0.1:49731/k/{T43}")), Some(49731));
        assert_eq!(vault_url_port(&format!("http://127.0.0.1:1/k/{T43}")), Some(1));
        assert_eq!(vault_url_port(&format!("http://127.0.0.1:65535/k/{T43}")), Some(65535));
        let refused = [
            format!("http://127.0.0.1:0/k/{T43}"),
            format!("http://127.0.0.1:65536/k/{T43}"),
            format!("http://127.0.0.1:100000/k/{T43}"),
            format!("http://127.0.0.1:049731/k/{T43}"),
            format!("http://127.0.0.1:08080/k/{T43}"),
            format!("http://127.0.0.1:00001/k/{T43}"),
            format!("http://127.0.0.1:99999/k/{T43}"),
            format!("http://127.0.0.1:/k/{T43}"),
            format!("http://127.0.0.1/k/{T43}"),
            format!("http://127.0.0.1:+80/k/{T43}"),
            format!("http://127.0.0.1:4973a/k/{T43}"),
            format!("http://127.0.0.1:49731/k/{t42}"),
            format!("http://127.0.0.1:49731/k/{t44}"),
            format!("http://127.0.0.1:49731/k/{T43}/"),
            format!("http://127.0.0.1:49731/k/{T43}/staging-api"),
            format!("http://127.0.0.1:49731/k/{T43}?x=1"),
            format!("http://127.0.0.1:49731/k/{T43}#f"),
            format!("https://127.0.0.1:49731/k/{T43}"),
            format!("http://localhost:49731/k/{T43}"),
            format!("http://127.0.0.2:49731/k/{T43}"),
            format!("http://[::1]:49731/k/{T43}"),
            format!("http://evil.example:49731/k/{T43}"),
            format!("http://user@127.0.0.1:49731/k/{T43}"),
            format!("http://127.0.0.1@evil.example:49731/k/{T43}"),
            format!("HTTP://127.0.0.1:49731/k/{T43}"),
            format!("http://127.0.0.1:49731/K/{T43}"),
            format!("http://127.0.0.1:49731//k/{T43}"),
            format!("http://127.0.0.1:49731/k/{}", T43.replace('A', "+")),
            format!("http://127.0.0.1:49731/k/{}", T43.replace('A', "=")),
            format!("http://127.0.0.1:49731/k/{}", T43.replace('A', "é")),
            format!(" http://127.0.0.1:49731/k/{T43}"),
            format!("http://127.0.0.1:49731/k/{T43} "),
            format!("http://127.0.0.1:49731/k/{T43}\n"),
            "http://127.0.0.1:49731/k/".to_string(),
            String::new(),
        ];
        for v in &refused {
            assert_eq!(vault_url_port(v), None, "{v:?}");
        }
        assert!(is_vault_url_var("FERRUM_VAULT_URL".as_ref()) && is_vault_url_var("ferrum_vault_url".as_ref()));
        assert!(!is_vault_url_var("FERRUM_VAULT_URL_X".as_ref()) && !is_vault_url_var("FERRUM_VAULT".as_ref()));
        // the allow list of a remote spawn is not changed in this task
        assert!(!env_allowed(VAULT_URL_VAR));
    }

    /// The variable passes a remote host's filter only in its exact shape
    /// and only for that host's own relay port; nothing else changes for other names.
    #[test]
    fn the_variable_passes_only_by_its_shape_and_the_relay_port() {
        let url = |port: &str| format!("http://127.0.0.1:{port}/k/{T43}");
        assert!(env_allowed_value(VAULT_URL_VAR, &url("49731"), Some(49731)));
        // another port, no relay, a value of another shape, another spelling of the name
        assert!(!env_allowed_value(VAULT_URL_VAR, &url("49732"), Some(49731)));
        assert!(!env_allowed_value(VAULT_URL_VAR, &url("49731"), None));
        assert!(!env_allowed_value(VAULT_URL_VAR, &format!("{}/", url("49731")), Some(49731)));
        assert!(!env_allowed_value(VAULT_URL_VAR, &url("049731"), Some(49731)));
        assert!(!env_allowed_value(VAULT_URL_VAR, "", Some(49731)));
        assert!(!env_allowed_value("ferrum_vault_url", &url("49731"), Some(49731)));
        assert!(!env_allowed_value("Ferrum_Vault_Url", &url("49731"), Some(49731)));
        // other names: the name rule alone, whatever the value or the relay
        assert!(env_allowed_value("CODEX_PATH", "/usr/bin/codex", None));
        assert!(env_allowed_value("CLAUDE_CODE_EXECUTABLE", "x", Some(1)));
        assert!(!env_allowed_value("LD_PRELOAD", &url("49731"), Some(49731)));
        assert!(!env_allowed_value("ANTHROPIC_BASE_URL", &url("49731"), Some(49731)));
        // the names-only rule is unchanged: the address is never allowed by its name alone
        assert!(!env_allowed(VAULT_URL_VAR));
    }
}

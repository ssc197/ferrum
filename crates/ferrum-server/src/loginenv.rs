//! The user's login-shell environment, adopted as the server's own at startup, so language
//! servers, git and terminals resolve tools exactly as in the user's terminal (`PATH` from
//! rc files, nvm / rustup / asdf / pyenv shims, `SSH_AUTH_SOCK`, ...). The program-
//! resolution rules still apply on top (see `lsp::check_command`).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Environment entries as raw bytes.
pub type EnvVars = Vec<(Vec<u8>, Vec<u8>)>;

const ENV_BEGIN: &[u8] = b"\0FERRUM-ENV-BEGIN\0";
const ENV_END: &[u8] = b"\0FERRUM-ENV-END\0";
/// Most bytes read back from the shell (an environment is a few KiB).
const ENV_CAP: u64 = 1024 * 1024;
const ENV_TIMEOUT: Duration = Duration::from_secs(10);

/// `--printenv`: this process's environment, NUL-separated, between markers (whatever the
/// user's rc files print around it is ignored).
pub fn print_env() {
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    let mut out = Vec::with_capacity(8192);
    out.extend_from_slice(ENV_BEGIN);
    for (k, v) in std::env::vars_os() {
        out.extend_from_slice(k.as_bytes());
        out.push(b'=');
        out.extend_from_slice(v.as_bytes());
        out.push(0);
    }
    out.extend_from_slice(ENV_END);
    let mut so = std::io::stdout().lock();
    let _ = so.write_all(&out);
    let _ = so.flush();
}

/// Parse `--printenv` output out of whatever surrounds it (`None` without both markers).
pub fn parse_env(raw: &[u8]) -> Option<EnvVars> {
    let b = raw.windows(ENV_BEGIN.len()).position(|w| w == ENV_BEGIN)? + ENV_BEGIN.len();
    let e = b + raw[b..].windows(ENV_END.len()).position(|w| w == ENV_END)?;
    let mut v = Vec::new();
    for item in raw[b..=e].split(|&c| c == 0).filter(|s| !s.is_empty()) {
        let Some(i) = item.iter().position(|&c| c == b'=') else { continue };
        if i == 0 {
            continue;
        }
        v.push((item[..i].to_vec(), item[i + 1..].to_vec()));
    }
    Some(v)
}

/// Variables that describe the capturing shell itself, not the user's setup.
const NOT_INHERITED: &[&str] = &["_", "PWD", "OLDPWD", "SHLVL", "FERRUM_SERVER_EXE", "PS1", "PS2", "PROMPT_COMMAND", "TERM", "COLUMNS", "LINES"];

/// Run `shell` once as a login + interactive shell (`-l -i -c` with a FIXED command that
/// re-executes `exe` with `--printenv`; the path reaches the command through an environment
/// variable, nothing is interpolated), in `home`, stdin from `/dev/null`, output to a private
/// temp file capped at 1 MiB, in its own process group, killed after 5 s. Shells with other
/// flags (csh, tcsh, nushell, ...) are not captured.
pub fn capture(shell: &str, home: &Path, exe: &Path) -> Result<EnvVars, String> {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    if !shell.starts_with('/') {
        return Err(format!("login shell `{shell}` is not an absolute path"));
    }
    let name = Path::new(shell).file_name().and_then(|n| n.to_str()).unwrap_or("");
    if !matches!(name, "bash" | "zsh" | "sh" | "dash" | "ksh" | "mksh" | "fish" | "ash") {
        return Err(format!("login shell `{name}` is not supported for environment capture"));
    }
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let out_path = std::env::temp_dir().join(format!("ferrum-env-{}-{nanos:x}", std::process::id()));
    let out = std::fs::OpenOptions::new().write(true).create_new(true).open(&out_path).map_err(|e| e.to_string())?;
    struct Rm(PathBuf);
    impl Drop for Rm {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _rm = Rm(out_path.clone());
    let mut cmd = std::process::Command::new(shell);
    cmd.args(["-l", "-i", "-c", "exec \"$FERRUM_SERVER_EXE\" --printenv"])
        .env("FERRUM_SERVER_EXE", exe)
        .current_dir(if home.is_dir() { home } else { Path::new("/") })
        .stdin(std::process::Stdio::null())
        .stdout(out)
        .stderr(std::process::Stdio::null());
    // A session of its own: no controlling terminal, so an interactive shell (or an rc
    // file) touching "the terminal" fails instead of being stopped by SIGTTOU / SIGTTIN
    // as a background process group would be; its group is also the kill target below.
    // SAFETY: `setsid` is async-signal-safe and the closure touches nothing else.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| format!("cannot start {shell}: {e}"))?;
    let t = Instant::now();
    // Startup only: a bounded wait, not an idle timer.
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if t.elapsed() < ENV_TIMEOUT => std::thread::sleep(Duration::from_millis(5)),
            _ => break None,
        }
    };
    // Whatever the rc files left running in that group goes too.
    // SAFETY: signalling the process group created above.
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.wait();
    if status.is_none() {
        return Err(format!("{shell} did not finish within {} s", ENV_TIMEOUT.as_secs()));
    }
    let mut raw = Vec::new();
    std::fs::File::open(&out_path).map_err(|e| e.to_string())?.take(ENV_CAP).read_to_end(&mut raw).map_err(|e| e.to_string())?;
    // An rc file may make the shell exit non-zero after printing: the markers decide.
    let mut vars = parse_env(&raw).ok_or_else(|| format!("{shell} did not report its environment ({status:?})"))?;
    vars.retain(|(k, _)| !NOT_INHERITED.iter().any(|n| n.as_bytes() == k.as_slice()));
    Ok(vars)
}

pub struct LoginEnvState {
    pub ok: bool,
    pub ms: u32,
    pub error: Option<String>,
    /// The captured variables (UTF-8 ones; others are skipped), applied on top of the
    /// server's own environment for every process it starts.
    pub vars: Vec<(String, String)>,
}

static STATE: std::sync::OnceLock<LoginEnvState> = std::sync::OnceLock::new();
static READY: (std::sync::Mutex<bool>, std::sync::Condvar) = (std::sync::Mutex::new(false), std::sync::Condvar::new());

/// Most time a service waits for the capture before starting a process without it.
pub const WAIT: Duration = Duration::from_secs(10);

fn finish(state: LoginEnvState) {
    let _ = STATE.set(state);
    *READY.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
    READY.1.notify_all();
}

/// Start capturing on a thread of its own (a user's zsh with plugins can take seconds; the
/// handshake must not wait for it). `FERRUM_SERVER_NO_LOGIN_ENV=1` skips it.
pub fn start(shell: String, home: PathBuf) {
    if std::env::var_os("FERRUM_SERVER_NO_LOGIN_ENV").is_some() {
        return finish(LoginEnvState { ok: false, ms: 0, error: Some("disabled".into()), vars: Vec::new() });
    }
    let spawned = std::thread::Builder::new().name("ferrum-login-env".into()).spawn(move || {
        let t = Instant::now();
        let r = std::env::current_exe().map_err(|e| e.to_string()).and_then(|exe| capture(&shell, &home, &exe));
        let ms = t.elapsed().as_millis().min(u32::MAX as u128) as u32;
        finish(match r {
            Ok(vars) => {
                log::info!("login environment of {shell} captured in {ms} ms");
                // never the Vault address, in any spelling
                let vars = vars
                    .into_iter()
                    .filter_map(|(k, v)| Some((String::from_utf8(k).ok()?, String::from_utf8(v).ok()?)))
                    .filter(|(k, _)| !ferrum_agent::launchguard::is_vault_url_var(k.as_ref()))
                    .collect();
                LoginEnvState { ok: true, ms, error: None, vars }
            }
            Err(e) => {
                log::warn!("login environment not captured: {e}");
                LoginEnvState { ok: false, ms, error: Some(e), vars: Vec::new() }
            }
        });
    });
    if let Err(e) = spawned {
        finish(LoginEnvState { ok: false, ms: 0, error: Some(e.to_string()), vars: Vec::new() });
    }
}

/// The capture result, waiting at most `max` for it (`None`: still running).
pub fn wait(max: Duration) -> Option<&'static LoginEnvState> {
    let g = READY.0.lock().unwrap_or_else(|e| e.into_inner());
    let _g = READY.1.wait_timeout_while(g, max, |ready| !*ready).map(|r| r.0).unwrap_or_else(|e| e.into_inner().0);
    STATE.get()
}

/// The captured variables (empty when the capture failed, is disabled or timed out).
pub fn vars() -> &'static [(String, String)] {
    wait(WAIT).map_or(&[], |s| s.vars.as_slice())
}

/// Variables never taken from the login environment into git's: they would point git at
/// another repository, object store or index than the workspace's (an rc file exporting
/// `GIT_DIR` for a dotfiles repository is common). The git hardening of `ferrum-workspace`
/// removes or overrides `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_COMMON_DIR`,
/// `GIT_CONFIG_PARAMETERS`, the pager / editor / askpass / prompt variables and the
/// external diff / ssh / proxy commands on top of whatever base it gets anyway; `GIT_CONFIG*`
/// pointing at the user's own config files is kept (user-level config is trusted, as in the
/// user's terminal).
const GIT_ENV_STRIP: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
    "GIT_PREFIX",
    "GIT_SUPER_PREFIX",
    "GIT_QUARANTINE_PATH",
    "GIT_SHALLOW_FILE",
    "GIT_GRAFT_FILE",
    "GIT_REPLACE_REF_BASE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_CONFIG_PARAMETERS",
];

/// The base environment of git processes: the captured login environment minus
/// [`GIT_ENV_STRIP`]. `None` while the capture runs, or when it failed / is disabled (git
/// then keeps the server's own environment). Never waits.
pub fn git_env() -> Option<ferrum_workspace::git::GitEnv> {
    static GIT_ENV: std::sync::OnceLock<Option<ferrum_workspace::git::GitEnv>> = std::sync::OnceLock::new();
    let st = wait(Duration::ZERO)?;
    GIT_ENV.get_or_init(|| git_env_from(st)).clone()
}

fn git_env_from(st: &LoginEnvState) -> Option<ferrum_workspace::git::GitEnv> {
    if !st.ok {
        return None;
    }
    let vars = st
        .vars
        .iter()
        .filter(|(k, _)| !GIT_ENV_STRIP.contains(&k.as_str()))
        .map(|(k, v)| (k.into(), v.into()))
        .collect::<Vec<(std::ffi::OsString, std::ffi::OsString)>>();
    Some(std::sync::Arc::new(vars))
}

/// `PATH` children get: the captured one, else this process's.
pub fn path() -> String {
    vars().iter().find(|(k, _)| k == "PATH").map(|(_, v)| v.clone()).or_else(|| std::env::var("PATH").ok()).unwrap_or_default()
}

/// WSL interop (Windows programs runnable from the distro) is enabled.
pub fn interop_enabled() -> bool {
    ["/proc/sys/fs/binfmt_misc/WSLInterop", "/proc/sys/fs/binfmt_misc/WSLInterop-late"]
        .iter()
        .any(|p| std::fs::read_to_string(p).is_ok_and(|s| s.lines().next().is_some_and(|l| l.trim() == "enabled")))
}

/// `PATH` without the entries WSL interop appends from Windows (`<automount root><drive>/...`):
/// language servers are resolved among Linux programs only, so a Windows `node.exe` or
/// `rust-analyzer.exe` is never picked and no lookup crawls the slow 9p mount. Terminals
/// keep the full `PATH` (`explorer.exe .` works there).
pub fn linux_only_path(path: &str, automount_root: &str) -> String {
    let root = format!("{}/", automount_root.trim_end_matches('/'));
    path.split(':')
        .filter(|e| {
            let Some(rest) = e.strip_prefix(&root) else { return true };
            let drive = rest.split('/').next().unwrap_or("");
            !(drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic())
        })
        .collect::<Vec<_>>()
        .join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_markers_and_noise() {
        let mut raw = b"motd: welcome\n".to_vec();
        raw.extend_from_slice(ENV_BEGIN);
        raw.extend_from_slice(b"PATH=/a:/b\0EMPTY=\0X=a=b\0=bad\0noeq\0");
        raw.extend_from_slice(ENV_END);
        raw.extend_from_slice(b"logout\n");
        let v = parse_env(&raw).unwrap();
        assert_eq!(v, vec![(b"PATH".to_vec(), b"/a:/b".to_vec()), (b"EMPTY".to_vec(), vec![]), (b"X".to_vec(), b"a=b".to_vec())]);
        assert!(parse_env(b"no markers").is_none());
        let mut cut = ENV_BEGIN.to_vec();
        cut.extend_from_slice(b"A=1\0");
        assert!(parse_env(&cut).is_none(), "truncated output is not trusted");
    }

    #[test]
    fn windows_path_entries_are_stripped() {
        let p = "/home/u/.cargo/bin:/usr/bin:/mnt/c/Windows/system32:/mnt/c/Program Files/nodejs:/mnt/data/bin:/mnt/wsl/x";
        assert_eq!(linux_only_path(p, "/mnt/"), "/home/u/.cargo/bin:/usr/bin:/mnt/data/bin:/mnt/wsl/x");
        assert_eq!(linux_only_path("/win/c/x:/usr/bin", "/win"), "/usr/bin");
    }

    #[test]
    fn git_env_strips_repository_location_variables() {
        let st = LoginEnvState {
            ok: true,
            ms: 1,
            error: None,
            vars: vec![
                ("PATH".into(), "/home/u/bin:/usr/bin".into()),
                ("SSH_AUTH_SOCK".into(), "/tmp/ssh-x/agent.1".into()),
                ("GIT_DIR".into(), "/home/u/.dotfiles".into()),
                ("GIT_WORK_TREE".into(), "/home/u".into()),
                ("GIT_OBJECT_DIRECTORY".into(), "/elsewhere".into()),
                ("GIT_CONFIG_GLOBAL".into(), "/home/u/.config/git/work".into()),
            ],
        };
        let env = git_env_from(&st).unwrap();
        let keys: Vec<String> = env.iter().map(|(k, _)| k.to_string_lossy().into_owned()).collect();
        assert_eq!(keys, ["PATH", "SSH_AUTH_SOCK", "GIT_CONFIG_GLOBAL"]);
        assert!(git_env_from(&LoginEnvState { ok: false, ms: 0, error: Some("x".into()), vars: vec![] }).is_none());
    }

    #[test]
    fn unsupported_shells_are_refused() {
        let home = std::env::temp_dir();
        let exe = Path::new("/bin/true");
        assert!(capture("csh", &home, exe).is_err());
        assert!(capture("/bin/tcsh", &home, exe).is_err());
    }
}

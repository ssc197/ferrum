//! macOS: the `PATH` of the user's login shell, for an app started by launchd.
//!
//! An app opened from Finder, the Dock or Spotlight gets launchd's `PATH`
//! (`/usr/bin:/bin:/usr/sbin:/sbin`), not the one the user's shell rc files build, so a
//! program installed in `~/.local/bin`, `/opt/homebrew/bin` and the like (Claude Code,
//! Codex, language servers) is "not installed" for Ferrum while the terminal finds it.
//! [`adopt`] asks the login shell for its `PATH` once at startup and puts its entries in
//! front of the process's own. The program-resolution policy (`program`) still applies on
//! top: relative and empty entries are dropped here, workspace entries later.

use std::path::Path;
use std::time::{Duration, Instant};

/// Marker around the reported `PATH` (whatever the rc files print around it is ignored).
const MARK: &str = "\u{1f}FERRUM-PATH\u{1f}";
/// The fixed command the shell runs: `printenv` reads the exported `PATH` (fish joins its
/// list with `:` on export), so no shell's own quoting of `$PATH` matters.
const SCRIPT: &str = r"printf '\037FERRUM-PATH\037'; /usr/bin/printenv PATH; printf '\037FERRUM-PATH\037'";
/// Most bytes read back from the shell.
const CAP: u64 = 256 * 1024;
/// Startup waits at most this long for a slow rc file.
const TIMEOUT: Duration = Duration::from_secs(5);

/// The `PATH` between the markers of `raw`, without the trailing newline.
pub fn parse(raw: &[u8]) -> Option<String> {
    let s = String::from_utf8_lossy(raw);
    let b = s.find(MARK)? + MARK.len();
    let e = b + s[b..].find(MARK)?;
    Some(s[b..e].trim_end_matches(['\n', '\r']).to_string())
}

/// `shell`'s entries first, then those of `current` it lacks; relative, empty and repeated
/// entries are dropped.
pub fn merge(shell: &str, current: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for e in shell.split(':').chain(current.split(':')) {
        if e.starts_with('/') && !out.contains(&e) {
            out.push(e);
        }
    }
    out.join(":")
}

/// Run `shell` as a login + interactive shell with [`SCRIPT`], in `home`, stdin from
/// `/dev/null`, in a session of its own (no controlling terminal), killed with its group
/// after [`TIMEOUT`]. Shells other than the sh / csh-free family are not asked.
#[cfg(unix)]
pub fn capture(shell: &str, home: &Path) -> Result<String, String> {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    if !shell.starts_with('/') {
        return Err(format!("login shell `{shell}` is not an absolute path"));
    }
    let name = Path::new(shell).file_name().and_then(|n| n.to_str()).unwrap_or("");
    if !matches!(name, "bash" | "zsh" | "sh" | "dash" | "ksh" | "mksh" | "fish" | "ash") {
        return Err(format!("login shell `{name}` is not supported for PATH capture"));
    }
    let mut cmd = std::process::Command::new(shell);
    cmd.args(["-l", "-i", "-c", SCRIPT])
        .current_dir(if home.is_dir() { home } else { Path::new("/") })
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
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
    let mut out = child.stdout.take().ok_or("no stdout")?;
    // Read on a thread so a shell that never closes stdout cannot hold startup past TIMEOUT.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut raw = Vec::new();
        let _ = (&mut out).take(CAP).read_to_end(&mut raw);
        let _ = tx.send(raw);
    });
    let t = Instant::now();
    let raw = rx.recv_timeout(TIMEOUT);
    // Whatever the rc files left running in that group goes too.
    // SAFETY: signalling the process group created above.
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.wait();
    let raw = raw.map_err(|_| format!("{shell} did not report its PATH within {} s", TIMEOUT.as_secs()))?;
    log::debug!("login PATH of {shell} read in {} ms", t.elapsed().as_millis());
    parse(&raw).ok_or_else(|| format!("{shell} did not report its PATH"))
}

/// The user's login shell: `$SHELL`, else the user database's.
#[cfg(target_os = "macos")]
fn user_shell() -> Option<String> {
    if let Some(s) = std::env::var("SHELL").ok().filter(|s| s.starts_with('/')) {
        return Some(s);
    }
    // SAFETY: getpwuid returns a pointer into static storage or null; read at once.
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if pw.is_null() || (*pw).pw_shell.is_null() {
            return None;
        }
        let s = std::ffi::CStr::from_ptr((*pw).pw_shell).to_string_lossy().into_owned();
        s.starts_with('/').then_some(s)
    }
}

/// When this process was started by launchd (parent pid 1: Finder, the Dock, Spotlight,
/// `open`), replace `PATH` with the login shell's entries followed by its own. Started from
/// a terminal, the inherited `PATH` is already the user's and nothing runs.
/// `FERRUM_NO_LOGIN_PATH=1` skips it.
///
/// # Safety
/// Sets an environment variable: call it while the process is single-threaded (the reader
/// thread it starts itself is finished or detached and does not touch the environment).
#[cfg(target_os = "macos")]
pub unsafe fn adopt() {
    // SAFETY: getppid cannot fail.
    if unsafe { libc::getppid() } != 1 || std::env::var_os("FERRUM_NO_LOGIN_PATH").is_some() {
        return;
    }
    let Some(shell) = user_shell() else { return };
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_else(|| "/".into());
    match capture(&shell, &home) {
        Ok(p) => {
            let current = std::env::var("PATH").unwrap_or_default();
            let merged = merge(&p, &current);
            if !merged.is_empty() {
                // SAFETY: the caller guarantees no other thread reads the environment.
                unsafe { std::env::set_var("PATH", &merged) };
            }
        }
        Err(e) => log::warn!("login shell PATH not adopted: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_between_markers_ignoring_rc_noise() {
        let raw = b"welcome!\n\x1fFERRUM-PATH\x1f/a/bin:/usr/bin\n\x1fFERRUM-PATH\x1fbye";
        assert_eq!(parse(raw).as_deref(), Some("/a/bin:/usr/bin"));
        assert_eq!(parse(b"no markers"), None);
        assert_eq!(parse(b"\x1fFERRUM-PATH\x1f/a"), None);
    }

    #[test]
    fn merge_puts_shell_first_and_drops_relative_and_repeats() {
        assert_eq!(merge("/h/.local/bin:.:/usr/bin::bin", "/usr/bin:/bin:/sbin"), "/h/.local/bin:/usr/bin:/bin:/sbin");
        assert_eq!(merge("", "/usr/bin"), "/usr/bin");
    }

    #[cfg(unix)]
    #[test]
    fn captures_from_sh() {
        let p = capture("/bin/sh", Path::new("/")).unwrap();
        assert!(p.split(':').any(|e| e.starts_with('/')), "{p}");
    }

    #[cfg(unix)]
    #[test]
    fn refuses_relative_and_unknown_shells() {
        assert!(capture("sh", Path::new("/")).is_err());
        assert!(capture("/bin/csh", Path::new("/")).is_err());
    }
}

//! Process setup (stdio, subreaper, descendant cleanup) and the control channel.

use crate::conv::{rp, stamp_of};
use crate::host::Host;
use ferrum_remote_proto::msg::{self, Msg, code};
use ferrum_remote_proto::version::{CAPABILITIES, MIN_COMPATIBLE, PROTOCOL_VERSION};
use ferrum_remote_proto::{Link, RemotePath, frame::CONTROL};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Take the protocol pipe off fds 0 / 1 and put `/dev/null` on fd 0 and stderr on fd 1:
/// nothing the server starts (git, language servers, a stray `println!`) can then read
/// protocol bytes from our stdin or write garbage into our stdout.
#[cfg(unix)]
pub fn take_stdio() -> std::io::Result<(File, File)> {
    use std::os::fd::FromRawFd;
    // SAFETY: plain fd syscalls on fds this process owns; each new fd is checked.
    unsafe {
        let inp = libc::fcntl(0, libc::F_DUPFD_CLOEXEC, 3);
        let out = libc::fcntl(1, libc::F_DUPFD_CLOEXEC, 3);
        if inp < 0 || out < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
        if null >= 0 {
            libc::dup2(null, 0);
            libc::close(null);
        }
        libc::dup2(2, 1);
        Ok((File::from_raw_fd(inp), File::from_raw_fd(out)))
    }
}

/// Orphaned descendants (a daemonizing build tool, a backgrounded shell job) are reparented
/// to us instead of init, so shutdown can find and kill them.
#[cfg(unix)]
pub fn become_subreaper() {
    #[cfg(target_os = "linux")]
    // SAFETY: prctl with integer arguments.
    unsafe {
        libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0);
    }
}

/// Direct children of this process (from `/proc`).
#[cfg(unix)]
pub fn children() -> Vec<i32> {
    let me = std::process::id() as i32;
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir("/proc") else { return out };
    for e in rd.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else { continue };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { continue };
        // pid (comm) state ppid ...: comm may contain spaces and parentheses.
        let Some(rest) = stat.rfind(')').map(|i| &stat[i + 1..]) else { continue };
        let mut f = rest.split_whitespace();
        let state = f.next();
        let ppid = f.next().and_then(|p| p.parse::<i32>().ok());
        if ppid == Some(me) && state != Some("Z") {
            out.push(pid);
        }
    }
    out
}

/// Kill every remaining descendant: SIGTERM to each child's process group and the child,
/// reap, SIGKILL whatever is left after `grace`. Repeats while reparented orphans appear.
#[cfg(unix)]
pub fn kill_descendants(grace: Duration) {
    let reap = || {
        // SAFETY: non-blocking waitpid on any child.
        while unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } > 0 {}
    };
    let deadline = Instant::now() + grace;
    let mut sig = libc::SIGTERM;
    loop {
        reap();
        let kids = children();
        if kids.is_empty() {
            return;
        }
        for pid in &kids {
            // SAFETY: signalling our own children / their groups.
            unsafe {
                let pg = libc::getpgid(*pid);
                if pg > 0 && pg != libc::getpgrp() {
                    libc::kill(-pg, sig);
                }
                libc::kill(*pid, sig);
            }
        }
        std::thread::sleep(Duration::from_millis(20));
        if Instant::now() >= deadline {
            if sig == libc::SIGKILL {
                reap();
                if Instant::now() >= deadline + grace {
                    log::warn!("processes left after shutdown: {:?}", children());
                    return;
                }
            }
            sig = libc::SIGKILL;
        }
    }
}

/// See `loginenv`: the user's shell ($SHELL, else /etc/passwd) and home.
#[cfg(unix)]
pub fn start_login_env() {
    let (_, pw_home, pw_shell) = passwd_entry();
    let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or(pw_shell);
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(pw_home));
    crate::loginenv::start(shell, home);
}

fn read_trim(p: &str) -> String {
    std::fs::read_to_string(p).map(|s| s.trim().to_string()).unwrap_or_default()
}

fn os_release() -> (String, String, String) {
    let text = std::fs::read_to_string("/etc/os-release").or_else(|_| std::fs::read_to_string("/usr/lib/os-release")).unwrap_or_default();
    let get = |k: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('=')))
            .map(|v| v.trim().trim_matches('"').to_string())
            .unwrap_or_default()
    };
    (get("PRETTY_NAME"), get("ID"), get("VERSION_ID"))
}

/// `[automount] root = ...` from `/etc/wsl.conf` (default `/mnt/`).
pub fn automount_root() -> String {
    let text = std::fs::read_to_string("/etc/wsl.conf").unwrap_or_default();
    let mut in_auto = false;
    for l in text.lines() {
        let l = l.trim();
        if l.starts_with('[') {
            in_auto = l.eq_ignore_ascii_case("[automount]");
            continue;
        }
        if in_auto
            && let Some((k, v)) = l.split_once('=')
            && k.trim().eq_ignore_ascii_case("root")
        {
            let v = v.trim().trim_matches('"');
            if v.starts_with('/') {
                return if v.ends_with('/') { v.to_string() } else { format!("{v}/") };
            }
        }
    }
    "/mnt/".into()
}

fn libc_name() -> String {
    if cfg!(target_env = "musl") {
        return "musl (static)".into();
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: returns a static NUL-terminated string.
        let v = unsafe { std::ffi::CStr::from_ptr(gnu_get_libc_version()) };
        return format!("glibc {}", v.to_string_lossy());
    }
    #[allow(unreachable_code)]
    "unknown".into()
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
unsafe extern "C" {
    fn gnu_get_libc_version() -> *const std::ffi::c_char;
}

#[cfg(unix)]
fn passwd_entry() -> (String, String, String) {
    // name, home, shell from /etc/passwd for our uid (getpwuid would need NSS; this is
    // only a fallback for unset environment variables).
    // SAFETY: getuid cannot fail.
    let uid = unsafe { libc::getuid() };
    let text = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    for l in text.lines() {
        let f: Vec<&str> = l.split(':').collect();
        if f.len() >= 7 && f[2].parse::<u32>().ok() == Some(uid) {
            return (f[0].into(), f[5].into(), f[6].into());
        }
    }
    (String::new(), String::new(), String::new())
}

#[cfg(unix)]
pub fn env_info(id: u64) -> msg::EnvInfo {
    let (pw_name, pw_home, pw_shell) = passwd_entry();
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(&pw_home));
    let (os_pretty, os_id, os_version) = os_release();
    let login = crate::loginenv::wait(Duration::ZERO);
    let kernel = read_trim("/proc/sys/kernel/osrelease");
    // WSL2 kernels: `...-microsoft-standard-WSL2`; WSL1 reports e.g. `4.4.0-19041-Microsoft`.
    let wsl2 = kernel.contains("WSL2") || kernel.contains("microsoft-standard");
    msg::EnvInfo {
        id,
        home: rp(&home),
        shell: std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or(pw_shell),
        user: std::env::var("USER").ok().filter(|s| !s.is_empty()).unwrap_or(pw_name),
        // SAFETY: getuid cannot fail.
        uid: unsafe { libc::getuid() },
        distro: std::env::var("WSL_DISTRO_NAME").unwrap_or_default(),
        os_pretty,
        os_id,
        os_version,
        kernel,
        arch: std::env::consts::ARCH.into(),
        libc: libc_name(),
        automount_root: automount_root(),
        wsl2,
        server_version: crate::VERSION.into(),
        build_id: crate::build_id(),
        pid: std::process::id(),
        temp_dir: rp(&std::env::temp_dir()),
        interop: crate::loginenv::interop_enabled(),
        // Never waits: a capture still running is reported as such.
        login_env: login.is_some_and(|l| l.ok),
        login_env_ms: login.map_or(0, |l| l.ms),
        login_env_error: match login {
            Some(l) => l.error.clone(),
            None => Some("pending".into()),
        },
        path: match login {
            Some(_) => crate::loginenv::path(),
            None => std::env::var("PATH").unwrap_or_default(),
        },
    }
}

#[cfg(unix)]
fn writable(p: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(p.as_os_str().as_bytes()) else { return false };
    // SAFETY: valid NUL-terminated path.
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

#[cfg(unix)]
pub fn readonly(p: &Path, md: &std::fs::Metadata) -> bool {
    md.permissions().readonly() || !writable(p)
}

#[cfg(unix)]
fn path_info(id: u64, path: &RemotePath, canonicalize: bool) -> msg::PathInfo {
    let p = path.to_native();
    let lmd = std::fs::symlink_metadata(&p);
    let md = std::fs::metadata(&p);
    let kind = match (&lmd, &md) {
        (Err(_), _) => 0,
        (Ok(_), Ok(m)) if m.is_file() => 1,
        (Ok(_), Ok(m)) if m.is_dir() => 2,
        (Ok(l), Err(_)) if l.file_type().is_symlink() => 3,
        _ => 4,
    };
    let canonical = if canonicalize { std::fs::canonicalize(&p).ok().map(|c| rp(&c)) } else { None };
    msg::PathInfo {
        id,
        kind,
        canonical,
        stamp: md.as_ref().ok().map(stamp_of),
        readonly: md.as_ref().map(|m| readonly(&p, m)).unwrap_or(false),
    }
}

static TEMP_N: AtomicU64 = AtomicU64::new(0);

#[cfg(unix)]
fn mk_temp(host: &Host, prefix: &str) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let clean: String = prefix.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(32).collect();
    for _ in 0..100 {
        let n = TEMP_N.fetch_add(1, Ordering::SeqCst);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        let d = std::env::temp_dir().join(format!("ferrum-{clean}-{}-{n}-{nanos:x}", std::process::id()));
        match std::fs::DirBuilder::new().mode(0o700).create(&d) {
            Ok(()) => {
                host.temps.lock().unwrap_or_else(|e| e.into_inner()).push(d.clone());
                return Ok(d);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("temp name collision"))
}

fn settings_layer(id: u64, root: &RemotePath) -> msg::SettingsLayer {
    let root = root.to_native();
    // The user layer is the client's; only the workspace layer lives here.
    let s = ferrum_workspace::Settings::load(PathBuf::from("/nonexistent/ferrum-remote-user-settings.json"), Some(&root));
    let json = serde_json::Value::Object(s.workspace_layer().clone()).to_string();
    msg::SettingsLayer { id, json, path: s.workspace_path().map(rp), error: None }
}

/// Handle one control-channel message.
#[cfg(unix)]
pub fn control(host: &Arc<Host>, link: &Link, m: Msg) {
    let send = |m: Msg| {
        link.send(CONTROL, &m);
    };
    match m {
        Msg::Hello(h) => {
            if let Err(e) = ferrum_remote_proto::version::check((PROTOCOL_VERSION, MIN_COMPATIBLE), (h.proto, h.min_compat)) {
                log::warn!("client {} ({}): {e}", h.version, h.build_id);
            }
            send(Msg::Welcome(msg::Welcome {
                proto: PROTOCOL_VERSION,
                min_compat: MIN_COMPATIBLE,
                build_id: crate::build_id(),
                version: crate::VERSION.into(),
                caps: CAPABILITIES.iter().map(|s| s.to_string()).collect(),
                pid: std::process::id(),
                arch: std::env::consts::ARCH.into(),
                os: std::env::consts::OS.into(),
            }));
        }
        Msg::Ping(p) => send(Msg::Pong(msg::Pong { id: p.id, payload: p.payload })),
        Msg::EnvQuery(q) => send(Msg::EnvInfo(env_info(q.id))),
        Msg::PathQuery(q) => send(Msg::PathInfo(path_info(q.id, &q.path, q.canonicalize))),
        Msg::SettingsQuery(q) => send(Msg::SettingsLayer(settings_layer(q.id, &q.root))),
        Msg::MkTemp(q) => match mk_temp(host, &q.prefix) {
            Ok(d) => send(Msg::Done(msg::Done { id: q.id, path: Some(rp(&d)) })),
            Err(e) => send(Msg::Error(msg::Error { id: q.id, code: code::IO, message: e.to_string() })),
        },
        Msg::RemoveTemp(q) => {
            let p = q.path.to_native();
            let mut temps = host.temps.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(i) = temps.iter().position(|t| *t == p) {
                temps.remove(i);
                drop(temps);
                let r = std::fs::remove_dir_all(&p);
                send(match r {
                    Ok(()) => Msg::Done(msg::Done { id: q.id, path: None }),
                    Err(e) => Msg::Error(msg::Error { id: q.id, code: code::IO, message: e.to_string() }),
                });
            } else {
                send(Msg::Error(msg::Error { id: q.id, code: code::REFUSED, message: "not a temp dir of this session".into() }));
            }
        }
        Msg::Shutdown(_) => {
            let _ = host.shutdown.send("shutdown requested".into());
        }
        Msg::Cancel(_) | Msg::Pong(_) => {}
        other => {
            if let Some(id) = other.request_id() {
                send(Msg::Error(msg::Error { id, code: code::UNSUPPORTED, message: format!("unsupported request {:#06x}", other.type_id()) }));
            } else {
                log::debug!("ignored control message {}", other.name());
            }
        }
    }
}

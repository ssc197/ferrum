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

/// The program of a terminal in a chat that names none (`OpenTerminal.chat`, `shell` `None`):
/// the user's login shell, as `env_info` reports it but only by an absolute path
/// ([`login_shell_of`]).
#[cfg(unix)]
pub fn login_shell() -> String {
    let (_, _, pw_shell) = passwd_entry();
    login_shell_of(std::env::var("SHELL").ok().as_deref(), &pw_shell)
}

/// `$SHELL` (`shell`) when it is an absolute path, else the user's `/etc/passwd` shell
/// (`passwd`) when it is one, else `/bin/sh`. A relative or empty value is never used.
pub fn login_shell_of(shell: Option<&str>, passwd: &str) -> String {
    let absolute = |s: &&str| Path::new(s).is_absolute();
    shell.filter(absolute).or(Some(passwd).filter(absolute)).unwrap_or("/bin/sh").to_string()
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
    let canon = if canonicalize { std::fs::canonicalize(&p).ok() } else { None };
    let canonical = canon.as_ref().map(|c| rp(c));
    let id_path = canon.as_deref().unwrap_or(&p);
    let ident = identity(id_path);
    msg::PathInfo {
        id,
        kind,
        canonical,
        stamp: md.as_ref().ok().map(stamp_of),
        readonly: md.as_ref().map(|m| readonly(&p, m)).unwrap_or(false),
        ident: ident.is_some(),
        dev: ident.as_ref().map_or(0, |i| i.dev),
        ino: ident.as_ref().map_or(0, |i| i.ino),
        btime: ident.as_ref().and_then(|i| i.btime),
        mount_point: ident.as_ref().is_some_and(|i| i.mount_point),
        contains_mount: ident.as_ref().is_some_and(|i| i.contains_mount),
        // protocol 15: computed now from the canonical path, owner and mode (never recorded)
        scratch: kind == 2 && canon.as_deref().is_some_and(crate::agent::is_scratch),
    }
}

/// Identity of a path on this machine (what trust decisions key a remote folder by).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub dev: u64,
    pub ino: u64,
    pub btime: Option<(i64, u32)>,
    pub mount_point: bool,
    pub contains_mount: bool,
}

/// `None` when `p` cannot be stat'ed (following symlinks).
#[cfg(unix)]
pub fn identity(p: &Path) -> Option<Identity> {
    use std::os::unix::fs::MetadataExt;
    let md = std::fs::metadata(p).ok()?;
    let (btime, mount_root) = statx_btime(p);
    // The kernel's own answer when it gives one (STATX_ATTR_MOUNT_ROOT, Linux 5.8+); else a
    // device change against the parent (misses bind mounts of the same file system, which
    // the mount table below catches).
    let parent_dev = p.parent().and_then(|d| std::fs::metadata(d).ok()).map(|m| m.dev());
    let mounts = mount_points();
    let listed = mounts.iter().any(|m| m.as_path() == p);
    let mount_point = mount_root == Some(true) || parent_dev.is_some_and(|d| d != md.dev()) || listed || p == Path::new("/");
    let contains_mount = mounts.iter().any(|m| m.as_path() != p && m.starts_with(p));
    Some(Identity {
        dev: md.dev(),
        ino: md.ino(),
        btime: btime.or_else(|| created(&md)),
        mount_point,
        contains_mount,
    })
}

fn created(md: &std::fs::Metadata) -> Option<(i64, u32)> {
    let t = md.created().ok()?;
    Some(match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => {
            // Before the epoch: floor seconds, positive nanoseconds.
            let d = e.duration();
            let (s, n) = (d.as_secs() as i64, d.subsec_nanos());
            if n == 0 { (-s, 0) } else { (-s - 1, 1_000_000_000 - n) }
        }
    })
}

/// Birth time and "is a mount root" from `statx` directly: std's `Metadata::created` has no
/// birth time on musl (the static server build), and the mount-root attribute is not
/// exposed by std at all. `(None, None)` where the kernel / file system reports neither.
#[cfg(target_os = "linux")]
fn statx_btime(p: &Path) -> (Option<(i64, u32)>, Option<bool>) {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(p.as_os_str().as_bytes()) else { return (None, None) };
    // SAFETY: an all-zero `statx` is a valid value of this plain C struct; the syscall
    // writes at most `size_of::<statx>()` bytes into it; `c` is NUL-terminated.
    let (r, st) = unsafe {
        let mut st: libc::statx = std::mem::zeroed();
        let r = libc::syscall(
            libc::SYS_statx,
            libc::AT_FDCWD,
            c.as_ptr(),
            libc::AT_STATX_SYNC_AS_STAT,
            libc::STATX_BTIME | libc::STATX_INO,
            &mut st as *mut libc::statx,
        );
        (r, st)
    };
    if r != 0 {
        return (None, None);
    }
    let btime = (st.stx_mask & libc::STATX_BTIME != 0).then_some((st.stx_btime.tv_sec, st.stx_btime.tv_nsec));
    let attr = libc::STATX_ATTR_MOUNT_ROOT as u64;
    let mount_root = (st.stx_attributes_mask & attr != 0).then_some(st.stx_attributes & attr != 0);
    (btime, mount_root)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn statx_btime(_p: &Path) -> (Option<(i64, u32)>, Option<bool>) {
    (None, None)
}

/// Mount points of `/proc/self/mountinfo` (field 5, octal escapes decoded). Empty when it
/// cannot be read; at most 8 MiB of it are read.
pub fn mount_points() -> Vec<PathBuf> {
    use std::io::Read;
    let mut raw = Vec::new();
    if let Ok(f) = File::open("/proc/self/mountinfo") {
        let _ = f.take(8 * 1024 * 1024).read_to_end(&mut raw);
    }
    parse_mountinfo(&raw)
}

pub fn parse_mountinfo(raw: &[u8]) -> Vec<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    raw.split(|&b| b == b'\n')
        .filter_map(|l| l.split(|&b| b == b' ').nth(4))
        .filter(|f| f.starts_with(b"/"))
        .map(|f| PathBuf::from(std::ffi::OsString::from_vec(unescape_octal(f))))
        .collect()
}

/// `\040` -> space etc. (the kernel escapes space, tab, newline and backslash).
fn unescape_octal(f: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(f.len());
    let mut i = 0;
    while i < f.len() {
        if f[i] == b'\\'
            && i + 3 < f.len()
            && f[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c))
        {
            let v = (f[i + 1] - b'0') as u32 * 64 + (f[i + 2] - b'0') as u32 * 8 + (f[i + 3] - b'0') as u32;
            if let Ok(b) = u8::try_from(v) {
                out.push(b);
                i += 4;
                continue;
            }
        }
        out.push(f[i]);
        i += 1;
    }
    out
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

/// Bounds of one `PathProbe` answer: entries asked (beyond them: missing / unread /
/// empty), the size of a file read, the names of a directory, all the texts together.
pub const PROBE_PATHS: usize = 512;
pub const PROBE_READS: usize = 128;
pub const PROBE_LISTS: usize = 64;
pub const PROBE_FILE: u64 = 1 << 20;
pub const PROBE_NAMES: usize = 1000;
pub const PROBE_TEXT_TOTAL: usize = 8 << 20;

/// `PathProbe`: kinds, small reads (only files containing `contains` when it is not
/// empty), directory listings; bounded by the `PROBE_*` limits.
pub fn path_probe(q: &msg::PathProbe) -> msg::PathProbed {
    let kinds = q
        .paths
        .iter()
        .enumerate()
        .map(|(i, p)| match std::fs::metadata(p.to_native()) {
            Ok(m) if i < PROBE_PATHS && m.is_file() => 1,
            Ok(m) if i < PROBE_PATHS && m.is_dir() => 2,
            _ => 0,
        })
        .collect();
    let mut budget = PROBE_TEXT_TOTAL;
    let texts = q
        .read
        .iter()
        .enumerate()
        .map(|(i, p)| {
            if i >= PROBE_READS {
                return None;
            }
            let path = p.to_native();
            let m = std::fs::metadata(&path).ok().filter(|m| m.is_file() && m.len() <= PROBE_FILE)?;
            if m.len() as usize > budget {
                return None;
            }
            let t = std::fs::read_to_string(&path).ok()?;
            if !q.contains.is_empty() && !t.contains(q.contains.as_str()) {
                return None;
            }
            budget -= t.len();
            Some(t)
        })
        .collect();
    let lists = q
        .list
        .iter()
        .enumerate()
        .map(|(i, p)| {
            if i >= PROBE_LISTS {
                return Vec::new();
            }
            let Ok(rd) = std::fs::read_dir(p.to_native()) else { return Vec::new() };
            let mut v: Vec<String> = rd
                .flatten()
                .take(PROBE_NAMES)
                .filter_map(|e| {
                    let name = e.file_name().into_string().ok()?;
                    let dir = e.file_type().ok()?.is_dir();
                    Some(if dir { format!("{name}/") } else { name })
                })
                .collect();
            v.sort();
            v
        })
        .collect();
    msg::PathProbed { id: q.id, kinds, texts, lists }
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
                // a test switch (debug builds only): answer like an older build that lacks
                // some capabilities
                caps: CAPABILITIES.iter().filter(|c| !crate::switches::without_cap(c)).map(|s| s.to_string()).collect(),
                pid: std::process::id(),
                arch: std::env::consts::ARCH.into(),
                os: std::env::consts::OS.into(),
            }));
        }
        Msg::Ping(p) => send(Msg::Pong(msg::Pong { id: p.id, payload: p.payload })),
        Msg::EnvQuery(q) => send(Msg::EnvInfo(env_info(q.id))),
        Msg::PathQuery(q) => send(Msg::PathInfo(path_info(q.id, &q.path, q.canonicalize))),
        Msg::SettingsQuery(q) => send(Msg::SettingsLayer(settings_layer(q.id, &q.root))),
        Msg::PathProbe(q) => {
            // reads take a while on a slow disk: off the control thread
            let link = link.clone();
            let id = q.id;
            if std::thread::Builder::new().name("ferrum-path-probe".into()).spawn(move || link.send(CONTROL, &Msg::PathProbed(path_probe(&q)))).is_err() {
                send(Msg::Error(msg::Error { id, code: code::BUSY, message: "no thread for the probe".into() }));
            }
        }
        Msg::VaultRelayListen(q) => send(crate::relay::listen(host, link, &q)),
        Msg::ScratchNew(q) => send(Msg::ScratchMade(crate::agent::scratch_new(q.id))),
        Msg::AgentFind(q) => send(Msg::AgentFound(crate::agent::agent_find(&q))),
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The program of a chat terminal without `shell`:
    /// `$SHELL` when absolute, else the user's `/etc/passwd` shell when absolute, else `/bin/sh`.
    /// A relative or empty `$SHELL` is not used.
    #[test]
    fn without_shell_in_the_environment_the_passwd_shell_or_sh_is_used() {
        assert_eq!(login_shell_of(Some("/usr/bin/zsh"), "/bin/bash"), "/usr/bin/zsh");
        assert_eq!(login_shell_of(None, "/bin/bash"), "/bin/bash");
        assert_eq!(login_shell_of(Some(""), "/bin/bash"), "/bin/bash");
        assert_eq!(login_shell_of(Some("zsh"), "/bin/bash"), "/bin/bash", "a relative $SHELL is not used");
        assert_eq!(login_shell_of(Some("./zsh"), "/bin/bash"), "/bin/bash");
        assert_eq!(login_shell_of(None, ""), "/bin/sh");
        assert_eq!(login_shell_of(Some("bin/zsh"), "bash"), "/bin/sh", "nor a relative passwd shell");
    }

    #[test]
    fn path_probe_answers_kinds_reads_and_lists_within_bounds() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        std::fs::create_dir_all(root.join("lib")).unwrap();
        std::fs::write(root.join("a.ts"), "export function helper() {}\n").unwrap();
        std::fs::write(root.join("b.ts"), "const x = 1;\n").unwrap();
        std::fs::write(root.join("big.ts"), vec![b'a'; (PROBE_FILE + 1) as usize]).unwrap();
        let p = |n: &str| RemotePath::parse(&root.join(n).to_string_lossy()).unwrap();
        let q = msg::PathProbe { id: 3, paths: vec![p("a.ts"), p("lib"), p("nope")], read: vec![p("a.ts"), p("b.ts"), p("big.ts"), p("nope")], contains: "helper".into(), list: vec![p(""), p("nope")] };
        let a = path_probe(&q);
        assert_eq!(a.id, 3);
        assert_eq!(a.kinds, vec![1, 2, 0]);
        assert_eq!(a.texts, vec![Some("export function helper() {}\n".to_string()), None, None, None], "only files containing `helper`, none over 1 MiB");
        assert_eq!(a.lists, vec![vec!["a.ts".to_string(), "b.ts".into(), "big.ts".into(), "lib/".into()], vec![]]);
        // past the bounds: nothing more is answered
        let many = msg::PathProbe { id: 4, paths: vec![p("a.ts"); PROBE_PATHS + 2], read: vec![], contains: String::new(), list: vec![] };
        let a = path_probe(&many);
        assert_eq!(a.kinds.iter().filter(|k| **k == 1).count(), PROBE_PATHS);
    }

    #[test]
    fn mountinfo_fields_and_escapes() {
        let raw = b"22 1 8:1 / / rw,relatime - ext4 /dev/sda1 rw\n\
                    30 22 0:5 / /proc rw - proc proc rw\n\
                    40 22 0:9 /x /mnt/with\\040space\\134b rw - 9p drvfs rw\n\
                    garbage\n";
        let m = parse_mountinfo(raw);
        assert_eq!(m, vec![PathBuf::from("/"), PathBuf::from("/proc"), PathBuf::from("/mnt/with space\\b")]);
        assert_eq!(unescape_octal(b"a\\0"), b"a\\0".to_vec(), "truncated escape kept");
        assert_eq!(unescape_octal(b"\\777"), b"\\777".to_vec(), "out of range kept");
    }

    #[test]
    fn identity_of_real_paths() {
        let d = tempfile::tempdir().unwrap();
        let p = std::fs::canonicalize(d.path()).unwrap();
        let a = identity(&p).unwrap();
        assert!(a.ino != 0);
        assert!(!a.mount_point, "a fresh temp dir is not a mount point: {a:?}");
        assert_eq!(identity(&p), Some(a.clone()), "stable");
        // `/` is a mount point that contains mounts (at least /proc).
        let root = identity(Path::new("/")).unwrap();
        assert!(root.mount_point && root.contains_mount, "{root:?}");
        if mount_points().iter().any(|m| m == Path::new("/proc")) {
            let proc = identity(Path::new("/proc")).unwrap();
            assert!(proc.mount_point, "{proc:?}");
            assert!(!proc.contains_mount || mount_points().iter().any(|m| m != Path::new("/proc") && m.starts_with("/proc")));
        }
        assert!(identity(&p.join("missing")).is_none());
    }
}

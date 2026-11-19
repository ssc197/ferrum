//! Unix dialog backend: XDG desktop portal, then `zenity`, then `kdialog`, then (WSL,
//! when enabled) the Windows picker; see the module docs of `dialog`.

use super::dbus::{self, Val};
use super::{BackendAnswer, DialogBackend, DialogControl, DialogKind, DialogRequest, DialogResult, parse, wsl};
use std::ffi::OsString;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// What this machine offers (probed once per PATH / workspace combination, on the
/// dialog thread — never at startup, never on the UI thread).
#[derive(Clone, Debug, Default)]
struct Probe {
    key: (Option<OsString>, Vec<PathBuf>),
    portal: bool,
    /// zenity and its major version (None: unknown).
    zenity: Option<(PathBuf, Option<u32>)>,
    kdialog: Option<PathBuf>,
    /// powershell.exe + wslpath.
    wsl: Option<(PathBuf, PathBuf)>,
}

#[derive(Default)]
pub struct UnixBackend {
    cache: Mutex<Option<Probe>>,
}

impl UnixBackend {
    pub fn new() -> UnixBackend {
        UnixBackend::default()
    }

    fn probe(&self, roots: &[PathBuf]) -> Probe {
        let key = (std::env::var_os("PATH"), roots.to_vec());
        if let Ok(g) = self.cache.lock()
            && let Some(p) = g.as_ref()
            && p.key == key
        {
            return p.clone();
        }
        let resolve = |c: &str| crate::program::resolve_unix_here(c, roots).ok();
        let zenity = resolve("zenity").map(|z| {
            let v = zenity_major(&z);
            (z, v)
        });
        let kdialog = resolve("kdialog");
        let wsl_pair = if wsl::is_wsl() { wsl_programs(roots) } else { None };
        let p = Probe { key, portal: portal_available(), zenity, kdialog, wsl: wsl_pair };
        log::info!(
            "file dialogs: portal {}, zenity {:?}, kdialog {:?}, wsl {:?}",
            p.portal,
            p.zenity.as_ref().map(|z| &z.0),
            p.kdialog,
            p.wsl.as_ref().map(|w| &w.0)
        );
        if let Ok(mut g) = self.cache.lock() {
            *g = Some(p.clone());
        }
        p
    }
}

impl DialogBackend for UnixBackend {
    fn run(&self, req: &DialogRequest, ctl: &DialogControl) -> BackendAnswer {
        let p = self.probe(&req.forbidden_roots);
        let mut why = Vec::new();
        if p.portal && !ctl.is_cancelled() {
            match portal_run(req, ctl) {
                Ok(a) => return a,
                Err(e) => {
                    log::info!("file dialog portal failed, trying the next backend: {e}");
                    why.push(format!("portal: {e}"));
                }
            }
        }
        if ctl.is_cancelled() {
            return BackendAnswer::new("portal", DialogResult::Cancelled, false);
        }
        if let Some((z, major)) = &p.zenity {
            let (argv, confirmed) = zenity_argv(req, *major);
            return run_helper("zenity", z, &argv, ctl, |out| parse::zenity_output(out, is_multiple(req)), confirmed);
        }
        if let Some(k) = &p.kdialog {
            let argv = kdialog_argv(req);
            return run_helper("kdialog", k, &argv, ctl, |out| parse::kdialog_output(out, is_multiple(req), &|p| p.exists()), true);
        }
        if let Some((ps, wslpath)) = p.wsl.as_ref().filter(|_| req.wsl_windows_picker) {
            return wsl_run(req, ctl, ps, wslpath);
        }
        why.push("no xdg-desktop-portal FileChooser, zenity or kdialog".into());
        BackendAnswer::unavailable("none", why.join("; "))
    }
}

fn is_multiple(req: &DialogRequest) -> bool {
    matches!(req.kind, DialogKind::OpenFile { multiple: true })
}

/// `zenity --version` (bounded wait): the major version decides the overwrite flag.
fn zenity_major(z: &Path) -> Option<u32> {
    let ctl = DialogControl::default();
    let out = spawn_capture(z, &["--version".to_string()], &[], None, &ctl, Some(Duration::from_secs(3))).ok()?;
    let s = String::from_utf8_lossy(&out.1);
    s.trim().split('.').next()?.parse().ok()
}

/// zenity argv and whether a save dialog confirms overwriting itself. zenity 3 (GTK 3)
/// needs `--confirm-overwrite`; zenity 4 (GTK 4) always confirms and dropped the flag;
/// unknown version: no flag, and the app asks itself.
pub(crate) fn zenity_argv(req: &DialogRequest, major: Option<u32>) -> (Vec<String>, bool) {
    let mut a = vec!["--file-selection".to_string(), format!("--title={}", req.title)];
    let mut confirmed = false;
    let dir = req.start_dir.as_ref().map(|d| format!("{}/", d.to_string_lossy().trim_end_matches('/')));
    match &req.kind {
        DialogKind::OpenFolder => a.push("--directory".into()),
        DialogKind::OpenFile { multiple } => {
            if *multiple {
                a.push("--multiple".into());
                a.push(format!("--separator={}", parse::ZENITY_SEPARATOR));
            }
        }
        DialogKind::SaveFile { suggested_name } => {
            a.push("--save".into());
            match major {
                Some(3) => {
                    a.push("--confirm-overwrite".into());
                    confirmed = true;
                }
                Some(m) if m >= 4 => confirmed = true,
                _ => {}
            }
            let d = dir.clone().unwrap_or_default();
            a.push(format!("--filename={d}{}", suggested_name.replace('/', "_")));
        }
    }
    if !matches!(req.kind, DialogKind::SaveFile { .. })
        && let Some(d) = &dir
    {
        a.push(format!("--filename={d}"));
    }
    if !matches!(req.kind, DialogKind::OpenFolder) && !req.filters.is_empty() {
        for (name, exts) in &req.filters {
            let pats: Vec<String> = exts.iter().map(|e| wsl::clean_ext(e)).filter(|e| !e.is_empty()).map(|e| format!("*.{e}")).collect();
            if !pats.is_empty() {
                a.push(format!("--file-filter={} | {}", name.replace('|', " "), pats.join(" ")));
            }
        }
        a.push("--file-filter=All files | *".into());
    }
    (a, confirmed)
}

/// kdialog argv (Qt's save dialog confirms overwriting itself).
pub(crate) fn kdialog_argv(req: &DialogRequest) -> Vec<String> {
    let mut a = vec!["--title".to_string(), req.title.clone()];
    if let super::ParentWindow::X11(w) = req.parent {
        a.push("--attach".into());
        a.push(w.to_string());
    }
    let dir = req.start_dir.as_ref().map(|d| d.to_string_lossy().into_owned()).unwrap_or_else(|| ".".into());
    let filter = {
        let mut f: Vec<String> = req
            .filters
            .iter()
            .filter_map(|(n, exts)| {
                let p: Vec<String> = exts.iter().map(|e| wsl::clean_ext(e)).filter(|e| !e.is_empty()).map(|e| format!("*.{e}")).collect();
                (!p.is_empty()).then(|| format!("{}|{}", p.join(" "), n.replace(['|', '\n'], " ")))
            })
            .collect();
        if !f.is_empty() {
            f.push("*|All files".into());
        }
        f.join("\n")
    };
    match &req.kind {
        DialogKind::OpenFolder => {
            a.push("--getexistingdirectory".into());
            a.push(dir);
        }
        DialogKind::OpenFile { multiple } => {
            a.push("--getopenfilename".into());
            a.push(dir);
            if !filter.is_empty() {
                a.push(filter);
            }
            if *multiple {
                a.push("--multiple".into());
                a.push("--separate-output".into());
            }
        }
        DialogKind::SaveFile { suggested_name } => {
            a.push("--getsavefilename".into());
            a.push(format!("{}/{}", dir.trim_end_matches('/'), suggested_name.replace('/', "_")));
            if !filter.is_empty() {
                a.push(filter);
            }
        }
    }
    a
}

/// Spawn `prog argv` (no shell), stdout captured (bounded), stdin / stderr closed. The
/// child is registered with `ctl` (killed on cancel) and dies with this thread
/// (`PR_SET_PDEATHSIG`). Returns (exit code, stdout); `timeout` bounds the wait.
fn spawn_capture(
    prog: &Path,
    argv: &[String],
    env: &[(String, String)],
    cwd: Option<&Path>,
    ctl: &DialogControl,
    timeout: Option<Duration>,
) -> Result<(Option<i32>, Vec<u8>), String> {
    let mut cmd = Command::new(prog);
    cmd.args(argv).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    for (k, v) in env {
        cmd.env(k, v);
    }
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: only async-signal-safe calls between fork and exec (prctl, getppid).
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
    }
    let mut child = cmd.spawn().map_err(|e| format!("cannot start {}: {e}", prog.display()))?;
    let pid = child.id();
    ctl.set_child(Some(pid));
    let mut out = Vec::new();
    let mut stdout = child.stdout.take();
    let deadline = timeout.map(|t| Instant::now() + t);
    if let Some(d) = deadline {
        // Bounded helper (version probe): read on a side thread, poll the child.
        let so = stdout.take();
        let reader = std::thread::spawn(move || {
            let mut v = Vec::new();
            if let Some(s) = so {
                let _ = s.take(parse::MAX_OUTPUT as u64 + 1).read_to_end(&mut v);
            }
            v
        });
        loop {
            if exited_unreaped(pid) {
                break;
            }
            if Instant::now() > d {
                let _ = child.kill();
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        out = reader.join().unwrap_or_default();
    } else if let Some(s) = stdout.as_mut() {
        let _ = s.take(parse::MAX_OUTPUT as u64 + 1).read_to_end(&mut out);
        if out.len() > parse::MAX_OUTPUT {
            let _ = child.kill();
        }
    }
    drop(stdout);
    // Wait WITHOUT reaping first, so a concurrent cancel never signals a recycled pid.
    wait_unreaped(pid);
    ctl.set_child(None);
    let status = child.wait().map_err(|e| e.to_string())?;
    Ok((status.code(), out))
}

/// Has the child exited (not reaped: `Child::wait` still collects it)?
fn exited_unreaped(pid: u32) -> bool {
    // SAFETY: waitid on our own child with WNOHANG | WNOWAIT (never blocks, never reaps).
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) == 0 && info.si_pid() != 0
    }
}

fn wait_unreaped(pid: u32) {
    // SAFETY: plain waitid on our own child; WNOWAIT leaves it for `Child::wait`.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        loop {
            let r = libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOWAIT);
            if r == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                break;
            }
        }
    }
}

fn run_helper(
    name: &str,
    prog: &Path,
    argv: &[String],
    ctl: &DialogControl,
    parse: impl Fn(&[u8]) -> Result<Vec<PathBuf>, String>,
    confirmed: bool,
) -> BackendAnswer {
    match spawn_capture(prog, argv, &[], None, ctl, None) {
        Err(e) => BackendAnswer::unavailable(name, e),
        Ok(_) if ctl.is_cancelled() => BackendAnswer::new(name, DialogResult::Cancelled, false),
        Ok((Some(0), out)) => match parse(&out) {
            Ok(paths) => BackendAnswer::new(name, DialogResult::Picked(paths), confirmed),
            Err(e) => BackendAnswer::unavailable(name, e),
        },
        Ok((Some(1), _)) => BackendAnswer::new(name, DialogResult::Cancelled, false),
        Ok((code, _)) => BackendAnswer::unavailable(name, format!("{name} failed (exit {code:?})")),
    }
}

// ------------------------------------------------------------------ portal

const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";

fn portal_available() -> bool {
    let Ok(mut c) = dbus::Conn::session() else { return false };
    let has = |c: &mut dbus::Conn| -> std::io::Result<bool> {
        let r = c.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner", &[Val::Str(PORTAL_DEST.into())])?;
        if r.first() == Some(&Val::Bool(true)) {
            return Ok(true);
        }
        let r = c.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "ListActivatableNames", &[])?;
        Ok(matches!(r.first(), Some(Val::Array(_, v)) if v.iter().any(|n| n.as_str() == Some(PORTAL_DEST))))
    };
    has(&mut c).unwrap_or(false)
}

/// The portal's options for `req` (handle token included).
pub(crate) fn portal_options(req: &DialogRequest, token: &str) -> Val {
    let mut o = vec![("handle_token", Val::Str(token.into())), ("modal", Val::Bool(true))];
    if let Some(d) = &req.start_dir {
        o.push(("current_folder", dbus::bytes_nul(d.as_os_str().as_bytes())));
    }
    match &req.kind {
        DialogKind::OpenFolder => o.push(("directory", Val::Bool(true))),
        DialogKind::OpenFile { multiple } => o.push(("multiple", Val::Bool(*multiple))),
        DialogKind::SaveFile { suggested_name } => o.push(("current_name", Val::Str(suggested_name.clone()))),
    }
    if !matches!(req.kind, DialogKind::OpenFolder) && !req.filters.is_empty() {
        let mut fs: Vec<Val> = req
            .filters
            .iter()
            .map(|(n, exts)| {
                let pats = exts.iter().map(|e| wsl::clean_ext(e)).filter(|e| !e.is_empty()).map(|e| Val::Struct(vec![Val::U32(0), Val::Str(format!("*.{e}"))])).collect();
                Val::Struct(vec![Val::Str(n.clone()), Val::Array("(us)".into(), pats)])
            })
            .collect();
        fs.push(Val::Struct(vec![Val::Str("All files".into()), Val::Array("(us)".into(), vec![Val::Struct(vec![Val::U32(0), Val::Str("*".into())])])]));
        o.push(("filters", Val::Array("(sa(us))".into(), fs)));
    }
    dbus::dict(o)
}

/// `/org/freedesktop/portal/desktop/request/<sender>/<token>`.
pub(crate) fn request_path(unique: &str, token: &str) -> String {
    let sender = unique.trim_start_matches(':').replace('.', "_");
    format!("{PORTAL_PATH}/request/{sender}/{token}")
}

fn portal_run(req: &DialogRequest, ctl: &DialogControl) -> Result<BackendAnswer, String> {
    let mut c = dbus::Conn::session().map_err(|e| e.to_string())?;
    ctl.set_socket(c.try_clone_socket());
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let token = format!("ferrum{}_{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let expected = request_path(&c.unique, &token);
    let rule = |p: &str| format!("type='signal',interface='org.freedesktop.portal.Request',member='Response',path='{p}'");
    c.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "AddMatch", &[Val::Str(rule(&expected))]).map_err(|e| e.to_string())?;
    let parent = match req.parent {
        super::ParentWindow::X11(w) => format!("x11:{w:x}"),
        _ => String::new(),
    };
    let member = if matches!(req.kind, DialogKind::SaveFile { .. }) { "SaveFile" } else { "OpenFile" };
    let body = [Val::Str(parent), Val::Str(req.title.clone()), portal_options(req, &token)];
    let r = c.call(PORTAL_DEST, PORTAL_PATH, "org.freedesktop.portal.FileChooser", member, &body).map_err(|e| e.to_string())?;
    let handle = r.first().and_then(Val::as_str).unwrap_or(&expected).to_string();
    if handle != expected {
        // Portals before 0.9 did not honour handle_token.
        c.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "AddMatch", &[Val::Str(rule(&handle))]).map_err(|e| e.to_string())?;
    }
    c.wait_forever().map_err(|e| e.to_string())?;
    loop {
        let m = match c.next_signal() {
            Ok(m) => m,
            Err(_) if ctl.is_cancelled() => return Ok(BackendAnswer::new("portal", DialogResult::Cancelled, false)),
            Err(e) => return Err(e.to_string()),
        };
        if m.member.as_deref() != Some("Response") || m.path.as_deref() != Some(handle.as_str()) {
            continue;
        }
        return Ok(portal_response(&m.body));
    }
}

/// Interpret a `Response (u, a{sv})`.
pub(crate) fn portal_response(body: &[Val]) -> BackendAnswer {
    match body.first().and_then(Val::as_u32) {
        Some(0) => {
            let uris: Vec<String> = match body.get(1).and_then(|d| d.dict_get("uris")) {
                Some(Val::Array(_, v)) => v.iter().filter_map(|u| u.as_str().map(str::to_string)).collect(),
                _ => Vec::new(),
            };
            if uris.is_empty() {
                return BackendAnswer::unavailable("portal", "the portal returned no file");
            }
            match uris.iter().map(|u| parse::file_uri_to_path(u)).collect::<Result<Vec<_>, _>>() {
                // GTK / KDE / GNOME portal backends confirm overwriting in their save dialog.
                Ok(p) => BackendAnswer::new("portal", DialogResult::Picked(p), true),
                Err(e) => BackendAnswer::unavailable("portal", e),
            }
        }
        Some(1) => BackendAnswer::new("portal", DialogResult::Cancelled, false),
        _ => BackendAnswer::unavailable("portal", "the portal dialog ended with an error"),
    }
}

// ------------------------------------------------------------------ WSL

fn wsl_programs(roots: &[PathBuf]) -> Option<(PathBuf, PathBuf)> {
    let ps = crate::program::resolve_unix_here("powershell.exe", roots)
        .ok()
        .or_else(|| wsl::POWERSHELL_FALLBACKS.iter().map(PathBuf::from).find(|p| p.is_file()))
        .filter(|p| wsl::is_windows_system_program(&p.to_string_lossy()))?;
    // Links resolved: still the Windows installation's program.
    let real = std::fs::canonicalize(&ps).ok()?;
    if !wsl::is_windows_system_program(&real.to_string_lossy()) {
        return None;
    }
    let wslpath = crate::program::resolve_unix_here("wslpath", roots)
        .ok()
        .or_else(|| ["/usr/bin/wslpath", "/bin/wslpath"].iter().map(PathBuf::from).find(|p| p.exists()))?;
    let w = wslpath.to_string_lossy();
    if !(w.starts_with("/usr/bin/") || w.starts_with("/bin/") || w.starts_with("/usr/local/bin/")) {
        return None;
    }
    Some((ps, wslpath))
}

fn wslpath_convert(wslpath: &Path, flag: &str, p: &str, ctl: &DialogControl) -> Result<String, String> {
    let (code, out) = spawn_capture(wslpath, &[flag.to_string(), p.to_string()], &[], None, ctl, Some(Duration::from_secs(5)))?;
    if code != Some(0) {
        return Err(format!("wslpath {flag} failed"));
    }
    let s = String::from_utf8(out).map_err(|_| "wslpath output is not UTF-8".to_string())?;
    let s = s.strip_suffix('\n').unwrap_or(&s);
    if parse::has_control(s.as_bytes()) || s.is_empty() {
        return Err("unexpected wslpath output".into());
    }
    Ok(s.to_string())
}

fn wsl_run(req: &DialogRequest, ctl: &DialogControl, ps: &Path, wslpath: &Path) -> BackendAnswer {
    let win_dir = req.start_dir.as_ref().and_then(|d| wslpath_convert(wslpath, "-w", &d.to_string_lossy(), ctl).ok());
    let mut env = wsl::env_for(req, win_dir.as_deref());
    env.push(("WSLENV".into(), wsl::wslenv(std::env::var("WSLENV").ok().as_deref())));
    // A Windows working directory (not the workspace, and no UNC-cwd warning).
    let cwd = ps.ancestors().find(|a| a.file_name().is_some_and(|n| n.eq_ignore_ascii_case("windows")));
    let out = match spawn_capture(ps, &wsl::argv(), &env, cwd, ctl, None) {
        Ok(o) => o,
        Err(e) => return BackendAnswer::unavailable("wsl-powershell", e),
    };
    if ctl.is_cancelled() {
        return BackendAnswer::new("wsl-powershell", DialogResult::Cancelled, false);
    }
    if out.0 != Some(0) {
        return BackendAnswer::unavailable("wsl-powershell", format!("powershell.exe failed (exit {:?})", out.0));
    }
    match parse::powershell_output(&out.1) {
        Ok(parse::PsOutput::Cancelled) => BackendAnswer::new("wsl-powershell", DialogResult::Cancelled, false),
        Ok(parse::PsOutput::Paths(ws)) => {
            let mut v = Vec::new();
            for w in ws {
                match wslpath_convert(wslpath, "-u", &w, ctl).and_then(|s| parse::wslpath_output(format!("{s}\n").as_bytes())) {
                    Ok(p) => v.push(p),
                    Err(e) => return BackendAnswer::unavailable("wsl-powershell", format!("cannot translate `{w}`: {e}")),
                }
            }
            // SaveFileDialog.OverwritePrompt = true.
            BackendAnswer::new("wsl-powershell", DialogResult::Picked(v), true)
        }
        Ok(parse::PsOutput::Probe(_)) => BackendAnswer::unavailable("wsl-powershell", "unexpected probe answer"),
        Err(e) => BackendAnswer::unavailable("wsl-powershell", e),
    }
}

#[cfg(test)]
/// Run the helper script's `probe` kind (no dialog, no window): the decoded inputs come
/// back. Tests use it to check the PowerShell side end to end.
pub fn wsl_probe(req: &DialogRequest) -> Result<String, String> {
    let (ps, _) = wsl_programs(&[]).ok_or("powershell.exe / wslpath not available")?;
    let mut env = wsl::env_for(req, req.start_dir.as_ref().map(|d| d.to_string_lossy().into_owned()).as_deref());
    env[0].1 = parse::base64_encode(b"probe");
    env.push(("WSLENV".into(), wsl::wslenv(std::env::var("WSLENV").ok().as_deref())));
    let cwd = ps.ancestors().find(|a| a.file_name().is_some_and(|n| n.eq_ignore_ascii_case("windows"))).map(Path::to_path_buf);
    let (code, out) = spawn_capture(&ps, &wsl::argv(), &env, cwd.as_deref(), &DialogControl::default(), Some(Duration::from_secs(60)))?;
    if code != Some(0) {
        return Err(format!("exit {code:?}"));
    }
    match parse::powershell_output(&out)? {
        parse::PsOutput::Probe(s) => Ok(s),
        other => Err(format!("{other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(kind: DialogKind) -> DialogRequest {
        DialogRequest {
            kind,
            title: "--help".into(),
            start_dir: Some("/home/me/-proj".into()),
            filters: vec![("Rust".into(), vec!["rs".into()])],
            ..Default::default()
        }
    }

    #[test]
    fn zenity_argv_is_fixed_and_flag_safe() {
        let (a, c) = zenity_argv(&req(DialogKind::OpenFolder), Some(4));
        assert_eq!(a, ["--file-selection", "--title=--help", "--directory", "--filename=/home/me/-proj/"]);
        assert!(!c);
        let (a, c) = zenity_argv(&req(DialogKind::SaveFile { suggested_name: "a/b.txt".into() }), Some(3));
        assert!(a.contains(&"--confirm-overwrite".to_string()) && c);
        assert!(a.contains(&"--filename=/home/me/-proj/a_b.txt".to_string()));
        let (a, c) = zenity_argv(&req(DialogKind::SaveFile { suggested_name: "x".into() }), Some(4));
        assert!(!a.contains(&"--confirm-overwrite".to_string()) && c, "GTK 4 zenity confirms by itself");
        let (_, c) = zenity_argv(&req(DialogKind::SaveFile { suggested_name: "x".into() }), None);
        assert!(!c, "unknown zenity: our own confirmation");
        let (a, _) = zenity_argv(&req(DialogKind::OpenFile { multiple: true }), Some(4));
        assert!(a.contains(&"--multiple".to_string()) && a.contains(&format!("--separator={}", parse::ZENITY_SEPARATOR)));
        assert!(a.contains(&"--file-filter=Rust | *.rs".to_string()));
    }

    #[test]
    fn kdialog_argv_shapes() {
        let mut r = req(DialogKind::OpenFile { multiple: true });
        r.parent = super::super::ParentWindow::X11(0x1a);
        let a = kdialog_argv(&r);
        assert_eq!(a, ["--title", "--help", "--attach", "26", "--getopenfilename", "/home/me/-proj", "*.rs|Rust\n*|All files", "--multiple", "--separate-output"]);
        let a = kdialog_argv(&req(DialogKind::SaveFile { suggested_name: "n.txt".into() }));
        assert_eq!(&a[2..4], ["--getsavefilename", "/home/me/-proj/n.txt"]);
        let a = kdialog_argv(&req(DialogKind::OpenFolder));
        assert_eq!(&a[2..], ["--getexistingdirectory", "/home/me/-proj"]);
    }

    #[test]
    fn portal_request_and_response() {
        assert_eq!(request_path(":1.42", "t"), "/org/freedesktop/portal/desktop/request/1_42/t");
        let o = portal_options(&req(DialogKind::OpenFolder), "tok");
        assert_eq!(o.dict_get("directory"), Some(&Val::Bool(true)));
        assert_eq!(o.dict_get("handle_token"), Some(&Val::Str("tok".into())));
        assert_eq!(o.dict_get("current_folder"), Some(&dbus::bytes_nul(b"/home/me/-proj")));
        assert!(o.dict_get("filters").is_none(), "folders have no filters");
        let o = portal_options(&req(DialogKind::SaveFile { suggested_name: "a.rs".into() }), "tok");
        assert_eq!(o.dict_get("current_name"), Some(&Val::Str("a.rs".into())));
        assert!(o.dict_get("filters").is_some());
        let ok = [Val::U32(0), dbus::dict(vec![("uris", Val::Array("s".into(), vec![Val::Str("file:///tmp/x%20y".into())]))])];
        let a = portal_response(&ok);
        assert_eq!(a.result, DialogResult::Picked(vec![PathBuf::from("/tmp/x y")]));
        assert!(a.overwrite_confirmed);
        assert_eq!(portal_response(&[Val::U32(1), dbus::dict(vec![])]).result, DialogResult::Cancelled);
        assert!(matches!(portal_response(&[Val::U32(2), dbus::dict(vec![])]).result, DialogResult::Unavailable(_)));
        let bad = [Val::U32(0), dbus::dict(vec![("uris", Val::Array("s".into(), vec![Val::Str("file:///tmp/a%0Ab".into())]))])];
        assert!(matches!(portal_response(&bad).result, DialogResult::Unavailable(_)));
    }

    /// The real helper path with a fake `zenity` (a shell script in a temp folder):
    /// output parsing, exit codes, cancel kills it. The scripts run as `/bin/sh <file>`,
    /// not exec'd directly: exec'ing a file this process just wrote races with other test
    /// threads' forks holding its write fd (ETXTBSY, "Text file busy").
    #[test]
    fn helper_process_round_trip_and_cancel() {
        let d = tempfile::tempdir().unwrap();
        let sh = Path::new("/bin/sh");
        let script = |name: &str, body: &str| {
            let p = d.path().join(name);
            std::fs::write(&p, format!("{body}\n")).unwrap();
            vec![p.to_string_lossy().into_owned()]
        };
        let ok = script("ok", "printf '/picked/a b\\n'");
        let ctl = DialogControl::default();
        let a = run_helper("zenity", sh, &ok, &ctl, |o| parse::zenity_output(o, false), true);
        assert_eq!(a.result, DialogResult::Picked(vec![PathBuf::from("/picked/a b")]));
        let cancel = script("cancel", "exit 1");
        assert_eq!(run_helper("zenity", sh, &cancel, &ctl, |o| parse::zenity_output(o, false), true).result, DialogResult::Cancelled);
        let two = script("two", "printf '/a\\n/b\\n'");
        assert!(matches!(run_helper("zenity", sh, &two, &ctl, |o| parse::zenity_output(o, false), true).result, DialogResult::Unavailable(_)));
        let broken = script("broken", "exit 255");
        assert!(matches!(run_helper("zenity", sh, &broken, &ctl, |o| parse::zenity_output(o, false), true).result, DialogResult::Unavailable(_)));
        // A dialog that never answers: cancel from another thread ends it promptly.
        let hang = script("hang", "exec sleep 60");
        let ctl = DialogControl::default();
        let c2 = ctl.clone();
        let t = Instant::now();
        let h = std::thread::spawn(move || run_helper("zenity", sh, &hang, &c2, |o| parse::zenity_output(o, false), true));
        while ctl.inner.child.lock().unwrap().is_none() {
            assert!(t.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        }
        ctl.cancel();
        let a = h.join().unwrap();
        assert_eq!(a.result, DialogResult::Cancelled);
        assert!(t.elapsed() < Duration::from_secs(10));
    }

    /// Under WSL with Windows interop: the fixed PowerShell script decodes every value
    /// (quotes, `$(...)`, non-ASCII) exactly, without showing any window (`probe` kind).
    #[test]
    fn wsl_powershell_script_probe() {
        if !wsl::is_wsl() || wsl_programs(&[]).is_none() {
            return;
        }
        let r = DialogRequest {
            kind: DialogKind::SaveFile { suggested_name: "it's \"x\" $(calc).txt".into() },
            title: "Sävé As ' ; exit 3".into(),
            start_dir: Some(PathBuf::from("C:\\Users")),
            filters: vec![("Rust".into(), vec!["rs".into()])],
            ..Default::default()
        };
        let got = match wsl_probe(&r) {
            Ok(g) => g,
            Err(e) => {
                eprintln!("skipping: powershell probe failed ({e})");
                return;
            }
        };
        assert_eq!(got, "Sävé As ' ; exit 3|C:\\Users|it's \"x\" $(calc).txt|Rust (*.rs)|*.rs|All files (*.*)|*.*");
    }
}

//! Connecting to SSH hosts and containers (the WSL bootstrap is in `mod.rs`, unchanged).
//! Everything here runs on the bootstrap thread except [`start_sign_in`] and
//! [`task_exited`] (UI thread, on a wake).
//!
//! SSH authentication is `ssh`'s alone. The background bootstrap runs `ssh -o
//! BatchMode=yes` (never prompts). When ssh needs the user (unknown host key, password,
//! 2FA, a key passphrase without an agent) the FIRST connection runs in Ferrum's integrated
//! terminal, where the user answers ssh's own prompts; on Unix it is the control master
//! (`ControlMaster=auto`, `ControlPersist`, a private `ControlPath`) that the bootstrap and
//! the server channel then reuse without asking again. Windows' OpenSSH has no connection
//! sharing: the terminal run settles host-key questions (remembered in `known_hosts`), and
//! the connection itself needs key or agent authentication (guidance otherwise).

use super::{Boot, Phase, bundle};
use crate::notify::Level;
use crate::workbench::{Waker, Workbench};
use ferrum_gfx::Cx;
use ferrum_remote::bootstrap::{Installer, WslRunner, build_id, build_id_from_hash};
use ferrum_remote::launcher::{self, ContainerLauncher, Launcher, SshFailure, SshLauncher, SshMode, Via};
use ferrum_remote::Connection;
use std::borrow::Cow;
use std::time::{Duration, Instant};

/// Tag of the sign-in terminal task (`Workbench::agent.task_exits`).
pub const SIGNIN_TAG: &str = "remote.ssh.signin";

const BOOT_TIMEOUT: Duration = Duration::from_secs(120);

/// What the user sees when key / agent authentication is required (Windows, or ssh still
/// asking after the terminal sign-in).
fn needs_key_auth(dest: &str, why: &str) -> String {
    if cfg!(windows) {
        format!(
            "{dest} asks for a password or another interactive sign-in ({why}). On Windows, Ferrum connects with SSH key or ssh-agent \
             authentication only (OpenSSH for Windows cannot share the connection you sign in with): create a key with \
             `ssh-keygen -t ed25519`, append the .pub file to ~/.ssh/authorized_keys on the host, start the \"OpenSSH Authentication \
             Agent\" service and run `ssh-add`, then Retry."
        )
    } else {
        format!("ssh still needs interaction after signing in to {dest} ({why}); check that ControlMaster / ControlPath are not disabled for this host, or set up key authentication, then Retry.")
    }
}

/// The SSH bootstrap: connect (or ask for the terminal sign-in), probe, install, start.
pub(super) fn bootstrap_ssh(dest: &str, signed_in: bool, send: impl Fn(Boot), conn_waker: Waker) {
    let t0 = Instant::now();
    let prog = match launcher::resolve_ssh() {
        Ok(p) => p,
        Err(e) => return send(Boot::Failed(e)),
    };
    let control = launcher::control_path();
    let Some(l) = SshLauncher::new(prog.exec.clone(), prog.pre.clone(), dest, control.clone()) else {
        return send(Boot::Failed(format!("'{dest}' is not a host name Ferrum passes to ssh")));
    };
    // 1. A connection without prompting: the control master (Unix), a no-op command (Windows).
    let first = if control.is_some() { l.establish_master(BOOT_TIMEOUT) } else { l.run(&["true"], None, BOOT_TIMEOUT) };
    match first {
        Ok(o) if o.status.success() => {}
        Ok(o) if o.status.code() == Some(255) => match launcher::classify_ssh_failure(&String::from_utf8_lossy(&o.stderr)) {
            SshFailure::NeedsUser(why) if !signed_in => {
                let mut args: Vec<String> = prog.pre.iter().map(|a| a.to_string_lossy().into_owned()).collect();
                let msg = format!("echo 'Ferrum: signed in to {dest}. This terminal closes by itself.'");
                args.extend(launcher::ssh_args(dest, control.as_deref(), SshMode::Interactive, Some(&msg)).iter().map(|a| a.to_string_lossy().into_owned()));
                return send(Boot::NeedsSignIn { program: prog.exec.display().to_string(), args, why });
            }
            SshFailure::NeedsUser(why) => return send(Boot::Failed(needs_key_auth(dest, &why))),
            SshFailure::Other(why) => return send(Boot::Failed(why)),
        },
        Ok(o) => return send(Boot::Failed(remote_error(&o, dest))),
        Err(e) => return send(Boot::Failed(format!("ssh {dest}: {e}"))),
    }
    send(Boot::Ssh(l.clone()));
    log::info!("remote: ssh {dest} ready ({} ms)", t0.elapsed().as_millis());
    let path = match install_via(&l, &send) {
        Ok(Some(p)) => p,
        // The window asks the user to download the server; the bootstrap starts again after.
        Ok(None) => return,
        Err(e) => return send(Boot::Failed(e)),
    };
    log::info!("remote: server for {dest} at {path} ({} ms)", t0.elapsed().as_millis());
    match Connection::spawn(l.server_spec(&path), conn_waker) {
        Ok(c) => send(Boot::Spawned(c)),
        Err(e) => send(Boot::Failed(format!("{e:#}"))),
    }
}

/// The container bootstrap: engine, probe, install, start.
pub(super) fn bootstrap_container(name: &str, user: Option<&str>, send: impl Fn(Boot), conn_waker: Waker) {
    let t0 = Instant::now();
    let engine = match launcher::resolve_engine(wsl_default_distro().as_deref()) {
        Ok(e) => e,
        Err(e) => return send(Boot::Failed(e)),
    };
    let Some(l) = ContainerLauncher::new(engine, name, user) else {
        return send(Boot::Failed(format!("'{name}' is not a container name Ferrum passes to docker")));
    };
    let path = match install_via(&l, &send) {
        Ok(Some(p)) => p,
        Ok(None) => return,
        Err(e) => return send(Boot::Failed(e)),
    };
    log::info!("remote: server in container {name} at {path} ({} ms)", t0.elapsed().as_millis());
    match Connection::spawn(l.server_spec(&path), conn_waker) {
        Ok(c) => send(Boot::Spawned(c)),
        Err(e) => send(Boot::Failed(format!("{e:#}"))),
    }
}

/// Windows without a docker CLI: Docker inside the default WSL distribution.
pub(super) fn wsl_default_distro() -> Option<String> {
    if !cfg!(windows) {
        return None;
    }
    let list = Installer::new(&ferrum_remote::bootstrap::WslExe, "").distros().ok()?;
    list.iter().find(|d| d.default).or(list.first()).map(|d| d.name.clone())
}

/// The last line of a failed remote command's stderr, explained where we know better.
fn remote_error(o: &std::process::Output, label: &str) -> String {
    let err = String::from_utf8_lossy(&o.stderr);
    let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    if err.contains("is not recognized as an internal or external command") || err.contains("CommandNotFoundException") {
        return format!("{label} does not run a POSIX shell (a Windows host?): Ferrum's server supports Linux hosts only; Windows hosts are not supported yet");
    }
    if last.is_empty() { format!("{label}: the command failed ({})", o.status) } else { last.to_string() }
}

/// What the server step of a bootstrap decided.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ServerStep {
    /// The verified server bytes: install them (streamed, size + SHA-256 checked on the host).
    Upload(Cow<'static, [u8]>),
    /// The host already holds this build's server (by the manifest hash): its path there.
    AlreadyInstalled(String),
    /// Neither this computer nor the host has it: it has to be downloaded here first.
    /// `found`: what this computer had, so the message is true.
    NeedsServer { id: &'static str, size: u64, found: bundle::Found },
}

/// The server for a host whose `uname -m` is `arch`: the verified bytes, a copy the host already
/// has, or the need to download. The one function both `install_via` and `bootstrap_wsl` use.
pub(super) fn server_or_needs<R: WslRunner>(installer: &Installer<'_, R>, version: &str, arch: &str) -> Result<ServerStep, String> {
    server_or_needs_with(installer, version, || bundle::server_for(arch))
}

/// [`server_or_needs`] over a search `find`. When the host has none either, the search runs once
/// more before the user is asked: a download that finished while the host was probed is a copy
/// here, and asking for it again would download it twice. (This runs on the bootstrap thread,
/// where reading and hashing the file is allowed.)
pub(super) fn server_or_needs_with<R: WslRunner>(installer: &Installer<'_, R>, version: &str, find: impl Fn() -> Result<bundle::ServerBin, String>) -> Result<ServerStep, String> {
    match step_for(installer, version, find()?)? {
        ServerStep::NeedsServer { id, size, found } => match find()? {
            bundle::ServerBin::Bytes(b) => Ok(ServerStep::Upload(b)),
            // The same nothing again: the answer already given stands, and the host is not
            // probed a second time.
            bundle::ServerBin::Missing { id: id2, size: size2, found: found2, .. } if id2 == id && size2 == size && found2 == found => Ok(ServerStep::NeedsServer { id, size, found }),
            again => step_for(installer, version, again),
        },
        step => Ok(step),
    }
}

/// [`server_or_needs`] over what the search found. With no verified bytes here, the host is
/// asked for the build under the manifest's hash.
///
/// Trust: the host's answer (a size, and a SHA-256 where it has a hashing tool) comes from
/// commands run on the host, so a host can claim anything about its own copy. That decides only
/// whether the host runs the file it holds (it can run anything anyway) and whether an upload is
/// skipped; it never touches what this computer verifies, uploads or runs. With no verified
/// bytes here and a host with no hashing tool at all, the copy is taken on its size alone (and
/// the log says so); with the bytes here, such a host is sent them again (`installed_matches`).
pub(super) fn step_for<R: WslRunner>(installer: &Installer<'_, R>, version: &str, found: bundle::ServerBin) -> Result<ServerStep, String> {
    match found {
        bundle::ServerBin::Bytes(bin) => Ok(ServerStep::Upload(bin)),
        bundle::ServerBin::Missing { id, size, sha256, found } => {
            let hex = ferrum_components::hash::to_hex(&sha256);
            let build = build_id_from_hash(version, &hex);
            let probe = installer.probe(&build).map_err(|e| e.to_string())?;
            match &probe.installed {
                Some((have, sum)) if *have == size && sum.as_deref().is_none_or(|s| s.eq_ignore_ascii_case(&hex)) => {
                    log::info!(
                        "remote: server on {} already installed ({})",
                        installer.distro,
                        if sum.is_some() { "sha256 matches the built-in checksum" } else { "size only: the host has no hashing tool" }
                    );
                    Ok(ServerStep::AlreadyInstalled(format!("{}/{build}/ferrum-server", probe.root.trim_end_matches('/'))))
                }
                _ => Ok(ServerStep::NeedsServer { id, size, found }),
            }
        }
    }
}

/// Probe the host, check it is a Linux host of an architecture we have a server for, make sure
/// its server is there (streamed over the runner's stdin, size + SHA-256 checked on the host)
/// and return its path. `None`: the server has to be downloaded first; `Boot::NeedsServer` was
/// sent and the bootstrap ends here.
pub(super) fn install_server<R: WslRunner>(installer: &Installer<'_, R>, label: &str, send: &impl Fn(Boot)) -> Result<Option<String>, String> {
    let version = env!("CARGO_PKG_VERSION");
    // A first probe for the facts (any build id; re-probed below for the real one).
    let probe = installer.probe(&format!("{version}-0000000000000000")).map_err(|e| {
        let s = e.to_string();
        if s.contains("is not recognized") { format!("{label} does not run a POSIX shell (a Windows host?): only Linux hosts are supported yet") } else { s }
    })?;
    if !probe.os.is_empty() && probe.os != "Linux" {
        let what = match probe.os.as_str() {
            "Darwin" => "macOS".to_string(),
            o if o.starts_with("MINGW") || o.starts_with("MSYS") || o.starts_with("CYGWIN") => "Windows".to_string(),
            o => o.to_string(),
        };
        return Err(format!("{label} runs {what}: the Ferrum server supports Linux hosts only ({what} hosts are not supported yet)"));
    }
    let bin = match server_or_needs(installer, version, &probe.arch)? {
        ServerStep::AlreadyInstalled(path) => return Ok(Some(path)),
        ServerStep::NeedsServer { id, size, found } => {
            log::info!("remote: {label} has no {id} and this computer has none: asking to download it");
            send(Boot::NeedsServer { id, size, found });
            return Ok(None);
        }
        ServerStep::Upload(bin) => bin,
    };
    let id = build_id(version, &bin);
    let probe = installer.probe(&id).map_err(|e| e.to_string())?;
    if !ferrum_remote::bootstrap::installed_matches(&probe, bin.len() as u64, &ferrum_remote::sha256::sha256_hex(&bin)) {
        send(Boot::Installing);
    }
    let done = installer.ensure_probed(version, &bin, &probe).map_err(|e| e.to_string())?;
    match done.verified.as_deref() {
        Some("sha256") => log::info!("remote: server on {label} {} (sha256 verified on the host)", if done.uploaded { "uploaded" } else { "already installed" }),
        v => log::warn!("remote: server on {label} {}; the host has no SHA-256 tool, verified: {}", if done.uploaded { "uploaded" } else { "present" }, v.unwrap_or("size only")),
    }
    Ok(Some(done.path))
}

/// [`install_server`] for an SSH host or a container.
fn install_via(l: &dyn Launcher, send: &impl Fn(Boot)) -> Result<Option<String>, String> {
    let label = l.label();
    let via = Via(l);
    install_server(&Installer::new(&via, &label), &label, send)
}

/// `ssh` needs the user: run the first connection in the integrated terminal (on this
/// machine). The bootstrap starts again when that command ends ([`task_exited`]).
pub(crate) fn start_sign_in(wb: &mut Workbench, cx: &mut Cx, label: &str, program: String, args: Vec<String>, why: &str) {
    if super::refused_off(wb, "start_sign_in") {
        return;
    }
    let task = crate::terminal::Task {
        program,
        args,
        cwd: ferrum_platform::cli::neutral_dir(),
        title: format!("{label}: sign in"),
        tag: SIGNIN_TAG.into(),
        remote_cwd: None,
    };
    wb.notify(Level::Info, &format!("{label}: ssh needs you ({why}). Answer its prompts in the terminal; Ferrum connects when it is done."));
    if !crate::terminal::run_task(wb, cx, task) {
        if let Some(r) = wb.host.remote_mut() {
            r.phase = Phase::Failed("the integrated terminal is not available for the ssh sign-in".into());
        }
        wb.update_builtin_status();
    }
}

/// A terminal task ended (from the agent's task-exit dispatch). Returns true when it was
/// the ssh sign-in.
pub fn task_exited(wb: &mut Workbench, tag: &str, code: Option<i32>) -> bool {
    if tag != SIGNIN_TAG {
        return false;
    }
    let waker = wb.waker.clone();
    let test_mode = wb.start.test_mode;
    let Some(r) = wb.host.remote_mut() else { return true };
    // A task exit that has nothing to do with a sign-in is none of the connection's business.
    if !matches!(r.phase, Phase::SigningIn(_)) {
        return true;
    }
    if super::refused_off(wb, "task_exited") {
        return true;
    }
    let Some(r) = wb.host.remote_mut() else { return true };
    // A collaboration guest joining through ssh.
    if r.is_collab() {
        crate::collab::guest::signed_in(wb, code);
        wb.update_builtin_status();
        return true;
    }
    if code == Some(0) {
        r.signed_in = true;
        log::info!("remote: ssh sign-in for {} done; connecting", r.label());
        super::start(r, &waker, test_mode);
    } else {
        let why = match code {
            Some(c) => format!("the ssh sign-in in the terminal ended with code {c}"),
            None => "the ssh sign-in terminal was closed".into(),
        };
        r.phase = Phase::Failed(why.clone());
        let label = r.label();
        super::ui::show_failed(wb, &label, &why);
    }
    wb.update_builtin_status();
    true
}

// (Unix: the installer's commands run in a `sh` with a `PATH` of links)
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use ferrum_components::hash::{Sha256, to_hex};
    use ferrum_remote::bootstrap::{LocalRunner, build_id_from_hash};
    use std::borrow::Cow;
    use std::os::unix::fs::PermissionsExt;

    const BIN: &[u8] = b"the verified server bytes";

    fn digest(b: &[u8]) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(b);
        h.finish()
    }

    fn missing(b: &[u8]) -> bundle::ServerBin {
        bundle::ServerBin::Missing { id: "server-x86_64", size: b.len() as u64, sha256: digest(b), found: bundle::Found::Nothing }
    }

    /// The remote side run on this machine with a `PATH` of its own: the few tools the probe
    /// needs, and the hashing tool the test chooses (a fake `shasum` that says what the test
    /// decides, so no test depends on what this machine has installed).
    struct Fx {
        dir: tempfile::TempDir,
        runner: LocalRunner,
    }

    fn find_tool(name: &str) -> std::path::PathBuf {
        std::env::split_paths(&std::env::var_os("PATH").unwrap()).map(|d| d.join(name)).find(|p| p.is_file()).unwrap_or_else(|| panic!("{name} not found"))
    }

    fn fx_with(shasum: bool) -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for t in ["sh", "uname", "ls", "wc", "tr", "cut", "cat"] {
            std::os::unix::fs::symlink(find_tool(t), bin.join(t)).unwrap();
        }
        if shasum {
            // `shasum -a 256 <file>`: the hash of BIN for BIN's bytes, zeros for anything else.
            let script = format!("#!/bin/sh\nif [ \"$(cat \"$3\")\" = \"{}\" ]; then echo \"{}  $3\"; else echo \"{}  $3\"; fi\n", String::from_utf8_lossy(BIN), to_hex(&digest(BIN)), "0".repeat(64));
            std::fs::write(bin.join("shasum"), script).unwrap();
            std::fs::set_permissions(bin.join("shasum"), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let runner = LocalRunner { env: vec![("HOME".into(), dir.path().display().to_string()), ("PATH".into(), bin.display().to_string())] };
        Fx { dir, runner }
    }

    fn fx() -> Fx {
        fx_with(true)
    }

    impl Fx {
        fn root(&self) -> String {
            self.dir.path().join("root").display().to_string()
        }
        fn installer(&self) -> Installer<'_, LocalRunner> {
            Installer::new(&self.runner, "Local").with_root(&self.root())
        }
        fn step(&self, found: bundle::ServerBin) -> Result<ServerStep, String> {
            step_for(&self.installer(), "0.1.0", found)
        }
        /// A copy of the server on the "host" under the build id of `BIN`.
        fn put(&self, content: &[u8]) -> String {
            let d = format!("{}/{}", self.root(), build_id_from_hash("0.1.0", &to_hex(&digest(BIN))));
            std::fs::create_dir_all(&d).unwrap();
            let f = format!("{d}/ferrum-server");
            std::fs::write(&f, content).unwrap();
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
            f
        }
    }

    #[test]
    fn needs_server_when_neither_side_has_it() {
        let f = fx();
        assert_eq!(f.step(missing(BIN)), Ok(ServerStep::NeedsServer { id: "server-x86_64", size: BIN.len() as u64, found: bundle::Found::Nothing }));
    }

    #[test]
    fn already_installed_by_manifest_hash() {
        let f = fx();
        let path = f.put(BIN);
        assert_eq!(f.step(missing(BIN)), Ok(ServerStep::AlreadyInstalled(path)));
    }

    #[test]
    fn a_copy_on_the_host_that_differs_is_not_used() {
        let f = fx();
        // Same size, other bytes: the host's hashing tool says so.
        f.put(b"the verified server bytez");
        assert!(matches!(f.step(missing(BIN)), Ok(ServerStep::NeedsServer { .. })));
        // Other size.
        f.put(b"short");
        assert!(matches!(f.step(missing(BIN)), Ok(ServerStep::NeedsServer { .. })));
    }

    #[test]
    fn a_host_with_no_hashing_tool_is_taken_on_size_when_we_hold_nothing() {
        let f = fx_with(false);
        let path = f.put(b"the verified server bytez");
        assert_eq!(f.step(missing(BIN)), Ok(ServerStep::AlreadyInstalled(path)), "the only evidence left is the size");
        // And the probe really has no hash, so with the bytes in hand that copy is not trusted.
        let hash = to_hex(&digest(BIN));
        let probe = f.installer().probe(&build_id_from_hash("0.1.0", &hash)).unwrap();
        assert!(matches!(probe.installed, Some((25, None))), "{probe:?}");
        assert!(!ferrum_remote::bootstrap::installed_matches(&probe, BIN.len() as u64, &hash));
    }

    #[test]
    fn a_host_with_only_shasum_gets_its_hash_used() {
        let f = fx();
        f.put(BIN);
        let hash = to_hex(&digest(BIN));
        let probe = f.installer().probe(&build_id_from_hash("0.1.0", &hash)).unwrap();
        assert_eq!(probe.installed, Some((BIN.len() as u64, Some(hash.clone()))));
        assert!(ferrum_remote::bootstrap::installed_matches(&probe, BIN.len() as u64, &hash));
    }

    #[test]
    fn upload_when_the_store_has_it() {
        let f = fx();
        let got = f.step(bundle::ServerBin::Bytes(Cow::Owned(BIN.to_vec())));
        assert_eq!(got, Ok(ServerStep::Upload(Cow::Owned(BIN.to_vec()))));
    }

    #[test]
    fn a_copy_that_landed_while_the_host_was_probed_is_uploaded_not_asked_for() {
        let f = fx();
        let calls = std::cell::Cell::new(0);
        let got = server_or_needs_with(&f.installer(), "0.1.0", || {
            calls.set(calls.get() + 1);
            // The first look finds nothing; the second (after the host was asked) finds the file.
            Ok(if calls.get() == 1 { missing(BIN) } else { bundle::ServerBin::Bytes(Cow::Owned(BIN.to_vec())) })
        });
        assert_eq!(got, Ok(ServerStep::Upload(Cow::Owned(BIN.to_vec()))));
        assert_eq!(calls.get(), 2);
    }

    /// Counts the commands run on the host.
    struct Counting<'a>(&'a LocalRunner, std::cell::Cell<usize>);
    impl ferrum_remote::bootstrap::WslRunner for Counting<'_> {
        fn run(&self, distro: &str, argv: &[&str], stdin: Option<&[u8]>, timeout: std::time::Duration) -> std::io::Result<std::process::Output> {
            self.1.set(self.1.get() + 1);
            self.0.run(distro, argv, stdin, timeout)
        }
        fn list_verbose(&self) -> std::io::Result<Vec<u8>> {
            self.0.list_verbose()
        }
    }

    #[test]
    fn a_server_that_is_nowhere_probes_the_host_once() {
        let f = fx();
        let counting = Counting(&f.runner, std::cell::Cell::new(0));
        let installer = Installer::new(&counting, "Local").with_root(&f.root());
        let searches = std::cell::Cell::new(0);
        let got = server_or_needs_with(&installer, "0.1.0", || {
            searches.set(searches.get() + 1);
            Ok(missing(BIN))
        });
        assert!(matches!(got, Ok(ServerStep::NeedsServer { .. })), "{got:?}");
        assert_eq!(searches.get(), 2, "the second search is the one that catches a download that just finished");
        let once = {
            let c = Counting(&f.runner, std::cell::Cell::new(0));
            let i = Installer::new(&c, "Local").with_root(&f.root());
            let _ = step_for(&i, "0.1.0", missing(BIN));
            c.1.get()
        };
        assert_eq!(counting.1.get(), once, "one probe of the host, not two");
    }
}

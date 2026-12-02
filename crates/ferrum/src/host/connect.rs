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
use ferrum_remote::bootstrap::{Installer, build_id};
use ferrum_remote::launcher::{self, ContainerLauncher, Launcher, SshFailure, SshLauncher, SshMode, Via};
use ferrum_remote::Connection;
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
        Ok(p) => p,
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
        Ok(p) => p,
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

/// Probe the host, check it is a Linux host of an architecture we have a server for,
/// install that server (streamed over the launcher's stdin, size + SHA-256 checked on the
/// remote side) and return its path there.
fn install_via(l: &dyn Launcher, send: &impl Fn(Boot)) -> Result<String, String> {
    let label = l.label();
    let via = Via(l);
    let version = env!("CARGO_PKG_VERSION");
    let installer = Installer::new(&via, &label);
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
    let bin = bundle::server_for(&probe.arch)?.into_bytes()?;
    let id = build_id(version, &bin);
    let probe = installer.probe(&id).map_err(|e| e.to_string())?;
    if probe.installed.as_ref().is_none_or(|(size, _)| *size != bin.len() as u64) {
        send(Boot::Installing);
    }
    let done = installer.ensure_probed(version, &bin, &probe).map_err(|e| e.to_string())?;
    match done.verified.as_deref() {
        Some("sha256") => log::info!("remote: server on {label} {} (sha256 verified on the host)", if done.uploaded { "uploaded" } else { "already installed" }),
        v => log::warn!("remote: server on {label} {}; the host has no SHA-256 tool, verified: {}", if done.uploaded { "uploaded" } else { "present" }, v.unwrap_or("size only")),
    }
    Ok(done.path)
}

/// `ssh` needs the user: run the first connection in the integrated terminal (on this
/// machine). The bootstrap starts again when that command ends ([`task_exited`]).
pub(crate) fn start_sign_in(wb: &mut Workbench, cx: &mut Cx, label: &str, program: String, args: Vec<String>, why: &str) {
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
    if !matches!(r.phase, Phase::SigningIn(_)) {
        return true;
    }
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

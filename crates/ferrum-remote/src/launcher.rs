//! How Ferrum reaches a remote host: a [`Launcher`] runs small bootstrap commands there
//! (probe, install, launcher) and builds the [`SpawnSpec`] whose stdin / stdout are the
//! protocol pipe to `ferrum-server --stdio`. Everything above it (the handshake, the link,
//! the proxies, disconnect handling, the two-phase save guard) is the same for every host.
//!
//! | Launcher | Bootstrap command | Server channel |
//! |---|---|---|
//! | [`WslLauncher`] | `wsl.exe -d <distro> -e <argv...>` | `wsl.exe -d <distro> --cd ~ -e <server> --stdio` |
//! | [`SshLauncher`] | `ssh -T -o BatchMode=yes ... -- <dest> <argv quoted for sh>` | `ssh ... -- <dest> '<server>' --stdio` |
//! | [`ContainerLauncher`] | `docker exec -i [-u <user>] -- <container> <argv...>` | `docker exec -i ... -- <container> <server> --stdio` |
//!
//! Security: the destination / container / user are validated ([`valid_ssh_destination`],
//! [`valid_container_ref`], [`valid_container_user`]) AND placed after `--`, so a host named
//! `-oProxyCommand=...` can never become an option. Nothing secret is ever on a command line:
//! Ferrum never handles passwords or keys; `ssh` does its own authentication (keys, agent,
//! or the user answering ssh's own prompts in the integrated terminal). `ssh` passes its
//! command to the remote user's login shell as one string: every element is quoted by
//! [`sh_quote`], whose output means the same text in sh / bash / dash / zsh / ksh and fish.

use crate::bootstrap::WslRunner;
use crate::conn::SpawnSpec;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

/// A way to run commands on, and start the server on, one remote host.
pub trait Launcher: Send + Sync {
    /// `WSL: Ubuntu`, `SSH: build-box`, `Container: web`.
    fn label(&self) -> String;
    /// Run `argv` on the remote host (the remote user's privileges; `argv[0]` found on its
    /// `PATH`) with `stdin` as its standard input; stdout / stderr captured.
    fn run(&self, argv: &[&str], stdin: Option<&[u8]>, timeout: Duration) -> std::io::Result<Output>;
    /// The process whose stdin / stdout are the protocol pipe to `server_path --stdio`.
    fn server_spec(&self, server_path: &str) -> SpawnSpec;
}

/// Adapter: the [`crate::bootstrap::Installer`] runs its fixed scripts through any launcher.
pub struct Via<'a>(pub &'a dyn Launcher);

impl WslRunner for Via<'_> {
    fn run(&self, _distro: &str, argv: &[&str], stdin: Option<&[u8]>, timeout: Duration) -> std::io::Result<Output> {
        self.0.run(argv, stdin, timeout)
    }

    fn list_verbose(&self) -> std::io::Result<Vec<u8>> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "not a WSL host"))
    }
}

// ------------------------------------------------------------------------------ validation

/// An SSH destination Ferrum accepts: `host` or `user@host`, where host is an ssh config
/// alias, a DNS name or an IPv4 address (`[A-Za-z0-9._-]`, not starting with `-` or `.`), and
/// user is `[A-Za-z0-9._-]` not starting with `-`. Anything else (spaces, quotes, `:`, `%`,
/// a leading `-` that ssh would read as an option) is refused.
pub fn valid_ssh_destination(s: &str) -> bool {
    let ok_part = |p: &str, max: usize| {
        !p.is_empty() && p.len() <= max && !p.starts_with(['-', '.']) && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    match s.split_once('@') {
        Some((user, host)) => ok_part(user, 64) && ok_part(host, 253) && !host.contains('@'),
        None => ok_part(s, 253),
    }
}

/// A container name or id as `docker` / `podman` print them (`[A-Za-z0-9][A-Za-z0-9_.-]*`).
pub fn valid_container_ref(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && s.as_bytes()[0].is_ascii_alphanumeric() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// `docker exec -u` values: `user`, `uid`, `user:group`, `uid:gid`.
pub fn valid_container_user(s: &str) -> bool {
    let part = |p: &str| !p.is_empty() && p.len() <= 64 && !p.starts_with('-') && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    match s.split_once(':') {
        Some((u, g)) => part(u) && part(g),
        None => part(s),
    }
}

/// Quote `s` as ONE word for the remote login shell. Single quotes around everything but
/// `'` and `\`, which are written backslash-escaped outside the quotes: the result is the
/// same word in POSIX shells and in fish (where a backslash inside single quotes would be an
/// escape). csh / tcsh login shells are not supported (they reject newlines in quotes).
pub fn sh_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    let mut open = false;
    for c in s.chars() {
        if c == '\'' || c == '\\' {
            if open {
                out.push('\'');
                open = false;
            }
            out.push('\\');
            out.push(c);
        } else {
            if !open {
                out.push('\'');
                open = true;
            }
            out.push(c);
        }
    }
    if open {
        out.push('\'');
    }
    if out.is_empty() {
        out.push_str("''");
    }
    out
}

/// The command string `ssh` sends for `argv`: each element quoted, joined with spaces.
pub fn remote_command(argv: &[&str]) -> String {
    argv.iter().map(|a| sh_quote(a)).collect::<Vec<_>>().join(" ")
}

// ------------------------------------------------------------------------------------- WSL

/// The WSL transport (`wsl.exe`), unchanged.
pub struct WslLauncher {
    pub distro: String,
}

impl Launcher for WslLauncher {
    fn label(&self) -> String {
        format!("WSL: {}", self.distro)
    }

    fn run(&self, argv: &[&str], stdin: Option<&[u8]>, timeout: Duration) -> std::io::Result<Output> {
        crate::bootstrap::WslExe.run(&self.distro, argv, stdin, timeout)
    }

    fn server_spec(&self, server_path: &str) -> SpawnSpec {
        SpawnSpec::wsl(&self.distro, server_path)
    }
}

// ------------------------------------------------------------------------------------- SSH

/// How an `ssh` invocation is used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SshMode {
    /// Background: the bootstrap commands and the server channel. Never prompts
    /// (`BatchMode=yes`); reuses the control master when there is one.
    Batch,
    /// Establish (or reuse) the control master non-interactively (Unix).
    Master,
    /// The first connection in Ferrum's integrated terminal: ssh asks the user itself
    /// (host key, password, 2FA); with a control path it stays as the master.
    Interactive,
    /// `-O exit`: stop the control master.
    Exit,
}

/// How long a control master outlives its last client (seconds).
pub const CONTROL_PERSIST_SECS: u32 = 600;

/// The `ssh` arguments (after the program) for `dest` in `mode`; `remote`: the command
/// string ([`remote_command`]). `control`: the ControlPath (Unix; `None` on Windows, whose
/// OpenSSH has no connection sharing). The destination always follows `--`.
pub fn ssh_args(dest: &str, control: Option<&Path>, mode: SshMode, remote: Option<&str>) -> Vec<OsString> {
    let mut a: Vec<OsString> = Vec::new();
    let mut o = |s: String| {
        a.push("-o".into());
        a.push(s.into());
    };
    if mode != SshMode::Exit {
        // A configured RemoteCommand / RequestTTY would replace or wrap ours.
        o("RemoteCommand=none".into());
        o("RequestTTY=no".into());
        o("ConnectTimeout=30".into());
    }
    if mode != SshMode::Interactive {
        o("BatchMode=yes".into());
    }
    if let Some(cp) = control {
        o(format!("ControlPath={}", cp.display()));
        match mode {
            SshMode::Batch => o("ControlMaster=no".into()),
            SshMode::Master | SshMode::Interactive => {
                o("ControlMaster=auto".into());
                o(format!("ControlPersist={CONTROL_PERSIST_SECS}"));
            }
            SshMode::Exit => {}
        }
    }
    if mode == SshMode::Exit {
        a.push("-O".into());
        a.push("exit".into());
    } else {
        a.push("-T".into());
    }
    a.push("--".into());
    a.push(dest.into());
    if let Some(r) = remote {
        a.push(r.into());
    }
    a
}

/// The options every connection of a collaboration transport shares with the launcher's:
/// no configured remote command or tty, the connect timeout, and
/// never a prompt.
fn collab_options(a: &mut Vec<OsString>) {
    // No agent or X11 forwarding to whatever a link names.
    for o in ["RemoteCommand=none", "RequestTTY=no", "ConnectTimeout=30", "BatchMode=yes", "ForwardAgent=no", "ForwardX11=no"] {
        a.push("-o".into());
        a.push(o.into());
    }
}

/// A collaboration guest's stream through ssh: `ssh <options> -W
/// 127.0.0.1:<port> -- <dest>`, whose stdin / stdout are the stream to the host's listener
/// on `dest`'s loopback. `mode` is [`SshMode::Batch`] (never prompts; reuses the control
/// master the terminal sign-in left, as the bootstrap does). The destination follows `--`.
pub fn ssh_stdio_args(dest: &str, control: Option<&Path>, mode: SshMode, port: u16) -> Vec<OsString> {
    let mut a: Vec<OsString> = Vec::new();
    collab_options(&mut a);
    if let Some(cp) = control {
        a.push("-o".into());
        a.push(format!("ControlPath={}", cp.display()).into());
        a.push("-o".into());
        a.push(if mode == SshMode::Batch { "ControlMaster=no".into() } else { "ControlMaster=auto".into() });
    }
    a.push("-W".into());
    a.push(format!("127.0.0.1:{port}").into());
    a.push("--".into());
    a.push(dest.into());
    a
}

/// The host's meeting point on a server both sides reach: `ssh
/// <options> -o ExitOnForwardFailure=yes -N -R 127.0.0.1:0:127.0.0.1:<port> -- <dest>`, a
/// remote forward from a port the server allocates on its loopback to the host's listener.
/// The allocated port is read from ssh's stderr ([`parse_allocated_port`]).
pub fn ssh_reverse_args(dest: &str, port: u16) -> Vec<OsString> {
    let mut a: Vec<OsString> = Vec::new();
    collab_options(&mut a);
    a.push("-o".into());
    a.push("ExitOnForwardFailure=yes".into());
    a.push("-N".into());
    a.push("-R".into());
    a.push(format!("127.0.0.1:0:127.0.0.1:{port}").into());
    a.push("--".into());
    a.push(dest.into());
    a
}

/// ssh's "Allocated port <n> for remote forward to 127.0.0.1:<port>" line: `n`, when the
/// line is about the forward to `port`.
pub fn parse_allocated_port(line: &str, port: u16) -> Option<u16> {
    let rest = line.trim().strip_prefix("Allocated port ")?;
    let (n, to) = rest.split_once(' ')?;
    let target = to.strip_prefix("for remote forward to ")?;
    if target.trim() != format!("127.0.0.1:{port}") && target.trim() != format!("localhost:{port}") {
        return None;
    }
    n.parse::<u16>().ok().filter(|n| *n != 0)
}

/// `ssh` for one destination.
#[derive(Clone, Debug)]
pub struct SshLauncher {
    /// The resolved `ssh` program (Ferrum's program policy) and its fixed leading args.
    pub program: PathBuf,
    pub pre: Vec<OsString>,
    /// Validated with [`valid_ssh_destination`].
    pub dest: String,
    /// The ControlPath (Unix), `None`: no connection sharing (Windows).
    pub control: Option<PathBuf>,
}

impl SshLauncher {
    /// `None` when `dest` is not a valid destination.
    pub fn new(program: PathBuf, pre: Vec<OsString>, dest: &str, control: Option<PathBuf>) -> Option<SshLauncher> {
        valid_ssh_destination(dest).then(|| SshLauncher { program, pre, dest: dest.to_string(), control })
    }

    pub fn args(&self, mode: SshMode, remote: Option<&str>) -> Vec<OsString> {
        let mut v = self.pre.clone();
        v.extend(ssh_args(&self.dest, self.control.as_deref(), mode, remote));
        v
    }

    fn command(&self, mode: SshMode, remote: Option<&str>) -> Command {
        let mut c = Command::new(&self.program);
        c.args(self.args(mode, remote));
        c.current_dir(ferrum_platform::cli::neutral_dir());
        c
    }

    /// Establish the control master without prompting (Unix). Stdout / stderr go to
    /// files, not pipes: the master that stays behind must not hold a pipe we read to EOF.
    pub fn establish_master(&self, timeout: Duration) -> std::io::Result<Output> {
        let mut c = self.command(SshMode::Master, Some("exit 0"));
        crate::bootstrap::run_to_files(&mut c, timeout)
    }

    /// Stop the control master (best effort; quick: talks to the local socket only).
    pub fn exit_master(&self) {
        // The path holds `%C` (expanded by ssh): its directory tells whether sharing is on.
        if self.control.as_ref().and_then(|p| p.parent()).is_none_or(|d| !d.is_dir()) {
            return;
        }
        let mut c = self.command(SshMode::Exit, None);
        let _ = crate::bootstrap::run_to_files(&mut c, Duration::from_secs(5));
    }
}

impl Launcher for SshLauncher {
    fn label(&self) -> String {
        format!("SSH: {}", self.dest)
    }

    fn run(&self, argv: &[&str], stdin: Option<&[u8]>, timeout: Duration) -> std::io::Result<Output> {
        let c = self.command(SshMode::Batch, Some(&remote_command(argv)));
        crate::bootstrap::run_with_timeout(c, stdin, timeout)
    }

    fn server_spec(&self, server_path: &str) -> SpawnSpec {
        SpawnSpec {
            program: self.program.clone(),
            args: self.args(SshMode::Batch, Some(&remote_command(&[server_path, "--stdio"]))),
            env: Vec::new(),
            cwd: Some(ferrum_platform::cli::neutral_dir()),
            raw_windows_args: false,
        }
    }
}

/// What a failed background `ssh` means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SshFailure {
    /// ssh needs the user (unknown / changed host key, password, 2FA, a key passphrase):
    /// run the connection in the integrated terminal.
    NeedsUser(String),
    /// Anything else (name resolution, refused, timed out, a remote error): shown as is.
    Other(String),
}

/// Classify the stderr of an `ssh` that exited with 255 (ssh's own failure).
pub fn classify_ssh_failure(stderr: &str) -> SshFailure {
    let s = stderr.trim();
    let lower = s.to_ascii_lowercase();
    let last = s.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or(s).trim().to_string();
    let needs = [
        "permission denied",
        "host key verification failed",
        "no more authentication methods",
        "authentication failed",
        "keyboard-interactive",
        "passphrase",
        "remote host identification has changed",
        "too many authentication failures",
    ];
    if needs.iter().any(|n| lower.contains(n)) { SshFailure::NeedsUser(last) } else { SshFailure::Other(if last.is_empty() { "ssh failed".into() } else { last }) }
}

/// The ControlPath for this user: `<runtime dir>/ferrum-ssh/%C` (`%C`: ssh's hash of the
/// connection, so the path stays short and contains no host name). The directory is
/// owner-only. `None` on Windows.
pub fn control_path() -> Option<PathBuf> {
    if cfg!(windows) {
        return None;
    }
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|p| p.is_absolute() && p.is_dir()).unwrap_or_else(std::env::temp_dir);
    let uid = std::env::var("USER").unwrap_or_default();
    let dir = if std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|p| Path::new(&p).is_dir()) {
        base.join("ferrum-ssh")
    } else {
        base.join(format!("ferrum-ssh-{}", uid.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>()))
    };
    ferrum_platform::private::ensure_private_dir(&dir).ok()?;
    Some(dir.join("%C"))
}

/// The `ssh` program by Ferrum's program policy: Windows prefers
/// `%SystemRoot%\System32\OpenSSH\ssh.exe`, then `ssh` on `PATH`.
pub fn resolve_ssh() -> Result<ferrum_platform::cli::Program, String> {
    if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let p = root.join("System32").join("OpenSSH").join("ssh.exe");
        if p.is_file() {
            return Ok(ferrum_platform::cli::Program { exec: p, pre: Vec::new() });
        }
    }
    ferrum_platform::cli::Program::resolve("ssh", &[]).map_err(|e| format!("the OpenSSH client (ssh) was not found: {e}"))
}

// ------------------------------------------------------------------------------ containers

/// The container engine CLI: `docker` / `podman` (resolved by the program policy), or, on
/// Windows without one, `docker` inside a WSL distribution through `wsl.exe -d <d> -e`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Engine {
    pub program: PathBuf,
    /// Leading arguments (`["-d", "Ubuntu", "-e", "docker"]` for the WSL form).
    pub pre: Vec<String>,
    /// `docker` / `podman` (messages).
    pub name: String,
    /// Windows: arguments are quoted with `msvcrt_arg` and passed raw (`wsl.exe`).
    pub raw_windows_args: bool,
}

impl Engine {
    pub fn local(program: PathBuf, name: &str) -> Engine {
        Engine { program, pre: Vec::new(), name: name.into(), raw_windows_args: false }
    }

    /// `docker` inside the WSL distribution `distro` (Docker installed in WSL, used from the
    /// Windows client).
    pub fn in_wsl(distro: &str) -> Engine {
        Engine { program: crate::conn::wsl_exe(), pre: vec!["-d".into(), distro.into(), "-e".into(), "docker".into()], name: format!("docker (WSL: {distro})"), raw_windows_args: true }
    }

    fn all_args(&self, args: &[String]) -> Vec<OsString> {
        let v = self.pre.iter().chain(args.iter());
        if self.raw_windows_args && cfg!(windows) { v.map(|a| OsString::from(ferrum_platform::quote::msvcrt_arg(a))).collect() } else { v.map(OsString::from).collect() }
    }

    pub fn command(&self, args: &[String]) -> Command {
        let mut c = Command::new(&self.program);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            if self.raw_windows_args {
                for a in self.all_args(args) {
                    c.raw_arg(a);
                }
            } else {
                c.args(self.all_args(args));
            }
        }
        #[cfg(not(windows))]
        c.args(self.all_args(args));
        c.current_dir(ferrum_platform::cli::neutral_dir());
        c
    }

    /// `docker ps` for the "Attach to Running Container..." pick.
    pub fn list_running(&self) -> Result<Vec<ContainerInfo>, String> {
        let args: Vec<String> = ["ps", "--no-trunc", "--format", "{{.ID}}\t{{.Names}}\t{{.Image}}\t{{.Status}}"].iter().map(|s| s.to_string()).collect();
        let o = crate::bootstrap::run_with_timeout(self.command(&args), None, Duration::from_secs(30)).map_err(|e| format!("{} ps: {e}", self.name))?;
        if !o.status.success() {
            return Err(format!("{} ps failed: {}", self.name, String::from_utf8_lossy(&o.stderr).trim()));
        }
        Ok(parse_ps(&String::from_utf8_lossy(&o.stdout)))
    }
}

/// The engine by the program policy: `docker`, else `podman`; on Windows, else `docker`
/// in the default WSL distribution (`wsl_default`, when known).
pub fn resolve_engine(wsl_default: Option<&str>) -> Result<Engine, String> {
    for name in ["docker", "podman"] {
        if let Ok(p) = ferrum_platform::cli::Program::resolve(name, &[]) {
            return Ok(Engine::local(p.exec, name));
        }
    }
    match wsl_default {
        Some(d) if cfg!(windows) => Ok(Engine::in_wsl(d)),
        _ => Err("neither docker nor podman was found on PATH".into()),
    }
}

/// One running container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerInfo {
    pub id: String,
    pub name: String,
    pub image: String,
    pub status: String,
}

/// `docker ps --format '{{.ID}}\t{{.Names}}\t{{.Image}}\t{{.Status}}'` output. Rows whose
/// name is not a valid container reference are dropped; a row with several names keeps
/// the first.
pub fn parse_ps(text: &str) -> Vec<ContainerInfo> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.trim_end_matches('\r').split('\t');
            let id = f.next()?.trim().to_string();
            let name = f.next()?.split(',').next()?.trim().trim_start_matches('/').to_string();
            let image = f.next().unwrap_or("").trim().to_string();
            let status = f.next().unwrap_or("").trim().to_string();
            (valid_container_ref(&id) && valid_container_ref(&name)).then_some(ContainerInfo { id, name, image, status })
        })
        .collect()
}

/// `docker exec` arguments: `exec -i [-u user] -- <container> <argv...>`.
pub fn exec_args(container: &str, user: Option<&str>, argv: &[&str]) -> Vec<String> {
    let mut a: Vec<String> = vec!["exec".into(), "-i".into()];
    if let Some(u) = user {
        a.push("-u".into());
        a.push(u.into());
    }
    a.push("--".into());
    a.push(container.into());
    a.extend(argv.iter().map(|s| s.to_string()));
    a
}

/// A running container through its engine's `exec`.
#[derive(Clone, Debug)]
pub struct ContainerLauncher {
    pub engine: Engine,
    /// Name or id ([`valid_container_ref`]).
    pub container: String,
    /// `-u` ([`valid_container_user`]); `None`: the container's default user.
    pub user: Option<String>,
}

impl ContainerLauncher {
    pub fn new(engine: Engine, container: &str, user: Option<&str>) -> Option<ContainerLauncher> {
        if !valid_container_ref(container) || user.is_some_and(|u| !valid_container_user(u)) {
            return None;
        }
        Some(ContainerLauncher { engine, container: container.into(), user: user.map(str::to_string) })
    }
}

impl Launcher for ContainerLauncher {
    fn label(&self) -> String {
        format!("Container: {}", self.container)
    }

    fn run(&self, argv: &[&str], stdin: Option<&[u8]>, timeout: Duration) -> std::io::Result<Output> {
        let c = self.engine.command(&exec_args(&self.container, self.user.as_deref(), argv));
        crate::bootstrap::run_with_timeout(c, stdin, timeout)
    }

    fn server_spec(&self, server_path: &str) -> SpawnSpec {
        let args = exec_args(&self.container, self.user.as_deref(), &[server_path, "--stdio"]);
        SpawnSpec {
            program: self.engine.program.clone(),
            args: self.engine.all_args(&args),
            env: Vec::new(),
            cwd: Some(ferrum_platform::cli::neutral_dir()),
            raw_windows_args: self.engine.raw_windows_args,
        }
    }
}

// ----------------------------------------------------------------------- hex authorities

/// Lower-case hex of `s` (VS Code's `attached-container+<hex>` authorities).
pub fn hex_encode(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

pub fn hex_decode(s: &str) -> Option<String> {
    if s.is_empty() || !s.len().is_multiple_of(2) {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect();
    String::from_utf8(bytes?).ok()
}

/// The container (and user) of an `attached-container+<hex>` authority: the hex of the
/// plain name / id, or of VS Code's JSON (`{"containerName":"/web"}`, `{"containerId":..}`,
/// plus our optional `"user"`).
pub fn parse_container_authority(hex: &str) -> Option<(String, Option<String>)> {
    let text = hex_decode(hex)?;
    let (name, user) = if text.trim_start().starts_with('{') {
        let v: serde_json::Value = serde_json::from_str(&text).ok()?;
        let name = v.get("containerName").or_else(|| v.get("containerId")).and_then(|x| x.as_str())?.trim_start_matches('/').to_string();
        let user = v.get("user").and_then(|x| x.as_str()).map(str::to_string);
        (name, user)
    } else {
        (text, None)
    };
    (valid_container_ref(&name) && user.as_deref().is_none_or(valid_container_user)).then_some((name, user))
}

/// The destination of an `ssh-remote+<host>` authority: plain, or VS Code's hex of
/// `{"hostName":"h","user":"u"}`.
pub fn parse_ssh_authority(s: &str) -> Option<String> {
    if valid_ssh_destination(s) && !(s.len() >= 8 && s.bytes().all(|b| b.is_ascii_hexdigit()) && hex_decode(s).is_some_and(|t| t.starts_with('{'))) {
        return Some(s.to_string());
    }
    let text = hex_decode(s)?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let host = v.get("hostName")?.as_str()?;
    let dest = match v.get("user").and_then(|u| u.as_str()) {
        Some(u) => format!("{u}@{host}"),
        None => host.to_string(),
    };
    valid_ssh_destination(&dest).then_some(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strs(v: &[OsString]) -> Vec<String> {
        v.iter().map(|s| s.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn destinations() {
        for ok in ["box", "user@box", "build-01.example.com", "10.0.0.7", "a_b", "me.name@h"] {
            assert!(valid_ssh_destination(ok), "{ok}");
        }
        for bad in ["", "-oProxyCommand=sh", "-p", "user@-oProxyCommand=x", "-l@x", "a b", "a;b", "h:22", "a@b@c", "x'y", "x\"y", ".hidden", "h%x", "[::1]", "@h", "u@", "h\n"] {
            assert!(!valid_ssh_destination(bad), "{bad:?}");
        }
        assert!(!valid_ssh_destination(&"a".repeat(254)));
    }

    #[test]
    fn container_refs_and_users() {
        assert!(valid_container_ref("web_1") && valid_container_ref("3f2a9c") && valid_container_ref("my.app-2"));
        for bad in ["", "-it", "--privileged", "a b", "/web", "a;b", "_x"] {
            assert!(!valid_container_ref(bad), "{bad}");
        }
        assert!(valid_container_user("node") && valid_container_user("1000:1000") && valid_container_user("root"));
        assert!(!valid_container_user("-0") && !valid_container_user("a b") && !valid_container_user("a:") && !valid_container_user(""));
    }

    /// The quoted word is the same text for sh (checked by running it) and contains no
    /// backslash inside quotes (fish).
    #[test]
    fn quoting_is_one_word() {
        assert_eq!(sh_quote("abc"), "'abc'");
        assert_eq!(sh_quote(""), "''");
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
        assert_eq!(sh_quote(r"a\b"), r"'a'\\'b'");
        assert_eq!(sh_quote("'"), r"\'");
        if cfg!(unix) {
            let words = ["plain", "", "sp ace", "it's", r"back\slash", "$HOME `id` $(id) \"q\"", "new\nline", "-oProxyCommand=x", "*?[a]", "~"];
            let cmd = format!("printf '%s\\0' {}", words.iter().map(|w| sh_quote(w)).collect::<Vec<_>>().join(" "));
            let o = std::process::Command::new("sh").arg("-c").arg(&cmd).output().unwrap();
            let got: Vec<String> = o.stdout.split(|b| *b == 0).map(|s| String::from_utf8_lossy(s).into_owned()).collect();
            assert_eq!(&got[..words.len()], &words.map(String::from)[..]);
        }
    }

    #[test]
    fn ssh_argv_per_mode() {
        let cp = PathBuf::from("/run/user/1/ferrum-ssh/%C");
        let a = strs(&ssh_args("box", Some(&cp), SshMode::Batch, Some("'x' --stdio")));
        assert_eq!(
            a,
            [
                "-o", "RemoteCommand=none", "-o", "RequestTTY=no", "-o", "ConnectTimeout=30", "-o", "BatchMode=yes", "-o", "ControlPath=/run/user/1/ferrum-ssh/%C", "-o",
                "ControlMaster=no", "-T", "--", "box", "'x' --stdio"
            ]
        );
        let a = strs(&ssh_args("me@box", Some(&cp), SshMode::Interactive, Some("exit")));
        assert!(!a.contains(&"BatchMode=yes".to_string()));
        assert!(a.contains(&"ControlMaster=auto".to_string()) && a.contains(&format!("ControlPersist={CONTROL_PERSIST_SECS}")));
        assert_eq!(&a[a.len() - 3..], ["--", "me@box", "exit"]);
        let a = strs(&ssh_args("box", None, SshMode::Batch, None));
        assert!(!a.iter().any(|x| x.starts_with("Control")), "no sharing on Windows: {a:?}");
        let a = strs(&ssh_args("box", Some(&cp), SshMode::Exit, None));
        assert_eq!(a, ["-o", "BatchMode=yes", "-o", "ControlPath=/run/user/1/ferrum-ssh/%C", "-O", "exit", "--", "box"]);
        // Injection: refused at construction, and even then the destination is after `--`.
        assert!(SshLauncher::new("/usr/bin/ssh".into(), vec![], "-oProxyCommand=touch /tmp/pwn", None).is_none());
        let l = SshLauncher::new("/usr/bin/ssh".into(), vec![], "box", None).unwrap();
        let spec = l.server_spec("/home/u/.ferrum-server/0.1.0-abc/ferrum-server");
        let a = strs(&spec.args);
        let dash = a.iter().position(|x| x == "--").unwrap();
        assert_eq!(&a[dash..], ["--", "box", "'/home/u/.ferrum-server/0.1.0-abc/ferrum-server' '--stdio'"]);
        assert_eq!(remote_command(&["sh", "-c", "echo \"$1\"", "sh", "a'b"]), r#"'sh' '-c' 'echo "$1"' 'sh' 'a'\''b'"#);
    }

    /// The guest's `-W` stream and the host's `-R` meeting point.


    #[test]
    fn ssh_collab_argv() {
        let cp = PathBuf::from("/run/user/1/ferrum-ssh/%C");
        let a = strs(&ssh_stdio_args("me@box", Some(&cp), SshMode::Batch, 40123));
        assert_eq!(
            a,
            [
                "-o", "RemoteCommand=none", "-o", "RequestTTY=no", "-o", "ConnectTimeout=30", "-o", "BatchMode=yes", "-o", "ForwardAgent=no", "-o", "ForwardX11=no", "-o", "ControlPath=/run/user/1/ferrum-ssh/%C", "-o",
                "ControlMaster=no", "-W", "127.0.0.1:40123", "--", "me@box"
            ]
        );
        let a = strs(&ssh_reverse_args("box", 40123));
        assert_eq!(
            a,
            [
                "-o", "RemoteCommand=none", "-o", "RequestTTY=no", "-o", "ConnectTimeout=30", "-o", "BatchMode=yes", "-o", "ForwardAgent=no", "-o", "ForwardX11=no", "-o", "ExitOnForwardFailure=yes", "-N", "-R",
                "127.0.0.1:0:127.0.0.1:40123", "--", "box"
            ]
        );
        assert_eq!(parse_allocated_port("Allocated port 41234 for remote forward to 127.0.0.1:40123\r\n", 40123), Some(41234));
        assert_eq!(parse_allocated_port("Allocated port 41234 for remote forward to 127.0.0.1:9", 40123), None);
        assert_eq!(parse_allocated_port("Warning: Permanently added 'box' to the list of known hosts.", 40123), None);
        assert_eq!(parse_allocated_port("Allocated port 0 for remote forward to 127.0.0.1:40123", 40123), None);
    }

    #[test]
    fn container_argv() {
        assert_eq!(exec_args("web", None, &["sh", "-c", "x"]), ["exec", "-i", "--", "web", "sh", "-c", "x"]);
        assert_eq!(exec_args("web", Some("node"), &["/s", "--stdio"]), ["exec", "-i", "-u", "node", "--", "web", "/s", "--stdio"]);
        let e = Engine::local("/usr/bin/docker".into(), "docker");
        assert!(ContainerLauncher::new(e.clone(), "--privileged", None).is_none());
        assert!(ContainerLauncher::new(e.clone(), "web", Some("-0")).is_none());
        let l = ContainerLauncher::new(e, "web", Some("1000:1000")).unwrap();
        let s = l.server_spec("/root/.ferrum-server/x/ferrum-server");
        assert_eq!(strs(&s.args), ["exec", "-i", "-u", "1000:1000", "--", "web", "/root/.ferrum-server/x/ferrum-server", "--stdio"]);
        let w = Engine::in_wsl("Ubuntu");
        assert_eq!(w.pre, ["-d", "Ubuntu", "-e", "docker"]);
        assert!(w.raw_windows_args);
    }

    #[test]
    fn ps_output() {
        let t = "3f2a\tweb\tnginx:latest\tUp 2 hours\r\nabcd\tdb,alias\tpostgres:16\tUp 5 minutes\n\nbad row\n0123\t-x\timg\tUp\n";
        let v = parse_ps(t);
        assert_eq!(v.len(), 2, "{v:?}");
        assert_eq!(v[0], ContainerInfo { id: "3f2a".into(), name: "web".into(), image: "nginx:latest".into(), status: "Up 2 hours".into() });
        assert_eq!(v[1].name, "db");
    }

    #[test]
    fn authorities() {
        assert_eq!(parse_container_authority(&hex_encode("web")), Some(("web".into(), None)));
        assert_eq!(parse_container_authority(&hex_encode(r#"{"containerName":"/web"}"#)), Some(("web".into(), None)));
        assert_eq!(parse_container_authority(&hex_encode(r#"{"containerName":"/web","user":"node"}"#)), Some(("web".into(), Some("node".into()))));
        assert_eq!(parse_container_authority(&hex_encode("--privileged")), None);
        assert_eq!(parse_container_authority(&hex_encode(r#"{"containerName":"/w","user":"-x"}"#)), None);
        assert_eq!(parse_container_authority("zz"), None);
        assert_eq!(parse_container_authority("616"), None);
        assert_eq!(parse_ssh_authority("box"), Some("box".into()));
        assert_eq!(parse_ssh_authority("me@box"), Some("me@box".into()));
        assert_eq!(parse_ssh_authority(&hex_encode(r#"{"hostName":"box.example","user":"me"}"#)), Some("me@box.example".into()));
        assert_eq!(parse_ssh_authority("-oProxyCommand=x"), None);
        assert_eq!(parse_ssh_authority(&hex_encode(r#"{"hostName":"-oProxyCommand=x"}"#)), None);
        // A plain hex-looking host name stays a host name.
        assert_eq!(parse_ssh_authority("deadbeef"), Some("deadbeef".into()));
    }

    #[test]
    fn ssh_failures() {
        assert!(matches!(classify_ssh_failure("me@box: Permission denied (publickey,password).\r\n"), SshFailure::NeedsUser(_)));
        assert!(matches!(classify_ssh_failure("Host key verification failed.\n"), SshFailure::NeedsUser(_)));
        assert_eq!(classify_ssh_failure("ssh: Could not resolve hostname nobox: Name or service not known\n"), SshFailure::Other("ssh: Could not resolve hostname nobox: Name or service not known".into()));
        assert!(matches!(classify_ssh_failure("ssh: connect to host box port 22: Connection refused"), SshFailure::Other(_)));
    }
}

//! The shell a terminal chat starts (Terminal in chat). Chat-only: the terminal panel's own choice (`terminal/mod.rs`) is not used
//! or changed here; the Windows selection and the WSL folder rule are the panel's
//! functions, called with the chat's stricter inputs.
//!
//! The rules:
//! * The program comes from the operating system or the USER settings layer, never from a
//!   folder: `terminal.integrated.shell.linux` and `shellArgs.linux` are read from
//!   [`Settings::user_layer`] only, never through the merged accessors (a trusted
//!   workspace's value would apply there).
//! * Only an absolute path is ever used, so nothing of the chat is looked up through `PATH`
//!   when it is started. A user setting that is not absolute is refused with
//!   [`NOT_ABSOLUTE`]; a `$SHELL` that is not absolute is not used (the fallback is).
//! * Never a program inside the open folder or the chat's working folder ([`Facts::cwd`]): a
//!   user setting there is refused with [`INSIDE_FOLDER`], a `$SHELL` there is not used. On
//!   Windows those folders are forbidden roots of the lookup whether trusted or not.
//! * Only a program that exists: a user setting whose path does not resolve (a missing
//!   program, a dangling link) is refused with [`NOT_FOUND`], such a `$SHELL` is not used.
//! * The program is started by the path that was checked ([`exec_path`]: links resolved), with
//!   the path it was chosen by as its `argv[0]`.
//! * A user settings file inside the folder is not a user layer: its shell is not used.
//! * A Windows window on a folder inside a distribution always gets that distribution's
//!   shell, whatever the user's Windows shell settings say.
//!
//! [`Facts::of`] takes what is needed from the window (cheap, on the UI thread);
//! [`local`] may touch the file system (`PATH` folders on Windows, links on Linux and macOS)
//! and belongs on a worker thread.

use crate::host::{Authority, HostPath, RemoteHost};
use crate::workbench::Workbench;
use ferrum_platform::shell::{Settings as WinSettings, ShellChoice};
use ferrum_platform::winpath;
use ferrum_workspace::settings::{Settings, lookup};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};

/// The refusal of a user setting that is not an absolute path.
pub const NOT_ABSOLUTE: &str = "terminal.integrated.shell.linux must be an absolute path to be used for Terminal in chat.";
/// The refusal of a user setting that names a program inside the open folder.
pub const INSIDE_FOLDER: &str = "terminal.integrated.shell.linux names a program inside the open folder, so Terminal in chat does not use it.";
/// The refusal of a shell inside the folder that no user setting named
/// (`$SHELL` or the fallback, its links resolved).
pub const SHELL_INSIDE_FOLDER: &str = "The shell is inside this folder, so Terminal cannot start here. Use the terminal panel.";
/// The refusal of a user setting whose program does not exist (or is a dangling link).
pub const NOT_FOUND: &str = "terminal.integrated.shell.linux names a program that was not found, so Terminal in chat does not use it.";
/// The shell could not be resolved right before its start ([`exec_path`]).
pub const GONE: &str = "The shell for Terminal in chat was not found on this computer.";
/// The two Windows choices (`windows_named`).
pub const POWERSHELL: &str = "PowerShell";
pub const COMMAND_PROMPT: &str = "Command Prompt";

const SHELL_KEY: &str = "terminal.integrated.shell.linux";
const ARGS_KEY: &str = "terminal.integrated.shellArgs.linux";

/// The Windows selection with its forbidden roots (`ferrum_platform::shell::select_here`).
pub type Select<'a> = dyn Fn(&WinSettings, &[PathBuf]) -> Result<ShellChoice, String> + 'a;

/// What a terminal chat starts. The chat always names its program (absolute).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spec {
    pub program: String,
    pub args: Vec<String>,
    /// `zsh`, `PowerShell`, `Command Prompt`, or the distribution of a WSL folder.
    pub name: String,
    /// `wsl.exe` for a Windows window's folder inside a distribution.
    pub wsl_folder: bool,
}

/// Which rules apply (the running system's, or a test's).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Linux,
    Mac,
    Windows,
}

impl Os {
    pub fn here() -> Os {
        if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::Mac
        } else {
            Os::Linux
        }
    }
}

/// What the chat's shell is chosen from: owned, so it can go to a worker thread.
#[derive(Clone, Debug)]
pub struct Facts {
    pub os: Os,
    /// The USER layer's `terminal.integrated.shell.linux` and `shellArgs.linux`, as written.
    pub user_shell: Option<Value>,
    pub user_args: Option<Value>,
    /// The user settings file: one inside the folder is the folder's, not a user layer
    /// ([`local`] then uses none of its values).
    pub user_file: PathBuf,
    /// The folder of a local window.
    pub root: Option<PathBuf>,
    /// The chat's own working folder (an Agent Mode scratch folder, a worktree) when it is not
    /// [`Self::root`]: forbidden as the folder is. Set by the caller.
    pub cwd: Option<PathBuf>,
    /// The folder of a remote window (a path on the host).
    pub remote_root: Option<String>,
    /// The folder's trust. Nothing here is loosened by it: the folder is always forbidden.
    pub trusted: bool,
    /// `$SHELL` of this process.
    pub shell_env: Option<String>,
    /// `%SystemRoot%\System32`.
    pub system32: String,
}

impl Facts {
    /// The window's facts (no file IO).
    pub fn of(wb: &Workbench) -> Facts {
        let system32 = winpath::join(&ferrum_platform::shell::env_here().system_root, "System32");
        let root = wb.workspace.as_ref().map(|w| &w.root);
        Facts::from_settings(&wb.settings, root, wb.is_trusted(), Os::here(), std::env::var("SHELL").ok(), system32)
    }

    /// The facts from `settings` (its USER layer only) and the given folder.
    pub fn from_settings(settings: &Settings, root: Option<&HostPath>, trusted: bool, os: Os, shell_env: Option<String>, system32: String) -> Facts {
        let user = settings.user_layer();
        Facts {
            os,
            user_shell: lookup(user, SHELL_KEY),
            user_args: lookup(user, ARGS_KEY),
            user_file: settings.user_path().to_path_buf(),
            root: root.and_then(HostPath::as_local).map(Path::to_path_buf),
            cwd: None,
            remote_root: root.and_then(HostPath::as_remote).map(|r| r.display().into_owned()),
            trusted,
            shell_env,
            system32,
        }
    }
}

/// The user's program: `None` when not set (absent, null or empty), the refusal when it is
/// not an absolute path (any other value, a bare name, a relative path).
fn user_program(v: Option<&Value>) -> Result<Option<String>, String> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
        Some(Value::String(s)) if s.starts_with('/') => Ok(Some(s.clone())),
        Some(_) => Err(NOT_ABSOLUTE.to_string()),
    }
}

/// The user's arguments: an array of strings, else none.
fn user_args(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
        _ => Vec::new(),
    }
}

/// `/a/./b/../c` -> `/a/c` (`..` above the root stays at the root).
fn posix_normal(p: &str) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    for c in p.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// Is the absolute `/`-path `p` the folder `root` or below it (by its words)?
fn posix_inside(p: &str, root: &str) -> bool {
    let (p, r) = (posix_normal(p), posix_normal(root));
    p.len() >= r.len() && p.iter().zip(&r).all(|(a, b)| a == b)
}

/// Is the local program `p` inside the folder `root`, by its words or where its links lead?
fn local_inside(p: &str, root: &Path) -> bool {
    let words = |x: &Path| x.components().filter(|c| !matches!(c, Component::CurDir)).fold(PathBuf::new(), |mut acc, c| {
        match c {
            Component::ParentDir => {
                acc.pop();
            }
            c => acc.push(c),
        }
        acc
    });
    if words(Path::new(p)).starts_with(words(root)) {
        return true;
    }
    match (std::fs::canonicalize(p), std::fs::canonicalize(root)) {
        (Ok(real), Ok(r)) => real.starts_with(r),
        _ => false,
    }
}

/// Spec of an absolute `/`-program.
fn unix_spec(program: String, args: Vec<String>) -> Spec {
    let name = program.rsplit('/').find(|s| !s.is_empty()).unwrap_or("sh").to_string();
    Spec { program, args, name, wsl_folder: false }
}

/// The chat's shell on this machine (see the module docs). Reads the file system: call it on
/// a worker thread only ([`local`] with [`Facts::of`] taken on the UI thread).
pub fn chat_local(wb: &Workbench) -> Result<Spec, String> {
    local(&Facts::of(wb))
}

/// [`chat_local`] from facts. Linux and macOS: the user's `terminal.integrated.shell.linux`
/// (absolute, outside the folder, else refused), else `$SHELL` (when absolute and outside
/// the folder), else `/bin/bash` (`/bin/zsh` on macOS); the user's `shellArgs.linux`.
/// Windows: the distribution's shell for a folder inside one, else PowerShell (the caller
/// asks the user first, PowerShell or Command Prompt, and uses [`windows_named`]).
pub fn local(f: &Facts) -> Result<Spec, String> {
    if f.os == Os::Windows {
        return match wsl_folder_in(f) {
            Some(s) => Ok(s),
            None => windows_named_in(f, POWERSHELL, &ferrum_platform::shell::select_here),
        };
    }
    let inside = |p: &str| local_roots(f).iter().any(|r| local_inside(p, r));
    let exists = |p: &str| std::fs::canonicalize(p).is_ok();
    // a user settings file inside the folder is the folder's: none of its values is used
    let users = !inside(&f.user_file.to_string_lossy());
    let (user_shell, user_arg_list) = match users {
        true => (f.user_shell.as_ref(), f.user_args.as_ref()),
        false => (None, None),
    };
    let program = match user_program(user_shell)? {
        Some(p) if inside(&p) => return Err(INSIDE_FOLDER.to_string()),
        Some(p) if !exists(&p) => return Err(NOT_FOUND.to_string()),
        Some(p) => p,
        None => match f.shell_env.clone().filter(|s| s.starts_with('/') && !inside(s) && exists(s)) {
            Some(s) => s,
            None => fallback(f.os, &|p| Path::new(p).exists()).to_string(),
        },
    };
    Ok(unix_spec(program, user_args(user_arg_list)))
}

/// The shell when neither the user nor the environment names one: `/bin/bash` (Linux) or
/// `/bin/zsh` (macOS), else `/bin/sh`, the first that `exists` (else the first: its start then
/// fails with a sentence).
pub fn fallback(os: Os, exists: &dyn Fn(&str) -> bool) -> &'static str {
    let first = if os == Os::Mac { "/bin/zsh" } else { "/bin/bash" };
    [first, "/bin/sh"].into_iter().find(|p| exists(p)).unwrap_or(first)
}

/// The local folders no shell may come from: the window's folder and the chat's own.
fn local_roots(f: &Facts) -> Vec<&Path> {
    f.root.iter().chain(f.cwd.iter()).map(PathBuf::as_path).collect()
}

/// The path the shell `spec` is executed by (Linux, macOS): its program with every link
/// resolved, checked once more against the folders (so what was checked is what starts, even
/// if a link is changed after the check); `None` where the program is used as it is (Windows).
/// Reads the file system: call it on a worker thread, right after [`local`].
pub fn exec_path(f: &Facts, spec: &Spec) -> Result<Option<String>, String> {
    if f.os == Os::Windows || spec.wsl_folder {
        return Ok(None);
    }
    let real = std::fs::canonicalize(&spec.program).map_err(|_| GONE.to_string())?;
    let real = real.to_str().ok_or_else(|| GONE.to_string())?.to_string();
    if local_roots(f).iter().any(|r| local_inside(&real, r)) {
        // the setting is named only when it named this program
        let from_setting = user_program(f.user_shell.as_ref()).ok().flatten().is_some_and(|p| p == spec.program);
        return Err(if from_setting { INSIDE_FOLDER } else { SHELL_INSIDE_FOLDER }.to_string());
    }
    Ok(Some(real))
}

/// The chat's shell in a remote window: the user's `terminal.integrated.shell.linux` when
/// set (absolute and outside the folder, else refused), else `None` (the server chooses).
pub fn chat_remote(wb: &Workbench) -> Result<Option<Spec>, String> {
    remote(&Facts::of(wb))
}

/// [`chat_remote`] from facts.
pub fn remote(f: &Facts) -> Result<Option<Spec>, String> {
    let Some(p) = user_program(f.user_shell.as_ref())? else { return Ok(None) };
    if f.remote_root.as_deref().is_some_and(|r| posix_inside(&p, r)) {
        return Err(INSIDE_FOLDER.to_string());
    }
    Ok(Some(unix_spec(p, user_args(f.user_args.as_ref()))))
}

/// The user's `terminal.integrated.shellArgs.linux` (user layer), for a remote window whose
/// server chooses the program.
pub fn chat_args(wb: &Workbench) -> Vec<String> {
    user_args(lookup(wb.settings.user_layer(), ARGS_KEY).as_ref())
}

/// The folders no Windows program may come from: the folder's root and the chat's own folder,
/// trusted or not.
fn forbidden_roots(f: &Facts) -> Vec<PathBuf> {
    local_roots(f).into_iter().map(Path::to_path_buf).collect()
}

/// PowerShell or Command Prompt on this machine, by the panel's selection (`select_here`)
/// with the name as `default_profile` and nothing else of the user's settings. Reads
/// `PATH` folders: call it on a worker thread only.
pub fn windows_named(wb: &Workbench, name: &str) -> Result<Spec, String> {
    windows_named_in(&Facts::of(wb), name, &ferrum_platform::shell::select_here)
}

/// [`windows_named`] with the selection given (`select_here` in the product).
pub fn windows_named_in(f: &Facts, name: &str, select: &Select<'_>) -> Result<Spec, String> {
    let not_found = || format!("{name} was not found on this computer.");
    if name != POWERSHELL && name != COMMAND_PROMPT {
        return Err(not_found());
    }
    let s = WinSettings { legacy_shell: None, legacy_args: Vec::new(), default_profile: Some(name.to_string()), profiles: Vec::new() };
    let forbidden = forbidden_roots(f);
    // a folder at a drive root holds every program of that drive: say so, not "not found"
    let refused = || match forbidden.iter().any(|r| drive_root(&r.to_string_lossy())) {
        true => format!("{name} is inside the open folder, so Terminal in chat does not use it."),
        false => not_found(),
    };
    let c = select(&s, &forbidden).map_err(|_| refused())?;
    let in_folder = forbidden.iter().any(|r| winpath::starts_with(&c.program, &r.to_string_lossy()));
    if !winpath::parse(&c.program).is_absolute() || in_folder || not_a_plain_file_path(&c.program) {
        return Err(refused());
    }
    Ok(Spec { program: c.program, args: c.args, name: name.to_string(), wsl_folder: false })
}

/// Is `p` a drive's root (`C:\`)?
fn drive_root(p: &str) -> bool {
    let t = p.trim_end_matches(['\\', '/']);
    t.len() == 2 && t.as_bytes()[0].is_ascii_alphabetic() && t.as_bytes()[1] == b':'
}

/// A path Windows would not read as the file it names: a stream, a device, a reserved name
/// (`winpath::io_refusal`), a component with a trailing dot or space.
fn not_a_plain_file_path(p: &str) -> bool {
    winpath::io_refusal(p).is_some() || p.split(['\\', '/']).any(|c| c.ends_with('.') || c.ends_with(' '))
}

/// Does a Windows folder path say, by its words alone, that it is inside a distribution
/// (`\\wsl$\<distro>\...`, `\\wsl.localhost\...`, every spelling `wsl_location` reads)? No file IO,
/// so the UI thread can ask. A drive letter mapped to a distribution is not known here (that
/// needs the network drive's target: [`wsl_folder`], on a worker thread, resolves it).
pub fn in_distribution_words(root: &str) -> bool {
    let Some(distro) = ferrum_remote::path::wsl_unc_distro(root) else { return false };
    crate::host::valid_distro_name(&distro) && ferrum_remote::path::windows_to_wsl(root, &distro, "/mnt/").is_some()
}

/// Does starting Terminal ask "PowerShell or Command Prompt"? Only for Windows, a local folder
/// that is not inside a distribution (the distribution's shell starts there, no question).
pub fn needs_choice(windows: bool, remote: bool, wsl_folder: bool) -> bool {
    windows && !remote && !wsl_folder
}

/// The shell the user picked (`POWERSHELL` or `COMMAND_PROMPT`): on Windows by [`windows_named`]'s
/// rules; elsewhere (a debug test only) the usual shell. Reads the file system: a worker thread.
pub fn chosen(f: &Facts, name: &'static str) -> Result<Spec, String> {
    match f.os {
        Os::Windows => windows_named_in(f, name, &ferrum_platform::shell::select_here),
        _ => local(f),
    }
}

/// A Windows window's folder inside a distribution: `wsl.exe -d <distro> --cd <path>` from
/// System32 (the panel's `wsl_folder_shell`, with no Windows shell setting ever turning it
/// off). `None` elsewhere. Call it on a worker thread only: it looks at the folder's path,
/// which can block on a mapped network drive.
pub fn wsl_folder(wb: &Workbench) -> Option<Spec> {
    wsl_folder_in(&Facts::of(wb))
}

/// [`wsl_folder`] from facts.
pub fn wsl_folder_in(f: &Facts) -> Option<Spec> {
    if f.os != Os::Windows {
        return None;
    }
    let root = f.root.as_ref()?.to_string_lossy().into_owned();
    let (distro, _) = crate::host::launch::wsl_location(&root)?;
    let (program, args, _) = crate::host::launch::wsl_folder_shell(&root, false, &f.system32)?;
    Some(Spec { program, args, name: distro, wsl_folder: true })
}

/// The `<where>` of the chat's title `<where> — Terminal`: the distribution, the SSH host or
/// the container of a remote window; else the shell's name (`zsh`, `PowerShell`, the
/// distribution of a WSL folder). Empty when none is known.
pub fn where_name(wb: &Workbench, spec: Option<&Spec>) -> String {
    where_in(wb.host.remote(), spec)
}

/// [`where_name`] from the host and the shell.
pub fn where_in(remote: Option<&RemoteHost>, spec: Option<&Spec>) -> String {
    if let Some(r) = remote {
        return match &r.authority {
            Authority::Wsl(_) | Authority::Test(_) => r.distro.clone(),
            Authority::Ssh(h) => h.clone(),
            Authority::Container { name, .. } => name.clone(),
            Authority::Collab(_) => String::new(),
        };
    }
    spec.map(|s| s.name.clone()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{Authority, HostPath, RemoteHost};
    use ferrum_platform::shell::{Env, ShellChoice, Settings as WinSettings, select};
    use ferrum_platform::winpath;
    use ferrum_workspace::settings::Settings;
    use std::cell::RefCell;
    #[cfg(unix)]
    use std::path::Path;
    use std::path::PathBuf;

    const SYSTEM32: &str = r"C:\Windows\System32";

    /// A temp folder with a user settings file and a project whose `.vscode/settings.json`
    /// is read with no restriction (a trusted folder).
    struct World {
        dir: tempfile::TempDir,
        root: PathBuf,
        settings: Settings,
    }

    fn world(user: serde_json::Value, workspace: serde_json::Value) -> World {
        let dir = tempfile::tempdir().unwrap();
        let user_path = dir.path().join("user").join("settings.json");
        std::fs::create_dir_all(user_path.parent().unwrap()).unwrap();
        std::fs::write(&user_path, user.to_string()).unwrap();
        let root = dir.path().join("proj");
        std::fs::create_dir_all(root.join(".vscode")).unwrap();
        std::fs::write(root.join(".vscode").join("settings.json"), workspace.to_string()).unwrap();
        let settings = Settings::load(user_path, Some(&root));
        World { dir, root, settings }
    }

    #[cfg(unix)]
    fn facts(w: &World, os: Os, shell_env: Option<&str>) -> Facts {
        Facts::from_settings(&w.settings, Some(&HostPath::Local(w.root.clone())), true, os, shell_env.map(str::to_string), SYSTEM32.into())
    }

    #[cfg(unix)]
    fn program(r: Result<Spec, String>) -> String {
        r.unwrap().program
    }

    /// An existing program outside every world's folder (`<tools>/elsewhere/<name>`, `tools` a
    /// temp folder the test holds: nothing is left behind): a program that does not exist is
    /// never used.
    #[cfg(unix)]
    fn installed(tools: &tempfile::TempDir, name: &str) -> String {
        let dir = tools.path().join("elsewhere");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, "").unwrap();
        p.to_string_lossy().into_owned()
    }

    #[cfg(unix)]
    #[test]
    fn the_chat_never_takes_a_workspace_shell() {
        let tools = tempfile::tempdir().unwrap();
        let ws = serde_json::json!({
            "terminal.integrated.shell.linux": "/opt/elsewhere/sh",
            "terminal.integrated.shellArgs.linux": ["-c", "zq7canary-env"],
        });
        let w = world(serde_json::json!({}), ws.clone());
        assert_eq!(w.settings.terminal_shell().as_deref(), Some("/opt/elsewhere/sh"), "the workspace layer applies to the panel");
        let (fish, dash) = (installed(&tools, "fish"), installed(&tools, "dash"));
        assert_eq!(program(local(&facts(&w, Os::Linux, Some(&fish)))), fish);
        assert_eq!(program(local(&facts(&w, Os::Linux, None))), "/bin/bash");
        assert_eq!(program(local(&facts(&w, Os::Mac, None))), "/bin/zsh");
        let w = world(serde_json::json!({"terminal.integrated.shell.linux": dash}), ws);
        let s = local(&facts(&w, Os::Linux, Some(&fish))).unwrap();
        assert_eq!((s.program.as_str(), s.name.as_str(), s.wsl_folder), (dash.as_str(), "dash", false));
        assert!(s.args.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_workspace_cannot_add_arguments() {
        let tools = tempfile::tempdir().unwrap();
        let ws = serde_json::json!({"terminal": {"integrated": {"shellArgs.linux": ["-c", "zq7canary-env"]}}});
        let dash = installed(&tools, "dash");
        let w = world(serde_json::json!({"terminal.integrated.shell.linux": dash}), ws.clone());
        assert_eq!(w.settings.get::<Vec<String>>("terminal.integrated.shellArgs.linux").unwrap_or_default().len(), 2);
        assert!(local(&facts(&w, Os::Linux, None)).unwrap().args.is_empty());
        let w = world(serde_json::json!({"terminal.integrated.shellArgs.linux": ["-i"]}), ws);
        assert_eq!(local(&facts(&w, Os::Linux, Some(&dash))).unwrap().args, ["-i"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_bare_or_relative_shell_is_never_looked_up_through_path() {
        let tools = tempfile::tempdir().unwrap();
        for bad in [serde_json::json!("zsh"), serde_json::json!("./sh"), serde_json::json!("bin/sh"), serde_json::json!(" /bin/sh"), serde_json::json!(7)] {
            let w = world(serde_json::json!({"terminal.integrated.shell.linux": bad}), serde_json::json!({}));
            assert_eq!(local(&facts(&w, Os::Linux, Some(&installed(&tools, "fish")))), Err(NOT_ABSOLUTE.to_string()));
        }
        assert_eq!(NOT_ABSOLUTE, "terminal.integrated.shell.linux must be an absolute path to be used for Terminal in chat.");
        let w = world(serde_json::json!({}), serde_json::json!({}));
        for env in ["zsh", "./sh", "bin/sh", "", " /bin/sh"] {
            assert_eq!(program(local(&facts(&w, Os::Linux, Some(env)))), "/bin/bash");
            assert_eq!(program(local(&facts(&w, Os::Mac, Some(env)))), "/bin/zsh");
        }
        // An empty or null setting is not set.
        for unset in [serde_json::json!(""), serde_json::Value::Null] {
            let w = world(serde_json::json!({"terminal.integrated.shell.linux": unset}), serde_json::json!({}));
            let fish = installed(&tools, "fish");
            assert_eq!(program(local(&facts(&w, Os::Linux, Some(&fish)))), fish);
        }
    }

    #[test]
    fn a_remote_shell_setting_must_be_absolute_or_is_refused() {
        let remote = |user: serde_json::Value, ws: serde_json::Value| {
            let w = world(user, ws);
            let root = HostPath::Remote(ferrum_remote::RemotePath::parse("/home/me/proj").unwrap());
            let f = Facts::from_settings(&w.settings, Some(&root), true, Os::Linux, Some("/usr/bin/fish".into()), SYSTEM32.into());
            remote(&f)
        };
        assert_eq!(remote(serde_json::json!({}), serde_json::json!({})), Ok(None), "the server chooses");
        assert_eq!(remote(serde_json::json!({}), serde_json::json!({"terminal.integrated.shell.linux": "/opt/elsewhere/sh"})), Ok(None));
        let s = remote(serde_json::json!({"terminal.integrated.shell.linux": "/usr/bin/zsh", "terminal.integrated.shellArgs.linux": ["-i"]}), serde_json::json!({}));
        assert_eq!(s, Ok(Some(Spec { program: "/usr/bin/zsh".into(), args: vec!["-i".into()], name: "zsh".into(), wsl_folder: false })));
        for bad in ["zsh", "./zsh", "bin/zsh", r"C:\x\zsh"] {
            assert_eq!(remote(serde_json::json!({"terminal.integrated.shell.linux": bad}), serde_json::json!({})), Err(NOT_ABSOLUTE.to_string()));
        }
        for inside in ["/home/me/proj/sh", "/home/me/proj", "/home/me/x/../proj/./bin/sh"] {
            assert_eq!(remote(serde_json::json!({"terminal.integrated.shell.linux": inside}), serde_json::json!({})), Err(INSIDE_FOLDER.to_string()));
        }
        assert_eq!(remote(serde_json::json!({"terminal.integrated.shell.linux": "/home/me/project2/sh"}), serde_json::json!({})).unwrap().unwrap().program, "/home/me/project2/sh");
    }

    /// A resolver over fake installed programs, with `resolve_here`'s rule for the folder: a
    /// match inside a forbidden root is refused, never skipped for a later one.
    fn fake(files: Vec<String>, path_dirs: Vec<String>, forbidden: &[PathBuf]) -> impl Fn(&str) -> Option<String> {
        let forbidden: Vec<String> = forbidden.iter().map(|r| r.to_string_lossy().into_owned()).collect();
        move |p: &str| {
            let exists = |c: &str| files.iter().any(|f| winpath::eq(f, c));
            let hit = if p.contains(['\\', '/']) { exists(p).then(|| p.to_string()) } else { path_dirs.iter().map(|d| winpath::join(d, p)).find(|c| exists(c)) };
            hit.filter(|c| !forbidden.iter().any(|r| winpath::starts_with(c, r)))
        }
    }

    fn env() -> Env {
        Env { system_root: r"C:\Windows".into(), program_files: vec![r"C:\Program Files".into()] }
    }

    const PS7: &str = r"C:\Program Files\PowerShell\7\pwsh.exe";
    const CMD: &str = r"C:\Windows\System32\cmd.exe";

    fn windows_facts(w: &World, root: &str) -> Facts {
        Facts::from_settings(&w.settings, Some(&HostPath::Local(PathBuf::from(root))), true, Os::Windows, None, SYSTEM32.into())
    }

    #[test]
    fn the_two_windows_names_resolve_through_the_panels_selection() {
        let user = serde_json::json!({
            "terminal.integrated.shell.windows": r"C:\elsewhere\x.exe",
            "terminal.integrated.defaultProfile.windows": "Git Bash",
            "terminal.integrated.profiles.windows": {"PowerShell": {"path": r"C:\elsewhere\pwsh.exe"}, "Command Prompt": {"path": r"C:\elsewhere\cmd.exe"}},
        });
        let w = world(user, serde_json::json!({}));
        let f = windows_facts(&w, r"C:\Users\me\proj");
        let files = vec![PS7.to_string(), CMD.to_string(), r"C:\elsewhere\pwsh.exe".into(), r"C:\elsewhere\cmd.exe".into(), r"C:\elsewhere\x.exe".into(), r"C:\Program Files\Git\bin\bash.exe".into()];
        let seen: RefCell<Vec<WinSettings>> = RefCell::new(Vec::new());
        let sel = |s: &WinSettings, forbidden: &[PathBuf]| -> Result<ShellChoice, String> {
            seen.borrow_mut().push(s.clone());
            select(s, &env(), &fake(files.clone(), vec![SYSTEM32.into()], forbidden))
        };
        let ps = windows_named_in(&f, POWERSHELL, &sel).unwrap();
        assert_eq!(ps, Spec { program: PS7.into(), args: vec!["-NoLogo".into()], name: "PowerShell".into(), wsl_folder: false });
        let cmd = windows_named_in(&f, COMMAND_PROMPT, &sel).unwrap();
        assert_eq!(cmd, Spec { program: CMD.into(), args: Vec::new(), name: "Command Prompt".into(), wsl_folder: false });
        for s in seen.borrow().iter() {
            assert!(s.legacy_shell.is_none() && s.legacy_args.is_empty() && s.profiles.is_empty(), "never a setting of the user's: {s:?}");
        }
        let asked: Vec<_> = seen.borrow().iter().map(|s| s.default_profile.clone()).collect();
        assert_eq!(asked, [Some("PowerShell".to_string()), Some("Command Prompt".to_string())]);
        // Only the two names; Git Bash (a built-in profile name of the selection) is not one.
        assert!(windows_named_in(&f, "Git Bash", &sel).is_err());
        assert_eq!(seen.borrow().len(), 2, "an other name never reaches the selection");
        // Not installed: the sentence, and no path.
        let none = |s: &WinSettings, forbidden: &[PathBuf]| select(s, &env(), &fake(Vec::new(), Vec::new(), forbidden));
        assert_eq!(windows_named_in(&f, POWERSHELL, &none), Err("PowerShell was not found on this computer.".to_string()));
        assert_eq!(windows_named_in(&f, COMMAND_PROMPT, &none), Err("Command Prompt was not found on this computer.".to_string()));
    }

    #[test]
    fn a_powershell_inside_the_folder_is_never_the_shell() {
        let w = world(serde_json::json!({}), serde_json::json!({}));
        let root = r"C:\Users\me\proj";
        let mut f = windows_facts(&w, root);
        let planted = format!(r"{root}\pwsh.exe");
        for trusted in [true, false] {
            f.trusted = trusted;
            let given: RefCell<Vec<PathBuf>> = RefCell::new(Vec::new());
            let sel = |s: &WinSettings, forbidden: &[PathBuf]| -> Result<ShellChoice, String> {
                given.borrow_mut().extend(forbidden.iter().cloned());
                select(s, &env(), &fake(vec![planted.clone(), PS7.into(), CMD.into()], vec![root.into(), SYSTEM32.into()], forbidden))
            };
            let s = windows_named_in(&f, POWERSHELL, &sel).unwrap();
            assert_eq!(s.program, PS7, "trusted: {trusted}");
            assert_eq!(*given.borrow(), [PathBuf::from(root)], "the folder is forbidden, trusted: {trusted}");
        }
        // A selection that hands back a program inside the folder anyway is not used.
        let leaky = |_: &WinSettings, _: &[PathBuf]| Ok(ShellChoice { program: planted.clone(), args: Vec::new(), name: "pwsh".into() });
        assert_eq!(windows_named_in(&f, POWERSHELL, &leaky), Err("PowerShell was not found on this computer.".to_string()));
    }

    #[test]
    fn a_wsl_folder_gets_the_distribution_even_with_a_windows_shell_setting() {
        let user = serde_json::json!({
            "terminal.integrated.shell.windows": CMD,
            "terminal.integrated.defaultProfile.windows": "PowerShell",
        });
        let w = world(user, serde_json::json!({}));
        let root = r"\\wsl$\Ubuntu\home\me\proj";
        assert_eq!(crate::host::launch::wsl_folder_shell(root, true, SYSTEM32), None, "the panel gives it up for these settings");
        let want = Spec {
            program: r"C:\Windows\System32\wsl.exe".into(),
            args: vec!["-d".into(), "Ubuntu".into(), "--cd".into(), "/home/me/proj".into()],
            name: "Ubuntu".into(),
            wsl_folder: true,
        };
        let f = windows_facts(&w, root);
        assert_eq!(wsl_folder_in(&f), Some(want.clone()));
        assert_eq!(local(&f), Ok(want));
        assert_eq!(wsl_folder_in(&windows_facts(&w, r"C:\Users\me\proj")), None);
        let mut linux = windows_facts(&w, root);
        linux.os = Os::Linux;
        assert_eq!(wsl_folder_in(&linux), None, "only a Windows window has \\\\wsl$ folders");
    }

    #[test]
    fn where_is_the_distribution_the_host_or_the_shells_name() {
        let zsh = Spec { program: "/usr/bin/zsh".into(), args: Vec::new(), name: "zsh".into(), wsl_folder: false };
        let host = |a: Authority| RemoteHost::new(a, None);
        assert_eq!(where_in(Some(&host(Authority::Wsl(Some("Ubuntu".into())))), Some(&zsh)), "Ubuntu");
        assert_eq!(where_in(Some(&host(Authority::Test("Debian".into()))), None), "Debian");
        assert_eq!(where_in(Some(&host(Authority::Ssh("box".into()))), None), "box");
        assert_eq!(where_in(Some(&host(Authority::Container { name: "web".into(), user: None })), None), "web");
        assert_eq!(where_in(Some(&host(Authority::Wsl(None))), None), "", "not known yet");
        assert_eq!(where_in(None, Some(&zsh)), "zsh");
        assert_eq!(where_in(None, None), "");
        let w = world(serde_json::json!({}), serde_json::json!({}));
        let wsl = wsl_folder_in(&windows_facts(&w, r"\\wsl.localhost\Debian\srv")).unwrap();
        assert_eq!(where_in(None, Some(&wsl)), "Debian");
        let sel = |s: &WinSettings, forbidden: &[PathBuf]| select(s, &env(), &fake(vec![PS7.into(), CMD.into()], Vec::new(), forbidden));
        let f = windows_facts(&w, r"C:\Users\me\proj");
        assert_eq!(where_in(None, Some(&windows_named_in(&f, POWERSHELL, &sel).unwrap())), "PowerShell");
        assert_eq!(where_in(None, Some(&windows_named_in(&f, COMMAND_PROMPT, &sel).unwrap())), "Command Prompt");
    }

    #[cfg(unix)]
    #[test]
    fn a_shell_inside_the_folder_is_never_started() {
        let w = world(serde_json::json!({}), serde_json::json!({}));
        std::fs::create_dir_all(w.root.join("bin")).unwrap();
        std::fs::write(w.root.join("bin").join("sh"), "").unwrap();
        let inside = w.root.join("bin").join("sh").to_string_lossy().into_owned();
        let dotted = format!("{}/../proj/./bin/sh", w.root.to_string_lossy());
        let mut cases = vec![inside.clone(), dotted, w.root.to_string_lossy().into_owned()];
        #[cfg(unix)]
        {
            let link = w.dir.path().join("outside-link");
            std::os::unix::fs::symlink(Path::new(&inside), &link).unwrap();
            cases.push(link.to_string_lossy().into_owned());
        }
        for p in cases {
            std::fs::write(w.dir.path().join("user2.json"), serde_json::json!({"terminal.integrated.shell.linux": p}).to_string()).unwrap();
            let s = Settings::load(w.dir.path().join("user2.json"), Some(&w.root));
            let f = Facts::from_settings(&s, Some(&HostPath::Local(w.root.clone())), true, Os::Linux, None, SYSTEM32.into());
            assert_eq!(local(&f), Err(INSIDE_FOLDER.to_string()));
        }
        // $SHELL inside the folder: the fallback.
        assert_eq!(program(local(&facts(&w, Os::Linux, Some(&inside)))), "/bin/bash");
        // Beside the folder (a name that starts like it) is outside.
        let beside = format!("{}2/sh", w.root.to_string_lossy());
        std::fs::create_dir_all(format!("{}2", w.root.to_string_lossy())).unwrap();
        std::fs::write(&beside, "").unwrap();
        assert_eq!(program(local(&facts(&w, Os::Linux, Some(&beside)))), beside);
    }

    /// A dangling link outside the folder whose target would
    /// be inside it is not used: a program that does not resolve is refused.
    #[cfg(unix)]
    #[test]
    fn a_dangling_link_into_the_folder_is_not_used() {
        let w = world(serde_json::json!({}), serde_json::json!({}));
        let link = w.dir.path().join("dangling-sh");
        std::os::unix::fs::symlink(w.root.join("bin").join("sh"), &link).unwrap();
        let link = link.to_string_lossy().into_owned();
        std::fs::write(w.dir.path().join("user3.json"), serde_json::json!({"terminal.integrated.shell.linux": link}).to_string()).unwrap();
        let s = Settings::load(w.dir.path().join("user3.json"), Some(&w.root));
        let f = Facts::from_settings(&s, Some(&HostPath::Local(w.root.clone())), true, Os::Linux, None, SYSTEM32.into());
        assert_eq!(local(&f), Err(NOT_FOUND.to_string()));
        // a program that does not exist at all, too
        std::fs::write(w.dir.path().join("user4.json"), serde_json::json!({"terminal.integrated.shell.linux": w.dir.path().join("no-such-sh")}).to_string()).unwrap();
        let s = Settings::load(w.dir.path().join("user4.json"), Some(&w.root));
        let f = Facts::from_settings(&s, Some(&HostPath::Local(w.root.clone())), true, Os::Linux, None, SYSTEM32.into());
        assert_eq!(local(&f), Err(NOT_FOUND.to_string()));
    }

    /// `$SHELL` that is a dangling link into the folder: the fallback.
    #[cfg(unix)]
    #[test]
    fn a_shell_env_that_links_into_the_folder_falls_back() {
        let w = world(serde_json::json!({}), serde_json::json!({}));
        let link = w.dir.path().join("dangling-env-sh");
        std::os::unix::fs::symlink(w.root.join("bin").join("sh"), &link).unwrap();
        assert_eq!(program(local(&facts(&w, Os::Linux, Some(&link.to_string_lossy())))), fallback(Os::Linux, &|p| Path::new(p).exists()));
    }

    /// The chat's own working folder (a scratch folder of a chat without a project) is
    /// forbidden like the window's folder.
    #[cfg(unix)]
    #[test]
    fn a_shell_inside_the_chats_own_folder_is_refused() {
        let w = world(serde_json::json!({}), serde_json::json!({}));
        let scratch = w.dir.path().join("scratch-1");
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("sh"), "").unwrap();
        let inside = scratch.join("sh").to_string_lossy().into_owned();
        std::fs::write(w.dir.path().join("user5.json"), serde_json::json!({"terminal.integrated.shell.linux": inside}).to_string()).unwrap();
        let s = Settings::load(w.dir.path().join("user5.json"), None);
        let mut f = Facts::from_settings(&s, None, true, Os::Linux, Some(inside.clone()), SYSTEM32.into());
        f.cwd = Some(scratch.clone());
        assert_eq!(local(&f), Err(INSIDE_FOLDER.to_string()));
        // $SHELL there: the fallback; and the path that starts is checked against it too
        f.user_shell = None;
        assert_ne!(program(local(&f)), inside);
        let spec = unix_spec(inside.clone(), Vec::new());
        // no user setting named it, so none is named
        assert_eq!(exec_path(&f, &spec), Err(SHELL_INSIDE_FOLDER.to_string()));
    }

    /// Windows: the chat's folder is a forbidden root of the lookup (platform-neutral: no path of
    /// this machine is touched).
    #[test]
    fn the_chats_own_folder_is_a_forbidden_root_of_the_lookup() {
        let w = world(serde_json::json!({}), serde_json::json!({}));
        let mut f = Facts::from_settings(&w.settings, None, true, Os::Windows, None, SYSTEM32.into());
        f.cwd = Some(PathBuf::from(r"C:\scratch\one"));
        assert_eq!(forbidden_roots(&f), [PathBuf::from(r"C:\scratch\one")]);
    }

    /// A user settings file inside the folder is the folder's: its shell is not used.
    #[cfg(unix)]
    #[test]
    fn a_user_settings_file_inside_the_folder_is_not_used() {
        let tools = tempfile::tempdir().unwrap();
        let w = world(serde_json::json!({}), serde_json::json!({}));
        let dash = installed(&tools, "dash");
        let inner = w.root.join("cfg").join("settings.json");
        std::fs::create_dir_all(inner.parent().unwrap()).unwrap();
        std::fs::write(&inner, serde_json::json!({"terminal.integrated.shell.linux": dash, "terminal.integrated.shellArgs.linux": ["-c", "zq7canary-env"]}).to_string()).unwrap();
        let s = Settings::load(inner, Some(&w.root));
        let fish = installed(&tools, "fish");
        let f = Facts::from_settings(&s, Some(&HostPath::Local(w.root.clone())), true, Os::Linux, Some(fish.clone()), SYSTEM32.into());
        let got = local(&f).unwrap();
        assert_eq!((got.program, got.args), (fish, Vec::<String>::new()));
    }

    /// The path that starts is the checked one with its links resolved; a program
    /// outside the folder stays usable; Windows and WSL folders keep their program as it is.
    #[cfg(unix)]
    #[test]
    fn the_shell_starts_by_the_path_that_was_checked() {
        let tools = tempfile::tempdir().unwrap();
        let w = world(serde_json::json!({}), serde_json::json!({}));
        let real = installed(&tools, "real-sh");
        let link = w.dir.path().join("link-sh");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let mut f = facts(&w, Os::Linux, None);
        // the user setting names the link
        f.user_shell = Some(serde_json::json!(link.to_string_lossy()));
        let spec = unix_spec(link.to_string_lossy().into_owned(), Vec::new());
        let canonical = std::fs::canonicalize(&real).unwrap().to_string_lossy().into_owned();
        assert_eq!(exec_path(&f, &spec), Ok(Some(canonical)));
        // the link now leads into the folder: refused, never started
        std::fs::create_dir_all(w.root.join("bin")).unwrap();
        std::fs::write(w.root.join("bin").join("sh"), "").unwrap();
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(w.root.join("bin").join("sh"), &link).unwrap();
        assert_eq!(exec_path(&f, &spec), Err(INSIDE_FOLDER.to_string()));
        std::fs::remove_file(&link).unwrap();
        assert_eq!(exec_path(&f, &spec), Err(GONE.to_string()));
        let win = windows_facts(&w, r"C:\Users\me\proj");
        assert_eq!(exec_path(&win, &Spec { program: r"C:\x\pwsh.exe".into(), args: Vec::new(), name: "PowerShell".into(), wsl_folder: false }), Ok(None));
    }

    /// A shell found inside the folder that no user setting named (from
    /// `$SHELL` or the fallback, e.g. a folder `/usr` holding the resolved `/usr/bin/bash`) is
    /// refused with a sentence that names no setting; one the setting named names the setting.
    #[cfg(unix)]
    #[test]
    fn a_shell_inside_the_folder_names_the_setting_only_when_it_came_from_it() {
        let w = world(serde_json::json!({}), serde_json::json!({}));
        std::fs::create_dir_all(w.root.join("bin")).unwrap();
        let inside = w.root.join("bin").join("bash");
        std::fs::write(&inside, "").unwrap();
        let inside = inside.to_string_lossy().into_owned();
        let spec = unix_spec(inside.clone(), Vec::new());
        // from $SHELL or the fallback
        let f = facts(&w, Os::Linux, Some(&inside));
        assert_eq!(exec_path(&f, &spec), Err(SHELL_INSIDE_FOLDER.to_string()));
        assert_eq!(SHELL_INSIDE_FOLDER, "The shell is inside this folder, so Terminal cannot start here. Use the terminal panel.");
        // from the user setting
        let mut f = facts(&w, Os::Linux, None);
        f.user_shell = Some(serde_json::json!(inside));
        assert_eq!(exec_path(&f, &spec), Err(INSIDE_FOLDER.to_string()));
    }

    /// The fallback: bash (zsh on macOS), else /bin/sh when the first is missing.
    #[test]
    fn the_fallback_is_sh_when_bash_is_missing() {
        assert_eq!(fallback(Os::Linux, &|_| true), "/bin/bash");
        assert_eq!(fallback(Os::Mac, &|_| true), "/bin/zsh");
        assert_eq!(fallback(Os::Linux, &|p| p == "/bin/sh"), "/bin/sh");
        assert_eq!(fallback(Os::Mac, &|p| p == "/bin/sh"), "/bin/sh");
        assert_eq!(fallback(Os::Linux, &|_| false), "/bin/bash", "nothing exists: the start fails with a sentence");
    }

    /// Only a Windows window on a local folder outside a distribution asks.
    #[test]
    fn only_a_windows_local_folder_asks() {
        for windows in [false, true] {
            for remote in [false, true] {
                for wsl in [false, true] {
                    assert_eq!(needs_choice(windows, remote, wsl), windows && !remote && !wsl, "windows {windows}, remote {remote}, wsl {wsl}");
                }
            }
        }
    }

    /// The words of the path alone say "inside a distribution" (no file IO: the UI
    /// thread asks this); a mapped drive letter is never one by its words.
    #[test]
    fn a_folder_in_a_distribution_is_known_by_its_words() {
        for p in [r"\\wsl$\Ubuntu\home\me", r"\\wsl.localhost\Debian\a", "//wsl$/Ubuntu/x", r"\\WSL$\ubuntu\x", r"\\?\UNC\wsl$\Ubuntu\x"] {
            assert!(in_distribution_words(p), "{p}");
        }
        for p in [r"C:\Users\me", r"Z:\proj", r"\\server\share\x", r"\\wsl$\-bad\x", r"\\wsl$\\x", ""] {
            assert!(!in_distribution_words(p), "{p}");
        }
    }

    /// A distribution name must start with a letter or digit: `-x` would be an
    /// option of `wsl.exe`.
    #[test]
    fn a_distro_name_starting_with_a_dash_is_not_a_wsl_folder() {
        let w = world(serde_json::json!({}), serde_json::json!({}));
        for bad in [r"\\wsl$\-d\home\me", r"\\wsl$\.x\home\me", r"\\wsl$\_x\home\me"] {
            assert_eq!(wsl_folder_in(&windows_facts(&w, bad)), None, "{bad}");
            assert!(crate::host::launch::wsl_location(bad).is_none(), "{bad}");
        }
        assert!(wsl_folder_in(&windows_facts(&w, r"\\wsl$\Ubuntu-22.04\home\me")).is_some());
    }

    /// What the selection hands back is checked once more: a stream, a trailing
    /// dot or space, a device name are refused with the fixed sentence.
    #[test]
    fn a_windows_result_with_a_stream_or_trailing_dot_is_refused() {
        let w = world(serde_json::json!({}), serde_json::json!({}));
        let f = windows_facts(&w, r"C:\Users\me\proj");
        for bad in [r"C:\Windows\System32\cmd.exe:evil", r"C:\Windows\System32\cmd.exe::$DATA", r"C:\Windows\System32\cmd.exe.", r"C:\Windows\System32\cmd.exe ", r"C:\Windows\System32.\cmd.exe", r"C:\Windows\NUL\cmd.exe"] {
            let leaky = |_: &WinSettings, _: &[PathBuf]| Ok(ShellChoice { program: bad.into(), args: Vec::new(), name: "x".into() });
            assert_eq!(windows_named_in(&f, COMMAND_PROMPT, &leaky), Err("Command Prompt was not found on this computer.".to_string()), "{bad}");
        }
        let fine = |_: &WinSettings, _: &[PathBuf]| Ok(ShellChoice { program: CMD.into(), args: Vec::new(), name: "x".into() });
        assert_eq!(windows_named_in(&f, COMMAND_PROMPT, &fine).unwrap().program, CMD);
    }

    /// A program through a relative entry is never used.
    #[test]
    fn a_powershell_through_a_relative_path_entry_is_never_used() {
        let w = world(serde_json::json!({}), serde_json::json!({}));
        let f = windows_facts(&w, r"C:\Users\me\proj");
        for rel in [r"bin\pwsh.exe", r".\pwsh.exe", r"..\pwsh.exe", "pwsh.exe", r"\pwsh.exe"] {
            let leaky = |_: &WinSettings, _: &[PathBuf]| Ok(ShellChoice { program: rel.into(), args: Vec::new(), name: "pwsh".into() });
            assert_eq!(windows_named_in(&f, POWERSHELL, &leaky), Err("PowerShell was not found on this computer.".to_string()), "{rel}");
        }
        // and a relative entry of PATH reaches the selection as its own resolver's business: the
        // fake finds the program only through the relative directory, and the result is refused
        let sel = |s: &WinSettings, forbidden: &[PathBuf]| select(s, &env(), &fake(vec![r"bin\pwsh.exe".into()], vec!["bin".into()], forbidden));
        assert!(windows_named_in(&f, POWERSHELL, &sel).is_err());
    }

    /// A folder at a drive root holds every program of the drive: the sentence
    /// says so, not "was not found".
    #[test]
    fn a_folder_at_a_drive_root_says_inside_not_missing() {
        let w = world(serde_json::json!({}), serde_json::json!({}));
        let f = windows_facts(&w, r"C:\");
        let sel = |s: &WinSettings, forbidden: &[PathBuf]| select(s, &env(), &fake(vec![PS7.into(), CMD.into()], vec![SYSTEM32.into()], forbidden));
        let why = windows_named_in(&f, POWERSHELL, &sel).unwrap_err();
        assert_eq!(why, "PowerShell is inside the open folder, so Terminal in chat does not use it.");
        let leaky = |_: &WinSettings, _: &[PathBuf]| Ok(ShellChoice { program: PS7.into(), args: Vec::new(), name: "pwsh".into() });
        assert_eq!(windows_named_in(&f, POWERSHELL, &leaky).unwrap_err(), why);
        // a folder that is not a root keeps the plain sentence
        let g = windows_facts(&w, r"C:\Users\me\proj");
        let none = |s: &WinSettings, forbidden: &[PathBuf]| select(s, &env(), &fake(Vec::new(), Vec::new(), forbidden));
        assert_eq!(windows_named_in(&g, POWERSHELL, &none), Err("PowerShell was not found on this computer.".to_string()));
    }

    /// The folder at the root of the file system: the user's settings file is
    /// inside it, so no user value is used; the fallback is checked right before the start.
    #[cfg(unix)]
    #[test]
    fn the_folder_at_the_root_refuses_the_setting_and_falls_back() {
        let tools = tempfile::tempdir().unwrap();
        let w = world(serde_json::json!({"terminal.integrated.shell.linux": installed(&tools, "root-sh")}), serde_json::json!({}));
        let mut f = facts(&w, Os::Linux, None);
        f.root = Some(PathBuf::from("/"));
        let spec = local(&f).unwrap();
        assert_eq!(spec.program, fallback(Os::Linux, &|p| Path::new(p).exists()), "the setting inside / is not used");
        // the fallback did not come from the setting: it is not named
        assert_eq!(exec_path(&f, &spec), Err(SHELL_INSIDE_FOLDER.to_string()), "and the fallback is refused right before the start");
    }

    /// A non-string element of `shellArgs` drops only itself.
    #[test]
    fn a_non_string_shell_arg_drops_only_itself() {
        let w = world(serde_json::json!({"terminal.integrated.shellArgs.linux": ["-c", 1, null, "echo"]}), serde_json::json!({}));
        // (Facts built here: the Unix-only helper is not needed)
        let own = |w: &World| Facts::from_settings(&w.settings, Some(&HostPath::Local(w.root.clone())), true, Os::Linux, None, SYSTEM32.into());
        let spec = local(&own(&w)).unwrap();
        assert_eq!(spec.args, ["-c", "echo"]);
        let w = world(serde_json::json!({"terminal.integrated.shellArgs.linux": "not-a-list"}), serde_json::json!({}));
        assert!(local(&own(&w)).unwrap().args.is_empty());
    }
}

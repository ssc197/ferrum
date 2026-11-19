//! Windows terminal shell selection (pure: program lookup is a closure).
//!
//! Order, like VS Code: the legacy `terminal.integrated.shell.windows` setting, else the
//! profile named by `terminal.integrated.defaultProfile.windows` in
//! `terminal.integrated.profiles.windows`, else the first installed of PowerShell 7
//! (`pwsh.exe` in `PATH`, then `%ProgramFiles%\PowerShell\7`), Windows PowerShell
//! (`%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe`) and
//! `%SystemRoot%\System32\cmd.exe`. The app passes values from the USER settings layer only.
//!
//! A WSL distribution is an ordinary profile: `{"path": "wsl.exe", "args": ["-d", "Ubuntu"]}`
//! (or the Ferrum shorthand `{"source": "WSL", "distro": "Ubuntu"}`). Built-in fallbacks are
//! absolute paths under `%SystemRoot%`; nothing is resolved relative to a current directory.

use crate::winpath;

/// A profile from `terminal.integrated.profiles.windows`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Profile {
    /// Candidate programs; the first one that resolves wins (VS Code allows a list).
    pub path: Vec<String>,
    pub args: Vec<String>,
    /// `PowerShell`, `Git Bash`, `WSL` (Ferrum also accepts `Command Prompt`).
    pub source: Option<String>,
    /// For `source: "WSL"`.
    pub distro: Option<String>,
}

/// What to start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellChoice {
    /// Absolute program path.
    pub program: String,
    pub args: Vec<String>,
    /// Tab name (`pwsh`, `powershell`, `cmd`, `wsl`, ...).
    pub name: String,
}

/// The environment the selection depends on.
#[derive(Clone, Debug, Default)]
pub struct Env {
    /// `%SystemRoot%` (`C:\Windows`).
    pub system_root: String,
    /// `%ProgramFiles%` and friends, in lookup order.
    pub program_files: Vec<String>,
}

/// Inputs from the user's settings.
#[derive(Clone, Debug, Default)]
pub struct Settings {
    pub legacy_shell: Option<String>,
    pub legacy_args: Vec<String>,
    pub default_profile: Option<String>,
    pub profiles: Vec<(String, Profile)>,
}

fn tab_name(program: &str) -> String {
    let p = winpath::parse(program);
    let last = p.parts.last().cloned().unwrap_or_else(|| program.to_string());
    let stem = match last.rfind('.') {
        Some(i) if i > 0 => last[..i].to_string(),
        _ => last,
    };
    stem.to_lowercase()
}

/// Resolve a program spelled in settings (`resolve` maps a bare name or absolute path to
/// an absolute existing program, or `None`).
fn choice(program: &str, args: Vec<String>, resolve: &dyn Fn(&str) -> Option<String>) -> Option<ShellChoice> {
    let program = resolve(program)?;
    Some(ShellChoice { name: tab_name(&program), program, args })
}

fn source_profile(src: &str, distro: Option<&str>, args: &[String], env: &Env, resolve: &dyn Fn(&str) -> Option<String>) -> Option<ShellChoice> {
    match src.to_ascii_lowercase().as_str() {
        "powershell" => powershell(env, resolve).map(|mut c| {
            if !args.is_empty() {
                c.args = args.to_vec();
            }
            c
        }),
        "command prompt" | "cmd" => choice(&winpath::join(&system32(env), "cmd.exe"), args.to_vec(), resolve),
        "git bash" => env
            .program_files
            .iter()
            .map(|pf| winpath::join(pf, r"Git\bin\bash.exe"))
            .find_map(|p| choice(&p, if args.is_empty() { vec!["--login".into(), "-i".into()] } else { args.to_vec() }, resolve)),
        "wsl" => {
            let mut a = Vec::new();
            if let Some(d) = distro.filter(|d| !d.is_empty()) {
                a.push("-d".to_string());
                a.push(d.to_string());
            }
            a.extend(args.iter().cloned());
            choice(&winpath::join(&system32(env), "wsl.exe"), a, resolve).map(|mut c| {
                if let Some(d) = distro {
                    c.name = format!("{d} (WSL)");
                }
                c
            })
        }
        _ => None,
    }
}

fn system32(env: &Env) -> String {
    winpath::join(&env.system_root, "System32")
}

fn powershell(env: &Env, resolve: &dyn Fn(&str) -> Option<String>) -> Option<ShellChoice> {
    let logo = || vec!["-NoLogo".to_string()];
    choice("pwsh.exe", logo(), resolve)
        .or_else(|| env.program_files.iter().find_map(|pf| choice(&winpath::join(pf, r"PowerShell\7\pwsh.exe"), logo(), resolve)))
        .or_else(|| choice(&winpath::join(&system32(env), r"WindowsPowerShell\v1.0\powershell.exe"), logo(), resolve))
}

/// The [`Env`] of this machine (`%SystemRoot%`, `%ProgramW6432%`, `%ProgramFiles%`,
/// `%ProgramFiles(x86)%`).
pub fn env_here() -> Env {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let mut program_files: Vec<String> = Vec::new();
    for k in ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(v) = var(k)
            && !program_files.iter().any(|p| winpath::eq(p, &v))
        {
            program_files.push(v);
        }
    }
    if program_files.is_empty() {
        program_files.push(r"C:\Program Files".to_string());
    }
    Env { system_root: var("SystemRoot").unwrap_or_else(|| r"C:\Windows".to_string()), program_files }
}

/// [`select`] on this machine, programs resolved with [`crate::program::resolve_here`]
/// (absolute `PATH` entries only; nothing inside `forbidden_roots`).
pub fn select_here(s: &Settings, forbidden_roots: &[std::path::PathBuf]) -> Result<ShellChoice, String> {
    let resolve = |p: &str| crate::program::resolve_here(p, None, forbidden_roots).ok().map(|p| p.to_string_lossy().into_owned());
    select(s, &env_here(), &resolve)
}

/// The shell to start (see the module docs). `Err` explains a configured shell or profile
/// that could not be resolved (the user asked for it explicitly, so there is no silent
/// fallback to a different program).
pub fn select(s: &Settings, env: &Env, resolve: &dyn Fn(&str) -> Option<String>) -> Result<ShellChoice, String> {
    if let Some(sh) = s.legacy_shell.as_deref().map(str::trim).filter(|x| !x.is_empty()) {
        return choice(sh, s.legacy_args.clone(), resolve)
            .ok_or_else(|| format!("terminal.integrated.shell.windows: `{sh}` was not found (or is not allowed)"));
    }
    if let Some(name) = s.default_profile.as_deref().filter(|x| !x.is_empty()) {
        let Some((_, p)) = s.profiles.iter().find(|(n, _)| n == name) else {
            // VS Code's built-in profile names work without a profiles entry.
            return source_profile(name, None, &[], env, resolve)
                .ok_or_else(|| format!("terminal.integrated.defaultProfile.windows: no profile named `{name}`"));
        };
        if let Some(c) = p.path.iter().find_map(|cand| choice(cand, p.args.clone(), resolve)) {
            return Ok(c);
        }
        if let Some(src) = &p.source
            && let Some(c) = source_profile(src, p.distro.as_deref(), &p.args, env, resolve)
        {
            return Ok(c);
        }
        return Err(format!("terminal profile `{name}`: no program found (or it is not allowed)"));
    }
    powershell(env, resolve)
        .or_else(|| choice(&winpath::join(&system32(env), "cmd.exe"), Vec::new(), resolve))
        .ok_or_else(|| "no shell found (pwsh.exe, powershell.exe or cmd.exe)".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> Env {
        Env { system_root: r"C:\Windows".into(), program_files: vec![r"C:\Program Files".into()] }
    }

    /// A resolver over a fake set of installed programs; bare names are looked up in
    /// `path_dirs`.
    fn resolver(files: &'static [&'static str], path_dirs: &'static [&'static str]) -> impl Fn(&str) -> Option<String> {
        move |p: &str| {
            let exists = |c: &str| files.iter().any(|f| winpath::eq(f, c));
            if p.contains(['\\', '/']) {
                return exists(p).then(|| p.to_string());
            }
            path_dirs.iter().map(|d| winpath::join(d, p)).find(|c| exists(c))
        }
    }

    #[test]
    fn auto_prefers_pwsh_then_windows_powershell_then_cmd() {
        let all: &[&str] = &[r"C:\Program Files\PowerShell\7\pwsh.exe", r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe", r"C:\Windows\System32\cmd.exe"];
        let c = select(&Settings::default(), &env(), &resolver(all, &[])).unwrap();
        assert_eq!((c.program.as_str(), c.name.as_str()), (r"C:\Program Files\PowerShell\7\pwsh.exe", "pwsh"));
        assert_eq!(c.args, ["-NoLogo"]);
        let in_path = select(&Settings::default(), &env(), &resolver(&[r"D:\ps7\pwsh.exe", r"C:\Windows\System32\cmd.exe"], &[r"D:\ps7"])).unwrap();
        assert_eq!(in_path.program, r"D:\ps7\pwsh.exe", "pwsh from PATH first");
        let c = select(&Settings::default(), &env(), &resolver(&all[1..], &[])).unwrap();
        assert_eq!(c.name, "powershell");
        let c = select(&Settings::default(), &env(), &resolver(&all[2..], &[])).unwrap();
        assert_eq!((c.name.as_str(), c.args.len()), ("cmd", 0));
        assert!(select(&Settings::default(), &env(), &resolver(&[], &[])).is_err());
    }

    #[test]
    fn legacy_setting_and_profiles() {
        let files: &[&str] = &[r"C:\Windows\System32\cmd.exe", r"C:\Windows\System32\wsl.exe", r"C:\Program Files\Git\bin\bash.exe", r"C:\Program Files\PowerShell\7\pwsh.exe"];
        let r = resolver(files, &[r"C:\Windows\System32"]);
        let s = Settings { legacy_shell: Some("cmd.exe".into()), legacy_args: vec!["/k".into()], ..Default::default() };
        let c = select(&s, &env(), &r).unwrap();
        assert_eq!((c.program.as_str(), c.args.clone()), (r"C:\Windows\System32\cmd.exe", vec!["/k".to_string()]));
        let missing = Settings { legacy_shell: Some(r"C:\nope\fish.exe".into()), ..Default::default() };
        assert!(select(&missing, &env(), &r).is_err(), "an explicit shell is never silently replaced");

        let wsl = Profile { path: vec!["wsl.exe".into()], args: vec!["-d".into(), "Ubuntu".into()], ..Default::default() };
        let short = Profile { source: Some("WSL".into()), distro: Some("Debian".into()), ..Default::default() };
        let git = Profile { source: Some("Git Bash".into()), ..Default::default() };
        let multi = Profile { path: vec![r"C:\missing\x.exe".into(), r"C:\Windows\System32\cmd.exe".into()], ..Default::default() };
        let profiles = vec![("Ubuntu".to_string(), wsl), ("Debian (WSL)".into(), short), ("Git Bash".into(), git), ("CMD".into(), multi)];
        let pick = |name: &str| select(&Settings { default_profile: Some(name.into()), profiles: profiles.clone(), ..Default::default() }, &env(), &r);
        let c = pick("Ubuntu").unwrap();
        assert_eq!((c.program.as_str(), c.args.clone()), (r"C:\Windows\System32\wsl.exe", vec!["-d".to_string(), "Ubuntu".to_string()]));
        let c = pick("Debian (WSL)").unwrap();
        assert_eq!((c.args.clone(), c.name.as_str()), (vec!["-d".to_string(), "Debian".to_string()], "Debian (WSL)"));
        assert_eq!(pick("Git Bash").unwrap().args, ["--login", "-i"]);
        assert_eq!(pick("CMD").unwrap().program, r"C:\Windows\System32\cmd.exe", "first existing candidate");
        assert_eq!(pick("PowerShell").unwrap().name, "pwsh", "built-in profile name without an entry");
        assert!(pick("Nope").is_err());
    }
}

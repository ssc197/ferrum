//! Every command-line program Ferrum itself starts (agents, their probes, routines, Codex
//! Cloud, the customization CLI operations, chat-history helpers, clipboard tools, the OS
//! scheduler, sign-in) is built HERE, by one rule:
//!
//! * **program**: resolved by Ferrum's program policy ([`crate::program`]: absolute `PATH`
//!   entries only, never the current directory, never inside a workspace folder); a
//!   `#!/usr/bin/env <name>` script (npm installs `claude`, `codex` and the adapters that
//!   way) runs as `<interpreter> [interpreter args] <script>` with the interpreter resolved
//!   by the SAME policy, never by the kernel's `env` searching `PATH`;
//! * **argv** = the resolved program + its fixed args + the operation's args, in that order
//!   ([`Program::pre`] keeps the script and fixed args, so an operation's args can never take
//!   the script's place);
//! * **PATH** of the child: the given one without relative or empty entries and without
//!   entries inside a workspace folder ([`sanitize_path`]);
//! * **cwd**: chosen per operation and stated ([`Cwd`]): a neutral directory (the user's home,
//!   else the temp folder) unless the operation needs the folder.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// A resolver of bare names / absolute paths (the platform policy, a remote host's policy, a
/// test fake): `(command, workspace roots) -> absolute path`.
pub type Resolve<'a> = &'a dyn Fn(&str, &[PathBuf]) -> Result<PathBuf, String>;

/// A program as Ferrum runs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    /// What is executed: the program itself, or the interpreter of its `env` line.
    pub exec: PathBuf,
    /// Before the operation's args: the interpreter's args and the script, then the
    /// program's fixed args.
    pub pre: Vec<OsString>,
}

/// The `#!/usr/bin/env <name> [args]` line of a script: `(name, args)`; `None` for anything
/// else (a binary, an absolute interpreter the kernel runs). `env` options and `VAR=x`
/// assignments before the name are skipped.
pub fn env_interpreter(script: &Path) -> Option<(String, Vec<String>)> {
    use std::io::Read;
    let mut f = std::fs::File::open(script).ok()?;
    let mut head = [0u8; 256];
    let n = f.read(&mut head).unwrap_or(0);
    let line = head[..n].strip_prefix(b"#!")?;
    let line = String::from_utf8_lossy(line.split(|b| *b == b'\n').next().unwrap_or(&[])).trim().to_string();
    let mut words: Vec<String> = line.split_whitespace().map(str::to_string).collect();
    if words.is_empty() {
        return None;
    }
    let interp = words.remove(0);
    if Path::new(&interp).file_name().and_then(|n| n.to_str()) != Some("env") {
        return None;
    }
    // `env`'s own options before the name (an option's ARGUMENT is never
    // taken for the interpreter): with an argument `-u NAME` / `-uNAME` / `--unset[=]NAME`,
    // `-C DIR` / `--chdir[=]DIR`, `-P DIR` (BSD); without `-i`, `-`, `-0`, `-v`,
    // `--ignore-environment`, `--null`, `--debug`; `-S` / `--split-string` (its string is
    // split on whitespace like the rest of the line; `-Snode` carries the first word);
    // `--` ends the options; `VAR=x` assignments are skipped. An unknown option: no guess.
    let mut i = 0;
    while i < words.len() {
        let w = words[i].clone();
        if w == "--" {
            i += 1;
            break;
        }
        if w == "-" || (!w.starts_with('-') && w.contains('=')) {
            i += 1; // `env -`, `env VAR=x node`
            continue;
        }
        if !w.starts_with('-') {
            break;
        }
        if matches!(w.as_str(), "-u" | "--unset" | "-C" | "--chdir" | "-P") {
            i += 2;
            continue;
        }
        let short_with_arg = !w.starts_with("--") && w.len() > 2 && (w.starts_with("-u") || w.starts_with("-C") || w.starts_with("-P"));
        if short_with_arg || w.starts_with("--unset=") || w.starts_with("--chdir=") {
            i += 1;
            continue;
        }
        if matches!(w.as_str(), "-i" | "-0" | "-v" | "--ignore-environment" | "--null" | "--debug" | "-S" | "--split-string") {
            i += 1;
            continue;
        }
        let split = w.strip_prefix("--split-string=").or_else(|| w.strip_prefix("-S").filter(|r| !r.is_empty() && !w.starts_with("--")));
        if let Some(rest) = split {
            words[i] = rest.to_string();
            continue;
        }
        return None;
    }
    let name = words.get(i)?.clone();
    Some((name, words[i + 1..].to_vec()))
}

/// This machine's program policy as a [`Resolve`].
pub fn resolve_here(command: &str, roots: &[PathBuf]) -> Result<PathBuf, String> {
    #[cfg(unix)]
    {
        crate::program::resolve_unix_here(command, roots).map_err(|e| e.to_string())
    }
    #[cfg(not(unix))]
    {
        crate::program::resolve_here(command, None, roots).map_err(|e| e.to_string())
    }
}

impl Program {
    /// `command` (a bare name or an absolute path) by this machine's policy, then its `env`
    /// interpreter.
    pub fn resolve(command: &str, roots: &[PathBuf]) -> Result<Program, String> {
        Program::resolve_with(command, roots, &resolve_here)
    }

    /// [`Program::resolve`] with another resolver (a remote host's policy, tests).
    pub fn resolve_with(command: &str, roots: &[PathBuf], resolve: Resolve<'_>) -> Result<Program, String> {
        let path = resolve(command, roots)?;
        Program::of_path(path, roots, resolve)
    }

    /// A program the policy already resolved to `path`: its `env` interpreter (resolved by
    /// `resolve`, never inside `roots`) runs it.
    pub fn of_path(path: PathBuf, roots: &[PathBuf], resolve: Resolve<'_>) -> Result<Program, String> {
        match env_interpreter(&path) {
            Some((name, rest)) => {
                let interp = resolve(&name, roots).map_err(|e| format!("the interpreter `{name}` of {}: {e}", path.display()))?;
                let mut pre: Vec<OsString> = rest.into_iter().map(OsString::from).collect();
                pre.push(path.into_os_string());
                Ok(Program { exec: interp, pre })
            }
            None => Ok(Program { exec: path, pre: Vec::new() }),
        }
    }

    /// A launch vector (`[exec, pre...]`, as a host reported it) back.
    pub fn from_launch(launch: &[OsString]) -> Option<Program> {
        let (exec, pre) = launch.split_first()?;
        Some(Program { exec: PathBuf::from(exec), pre: pre.to_vec() })
    }

    /// `[exec, pre...]`.
    pub fn launch(&self) -> Vec<OsString> {
        let mut v = vec![self.exec.clone().into_os_string()];
        v.extend(self.pre.iter().cloned());
        v
    }

    /// The program's fixed args after the script.
    pub fn with_fixed<S: AsRef<OsStr>>(mut self, fixed: &[S]) -> Program {
        self.pre.extend(fixed.iter().map(|a| a.as_ref().to_os_string()));
        self
    }
}

/// Where an invocation runs (stated by every caller).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cwd {
    /// The user's home, else the temp folder: agent CLIs read project configuration from
    /// their working directory, so everything that does not need the folder runs here.
    Neutral,
    /// The open folder (the operation works on it: an agent session, `codex cloud apply`).
    Folder(PathBuf),
    /// A home directory named by the caller (a remote host's user home, a probe's cwd).
    Home(PathBuf),
}

impl Cwd {
    pub fn path(&self) -> PathBuf {
        match self {
            Cwd::Neutral => neutral_dir(),
            Cwd::Folder(p) | Cwd::Home(p) => p.clone(),
        }
    }
}

/// The neutral working directory: home, else the temp folder (never a workspace).
pub fn neutral_dir() -> PathBuf {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).filter(|h| h.is_absolute() && h.is_dir());
    home.unwrap_or_else(std::env::temp_dir)
}

/// `p` without empty / relative entries and without entries inside `roots` (or their
/// canonical forms): such an entry would make a bare name the child runs resolve to the
/// repository's program. `None` when nothing is left or the list cannot be joined.
pub fn sanitize_path(p: &OsStr, roots: &[PathBuf]) -> Option<OsString> {
    let mut all: Vec<PathBuf> = roots.iter().filter(|r| !r.as_os_str().is_empty()).cloned().collect();
    all.extend(roots.iter().filter_map(|r| std::fs::canonicalize(r).ok()));
    let inside = |e: &Path| {
        let real = std::fs::canonicalize(e).ok();
        all.iter().any(|r| e.starts_with(r) || real.as_ref().is_some_and(|x| x.starts_with(r)))
    };
    let keep: Vec<PathBuf> = std::env::split_paths(p).filter(|e| !e.as_os_str().is_empty() && e.is_absolute() && !inside(e)).collect();
    std::env::join_paths(keep).ok()
}

/// One invocation: exactly what is executed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invocation {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub cwd: PathBuf,
    /// The child's `PATH` (sanitized); `None`: no `PATH` at all.
    pub path: Option<OsString>,
}

/// Build the invocation of `program` with the operation's `args` in `cwd`; `path_env` is the
/// `PATH` the child would inherit (`None`: this process's), sanitized against `roots`.
pub fn invocation<S: AsRef<OsStr>>(program: &Program, args: &[S], cwd: Cwd, roots: &[PathBuf], path_env: Option<&OsStr>) -> Invocation {
    let mut argv = program.pre.clone();
    argv.extend(args.iter().map(|a| a.as_ref().to_os_string()));
    let path = match path_env {
        Some(p) => Some(p.to_os_string()),
        None => std::env::var_os("PATH"),
    };
    Invocation { program: program.exec.clone(), args: argv, cwd: cwd.path(), path: path.and_then(|p| sanitize_path(&p, roots)) }
}

impl Invocation {
    /// The command: program, args, cwd, `PATH`; stdin closed (callers that pipe set it).
    pub fn command(&self) -> std::process::Command {
        self.command_env(false, std::iter::empty::<(OsString, OsString)>())
    }

    /// [`Invocation::command`] with an environment: `clear` starts from nothing, then `set`;
    /// the sanitized `PATH` is applied last (it wins over a `PATH` in `set`).
    pub fn command_env<K: AsRef<OsStr>, V: AsRef<OsStr>>(&self, clear: bool, set: impl IntoIterator<Item = (K, V)>) -> std::process::Command {
        let mut c = std::process::Command::new(&self.program);
        self.apply(&mut c, clear, set);
        c.args(&self.args);
        c
    }

    /// The same invocation started through `wrapper wrapper_args.. <program> <args>..` (the
    /// agent reaper).
    pub fn command_via<K: AsRef<OsStr>, V: AsRef<OsStr>>(&self, wrapper: &Path, wrapper_args: &[&OsStr], clear: bool, set: impl IntoIterator<Item = (K, V)>) -> std::process::Command {
        let mut c = std::process::Command::new(wrapper);
        self.apply(&mut c, clear, set);
        c.args(wrapper_args).arg(&self.program).args(&self.args);
        c
    }

    fn apply<K: AsRef<OsStr>, V: AsRef<OsStr>>(&self, c: &mut std::process::Command, clear: bool, set: impl IntoIterator<Item = (K, V)>) {
        if clear {
            c.env_clear();
        }
        for (k, v) in set {
            c.env(k, v);
        }
        match &self.path {
            Some(p) => c.env("PATH", p),
            None => c.env_remove("PATH"),
        };
        c.current_dir(&self.cwd).stdin(std::process::Stdio::null());
    }

    /// `program args..` for logs and transcripts.
    pub fn display(&self) -> String {
        let mut s = self.program.to_string_lossy().into_owned();
        for a in &self.args {
            s.push(' ');
            s.push_str(&a.to_string_lossy());
        }
        s
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn exe(p: &Path, body: &str) {
        std::fs::write(p, body).unwrap();
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn interpreted_scripts_keep_their_script_and_fixed_args_before_the_operation() {
        let d = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(d.path()).unwrap();
        let (bin, ws) = (base.join("bin"), base.join("ws"));
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(ws.join("tools")).unwrap();
        exe(&bin.join("codex"), "#!/usr/bin/env -S node --no-warnings\n");
        exe(&bin.join("node"), "");
        let resolve = |n: &str, _r: &[PathBuf]| if n.starts_with('/') { Ok(PathBuf::from(n)) } else { Ok(bin.join(n)) };
        let p = Program::resolve_with("codex", std::slice::from_ref(&ws), &resolve).unwrap().with_fixed(&["--fixed"]);
        assert_eq!(p.exec, bin.join("node"));
        let path = format!("rel:{}:::/usr/bin:{}", ws.join("tools").display(), bin.display());
        let inv = invocation(&p, &["cloud", "exec"], Cwd::Folder(ws.clone()), std::slice::from_ref(&ws), Some(OsStr::new(&path)));
        let args: Vec<String> = inv.args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args, vec!["--no-warnings".to_string(), bin.join("codex").display().to_string(), "--fixed".into(), "cloud".into(), "exec".into()]);
        assert_eq!(inv.cwd, ws);
        assert_eq!(inv.path, Some(OsString::from(format!("/usr/bin:{}", bin.display()))), "relative, empty and in-folder entries dropped");
        assert_eq!(invocation(&p, &[] as &[&str], Cwd::Neutral, &[], None).cwd, neutral_dir());
        // the interpreter is refused like any program
        let refuse = |n: &str, _r: &[PathBuf]| if n == "node" { Err("refused: inside the workspace".to_string()) } else { Ok(bin.join(n)) };
        assert!(Program::resolve_with("codex", &[], &refuse).unwrap_err().contains("interpreter `node`"));
        // a binary: no interpreter
        exe(&bin.join("tool"), "\x7fELF");
        assert_eq!(Program::resolve_with("tool", &[], &resolve).unwrap(), Program { exec: bin.join("tool"), pre: vec![] });
    }

    /// `env` options before the interpreter's name — with an argument
    /// (`-u NAME`, `-C DIR`, `--unset=NAME`), without (`-i`, `-`, `--`), `-S` with the rest
    /// split — never make an option's argument the interpreter.
    #[test]
    fn env_options_are_parsed() {
        let d = tempfile::tempdir().unwrap();
        let s = d.path().join("tool");
        let parse = |line: &str| {
            std::fs::write(&s, format!("{line}\n")).unwrap();
            env_interpreter(&s)
        };
        let node = |rest: &[&str]| Some(("node".to_string(), rest.iter().map(|r| r.to_string()).collect::<Vec<_>>()));
        assert_eq!(parse("#!/usr/bin/env -u NODE_OPTIONS node"), node(&[]));
        assert_eq!(parse("#!/usr/bin/env -uNODE_OPTIONS node --x"), node(&["--x"]));
        assert_eq!(parse("#!/usr/bin/env --unset=NODE_OPTIONS node"), node(&[]));
        assert_eq!(parse("#!/usr/bin/env --unset NODE_OPTIONS -i A=b node"), node(&[]));
        assert_eq!(parse("#!/usr/bin/env -C /tmp node"), node(&[]));
        assert_eq!(parse("#!/usr/bin/env -i -- node a"), node(&["a"]));
        assert_eq!(parse("#!/usr/bin/env -S node --no-warnings"), node(&["--no-warnings"]));
        assert_eq!(parse("#!/usr/bin/env -S -u X node --a"), node(&["--a"]));
        assert_eq!(parse("#!/usr/bin/env -Snode --a"), node(&["--a"]));
        assert_eq!(parse("#!/usr/bin/env node"), node(&[]));
        // an option that is not known: no interpreter is guessed (fails closed)
        assert_eq!(parse("#!/usr/bin/env --frobnicate x node"), None);
        assert_eq!(parse("#!/usr/bin/env -u"), None);
    }
}

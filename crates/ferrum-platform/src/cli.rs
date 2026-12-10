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
        // An npm `.cmd` shim: its interpreter by the policy, with its script —
        // never cmd.exe searching the current directory for `node`.
        if crate::program::is_batch(&path.to_string_lossy())
            && let Some(shim) = std::fs::read(&path).ok().filter(|b| b.len() <= 64 * 1024).and_then(|b| crate::program::parse_npm_shim(&String::from_utf8_lossy(&b)))
        {
            let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
            let mut target = dir.clone();
            target.extend(shim.target.split('\\'));
            if !target.is_file() {
                return Err(format!("{} starts {}, which does not exist", path.display(), target.display()));
            }
            return match shim.prog {
                Some(p) => {
                    // the shim's own choice first: `<its folder>\node.exe` when it exists
                    let local = dir.join(format!("{p}.exe"));
                    let found = if local.is_file() { resolve(&local.to_string_lossy(), roots) } else { resolve(&p, roots) };
                    let interp = found.map_err(|e| format!("the interpreter `{p}` of {}: {e}", path.display()))?;
                    let mut pre: Vec<OsString> = shim.args.into_iter().map(OsString::from).collect();
                    pre.push(target.into_os_string());
                    Ok(Program { exec: interp, pre })
                }
                None if crate::program::is_batch(&target.to_string_lossy()) => Err(format!("{} starts another batch file", path.display())),
                None => Program::of_path(resolve(&target.to_string_lossy(), roots)?, roots, resolve),
            };
        }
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
/// repository's program. `None` when nothing is left or the list cannot be joined: never an
/// empty list, which glibc, shells and libuv read as "the current directory" (an [`Invocation`] then has no `PATH` at all, and an agent is not started:
/// `ferrum_agent::transport::NO_PATH_TEXT`).
pub fn sanitize_path(p: &OsStr, roots: &[PathBuf]) -> Option<OsString> {
    let mut all: Vec<PathBuf> = roots.iter().filter(|r| !r.as_os_str().is_empty()).cloned().collect();
    all.extend(roots.iter().filter_map(|r| std::fs::canonicalize(r).ok()));
    // (m3) an entry that does not exist yet is judged by where it will be
    // (its longest existing ancestor resolved, the rest put back), and on systems whose file
    // names ignore case, in any case
    let inside = |e: &Path| {
        let real = real_place(e);
        // (m-C) a `..` after a folder that does not exist yet cannot be placed:
        // a folder made later decides where it leads, so the entry counts as inside (removed)
        if real.is_none() && e.components().any(|c| c == std::path::Component::ParentDir) {
            return true;
        }
        all.iter().any(|r| under(e, r) || real.as_ref().is_some_and(|x| under(x, r)))
    };
    let keep: Vec<PathBuf> = std::env::split_paths(p).filter(|e| !e.as_os_str().is_empty() && e.is_absolute() && !inside(e)).collect();
    std::env::join_paths(keep).ok().filter(|j| !j.is_empty())
}

/// Where `e` is, or will be once it exists: the longest existing ancestor resolved (links
/// followed) and the rest put back. `None` when no part resolves, or the rest has a `..` (which
/// a later folder could turn anywhere: [`sanitize_path`] removes such an entry).
fn real_place(e: &Path) -> Option<PathBuf> {
    let mut rest: Vec<&OsStr> = Vec::new();
    let mut at = e;
    loop {
        if let Ok(real) = std::fs::canonicalize(at) {
            return Some(rest.iter().rev().fold(real, |p, part| p.join(part)));
        }
        rest.push(at.file_name()?);
        at = at.parent()?;
    }
}

/// Is `e` the folder `root` or inside it? Component by component; on Windows and macOS (file
/// names that ignore case by default) ignoring ASCII case.
fn under(e: &Path, root: &Path) -> bool {
    if !cfg!(any(windows, target_os = "macos")) {
        return e.starts_with(root);
    }
    let mut ec = e.components();
    root.components().all(|r| ec.next().is_some_and(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case(&r.as_os_str().to_string_lossy())))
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
    // A batch program (`.cmd` / `.bat`, run by cmd.exe) that is not an npm shim: cmd.exe
    // looks for the commands it runs in its CURRENT directory first — never an opened folder
    // (see also `NoDefaultCurrentDirectoryInExePath` in [`Invocation::command`]).
    let cwd = if is_batch_program(&program.exec) { neutral_dir() } else { cwd.path() };
    Invocation { program: program.exec.clone(), args: argv, cwd, path: path.and_then(|p| sanitize_path(&p, roots)) }
}

/// A batch file (run through cmd.exe on Windows).
fn is_batch_program(p: &Path) -> bool {
    crate::program::is_batch(&p.to_string_lossy())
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
        // cmd.exe (and what it starts) then never searches the current directory for a
        // bare program name.
        if is_batch_program(&self.program) {
            c.env("NoDefaultCurrentDirectoryInExePath", "1");
        }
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

    /// Nothing left after the sanitizing is `None` (no `PATH` at all),
    /// never `Some("")`, which glibc, shells and libuv read as the current directory.
    #[test]
    fn a_path_with_nothing_left_is_none_never_empty() {
        let ws = PathBuf::from("/w");
        assert_eq!(sanitize_path(OsStr::new("rel:.::"), &[]), None);
        assert_eq!(sanitize_path(OsStr::new(""), &[]), None);
        assert_eq!(sanitize_path(OsStr::new("/w/bin:/w/node_modules/.bin:sub"), std::slice::from_ref(&ws)), None);
        assert_eq!(sanitize_path(OsStr::new("/w/bin:/usr/bin"), std::slice::from_ref(&ws)), Some(OsString::from("/usr/bin")));
        let inv = invocation(&Program { exec: "/usr/bin/env".into(), pre: vec![] }, &[] as &[&str], Cwd::Neutral, &[], Some(OsStr::new(".:rel")));
        assert_eq!(inv.path, None);
        let envs: Vec<_> = inv.command().get_envs().map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string))).collect();
        assert!(envs.contains(&(OsString::from("PATH"), None)), "PATH removed, never set empty: {envs:?}");
    }

    /// A `PATH` entry that does not exist yet is judged by where it will
    /// be: its longest existing ancestor is resolved and the rest put back. A symlinked spelling
    /// of the folder with a `node_modules/.bin` not made yet is removed; an unrelated entry that
    /// does not exist is kept.
    #[cfg(unix)]
    #[test]
    fn an_entry_that_does_not_exist_yet_is_judged_by_its_real_place() {
        let d = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(d.path()).unwrap();
        let (real, link) = (base.join("data/code"), base.join("code"));
        std::fs::create_dir_all(real.join("proj")).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let root = real.join("proj");
        let in_link = link.join("proj/node_modules/.bin");
        let elsewhere = base.join("not-made-yet/bin");
        let path = std::env::join_paths([in_link.as_path(), elsewhere.as_path(), Path::new("/usr/bin")]).unwrap();
        let got = sanitize_path(&path, std::slice::from_ref(&root)).unwrap();
        let kept: Vec<PathBuf> = std::env::split_paths(&got).collect();
        assert_eq!(kept, vec![elsewhere.clone(), PathBuf::from("/usr/bin")], "the folder's own entry, spelled through the link, is removed");
        // the root given through the link, the entry through the real folder: removed too
        let path = std::env::join_paths([root.join("node_modules/.bin"), elsewhere.clone()]).unwrap();
        assert_eq!(sanitize_path(&path, &[link.join("proj")]), Some(elsewhere.clone().into_os_string()));
    }

    /// An entry with a `..` after a folder that does not exist yet cannot
    /// be placed (a folder made later decides where the `..` leads): it is removed, fail-closed.
    /// The same entry through a folder that exists is judged by its real place.
    #[cfg(unix)]
    #[test]
    fn an_entry_with_dot_dot_after_a_missing_folder_is_removed() {
        let d = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(d.path()).unwrap();
        let (real, link) = (base.join("data/code"), base.join("code"));
        std::fs::create_dir_all(real.join("proj")).unwrap();
        std::fs::create_dir_all(base.join("tools")).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let root = real.join("proj");
        let through_missing = link.join("proj/missing/../bin");
        let elsewhere_missing = base.join("other/missing/../../code/proj/node_modules/.bin");
        let resolvable = base.join("tools/../outside/bin");
        let path = std::env::join_paths([through_missing.as_path(), elsewhere_missing.as_path(), resolvable.as_path(), Path::new("/usr/bin")]).unwrap();
        let got = sanitize_path(&path, std::slice::from_ref(&root)).unwrap();
        let kept: Vec<PathBuf> = std::env::split_paths(&got).collect();
        assert_eq!(kept, vec![resolvable, PathBuf::from("/usr/bin")], "the entries with a `..` after a missing folder are removed");
    }

    /// On Windows and macOS (file names that ignore case) an entry spelled
    /// in another case is inside the folder all the same.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn an_entry_in_another_case_is_inside_the_folder() {
        let d = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(d.path()).unwrap();
        let root = base.join("Proj");
        std::fs::create_dir_all(&root).unwrap();
        let other_case = base.join("proj").join("bin");
        let elsewhere = base.join("Other").join("bin");
        let path = std::env::join_paths([other_case.as_path(), elsewhere.as_path()]).unwrap();
        assert_eq!(sanitize_path(&path, std::slice::from_ref(&root)), Some(elsewhere.into_os_string()));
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

    /// An npm `.cmd` shim runs as the policy-resolved node with its script
    /// (never through cmd.exe, which would search the current directory for `node`); a
    /// batch program that is not a shim runs in the neutral folder with
    /// `NoDefaultCurrentDirectoryInExePath=1`.
    #[test]
    fn npm_cmd_shims_run_as_node_and_their_script() {
        let d = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(d.path()).unwrap();
        let (npm, bin, ws) = (base.join("npm"), base.join("bin"), base.join("ws"));
        for p in [&npm, &bin, &ws] {
            std::fs::create_dir_all(p).unwrap();
        }
        let real = |n: &str| std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/npm-shims").join(n)).unwrap();
        std::fs::write(npm.join("codex.cmd"), real("codex.cmd")).unwrap();
        std::fs::write(npm.join("claude-code-acp.cmd"), real("claude-code-acp.cmd")).unwrap();
        std::fs::write(npm.join("npm.cmd"), real("npm.cmd")).unwrap();
        let script = npm.join("node_modules/@openai/codex/bin/codex.js");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(&script, "#!/usr/bin/env node\n").unwrap();
        exe(&bin.join("node"), "");
        let resolve = |n: &str, _r: &[PathBuf]| if n.starts_with('/') { Ok(PathBuf::from(n)) } else { Ok(bin.join(n)) };
        let p = Program::resolve_with(&npm.join("codex.cmd").to_string_lossy(), std::slice::from_ref(&ws), &resolve).unwrap();
        assert_eq!(p, Program { exec: bin.join("node"), pre: vec![script.clone().into_os_string()] });
        let inv = invocation(&p, &["exec"], Cwd::Folder(ws.clone()), std::slice::from_ref(&ws), None);
        assert_eq!(inv.cwd, ws, "node itself runs in the folder");
        // a node.exe next to the shim is what the shim would run: resolved by the policy
        exe(&npm.join("node.exe"), "");
        assert_eq!(Program::resolve_with(&npm.join("codex.cmd").to_string_lossy(), &[], &resolve).unwrap().exec, npm.join("node.exe"));
        let refuse = |n: &str, _r: &[PathBuf]| if n.ends_with("node.exe") { Err("refused".to_string()) } else { resolve(n, _r) };
        assert!(Program::resolve_with(&npm.join("codex.cmd").to_string_lossy(), &[], &refuse).is_err(), "the shim's node is judged by the policy too");
        // the script of a shim must exist
        assert!(Program::resolve_with(&npm.join("claude-code-acp.cmd").to_string_lossy(), &[], &resolve).unwrap_err().contains("index.js"));
        // not a shim: the batch program itself, run in the neutral folder, with cmd.exe told
        // not to search the current directory
        let b = Program::resolve_with(&npm.join("npm.cmd").to_string_lossy(), &[], &resolve).unwrap();
        assert_eq!(b, Program { exec: npm.join("npm.cmd"), pre: vec![] });
        let inv = invocation(&b, &["x"], Cwd::Folder(ws.clone()), std::slice::from_ref(&ws), None);
        assert_eq!(inv.cwd, neutral_dir());
        let c = inv.command();
        assert!(c.get_envs().any(|(k, v)| k == "NoDefaultCurrentDirectoryInExePath" && v == Some(OsStr::new("1"))));
        assert!(!invocation(&p, &["x"], Cwd::Neutral, &[], None).command().get_envs().any(|(k, _)| k == "NoDefaultCurrentDirectoryInExePath"));
    }
}

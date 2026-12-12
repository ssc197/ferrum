//! Windows program resolution policy (pure: the file system is a probe closure, so the
//! policy is unit-tested on every platform with a fake file system).
//!
//! What Windows itself would do is dangerous for an editor that opens untrusted folders:
//! `CreateProcessW` with a bare name searches the application directory and the CURRENT
//! directory before `PATH`; `cmd.exe` and `ShellExecute` honour `PATHEXT` (`.bat`, `.cmd`,
//! `.vbs`, `.js`...), and batch files re-parse their arguments through `cmd.exe` (the
//! "BatBadBut" argument-injection class). A repository can ship `git.exe`,
//! `rust-analyzer.exe` or `node.cmd` in its root. [`resolve`] therefore resolves every
//! program to an absolute path before anything is spawned:
//!
//! * a path-like command (`\`, `/` or `:` in it) must be absolute (`C:\x\y.exe`,
//!   `\\srv\share\y.exe`); drive-relative (`C:y.exe`), current-drive-rooted (`\y.exe`),
//!   relative (`bin\y.exe`) and device-namespace (`\\.\`, `\\?\GLOBALROOT`) forms are refused;
//! * a bare name is searched in the ABSOLUTE `PATH` entries only, in order — never the
//!   current directory, never the application directory; when the first match comes from a
//!   relative (or empty) entry the command is refused instead of picking a later match;
//!   entries with unexpanded `%VARS%` are skipped;
//! * without an extension, the `PATHEXT` order is used, restricted to `.com` / `.exe` (and
//!   `.bat` / `.cmd`, see next point); script hosts (`.vbs`, `.js`, `.ps1`, ...) are never run;
//! * a batch file (`.bat` / `.cmd`) is used only when the command names that extension
//!   itself (`typescript-language-server.cmd`, `C:\tools\x.bat`): an explicit choice in a
//!   settings file the user controls. A bare name that would resolve to a batch file is
//!   refused with a hint, so `node.cmd` planted earlier in `PATH` is never picked silently;
//! * the result must not lie inside any of `forbidden_roots` (the workspace folders).

use crate::winpath;

/// Why a command was not resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveError {
    NotFound(String),
    Refused(String),
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResolveError::NotFound(m) | ResolveError::Refused(m) => f.write_str(m),
        }
    }
}

/// One resolution request (all strings are Windows path spellings).
#[derive(Clone, Debug, Default)]
pub struct Query<'a> {
    pub command: &'a str,
    /// `PATH` (`;`-separated, entries may be quoted). `None`: no search path.
    pub path_env: Option<&'a str>,
    /// `PATHEXT`; `None` uses `.COM;.EXE;.BAT;.CMD`.
    pub pathext: Option<&'a str>,
    /// Directories relative `PATH` entries would resolve against (the child's and our
    /// current directory): a match there makes the command refused, never used.
    pub cwds: &'a [String],
    /// No result may lie inside these folders.
    pub forbidden_roots: &'a [String],
}

const PROGRAM_EXTS: &[&str] = &[".com", ".exe"];
const BATCH_EXTS: &[&str] = &[".bat", ".cmd"];

/// Is this extension a batch file (run through `cmd.exe`)?
pub fn is_batch(path: &str) -> bool {
    winpath::extension(path).is_some_and(|e| BATCH_EXTS.contains(&e.as_str()))
}

/// What an npm `.cmd` shim (written by npm's `cmd-shim`) starts. Run
/// through `cmd.exe`, such a shim falls back to a bare `node` that cmd.exe looks up in the
/// CURRENT directory first (an opened folder's `node.exe` / `node.cmd`); Ferrum instead
/// runs `prog` (resolved by its own policy) with `args` and the script itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NpmShim {
    /// The interpreter's name (`node`): the shim runs `<its folder>\<prog>.exe` when that
    /// exists, else `<prog>` by search. `None`: `target` is the program itself.
    pub prog: Option<String>,
    /// The interpreter's fixed args (from the script's `#!/usr/bin/env -S node --x` line).
    pub args: Vec<String>,
    /// The script (or program), relative to the shim's folder, `\`-separated.
    pub target: String,
}

/// The fixed first lines of every shim `cmd-shim` writes.
const SHIM_HEAD: &[&str] = &["@ECHO off", "GOTO start", ":find_dp0", "SET dp0=%~dp0", "EXIT /b", ":start", "SETLOCAL", "CALL :find_dp0"];

/// Read the text of a `.cmd` file as an npm shim: exactly the lines `cmd-shim` writes (its
/// current format, with or without a `node.exe` fallback; checked against texts it
/// generated), nothing else — no environment variables set, no other commands, a script
/// inside the shim's folder. `None`: not a shim (it is then run as the batch program it is).
pub fn parse_npm_shim(text: &str) -> Option<NpmShim> {
    let lines: Vec<&str> = text.split('\n').map(|l| l.trim_end_matches('\r').trim()).filter(|l| !l.is_empty()).collect();
    if lines.len() < SHIM_HEAD.len() || !lines.iter().zip(SHIM_HEAD).all(|(l, h)| l.eq_ignore_ascii_case(h)) {
        return None;
    }
    let rest = &lines[SHIM_HEAD.len()..];
    // a word without anything cmd.exe would treat specially
    let plain = |s: &str| !s.is_empty() && !s.chars().any(|c| matches!(c, '%' | '"' | '&' | '|' | '<' | '>' | '^' | '(' | ')' | '!' | '\0'..='\u{1f}'));
    let target_of = |t: &str| -> Option<String> {
        let rel = t.strip_prefix("%dp0%\\")?;
        let ok = plain(rel) && !rel.contains(':') && !rel.starts_with('\\') && rel.split(['\\', '/']).all(|c| !c.is_empty() && c != "." && c != "..");
        ok.then(|| rel.to_string())
    };
    // `<words> %*`: the words (a quoted word without its quotes)
    let words = |l: &str| -> Option<Vec<String>> {
        let body = l.strip_suffix("%*")?;
        let mut out = Vec::new();
        let mut it = body.chars().peekable();
        loop {
            while it.peek().is_some_and(|c| *c == ' ' || *c == '\t') {
                it.next();
            }
            let Some(&c) = it.peek() else { break };
            let mut w = String::new();
            if c == '"' {
                it.next();
                loop {
                    match it.next() {
                        Some('"') => break,
                        Some(x) => w.push(x),
                        None => return None,
                    }
                }
            } else {
                while let Some(&x) = it.peek() {
                    if x == ' ' || x == '\t' {
                        break;
                    }
                    w.push(x);
                    it.next();
                }
            }
            out.push(w);
        }
        Some(out)
    };
    match rest {
        // the program itself (no interpreter)
        [line] => {
            let w = words(line)?;
            let [t] = w.as_slice() else { return None };
            Some(NpmShim { prog: None, args: Vec::new(), target: target_of(t)? })
        }
        [if_exist, set_local, else_, set_bare, pathext, close, run] => {
            let p = if_exist.strip_prefix("IF EXIST \"%dp0%\\")?.strip_suffix(".exe\" (")?;
            let simple = !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
            let shape = simple
                && *set_local == format!("SET \"_prog=%dp0%\\{p}.exe\"")
                && *else_ == ") ELSE ("
                && *set_bare == format!("SET \"_prog={p}\"")
                && *pathext == "SET PATHEXT=%PATHEXT:;.JS;=;%"
                && *close == ")";
            if !shape {
                return None;
            }
            let w = words(run.strip_prefix("endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & ")?)?;
            let (first, tail) = w.split_first()?;
            let (t, args) = tail.split_last()?;
            if first != "%_prog%" || !args.iter().all(|a| plain(a)) {
                return None;
            }
            Some(NpmShim { prog: Some(p.to_string()), args: args.to_vec(), target: target_of(t)? })
        }
        _ => None,
    }
}

/// Split a `PATH`-style list: `;` separated, a `"..."` entry may contain `;`.
pub fn split_path_list(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in s.chars() {
        match c {
            '"' => quoted = !quoted,
            ';' if !quoted => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// Resolve `q.command` (see the module docs). `is_file` answers "is there a regular file
/// at this absolute or relative path?".
pub fn resolve(q: &Query<'_>, is_file: &dyn Fn(&str) -> bool) -> Result<String, ResolveError> {
    resolve_as(q, is_file, false)
}

/// [`resolve`], except that a bare name may resolve to a batch file (`gemini` to
/// `gemini.cmd`, the first match in the same `PATH` and `PATHEXT` order): for a caller that
/// never runs a batch file through `cmd.exe` and accepts only what it can read as an npm shim
/// (terminal agents: `ferrum_agent::registry::launch_terminal`).
pub fn resolve_batch_by_name(q: &Query<'_>, is_file: &dyn Fn(&str) -> bool) -> Result<String, ResolveError> {
    resolve_as(q, is_file, true)
}

fn resolve_as(q: &Query<'_>, is_file: &dyn Fn(&str) -> bool, batch_by_name: bool) -> Result<String, ResolveError> {
    let command = q.command.trim().trim_matches('"');
    if command.is_empty() {
        return Err(ResolveError::NotFound("empty command".into()));
    }
    let explicit_ext = winpath::extension(command);
    if let Some(e) = &explicit_ext
        && !PROGRAM_EXTS.contains(&e.as_str())
        && !BATCH_EXTS.contains(&e.as_str())
        && (command.contains(['\\', '/', ':']) || is_known_script_ext(e))
    {
        return Err(ResolveError::Refused(format!("`{command}` is not a program Ferrum runs directly ({e} files are not executables)")));
    }
    let explicit_batch = explicit_ext.as_deref().is_some_and(|e| BATCH_EXTS.contains(&e));
    // Extensions to try, in PATHEXT order.
    let exts: Vec<String> = match &explicit_ext {
        Some(e) if PROGRAM_EXTS.contains(&e.as_str()) || BATCH_EXTS.contains(&e.as_str()) => vec![String::new()],
        _ => {
            let pe = q.pathext.filter(|s| !s.trim().is_empty()).unwrap_or(".COM;.EXE;.BAT;.CMD");
            let mut v: Vec<String> = pe
                .split(';')
                .map(|e| e.trim().to_ascii_lowercase())
                .filter(|e| PROGRAM_EXTS.contains(&e.as_str()) || BATCH_EXTS.contains(&e.as_str()))
                .collect();
            if !v.iter().any(|e| e == ".exe") {
                v.push(".exe".into());
            }
            v.dedup();
            v
        }
    };
    let check = |cand: &str| -> Result<String, ResolveError> {
        if is_batch(cand) && !explicit_batch && !batch_by_name {
            return Err(ResolveError::Refused(format!(
                "`{command}` resolves to the batch file `{cand}`, which runs through cmd.exe; to use it, name it explicitly \
                 (`{}`) in your settings",
                cand.rsplit(['\\', '/']).next().unwrap_or(cand)
            )));
        }
        if let Some(r) = q.forbidden_roots.iter().find(|r| winpath::starts_with(cand, r)) {
            return Err(ResolveError::Refused(format!("`{cand}` lies inside the workspace folder `{r}`; refusing to run it")));
        }
        Ok(cand.to_string())
    };

    if command.contains(['\\', '/', ':']) {
        let p = winpath::parse(command);
        if let Some(why) = winpath::io_refusal(command) {
            return Err(ResolveError::Refused(why));
        }
        if !p.is_absolute() {
            return Err(ResolveError::Refused(format!(
                "`{command}` is not an absolute path (it would resolve against a current directory or drive); use a full path like C:\\tools\\program.exe"
            )));
        }
        for e in &exts {
            let cand = format!("{command}{e}");
            if is_file(&cand) {
                return check(&cand);
            }
        }
        return Err(ResolveError::NotFound(format!("`{command}` does not exist")));
    }

    let Some(path_env) = q.path_env else {
        return Err(ResolveError::NotFound(format!("`{command}` was not found (no PATH)")));
    };
    for raw in split_path_list(path_env) {
        let dir = raw.trim();
        if dir.contains('%') {
            continue; // unexpanded REG_EXPAND_SZ entry: not a directory
        }
        let absolute = winpath::parse(dir).is_absolute() && winpath::io_refusal(dir).is_none();
        for e in &exts {
            let name = format!("{command}{e}");
            if !absolute {
                let rel = winpath::join(dir, &name);
                let hit = is_file(&rel) || q.cwds.iter().any(|c| is_file(&winpath::join(c, &rel)));
                if hit {
                    return Err(ResolveError::Refused(format!(
                        "`{command}` resolves through the relative PATH entry `{dir}`; refusing to run it"
                    )));
                }
                continue;
            }
            let cand = winpath::join(dir, &name);
            if is_file(&cand) {
                return check(&cand);
            }
        }
    }
    Err(ResolveError::NotFound(format!("`{command}` was not found in PATH")))
}

/// [`resolve`] against this machine: `PATH` (or `path_env`), `PATHEXT`, the current
/// directory (only to REFUSE relative entries), the real file system. Besides the textual
/// containment check, the canonical location of the result (links resolved) must not lie
/// inside a forbidden root either.
pub fn resolve_here(
    command: &str,
    path_env: Option<&std::ffi::OsStr>,
    forbidden_roots: &[std::path::PathBuf],
) -> Result<std::path::PathBuf, ResolveError> {
    resolve_here_as(command, path_env, forbidden_roots, false)
}

/// [`resolve_here`] with [`resolve_batch_by_name`]'s rule.
pub fn resolve_here_batch_by_name(command: &str, forbidden_roots: &[std::path::PathBuf]) -> Result<std::path::PathBuf, ResolveError> {
    resolve_here_as(command, None, forbidden_roots, true)
}

fn resolve_here_as(
    command: &str,
    path_env: Option<&std::ffi::OsStr>,
    forbidden_roots: &[std::path::PathBuf],
    batch_by_name: bool,
) -> Result<std::path::PathBuf, ResolveError> {
    let path = match path_env {
        Some(p) => p.to_str().map(str::to_string),
        None => std::env::var("PATH").ok(),
    };
    let pathext = std::env::var("PATHEXT").ok();
    let cwds: Vec<String> = std::env::current_dir().ok().map(|c| c.to_string_lossy().into_owned()).into_iter().collect();
    let mut roots: Vec<String> = forbidden_roots.iter().map(|r| r.to_string_lossy().into_owned()).collect();
    roots.extend(forbidden_roots.iter().filter_map(|r| crate::paths::canonicalize(r).ok()).map(|r| r.to_string_lossy().into_owned()));
    let q = Query { command, path_env: path.as_deref(), pathext: pathext.as_deref(), cwds: &cwds, forbidden_roots: &roots };
    let found = std::path::PathBuf::from(resolve_as(&q, &|p| std::fs::metadata(p).is_ok_and(|m| m.is_file()), batch_by_name)?);
    if let Ok(real) = crate::paths::canonicalize(&found)
        && let Some(r) = roots.iter().find(|r| winpath::starts_with(&real.to_string_lossy(), r))
    {
        return Err(ResolveError::Refused(format!("`{}` resolves into the workspace folder `{r}`; refusing to run it", found.display())));
    }
    Ok(found)
}

/// The Unix counterpart of [`resolve`], for helper programs Ferrum itself runs (the file
/// dialog helpers `zenity` / `kdialog`, `powershell.exe` and `wslpath` under WSL). Same
/// rules as the language-server policy: a path-like command (`/` in it) must be absolute;
/// a bare name is searched in the ABSOLUTE `PATH` entries in order; when the first match
/// would come from a relative (or empty) entry — the current directory, i.e. possibly the
/// opened folder — the command is refused instead of picking a later match; the result
/// must not lie inside any of `forbidden_roots` (the workspace folders). `is_exec`
/// answers "is there an executable regular file at this path?" (relative paths resolve
/// against our current directory; `cwds` lists the other directories a relative entry
/// would resolve against).
pub fn resolve_unix(
    command: &str,
    path_env: Option<&str>,
    cwds: &[String],
    forbidden_roots: &[String],
    is_exec: &dyn Fn(&str) -> bool,
) -> Result<String, ResolveError> {
    let command = command.trim();
    if command.is_empty() {
        return Err(ResolveError::NotFound("empty command".into()));
    }
    let inside = |cand: &str| {
        forbidden_roots.iter().find(|r| {
            let r = r.trim_end_matches('/');
            !r.is_empty() && (cand == r || cand.strip_prefix(r).is_some_and(|rest| rest.starts_with('/')))
        })
    };
    let check = |cand: String| -> Result<String, ResolveError> {
        match inside(&cand) {
            Some(r) => Err(ResolveError::Refused(format!("`{cand}` lies inside the workspace folder `{r}`; refusing to run it"))),
            None => Ok(cand),
        }
    };
    if command.contains('/') {
        if !command.starts_with('/') {
            return Err(ResolveError::Refused(format!("`{command}` is a relative path; use an absolute path")));
        }
        return if is_exec(command) { check(command.to_string()) } else { Err(ResolveError::NotFound(format!("`{command}` does not exist"))) };
    }
    let Some(path_env) = path_env else {
        return Err(ResolveError::NotFound(format!("`{command}` was not found (no PATH)")));
    };
    for dir in path_env.split(':') {
        if !dir.starts_with('/') {
            let d = dir.trim_start_matches("./").trim_end_matches('/');
            let rel = if d.is_empty() || d == "." { command.to_string() } else { format!("{d}/{command}") };
            if is_exec(&rel) || cwds.iter().any(|c| is_exec(&format!("{}/{rel}", c.trim_end_matches('/')))) {
                return Err(ResolveError::Refused(format!("`{command}` resolves through the relative PATH entry `{dir}`; refusing to run it")));
            }
            continue;
        }
        let cand = format!("{}/{command}", dir.trim_end_matches('/'));
        if is_exec(&cand) {
            return check(cand);
        }
    }
    Err(ResolveError::NotFound(format!("`{command}` was not found in PATH")))
}

/// [`resolve_unix`] against this machine (`PATH`, our current directory, the real file
/// system); the canonical location of the result (links resolved) must lie outside the
/// forbidden roots (and their canonical forms) too.
#[cfg(unix)]
pub fn resolve_unix_here(command: &str, forbidden_roots: &[std::path::PathBuf]) -> Result<std::path::PathBuf, ResolveError> {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var("PATH").ok();
    let cwds: Vec<String> = std::env::current_dir().ok().map(|c| c.to_string_lossy().into_owned()).into_iter().collect();
    let mut roots: Vec<String> = forbidden_roots.iter().map(|r| r.to_string_lossy().into_owned()).collect();
    roots.extend(forbidden_roots.iter().filter_map(|r| std::fs::canonicalize(r).ok()).map(|r| r.to_string_lossy().into_owned()));
    let is_exec = |p: &str| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    let found = resolve_unix(command, path.as_deref(), &cwds, &roots, &is_exec)?;
    let real = std::fs::canonicalize(&found).map_err(|e| ResolveError::NotFound(format!("`{found}`: {e}")))?;
    let real_s = real.to_string_lossy();
    if let Some(r) = roots.iter().map(|r| r.trim_end_matches('/')).find(|r| !r.is_empty() && (real_s == *r || real_s.strip_prefix(r).is_some_and(|x| x.starts_with('/')))) {
        return Err(ResolveError::Refused(format!("`{found}` resolves into the workspace folder `{r}`; refusing to run it")));
    }
    Ok(std::path::PathBuf::from(found))
}

fn is_known_script_ext(e: &str) -> bool {
    matches!(e, ".ps1" | ".vbs" | ".vbe" | ".js" | ".jse" | ".wsf" | ".wsh" | ".msc" | ".py" | ".pyw" | ".lnk" | ".url" | ".scr" | ".cpl" | ".hta" | ".msi")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn fs(files: &[&str]) -> impl Fn(&str) -> bool {
        let set: HashSet<String> = files.iter().map(|f| winpath::key(f)).collect();
        move |p: &str| set.contains(&winpath::key(p))
    }

    fn q<'a>(command: &'a str, path: &'a str, roots: &'a [String], cwds: &'a [String]) -> Query<'a> {
        Query { command, path_env: Some(path), pathext: Some(".COM;.EXE;.BAT;.CMD;.VBS;.JS"), cwds, forbidden_roots: roots }
    }

    #[test]
    fn bare_names_use_absolute_path_entries_and_pathext() {
        let f = fs(&[r"C:\Program Files\Git\cmd\git.exe", r"C:\tools\rust-analyzer.exe", r"C:\tools\x.com"]);
        let path = r#"C:\Windows\System32;"C:\Program Files\Git\cmd";C:\tools"#;
        assert_eq!(resolve(&q("git", path, &[], &[]), &f).unwrap(), r"C:\Program Files\Git\cmd\git.exe");
        assert_eq!(resolve(&q("rust-analyzer", path, &[], &[]), &f).unwrap(), r"C:\tools\rust-analyzer.exe");
        assert_eq!(resolve(&q("GIT.EXE", path, &[], &[]), &f).unwrap(), r"C:\Program Files\Git\cmd\GIT.EXE");
        assert_eq!(resolve(&q("x", path, &[], &[]), &f).unwrap(), r"C:\tools\x.com", ".com before .exe (PATHEXT order)");
        assert!(matches!(resolve(&q("nope", path, &[], &[]), &f), Err(ResolveError::NotFound(_))));
        assert!(matches!(resolve(&q("", path, &[], &[]), &f), Err(ResolveError::NotFound(_))));
    }

    /// A repository root (the current directory) is never searched, and a relative PATH
    /// entry that would find the program refuses instead of falling through.
    #[test]
    fn current_directory_and_relative_entries_are_never_used() {
        let repo = vec![r"C:\src\evil".to_string()];
        let f = fs(&[r"C:\src\evil\git.exe", r"C:\src\evil\tools\git.exe", r"C:\Git\cmd\git.exe"]);
        assert_eq!(resolve(&q("git", r"C:\Git\cmd", &[], &repo), &f).unwrap(), r"C:\Git\cmd\git.exe", "cwd is not searched");
        for rel in [".", "", "tools", r".\tools"] {
            let path = format!(r"{rel};C:\Git\cmd");
            let r = resolve(&q("git", &path, &[], &repo), &f);
            assert!(matches!(r, Err(ResolveError::Refused(_))), "entry {rel:?}: {r:?}");
        }
        // A relative entry without the program is skipped.
        let f2 = fs(&[r"C:\Git\cmd\git.exe"]);
        assert_eq!(resolve(&q("git", r".;C:\Git\cmd", &[], &repo), &f2).unwrap(), r"C:\Git\cmd\git.exe");
        // Unexpanded variables are not directories.
        assert_eq!(resolve(&q("git", r"%EVIL%;C:\Git\cmd", &[], &repo), &f).unwrap(), r"C:\Git\cmd\git.exe");
    }

    #[test]
    fn programs_inside_the_workspace_are_refused() {
        let roots = vec![r"C:\Users\me\proj".to_string()];
        let f = fs(&[r"C:\Users\me\proj\bin\rust-analyzer.exe", r"C:\tools\rust-analyzer.exe"]);
        let path = r"c:\users\ME\proj\bin;C:\tools";
        assert!(matches!(resolve(&q("rust-analyzer", path, &roots, &[]), &f), Err(ResolveError::Refused(_))), "first match decides");
        let abs = r"C:\USERS\me\Proj\bin\rust-analyzer.exe";
        assert!(matches!(resolve(&q(abs, "", &roots, &[]), &f), Err(ResolveError::Refused(_))), "case-insensitive containment");
        let verbatim = r"\\?\C:\Users\me\proj\bin\rust-analyzer.exe";
        assert!(matches!(resolve(&q(verbatim, "", &roots, &[]), &f), Err(ResolveError::Refused(_))));
        assert_eq!(resolve(&q(r"C:\tools\rust-analyzer.exe", "", &roots, &[]), &f).unwrap(), r"C:\tools\rust-analyzer.exe");
    }

    #[test]
    fn batch_files_need_an_explicit_extension() {
        let f = fs(&[r"C:\npm\typescript-language-server.cmd", r"C:\npm\node.cmd", r"C:\node\node.exe", r"C:\x\run.bat", r"C:\x\tool.vbs"]);
        let path = r"C:\npm;C:\node";
        let r = resolve(&q("node", path, &[], &[]), &f);
        assert!(matches!(&r, Err(ResolveError::Refused(m)) if m.contains("node.cmd")), "planted node.cmd is not picked silently: {r:?}");
        assert!(matches!(resolve(&q("typescript-language-server", path, &[], &[]), &f), Err(ResolveError::Refused(_))));
        assert_eq!(resolve(&q("typescript-language-server.cmd", path, &[], &[]), &f).unwrap(), r"C:\npm\typescript-language-server.cmd");
        assert_eq!(resolve(&q(r"C:\x\run.bat", "", &[], &[]), &f).unwrap(), r"C:\x\run.bat");
        // Script hosts are never run, even when PATHEXT lists them.
        assert!(matches!(resolve(&q("tool", r"C:\x", &[], &[]), &f), Err(ResolveError::NotFound(_))));
        assert!(matches!(resolve(&q(r"C:\x\tool.vbs", "", &[], &[]), &f), Err(ResolveError::Refused(_))));
        assert!(matches!(resolve(&q("tool.ps1", r"C:\x", &[], &[]), &f), Err(ResolveError::Refused(_))));
    }

    #[test]
    fn path_like_commands_must_be_absolute() {
        let f = fs(&[r"C:\proj\bin\srv.exe", r"\\srv\share\tools\srv.exe", r"C:\tools\srv.exe"]);
        for c in [r"bin\srv.exe", r".\srv.exe", r"C:srv.exe", r"\tools\srv.exe", "bin/srv", r"\\.\pipe\srv", r"\\?\GLOBALROOT\Device\x.exe", r"C:\tools\srv.exe:ads"] {
            assert!(matches!(resolve(&q(c, r"C:\tools", &[], &[]), &f), Err(ResolveError::Refused(_))), "{c}");
        }
        assert_eq!(resolve(&q(r"C:\tools\srv", "", &[], &[]), &f).unwrap(), r"C:\tools\srv.exe", ".exe appended like CreateProcess");
        assert_eq!(resolve(&q(r"\\srv\share\tools\srv.exe", "", &[], &[]), &f).unwrap(), r"\\srv\share\tools\srv.exe");
        assert!(matches!(resolve(&q(r"C:\tools\missing.exe", "", &[], &[]), &f), Err(ResolveError::NotFound(_))));
    }

    /// A `zenity` planted in the workspace (or the current directory) is never run: neither
    /// through a relative PATH entry, nor through an absolute entry pointing into the folder.
    #[test]
    fn unix_helpers_planted_in_the_workspace_are_refused() {
        let files: HashSet<&str> = ["/home/me/proj/zenity", "/home/me/proj/bin/zenity", "/usr/bin/zenity", "/usr/bin/kdialog"].into();
        let ex = |p: &str| files.contains(p);
        let roots = vec!["/home/me/proj".to_string()];
        let cwd = vec!["/home/me/proj".to_string()];
        assert_eq!(resolve_unix("zenity", Some("/usr/local/bin:/usr/bin"), &cwd, &roots, &ex).unwrap(), "/usr/bin/zenity");
        for path in [".:/usr/bin", ":/usr/bin", "bin:/usr/bin", "/usr/local/bin::/usr/bin"] {
            let r = resolve_unix("zenity", Some(path), &cwd, &roots, &ex);
            assert!(matches!(r, Err(ResolveError::Refused(_))), "{path}: {r:?}");
        }
        let r = resolve_unix("zenity", Some("/home/me/proj/bin:/usr/bin"), &cwd, &roots, &ex);
        assert!(matches!(r, Err(ResolveError::Refused(_))), "absolute entry inside the workspace: {r:?}");
        assert!(matches!(resolve_unix("./zenity", Some("/usr/bin"), &cwd, &roots, &ex), Err(ResolveError::Refused(_))));
        assert!(matches!(resolve_unix("/home/me/proj/zenity", None, &cwd, &roots, &ex), Err(ResolveError::Refused(_))));
        assert_eq!(resolve_unix("/usr/bin/kdialog", None, &cwd, &roots, &ex).unwrap(), "/usr/bin/kdialog");
        assert!(matches!(resolve_unix("kdialog", Some("/opt/x"), &cwd, &roots, &ex), Err(ResolveError::NotFound(_))));
        // `/home/me/project2` is not inside `/home/me/proj`.
        let f2: HashSet<&str> = ["/home/me/proj2/zenity"].into();
        assert_eq!(resolve_unix("zenity", Some("/home/me/proj2"), &[], &roots, &|p| f2.contains(p)).unwrap(), "/home/me/proj2/zenity");
    }

    #[cfg(unix)]
    #[test]
    fn unix_resolution_here_refuses_links_into_the_workspace() {
        use std::os::unix::fs::PermissionsExt;
        let ws = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let planted = ws.path().join("zenity");
        std::fs::write(&planted, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&planted, outside.path().join("zenity")).unwrap();
        // Through PATH is environment-global; test the canonical check through an absolute command.
        let cmd = outside.path().join("zenity");
        let r = resolve_unix_here(&cmd.to_string_lossy(), &[ws.path().to_path_buf()]);
        assert!(matches!(r, Err(ResolveError::Refused(_))), "{r:?}");
        assert!(resolve_unix_here(&cmd.to_string_lossy(), &[]).is_ok());
    }

    /// The `.cmd` shims npm writes (texts generated by npm's own `cmd-shim`,
    /// byte for byte, in `testdata/npm-shims`) are read as "node + script" (or the native
    /// program they start); anything else is not a shim.
    #[test]
    fn npm_shims_are_parsed_from_their_real_texts() {
        let shim = |n: &str| std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/npm-shims").join(n)).unwrap();
        assert_eq!(
            parse_npm_shim(&shim("codex.cmd")),
            Some(NpmShim { prog: Some("node".into()), args: vec![], target: r"node_modules\@openai\codex\bin\codex.js".into() })
        );
        assert_eq!(
            parse_npm_shim(&shim("claude-code-acp.cmd")),
            Some(NpmShim { prog: Some("node".into()), args: vec!["--no-warnings".into()], target: r"node_modules\@zed-industries\claude-code-acp\dist\index.js".into() })
        );
        assert_eq!(parse_npm_shim(&shim("native-tool.cmd")), Some(NpmShim { prog: None, args: vec![], target: r"node_modules\tool.exe".into() }));
        // npm's own `npm.cmd` (variables, a FOR loop) is not a cmd-shim: run as a batch program.
        assert_eq!(parse_npm_shim(&shim("npm.cmd")), None);
        // LF line endings parse the same
        assert!(parse_npm_shim(&shim("codex.cmd").replace("\r\n", "\n")).is_some());
        // anything that could do more than start the program is not a shim
        let c = shim("codex.cmd");
        for bad in [
            c.replace(r#""%dp0%\node_modules\@openai\codex\bin\codex.js" %*"#, r#""%dp0%\node_modules\@openai\codex\bin\codex.js" & calc %*"#),
            c.replace(r"node_modules\@openai", r"..\..\evil"),
            c.replace(r"node_modules\@openai", r"%USERPROFILE%\x"),
            c.replace("SETLOCAL\r\n", "SETLOCAL\r\n@SET NODE_OPTIONS=--require x\r\n"),
            c.replace("\"%_prog%\"", "\"%_prog%\" --require %dp0%\\x.js"),
            c.replace("SET \"_prog=node\"", "SET \"_prog=C:\\x\\node\""),
            String::from("@ECHO off\r\nnode x.js %*\r\n"),
        ] {
            assert_eq!(parse_npm_shim(&bad), None, "{bad}");
        }
    }

    #[test]
    fn path_list_splitting() {
        assert_eq!(split_path_list(r#"a;"b;c";;d"#), ["a", "b;c", "", "d"]);
    }
}

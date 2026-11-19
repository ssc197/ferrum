//! Resolving a server command to an absolute program path before it is spawned.
//!
//! `Command::new("rust-analyzer")` searches `PATH` at spawn time, and a relative `PATH`
//! entry (`.`, `bin`, or an empty entry, which means the current directory) would resolve
//! the program relative to the server's working directory — the workspace root, i.e. a
//! file the repository controls. [`resolve_program`] resolves the command up front:
//!
//! * an absolute command is used as is (it must be an executable file);
//! * a command containing `/` but not absolute is refused (it would be relative to the
//!   working directory);
//! * a bare name is looked up in the absolute `PATH` entries in order; when the first
//!   match would come from a relative (or empty) entry the command is refused rather than
//!   silently picking a later match.
//!
//! On Windows the same rules plus Windows' own hazards (current/application directory
//! search, `PATHEXT`, batch files run through `cmd.exe`, drive-relative paths, device paths)
//! are applied by `ferrum_platform::program::resolve`: see that module.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Why a command was not resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProgramError {
    /// No such program (reported like a missing server: "not installed").
    NotFound(String),
    /// Refused for safety (relative path, relative PATH entry, untrusted location...).
    Refused(String),
}

impl std::fmt::Display for ProgramError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProgramError::NotFound(m) | ProgramError::Refused(m) => f.write_str(m),
        }
    }
}

fn is_executable_file(p: &Path) -> bool {
    let Ok(md) = std::fs::metadata(p) else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        md.is_file() && md.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        md.is_file()
    }
}

/// Resolve `command` to an absolute program path (see the module docs). `path_env` is the
/// `PATH` the program would be searched in (`None`: no search path); `cwd` is the working
/// directory the server would start in (relative entries would resolve against it).
pub fn resolve_program(command: &str, path_env: Option<&OsStr>, cwd: &Path) -> Result<PathBuf, ProgramError> {
    if cfg!(windows) {
        return resolve_windows(command, path_env, cwd);
    }
    let command = command.trim();
    if command.is_empty() {
        return Err(ProgramError::NotFound("empty command".into()));
    }
    let p = Path::new(command);
    if p.is_absolute() {
        return if is_executable_file(p) {
            Ok(p.to_path_buf())
        } else if p.exists() {
            Err(ProgramError::Refused(format!("`{command}` is not an executable file")))
        } else {
            Err(ProgramError::NotFound(format!("`{command}` does not exist")))
        };
    }
    if command.contains('/') {
        return Err(ProgramError::Refused(format!(
            "`{command}` is a relative path (it would resolve inside the working directory); use an absolute path"
        )));
    }
    let Some(path_env) = path_env else {
        return Err(ProgramError::NotFound(format!("`{command}` was not found (no PATH)")));
    };
    for dir in std::env::split_paths(path_env) {
        let cand = dir.join(command);
        if !dir.is_absolute() {
            // `.`, `bin`, or an empty entry: relative to the working directory. Refuse when
            // the program is there (relative to the server's cwd or to ours).
            if is_executable_file(&cwd.join(&cand)) || is_executable_file(&cand) {
                return Err(ProgramError::Refused(format!(
                    "`{command}` resolves through the relative PATH entry `{}`; refusing to run it",
                    dir.display()
                )));
            }
            continue;
        }
        if is_executable_file(&cand) {
            return Ok(cand);
        }
    }
    Err(ProgramError::NotFound(format!("`{command}` was not found in PATH")))
}

/// The Windows policy (`ferrum_platform::program`) against the real file system.
fn resolve_windows(command: &str, path_env: Option<&OsStr>, cwd: &Path) -> Result<PathBuf, ProgramError> {
    use ferrum_platform::program::{Query, ResolveError, resolve};
    let path = path_env.map(|p| p.to_string_lossy().into_owned());
    let pathext = std::env::var("PATHEXT").ok();
    let mut cwds = vec![cwd.to_string_lossy().into_owned()];
    cwds.extend(std::env::current_dir().ok().map(|c| c.to_string_lossy().into_owned()));
    let q = Query { command, path_env: path.as_deref(), pathext: pathext.as_deref(), cwds: &cwds, forbidden_roots: &[] };
    resolve(&q, &|p| std::fs::metadata(p).is_ok_and(|m| m.is_file())).map(PathBuf::from).map_err(|e| match e {
        ResolveError::NotFound(m) => ProgramError::NotFound(m),
        ResolveError::Refused(m) => ProgramError::Refused(m),
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn exe(p: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(p, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn absolute_relative_and_path_lookup() {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        exe(&bin.join("srv"));
        let path = OsString::from(bin.as_os_str());
        assert_eq!(resolve_program("srv", Some(&path), d.path()).unwrap(), bin.join("srv"));
        assert_eq!(resolve_program(bin.join("srv").to_str().unwrap(), None, d.path()).unwrap(), bin.join("srv"));
        assert!(resolve_program("./srv", Some(&path), d.path()).is_err(), "relative path with a slash");
        assert!(resolve_program("bin/srv", Some(&path), d.path()).is_err());
        assert!(resolve_program("nope", Some(&path), d.path()).is_err());
        assert!(resolve_program("", Some(&path), d.path()).is_err());
        // A non-executable file is not a program.
        std::fs::write(bin.join("plain"), "x").unwrap();
        assert!(resolve_program("plain", Some(&path), d.path()).is_err());
    }

    /// The "also noted" finding: `.` in PATH must not make a repository-controlled file the
    /// language server (the server's cwd is the repository).
    #[test]
    fn relative_path_entries_are_refused_not_followed() {
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("repo");
        let bin = d.path().join("bin");
        std::fs::create_dir_all(repo.join("tools")).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        exe(&bin.join("srv"));
        exe(&repo.join("srv"));
        exe(&repo.join("tools/srv"));
        for rel in [".", "", "tools"] {
            let joined = std::env::join_paths([PathBuf::from(rel), bin.clone()]).unwrap();
            let r = resolve_program("srv", Some(&joined), &repo);
            assert!(r.is_err(), "PATH entry {rel:?}: {r:?}");
        }
        // A relative entry without the program is skipped; the absolute one is used.
        std::fs::remove_file(repo.join("srv")).unwrap();
        let joined = std::env::join_paths([PathBuf::from("."), bin.clone()]).unwrap();
        assert_eq!(resolve_program("srv", Some(&joined), &repo).unwrap(), bin.join("srv"));
    }
}

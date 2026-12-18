//! Where Go puts the programs it builds with `go install`, worked out as `go env` does and
//! without running `go`: `GOBIN`, else `bin` in the first directory of `GOPATH`, else
//! `$HOME/go/bin`. Each of the two variables is taken from the environment, else from Go's own
//! settings file (`go env -w` writes it: `go/env` in the user's configuration directory, or
//! the file `GOENV` names).
//!
//! gopls is built there by the user's Go, and that directory is often not on `PATH`: a `gopls`
//! that `PATH` does not have is looked for there ([`find`]).
//!
//! `PATH` is the user's own choice of where programs come from; this directory is one Ferrum
//! looks in by itself. So, on Unix, a program there is taken only when nobody but the user
//! (or root) could have put it there or could replace it ([`refusal`]): the file and its
//! directory belong to the user or to root, and neither the group nor others may write
//! either. A shared `GOPATH` that a group may write, or the world-writable `/go` of a
//! container image, is a place where another user of the machine could leave a `gopls`.
//! Windows has no such check here: the file is taken as it is found, as a program on `PATH` is.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

fn absolute(v: OsString) -> Option<PathBuf> {
    Some(PathBuf::from(v)).filter(|p| p.is_absolute())
}

/// The user's configuration directory as Go's `os.UserConfigDir` names it.
fn config_dir(var: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    if cfg!(windows) {
        var("AppData").and_then(absolute)
    } else if cfg!(target_os = "macos") {
        var("HOME").and_then(absolute).map(|h| h.join("Library").join("Application Support"))
    } else {
        var("XDG_CONFIG_HOME").and_then(absolute).or_else(|| var("HOME").and_then(absolute).map(|h| h.join(".config")))
    }
}

/// `name` in the text of Go's settings file (`NAME=value` lines; the last one wins, as Go
/// reads it).
fn in_settings(text: &str, name: &str) -> Option<OsString> {
    text.lines().filter_map(|l| l.trim().strip_prefix(name)?.strip_prefix('=')).next_back().filter(|v| !v.is_empty()).map(OsString::from)
}

/// The directory `go install` writes to, for the environment `var` answers from. `None`: it
/// cannot be told (no home directory).
pub fn bin_dir(var: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let set = |name: &str| var(name).filter(|v| !v.is_empty());
    let file = match set("GOENV") {
        Some(off) if off == "off" => None,
        Some(named) => absolute(named),
        None => config_dir(var).map(|d| d.join("go").join("env")),
    };
    // A small file of the user's own; one that is large or unreadable is not Go's.
    let settings = file.filter(|f| std::fs::metadata(f).is_ok_and(|m| m.is_file() && m.len() <= 64 * 1024)).and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
    let value = |name: &str| set(name).or_else(|| in_settings(&settings, name));
    if let Some(bin) = value("GOBIN").and_then(absolute) {
        return Some(bin);
    }
    let gopath = match value("GOPATH") {
        Some(list) => std::env::split_paths(&list).find(|p| !p.as_os_str().is_empty()).filter(|p| p.is_absolute()),
        None => var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).and_then(absolute).map(|h| h.join("go")),
    };
    gopath.map(|p| p.join("bin"))
}

/// The program `name` (`gopls`) in the directory `go install` writes to, when it is a program
/// there. `env`: variables that come before the process's own (a server's configured
/// environment).
pub fn find(name: &str, env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let var = |n: &str| env(n).or_else(|| std::env::var_os(n));
    let file = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    let candidate = bin_dir(&var)?.join(file);
    let program = crate::resolve_program(candidate.to_str()?, None, Path::new("/")).ok()?;
    if let Some(why) = refusal(&program) {
        log::warn!("`{}` is not used: {why}", program.display());
        return None;
    }
    Some(program)
}

/// Why the program at `path`, in a directory Ferrum looked in by itself, is not started
/// (`None`: it may be). Unix: the file (what a link at its name points to) and the directory
/// it lies in must belong to the user or to root, and neither the group nor others may write
/// either of them. Elsewhere there is no such rule.
pub fn refusal(path: &Path) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };
        let real = match std::fs::canonicalize(path) {
            Ok(real) => real,
            Err(e) => return Some(format!("{e}")),
        };
        let mut checked = vec![(real.clone(), "it")];
        // Both directories: the one Go names, and the one the program really lies in.
        for dir in [path.parent(), real.parent()].into_iter().flatten() {
            if !checked.iter().any(|(p, _)| p == dir) {
                checked.push((dir.to_path_buf(), "its directory"));
            }
        }
        for (p, what) in checked {
            let m = match std::fs::metadata(&p) {
                Ok(m) => m,
                Err(e) => return Some(format!("{}: {e}", p.display())),
            };
            if m.uid() != me && m.uid() != 0 {
                return Some(format!("{what} ({}) belongs to another user", p.display()));
            }
            if m.mode() & 0o022 != 0 {
                return Some(format!("{what} ({}) is writable by other users", p.display()));
            }
        }
    }
    let _ = path;
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(list: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + use<> {
        let list: Vec<(String, String)> = list.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |n: &str| list.iter().find(|(k, _)| k == n).map(|(_, v)| OsString::from(v))
    }

    #[cfg(unix)]
    #[test]
    fn the_directory_is_gobin_then_the_first_gopath_then_the_home() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().to_str().unwrap();
        let off = ("GOENV", "off");
        assert_eq!(bin_dir(&vars(&[("HOME", home), off])), Some(d.path().join("go/bin")));
        assert_eq!(bin_dir(&vars(&[("HOME", home), ("GOPATH", "/a/gp:/b/gp"), off])), Some(PathBuf::from("/a/gp/bin")));
        assert_eq!(bin_dir(&vars(&[("HOME", home), ("GOPATH", "/a/gp"), ("GOBIN", "/opt/gobin"), off])), Some(PathBuf::from("/opt/gobin")));
        // Nothing relative is a place to look in.
        assert_eq!(bin_dir(&vars(&[("HOME", home), ("GOBIN", "bin"), off])), Some(d.path().join("go/bin")));
        assert_eq!(bin_dir(&vars(&[("HOME", home), ("GOPATH", "rel"), off])), None);
        assert_eq!(bin_dir(&vars(&[off])), None);
        // Go's own settings file, where the environment says nothing.
        let cfg = d.path().join("cfg");
        std::fs::create_dir_all(cfg.join("go")).unwrap();
        std::fs::write(cfg.join("go/env"), "GOPROXY=direct\nGOPATH=/from/file\nGOPATH=/from/file2\n").unwrap();
        let xdg = ("XDG_CONFIG_HOME", cfg.to_str().unwrap());
        if !cfg!(target_os = "macos") {
            assert_eq!(bin_dir(&vars(&[("HOME", home), xdg])), Some(PathBuf::from("/from/file2/bin")));
            assert_eq!(bin_dir(&vars(&[("HOME", home), xdg, ("GOPATH", "/from/env")])), Some(PathBuf::from("/from/env/bin")));
            assert_eq!(bin_dir(&vars(&[("HOME", home), xdg, off])), Some(d.path().join("go/bin")));
        }
        let named = d.path().join("named-env");
        std::fs::write(&named, "GOBIN=/named/bin\n").unwrap();
        assert_eq!(bin_dir(&vars(&[("HOME", home), ("GOENV", named.to_str().unwrap())])), Some(PathBuf::from("/named/bin")));
    }

    #[cfg(unix)]
    #[test]
    fn only_a_program_in_that_directory_is_found() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("gobin");
        std::fs::create_dir(&bin).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let env = vars(&[("GOBIN", bin.to_str().unwrap()), ("GOENV", "off")]);
        assert_eq!(find("gopls", &env), None);
        std::fs::write(bin.join("gopls"), "#!/bin/sh\n").unwrap();
        assert_eq!(find("gopls", &env), None, "a file that is no program");
        std::fs::set_permissions(bin.join("gopls"), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(find("gopls", &env), Some(bin.join("gopls")));
        assert_eq!(find("other", &env), None);
    }

    /// Go's directory is not on `PATH`, so nothing but this check stands between what lies
    /// there and a start: a program another user could have put there, or could replace, is
    /// not found.
    #[cfg(unix)]
    #[test]
    fn a_program_others_could_have_written_is_not_found() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("gobin");
        std::fs::create_dir(&bin).unwrap();
        let program = bin.join("gopls");
        std::fs::write(&program, "#!/bin/sh\n").unwrap();
        let set = |p: &Path, mode: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
        let env = vars(&[("GOBIN", bin.to_str().unwrap()), ("GOENV", "off")]);
        for (dir, file, found, what) in [
            (0o755, 0o755, true, "the user's own, written by nobody else"),
            (0o700, 0o500, true, "private"),
            (0o775, 0o755, false, "a directory the group may write"),
            (0o1777, 0o755, false, "a directory everyone may write, sticky or not"),
            (0o757, 0o755, false, "a directory others may write"),
            (0o755, 0o775, false, "a file the group may write"),
            (0o755, 0o757, false, "a file others may write"),
        ] {
            set(&bin, dir);
            set(&program, file);
            assert_eq!(find("gopls", &env).is_some(), found, "{what}");
            assert_eq!(refusal(&program).is_none(), found, "{what}");
        }
        set(&bin, 0o755);
        set(&program, 0o755);
        // A link in the user's own directory is the user's choice; what it names is checked.
        let elsewhere = d.path().join("shared");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::rename(&program, elsewhere.join("gopls")).unwrap();
        std::os::unix::fs::symlink(elsewhere.join("gopls"), &program).unwrap();
        set(&elsewhere, 0o755);
        assert_eq!(find("gopls", &env), Some(program.clone()));
        set(&elsewhere, 0o777);
        assert_eq!(find("gopls", &env), None, "the program the link names lies where others may write");
        set(&elsewhere, 0o755);
        set(&elsewhere.join("gopls"), 0o777);
        assert_eq!(find("gopls", &env), None, "the program the link names may be written by others");
    }
}

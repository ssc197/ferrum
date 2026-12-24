//! Open a folder or a web URL with the operating system.
//!
//! Untrusted strings never reach a shell: Linux runs `xdg-open <arg>` and macOS `open <arg>`
//! directly (no shell, one argument); Windows calls `ShellExecuteW("open", ...)` with an
//! absolute directory path or a URL that passed [`validate_url`] — never `cmd /c start`,
//! whose parser treats `&`, `|` and `^` as commands. [`launch_for`] is the choice, per
//! platform, so it is tested on every platform. A remote window opens links here, on the
//! machine the window runs on (the call never goes to the remote host).

use std::io;
use std::path::Path;

/// Accept only `http://` / `https://` URLs without whitespace, control characters, quotes
/// or backslashes (what `ShellExecute` could misread as a path or arguments).
pub fn validate_url(url: &str) -> Result<&str, String> {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(format!("only http and https links can be opened: `{url}`"));
    }
    if url.len() > 2048 || url.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\\' | '<' | '>' | '^' | '`')) {
        return Err(format!("the link contains characters that cannot be opened safely: `{url}`"));
    }
    let host = url.split_once("://").map(|(_, r)| r).unwrap_or("");
    if host.is_empty() || host.starts_with('/') {
        return Err(format!("the link has no host: `{url}`"));
    }
    Ok(url)
}

/// [`validate_url`], and also a `mailto:` address (the same character rules, at most 2048
/// bytes, an address after the scheme).
pub fn validate_link(url: &str) -> Result<&str, String> {
    let is_mail = url.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("mailto:"));
    if !is_mail {
        return validate_url(url);
    }
    if url.len() > 2048 || url.len() == 7 || url.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\\' | '<' | '>' | '^' | '`')) {
        return Err("the link contains characters that cannot be opened safely".to_string());
    }
    Ok(url)
}

/// A platform's way to hand `target` to the default handler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Launch {
    /// Run `program` with exactly these arguments (no shell).
    Exec { program: &'static str, args: Vec<std::ffi::OsString> },
    /// `ShellExecuteW(NULL, verb, file, NULL, NULL, SW_SHOWNORMAL)`.
    ShellExecute { verb: &'static str, file: std::ffi::OsString },
    /// Windows Explorer opens the folder of `file` with the file selected.
    Select { file: std::ffi::OsString },
}

/// The operating systems [`launch_for`] knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Linux,
    MacOs,
    Windows,
}

impl Os {
    pub fn current() -> Os {
        if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::MacOs
        } else {
            Os::Linux
        }
    }
}

/// How `os` opens `target` (an already validated URL or absolute folder).
pub fn launch_for(os: Os, target: &std::ffi::OsStr) -> Launch {
    match os {
        Os::Windows => Launch::ShellExecute { verb: "open", file: target.to_os_string() },
        // `--` is not needed: a validated URL starts with `http`, a folder with `/`
        Os::MacOs => Launch::Exec { program: "open", args: vec![target.to_os_string()] },
        Os::Linux => Launch::Exec { program: "xdg-open", args: vec![target.to_os_string()] },
    }
}

/// Show the absolute directory `dir` in the system file manager. Returns once the request
/// was handed off (never waits for the file manager).
pub fn open_folder(dir: &Path) -> io::Result<()> {
    if !dir.is_absolute() || !dir.is_dir() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("not a folder: {}", dir.display())));
    }
    imp::open(dir.as_os_str())
}

/// How `os` shows the file `file` in its file manager: selected in its folder on Windows, the
/// folder alone elsewhere (`xdg-open` cannot select).
pub fn reveal_for(os: Os, file: &Path) -> Launch {
    match os {
        Os::Windows => Launch::Select { file: file.as_os_str().to_os_string() },
        _ => launch_for(os, file.parent().unwrap_or(file).as_os_str()),
    }
}

/// Show the absolute, existing `path` in the system file manager: a folder is opened, a file
/// is shown in its folder (selected, where the file manager can do that).
pub fn reveal(path: &Path) -> io::Result<()> {
    let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidInput, format!("{what}: {}", path.display()));
    if !path.is_absolute() {
        return Err(bad("not an absolute path"));
    }
    if path.is_dir() {
        return imp::open(path.as_os_str());
    }
    if !path.exists() {
        return Err(bad("no such file"));
    }
    match reveal_for(Os::current(), path) {
        Launch::Select { file } => imp::select(&file),
        _ => open_folder(path.parent().ok_or_else(|| bad("no folder"))?),
    }
}

/// The Windows path of `path` (absolute, as Linux spells it) in the WSL distribution `distro`:
/// `\\wsl.localhost\<distro>\...`. Refused: a name Windows cannot spell (`\ : * ? " < > |`,
/// control characters, a trailing dot or space, which Windows would drop and so name another
/// file), and `.` / `..`.
pub fn wsl_unc(distro: &str, path: &str) -> Result<String, String> {
    let name_ok = distro.len() <= 64
        && distro.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && distro.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !name_ok {
        return Err("the WSL distribution has no name Windows Explorer can open".to_string());
    }
    if !path.starts_with('/') || path.len() > 4096 {
        return Err("not an absolute path of the distribution".to_string());
    }
    let mut out = format!("\\\\wsl.localhost\\{distro}");
    for part in path.split('/').filter(|p| !p.is_empty()) {
        let odd = part == "."
            || part == ".."
            || part.ends_with(['.', ' '])
            || part.chars().any(|c| c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'));
        if odd {
            return Err("Windows Explorer cannot show a name with these characters".to_string());
        }
        out.push('\\');
        out.push_str(part);
    }
    if out.len() == distro.len() + 16 {
        out.push('\\');
    }
    Ok(out)
}

/// Open an http(s) URL in the default browser.
pub fn open_url(url: &str) -> io::Result<()> {
    let url = validate_url(url).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    imp::open(std::ffi::OsStr::new(url))
}

/// Open an http(s) or `mailto:` link with the default handler.
pub fn open_link(url: &str) -> io::Result<()> {
    let url = validate_link(url).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    imp::open(std::ffi::OsStr::new(url))
}

#[cfg(unix)]
mod imp {
    use super::*;

    pub fn open(target: &std::ffi::OsStr) -> io::Result<()> {
        let Launch::Exec { program, args } = launch_for(Os::current(), target) else {
            return Err(io::Error::other("no opener for this platform"));
        };
        let mut child = std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    /// (never asked for: [`reveal_for`] selects on Windows only)
    pub fn select(file: &std::ffi::OsStr) -> io::Result<()> {
        open(Path::new(file).parent().unwrap_or(Path::new(file)).as_os_str())
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    pub fn open(target: &std::ffi::OsStr) -> io::Result<()> {
        let Launch::ShellExecute { verb, file } = launch_for(Os::Windows, target) else {
            return Err(io::Error::other("no opener for this platform"));
        };
        let verb = crate::wide(std::ffi::OsStr::new(verb));
        let file = crate::wide(&file);
        // SAFETY: NUL-terminated UTF-16 buffers outlive the call; no parameters, no
        // directory, no owner window are passed (null is allowed for each).
        let r = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
        // ShellExecuteW returns a value > 32 on success.
        if (r as isize) > 32 { Ok(()) } else { Err(io::Error::other(format!("ShellExecute failed ({})", r as isize))) }
    }

    /// `<Windows folder>\explorer.exe /select,"<file>"`: no shell, Explorer's own program by
    /// its full path. A quote cannot be part of a Windows file name; one is refused, so the
    /// argument cannot end early.
    pub fn select(file: &std::ffi::OsStr) -> io::Result<()> {
        use std::os::windows::ffi::OsStringExt;
        use std::os::windows::process::CommandExt;
        let text = file.to_str().filter(|t| !t.chars().any(|c| c == '"' || c.is_control()));
        let Some(text) = text else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "this file name cannot be shown in Explorer"));
        };
        let mut buf = [0u16; 300];
        // SAFETY: the buffer is writable for the length passed.
        let n = unsafe { windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if n == 0 || n >= buf.len() {
            return Err(io::Error::other("the Windows folder is not known"));
        }
        let explorer = std::path::PathBuf::from(std::ffi::OsString::from_wide(&buf[..n])).join("explorer.exe");
        let mut child = std::process::Command::new(explorer)
            .raw_arg(format!("/select,\"{text}\""))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        // (Explorer's exit code says nothing: it is 1 also when the window opened)
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        for ok in ["https://example.com/a?b=c#d", "http://localhost:8080/", "HTTPS://Example.com"] {
            assert!(validate_url(ok).is_ok(), "{ok}");
        }
        for bad in ["file:///C:/Windows/System32/calc.exe", "C:\\x.exe", "javascript:alert(1)", "https://a b", "https://x\"&calc", "https://x\\y", "https://", "http:///etc", "ms-settings:privacy", "https://a\nb", "\\\\srv\\share"] {
            assert!(validate_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn links_also_allow_mail_addresses() {
        for ok in ["https://example.com/a", "mailto:me@example.com", "MAILTO:me@example.com?subject=hi"] {
            assert!(validate_link(ok).is_ok(), "{ok}");
        }
        for bad in ["mailto:", "mailto:a b@c", "mailto:a\\b", "file:///etc/passwd", "ms-settings:privacy", "javascript:alert(1)"] {
            assert!(validate_link(bad).is_err(), "{bad}");
        }
        assert!(validate_url("mailto:me@example.com").is_err(), "the web-only check is unchanged");
    }

    #[test]
    fn each_platform_hands_the_url_over_as_one_argument() {
        let u = std::ffi::OsStr::new("https://example.com/a?b=c&d=e");
        assert_eq!(launch_for(Os::Linux, u), Launch::Exec { program: "xdg-open", args: vec![u.into()] });
        assert_eq!(launch_for(Os::MacOs, u), Launch::Exec { program: "open", args: vec![u.into()] });
        assert_eq!(launch_for(Os::Windows, u), Launch::ShellExecute { verb: "open", file: u.into() });
        // what the build runs on
        let want = if cfg!(windows) { Os::Windows } else if cfg!(target_os = "macos") { Os::MacOs } else { Os::Linux };
        assert_eq!(Os::current(), want);
        // nothing is opened that did not pass the check (mailto included: `attach=` makes
        // mail clients attach local files)
        for bad in ["mailto:a@b.c?attach=/etc/passwd", "file:///etc/passwd", "https://x\"&calc"] {
            assert!(open_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_wsl_path_becomes_the_path_windows_opens() {
        assert_eq!(wsl_unc("Ubuntu", "/home/me/kt/Images/a b.png").unwrap(), r"\\wsl.localhost\Ubuntu\home\me\kt\Images\a b.png");
        assert_eq!(wsl_unc("Ubuntu-24.04", "/").unwrap(), r"\\wsl.localhost\Ubuntu-24.04\");
        assert_eq!(wsl_unc("Ubuntu", "//home//me/").unwrap(), r"\\wsl.localhost\Ubuntu\home\me");
        for bad in ["home/me", "", "/a/../b", "/a/./b", "/a/b:c", "/a/q?", "/a/\"x\"", "/a/b\\c", "/a/x.", "/a/x ", "/a/x\ny", "/a/<b>", "/a/b|c", "/a/*"] {
            assert!(wsl_unc("Ubuntu", bad).is_err(), "{bad:?}");
        }
        for bad in ["", "-x", "a b", "a\\b", "..", "a/b", "a\"b"] {
            assert!(wsl_unc(bad, "/home").is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_file_is_selected_on_windows_and_its_folder_opened_elsewhere() {
        let f = Path::new("/home/me/a.txt");
        assert_eq!(reveal_for(Os::Windows, f), Launch::Select { file: f.into() });
        assert_eq!(reveal_for(Os::Linux, f), Launch::Exec { program: "xdg-open", args: vec!["/home/me".into()] });
        assert_eq!(reveal_for(Os::MacOs, f), Launch::Exec { program: "open", args: vec!["/home/me".into()] });
        assert!(reveal(Path::new("relative")).is_err());
        assert!(reveal(&tempfile::tempdir().unwrap().path().join("absent")).is_err());
    }

    #[test]
    fn folders_must_be_absolute_directories() {
        assert!(open_folder(Path::new("relative")).is_err());
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("f");
        std::fs::write(&f, "").unwrap();
        assert!(open_folder(&f).is_err());
    }
}

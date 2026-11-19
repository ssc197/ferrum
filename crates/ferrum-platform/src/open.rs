//! Open a folder or a web URL with the operating system.
//!
//! Untrusted strings never reach a shell: Unix runs `xdg-open <arg>` directly (no shell);
//! Windows calls `ShellExecuteW("open", ...)` with an absolute directory path or a URL that
//! passed [`validate_url`] — never `cmd /c start`, whose parser treats `&`, `|` and `^` as
//! commands.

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

/// Show the absolute directory `dir` in the system file manager. Returns once the request
/// was handed off (never waits for the file manager).
pub fn open_folder(dir: &Path) -> io::Result<()> {
    if !dir.is_absolute() || !dir.is_dir() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("not a folder: {}", dir.display())));
    }
    imp::open(dir.as_os_str())
}

/// Open an http(s) URL in the default browser.
pub fn open_url(url: &str) -> io::Result<()> {
    let url = validate_url(url).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    imp::open(std::ffi::OsStr::new(url))
}

#[cfg(unix)]
mod imp {
    use super::*;

    pub fn open(target: &std::ffi::OsStr) -> io::Result<()> {
        let mut child = std::process::Command::new("xdg-open").arg(target).spawn()?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    pub fn open(target: &std::ffi::OsStr) -> io::Result<()> {
        let verb = crate::wide(std::ffi::OsStr::new("open"));
        let file = crate::wide(target);
        // SAFETY: NUL-terminated UTF-16 buffers outlive the call; no parameters, no
        // directory, no owner window are passed (null is allowed for each).
        let r = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
        // ShellExecuteW returns a value > 32 on success.
        if (r as isize) > 32 { Ok(()) } else { Err(io::Error::other(format!("ShellExecute failed ({})", r as isize))) }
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
    fn folders_must_be_absolute_directories() {
        assert!(open_folder(Path::new("relative")).is_err());
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("f");
        std::fs::write(&f, "").unwrap();
        assert!(open_folder(&f).is_err());
    }
}

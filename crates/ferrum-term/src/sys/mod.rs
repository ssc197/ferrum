//! The platform half of the terminal: everything that differs between a Unix pty and a
//! Windows ConPTY lives here, behind the same small set of items, so `lib.rs` and
//! `pty_loop.rs` have no `cfg`s.
//!
//! | item | Unix | Windows |
//! |---|---|---|
//! | poller tokens | upstream's private `0` / `1` | upstream's `tty::PTY_*_TOKEN` (`2` / `1`) |
//! | `READ_ZERO_IS_EOF` | yes (hung-up slave) | no: the pipe reader returns 0 for "nothing yet" |
//! | `stop_reading` | remove the master fd from the poller | drop the reader's interest |
//! | [`ChildControl::hangup`] | `SIGHUP` to the session's process group | close the pseudoconsole (its clients get `CTRL_CLOSE_EVENT`) |
//! | [`ChildControl::kill`] | `SIGKILL` to the process group | `TerminateJobObject` on the shell's job (whole tree) |
//! | exit code | `code` or `128 + signal` | the process exit code |
//! | default shell | `$SHELL`, then `/bin/bash` | PowerShell 7, Windows PowerShell, `cmd.exe` |
//! | OSC 7 path | raw bytes | `file:///C:/x` -> `C:\x` (UTF-8 only) |

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::*;

/// `file://` URL path (already percent-decoded, `/C:/Users/me`) -> Windows path string
/// (`C:\Users\me`). `None` for anything that is not an absolute drive path: a UNC host is
/// dropped by the URL parser, and other shapes (`/c/Users`, `/home/x` from a WSL shell)
/// are not Windows paths.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn windows_path_from_url_path(p: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(p).ok()?;
    let b = s.as_bytes();
    if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' && (b.len() == 3 || b[3] == b'/') {
        let mut out = format!("{}:", (b[1] as char).to_ascii_uppercase());
        out.push_str(&s[3..].replace('/', "\\"));
        if out.len() == 2 {
            out.push('\\');
        }
        return ferrum_platform::winpath::io_refusal(&out).is_none().then_some(out);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc7_windows_paths() {
        assert_eq!(windows_path_from_url_path(b"/C:/Users/me/a b").as_deref(), Some(r"C:\Users\me\a b"));
        assert_eq!(windows_path_from_url_path(b"/d:").as_deref(), Some(r"D:\"));
        assert_eq!(windows_path_from_url_path(b"/c:/").as_deref(), Some(r"C:\"));
        assert_eq!(windows_path_from_url_path(b"/home/me"), None);
        assert_eq!(windows_path_from_url_path(b"/c/Users"), None);
        assert_eq!(windows_path_from_url_path(b"/C:/x/nul"), None, "device names are not directories");
        assert_eq!(windows_path_from_url_path(b"/C:/x/\xff"), None);
    }
}

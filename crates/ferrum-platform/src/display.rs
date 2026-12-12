//! Linux / BSD: can the window system be reached at all? (`ferrum` start, before the event loop.)
//!
//! The window libraries are loaded at run time (`dlopen`), and a dependency of ours (winit's
//! `xkbcommon-dl`) PANICS when `libxkbcommon-x11.so` is missing. Ferrum therefore asks the same
//! loader first, with the sonames the chosen backend needs, and ends with one clear line naming
//! the library and the Debian package instead of a panic and a backtrace hint.
//!
//! The decision is pure ([`check`] takes the loader and the environment), so it is tested
//! with a fake loader; [`loadable`] is the real probe.

/// Which window system the start would use (winit's own order: Wayland first, then X11).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Wayland,
    X11,
}

/// A shared library the backend cannot start without: its soname and the Debian / Ubuntu package.
pub type Lib = (&'static str, &'static str);

/// What each backend loads at start (the `dlopen`ed ones; `libX11` and friends for X11).
pub fn required(b: Backend) -> &'static [Lib] {
    match b {
        Backend::Wayland => &[("libwayland-client.so.0", "libwayland-client0"), ("libxkbcommon.so.0", "libxkbcommon0")],
        Backend::X11 => &[
            ("libX11.so.6", "libx11-6"),
            ("libX11-xcb.so.1", "libx11-xcb1"),
            ("libXcursor.so.1", "libxcursor1"),
            ("libXi.so.6", "libxi6"),
            ("libxkbcommon.so.0", "libxkbcommon0"),
            ("libxkbcommon-x11.so.0", "libxkbcommon-x11-0"),
        ],
    }
}

/// The backend the environment selects, or `None` when there is no display at all.
pub fn backend_of(wayland_display: bool, wayland_socket: bool, x_display: bool) -> Option<Backend> {
    if wayland_display || wayland_socket {
        Some(Backend::Wayland)
    } else if x_display {
        Some(Backend::X11)
    } else {
        None
    }
}

/// `Ok(())` when the start can go on; `Err(line)` is the one line to print (no `ferrum: ` prefix).
pub fn check(env: Option<Backend>, loadable: &dyn Fn(&str) -> bool) -> Result<(), String> {
    let Some(b) = env else {
        return Err("no display: neither WAYLAND_DISPLAY nor DISPLAY is set. Start Ferrum from a desktop session (or set DISPLAY).".into());
    };
    match required(b).iter().find(|(soname, _)| !loadable(soname)) {
        None => Ok(()),
        Some((soname, pkg)) => Err(format!(
            "cannot open a window: the library {soname} is missing ({} session). Install the package {pkg} (Debian / Ubuntu: sudo apt install {pkg}).",
            if b == Backend::Wayland { "Wayland" } else { "X11" }
        )),
    }
}

/// The real loader: can `soname` be opened by the dynamic loader? (Opened and closed again.)
#[cfg(unix)]
pub fn loadable(soname: &str) -> bool {
    let Ok(c) = std::ffi::CString::new(soname) else { return false };
    // SAFETY: dlopen / dlclose on a NUL-terminated name; the handle is not used.
    unsafe {
        let h = libc::dlopen(c.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
        if h.is_null() {
            return false;
        }
        libc::dlclose(h);
    }
    true
}

#[cfg(not(unix))]
pub fn loadable(_soname: &str) -> bool {
    true
}

/// The whole start-up check against the real environment and loader.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn preflight() -> Result<(), String> {
    let has = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    check(backend_of(has("WAYLAND_DISPLAY"), has("WAYLAND_SOCKET"), has("DISPLAY")), &loadable)
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
pub fn preflight() -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_library_is_named_with_its_package() {
        let missing = |s: &str| s != "libxkbcommon-x11.so.0";
        let e = check(Some(Backend::X11), &missing).unwrap_err();
        assert!(e.contains("libxkbcommon-x11.so.0") && e.contains("libxkbcommon-x11-0"), "{e}");
        assert!(e.starts_with("cannot open a window"), "{e}");
        assert!(!e.contains('\n'), "one line: {e}");
        assert!(check(Some(Backend::X11), &|_| true).is_ok());
    }

    #[test]
    fn wayland_needs_less_than_x11() {
        // only the X11 libraries are missing: a Wayland session starts
        let wayland_only = |s: &str| required(Backend::Wayland).iter().any(|(n, _)| *n == s);
        assert!(check(Some(Backend::Wayland), &wayland_only).is_ok());
        assert!(check(Some(Backend::X11), &wayland_only).is_err());
    }

    #[test]
    fn no_display_is_a_clean_message() {
        assert_eq!(backend_of(false, false, false), None);
        let e = check(None, &|_| true).unwrap_err();
        assert!(e.contains("WAYLAND_DISPLAY") && e.contains("DISPLAY"), "{e}");
        assert_eq!(backend_of(true, false, true), Some(Backend::Wayland), "Wayland first, as winit does");
        assert_eq!(backend_of(false, false, true), Some(Backend::X11));
    }

    #[cfg(unix)]
    #[test]
    fn the_real_probe_says_no_to_a_name_that_does_not_exist() {
        assert!(!loadable("libferrum-no-such-library.so.9"));
        assert!(loadable("libc.so.6"));
        let e = check(Some(Backend::X11), &|s| loadable(s) && s != "libX11.so.6").unwrap_err();
        assert!(e.contains("libX11.so.6"), "{e}");
    }
}

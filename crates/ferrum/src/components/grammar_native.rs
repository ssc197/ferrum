//! Loading a grammar library from a file handle that was already hashed. Its Windows half
//! uses std and libloading only, so this file can be compile-checked for Windows on its own (the
//! tree-sitter build scripts stop `cargo check -p ferrum` for a Windows target).
//!
//! The caller opens the file with `ferrum_components::store::open_verified`, which hashes it
//! through that handle; [`load_verified`] then loads the object the handle refers to while the
//! handle is open:
//! - Linux: `dlopen("/proc/self/fd/<fd>", RTLD_NOW | RTLD_LOCAL)`. The magic link names the open
//!   file itself, so a file renamed over the path after the check is not what is loaded. The link
//!   must resolve to the handle's own device and inode, else nothing is loaded (fail closed: no
//!   `/proc` means no loading). `RTLD_LOCAL`: the library's symbols never join the global
//!   namespace. No search path is involved: the name is the fd path, never a bare name.
//! - Windows: the handle was opened sharing reads only, so the file cannot be written, renamed or
//!   deleted while it lives; `LoadLibraryExW(<absolute path>, LOAD_LIBRARY_SEARCH_SYSTEM32)` runs
//!   while it is held. Not `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR`: that would look for the library's
//!   own imports in its directory (the user-writable store) first; the pack is built with a static
//!   CRT and imports nothing outside System32 (build-windows.ps1 checks it).
//! - Elsewhere: nothing is ever loaded.
//!
//! A library is never unloaded: a `tree_sitter::Language` points into it. The caller keeps every
//! [`Lib`] for the life of the process, and a `Lib` keeps its verified `File` open as long: on Linux
//! glibc records the object under its name `/proc/self/fd/<n>` and, given that name again, returns
//! the object already loaded without opening anything, so the number must never be reused for
//! another group's file. The rule: a descriptor under which an object was loaded is never closed,
//! also when the caller gives that library up ([`Lib::discard`]). A failed `dlopen` loaded nothing,
//! and gives its descriptor back.
//!
//! A failure says whether it may pass ([`Refusal::transient`]): an open, read or attribute error,
//! or a `dlopen` that ran out of descriptors or memory, is tried again later; anything else about
//! the file refuses it until the group is installed again.
//!
//! Scope: the guarantee covers a file replaced (renamed or deleted and recreated) between the check
//! and the load, and other users. A process running as the same user can change the verified file
//! in place or the editor itself (`LD_PRELOAD`, ptrace) and is outside the model.

use std::fs::File;
use std::path::Path;

/// The export every grammar library has per language: returns a `const TSLanguage *`.
pub type LanguageFn = unsafe extern "C" fn() -> *const ();

#[cfg(target_os = "linux")]
type Inner = libloading::os::unix::Library;
#[cfg(windows)]
type Inner = libloading::os::windows::Library;
#[cfg(not(any(target_os = "linux", windows)))]
type Inner = std::convert::Infallible;

/// Why a library was not loaded.
#[derive(Debug)]
pub struct Refusal {
    /// Trying again later may work (an open, read or attribute error; too many open files; no
    /// memory): the group is not refused for good.
    pub transient: bool,
    pub text: String,
}

impl Refusal {
    pub fn refused(text: impl Into<String>) -> Refusal {
        Refusal { transient: false, text: text.into() }
    }
    pub fn transient(text: impl Into<String>) -> Refusal {
        Refusal { transient: true, text: text.into() }
    }
}

/// A loaded grammar library, with the verified handle it was loaded through (kept open for life).
pub struct Lib(std::mem::ManuallyDrop<Inner>, #[allow(dead_code)] File);

impl Lib {
    /// Give up a library that must not be used (the caller refused it). The object is not
    /// unloaded (never unloaded: it may be shared with a library in use). On Linux its descriptor
    /// is not closed either: the loader still knows the object as `/proc/self/fd/<n>`, and a
    /// reused number would hand that object to the next file loaded under it.
    pub fn discard(self) {
        let Lib(inner, file) = self;
        #[cfg(target_os = "linux")]
        std::mem::forget(file);
        #[cfg(not(target_os = "linux"))]
        drop(file);
        let _ = inner; // `ManuallyDrop`: no dlclose / FreeLibrary
    }
}

impl Lib {
    /// The language function `name` exports, if it does.
    #[cfg(any(target_os = "linux", windows))]
    pub fn symbol(&self, name: &str) -> Option<LanguageFn> {
        let mut z = Vec::with_capacity(name.len() + 1);
        z.extend_from_slice(name.as_bytes());
        z.push(0);
        // SAFETY: every `ferrum_grammar_<lang>` export of the pack has exactly this signature
        // (the grammar pack builds them; the bytes were hash-checked against the list built into this
        // executable). The pointer is copied out of the `Symbol`, and stays valid because the
        // library is never unloaded.
        unsafe { self.0.get::<LanguageFn>(&z).ok().map(|s| *s) }
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    pub fn symbol(&self, _name: &str) -> Option<LanguageFn> {
        match *self.0 {}
    }
}

/// Unix: a file another user may write is never loaded: group- or world-writable, or owned by a
/// user other than this one or root (an owner can always write). This stops other users only; the
/// same user is outside the model (see the module docs).
#[cfg(unix)]
pub fn check_file(f: &File) -> Result<(), Refusal> {
    use std::os::unix::fs::MetadataExt;
    let m = f.metadata().map_err(|e| Refusal::transient(format!("could not read its attributes: {e}")))?;
    if m.mode() & 0o022 != 0 {
        return Err(Refusal::refused("the file is writable by other users"));
    }
    if !ferrum_platform::private::owned_by_me(&m) && m.uid() != 0 {
        return Err(Refusal::refused("the file belongs to another user"));
    }
    Ok(())
}

/// Windows: the handle already refuses writers and deleters (see the module docs).
#[cfg(not(unix))]
pub fn check_file(_f: &File) -> Result<(), Refusal> {
    Ok(())
}

/// Linux: the error numbers a `dlopen` may fail with that pass (interrupted, an IO error, no
/// resources, no memory, too many open files in the system or in this process). `dlerror` ends
/// with `strerror` of the failed open or map; the same text comes from the C library here.
#[cfg(target_os = "linux")]
const PASSING_ERRNO: [i32; 6] = [4, 5, 11, 12, 23, 24];

#[cfg(target_os = "linux")]
pub fn dl_error_is_transient(desc: &str) -> bool {
    PASSING_ERRNO.iter().any(|&n| {
        let full = std::io::Error::from_raw_os_error(n).to_string();
        let text = full.rsplit_once(" (os error").map_or(full.as_str(), |(t, _)| t);
        !text.is_empty() && desc.ends_with(text)
    })
}

/// Windows: the errors of `LoadLibraryExW` that pass: too many open files, not enough memory (8,
/// 14), a sharing or lock violation (an antivirus scan holds the file), no system resources, the
/// commit limit.
#[cfg(windows)]
const PASSING_WIN32: [i32; 7] = [4, 8, 14, 32, 33, 1450, 1455];

/// Load the library whose verified handle is `f` (`path` is where it was opened). On success the
/// returned [`Lib`] keeps `f` open; on failure `f` is closed.
#[cfg(target_os = "linux")]
pub fn load_verified(f: File, _path: &Path) -> Result<Lib, Refusal> {
    use libloading::os::unix::{Library, RTLD_LOCAL, RTLD_NOW};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    let via = format!("/proc/self/fd/{}", f.as_raw_fd());
    let own = f.metadata().map_err(|e| Refusal::transient(format!("could not read its attributes: {e}")))?;
    let linked = std::fs::metadata(&via).map_err(|e| {
        let text = format!("{via} is not available ({e}): a library is only ever loaded through its checked handle");
        // No `/proc`: refused (fail closed). Any other error (no memory, too many files) passes.
        if e.kind() == std::io::ErrorKind::NotFound { Refusal::refused(text) } else { Refusal::transient(text) }
    })?;
    if (linked.dev(), linked.ino()) != (own.dev(), own.ino()) {
        return Err(Refusal::refused(format!("{via} does not lead to the checked file: /proc is not the process file system")));
    }
    // SAFETY: loading runs the library's initialisers. The file is the inode whose bytes matched
    // the SHA-256 compiled into this executable (checked through this handle, which is open), and
    // it cannot be written by another user (`check_file`).
    let lib = unsafe { Library::open(Some(&via), RTLD_NOW | RTLD_LOCAL) }.map_err(|e| {
        let text = e.to_string();
        Refusal { transient: dl_error_is_transient(&text), text }
    })?;
    Ok(Lib(std::mem::ManuallyDrop::new(lib), f))
}

#[cfg(windows)]
pub fn load_verified(f: File, path: &Path) -> Result<Lib, Refusal> {
    use libloading::os::windows::{LOAD_LIBRARY_SEARCH_SYSTEM32, Library};
    if !path.is_absolute() {
        return Err(Refusal::refused("the path is not absolute"));
    }
    // Backslashes only (a `C:/x` store root from the environment): forward slashes are not
    // converted for every form of path the loader accepts. Long paths are not handled here.
    let Some(text) = path.as_os_str().to_str() else { return Err(Refusal::refused("the path is not valid Unicode")) };
    let native = text.replace('/', "\\");
    // `f` (shared for reading only) is open across the load and kept by the returned `Lib`: the
    // file cannot be written, renamed or deleted under it.
    // SAFETY: as on Linux; the file is locked against writes, renames and deletion while `f` lives.
    let lib = unsafe { Library::load_with_flags(&native, LOAD_LIBRARY_SEARCH_SYSTEM32) }.map_err(|e| {
        let source = std::error::Error::source(&e);
        let code = source.and_then(|s| s.downcast_ref::<std::io::Error>()).and_then(std::io::Error::raw_os_error);
        let text = match source {
            Some(s) => format!("{e}: {s}"),
            None => e.to_string(),
        };
        Refusal { transient: code.is_some_and(|c| PASSING_WIN32.contains(&c)), text }
    })?;
    Ok(Lib(std::mem::ManuallyDrop::new(lib), f))
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn load_verified(_f: File, _path: &Path) -> Result<Lib, Refusal> {
    Err(Refusal::refused("grammar libraries are not loaded on this platform"))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_dlopen_out_of_descriptors_or_memory_passes_and_a_bad_file_does_not() {
        let text = |n: i32| {
            let full = std::io::Error::from_raw_os_error(n).to_string();
            full.rsplit_once(" (os error").map_or(full.clone(), |(t, _)| t.to_string())
        };
        assert!(dl_error_is_transient(&format!("/proc/self/fd/9: cannot open shared object file: {}", text(24))), "EMFILE");
        assert!(dl_error_is_transient(&format!("/proc/self/fd/9: cannot open shared object file: {}", text(23))), "ENFILE");
        assert!(dl_error_is_transient(&format!("/proc/self/fd/9: failed to map segment from shared object: {}", text(12))), "ENOMEM");
        assert!(!dl_error_is_transient("/proc/self/fd/9: invalid ELF header"));
        assert!(!dl_error_is_transient(&format!("/proc/self/fd/9: cannot open shared object file: {}", text(2))), "ENOENT");
        assert!(!dl_error_is_transient(""));
    }
}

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
//!   CRT and imports nothing outside System32.
//! - Elsewhere: nothing is ever loaded.
//!
//! A library is never unloaded: a `tree_sitter::Language` points into it. The caller keeps every
//! [`Lib`] for the life of the process, and a `Lib` keeps its verified `File` open as long: on Linux
//! glibc records the object under its name `/proc/self/fd/<n>` and, given that name again, returns
//! the object already loaded without opening anything, so the number must never be reused for
//! another group's file (four descriptors at most). A refused load gives its descriptor back.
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

/// A loaded grammar library, with the verified handle it was loaded through (kept open for life).
pub struct Lib(std::mem::ManuallyDrop<Inner>, #[allow(dead_code)] File);

impl Lib {
    /// Give up a library that must not be used (the caller refused it): its descriptor is closed,
    /// the object is not unloaded (never unloaded: it may be shared with a library in use).
    pub fn discard(self) {
        let Lib(inner, file) = self;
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
pub fn check_file(f: &File) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let m = f.metadata().map_err(|e| format!("could not read its attributes: {e}"))?;
    if m.mode() & 0o022 != 0 {
        return Err("the file is writable by other users".into());
    }
    if !ferrum_platform::private::owned_by_me(&m) && m.uid() != 0 {
        return Err("the file belongs to another user".into());
    }
    Ok(())
}

/// Windows: the handle already refuses writers and deleters (see the module docs).
#[cfg(not(unix))]
pub fn check_file(_f: &File) -> Result<(), String> {
    Ok(())
}

/// Load the library whose verified handle is `f` (`path` is where it was opened). On success the
/// returned [`Lib`] keeps `f` open; on failure `f` is closed.
#[cfg(target_os = "linux")]
pub fn load_verified(f: File, _path: &Path) -> Result<Lib, String> {
    use libloading::os::unix::{Library, RTLD_LOCAL, RTLD_NOW};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    let via = format!("/proc/self/fd/{}", f.as_raw_fd());
    let own = f.metadata().map_err(|e| format!("could not read its attributes: {e}"))?;
    let linked = std::fs::metadata(&via).map_err(|e| format!("{via} is not available ({e}): a library is only ever loaded through its checked handle"))?;
    if (linked.dev(), linked.ino()) != (own.dev(), own.ino()) {
        return Err(format!("{via} does not lead to the checked file: /proc is not the process file system"));
    }
    // SAFETY: loading runs the library's initialisers. The file is the inode whose bytes matched
    // the SHA-256 compiled into this executable (checked through this handle, which is open), and
    // it cannot be written by another user (`check_file`).
    let lib = unsafe { Library::open(Some(&via), RTLD_NOW | RTLD_LOCAL) }.map_err(|e| e.to_string())?;
    Ok(Lib(std::mem::ManuallyDrop::new(lib), f))
}

#[cfg(windows)]
pub fn load_verified(f: File, path: &Path) -> Result<Lib, String> {
    use libloading::os::windows::{LOAD_LIBRARY_SEARCH_SYSTEM32, Library};
    if !path.is_absolute() {
        return Err("the path is not absolute".into());
    }
    // Backslashes only (a `C:/x` store root from the environment): forward slashes are not
    // converted for every form of path the loader accepts. Long paths are not handled here.
    let Some(text) = path.as_os_str().to_str() else { return Err("the path is not valid Unicode".into()) };
    let native = text.replace('/', "\\");
    // `f` (shared for reading only) is open across the load and kept by the returned `Lib`: the
    // file cannot be written, renamed or deleted under it.
    // SAFETY: as on Linux; the file is locked against writes, renames and deletion while `f` lives.
    let lib = unsafe { Library::load_with_flags(&native, LOAD_LIBRARY_SEARCH_SYSTEM32) }.map_err(|e| e.to_string())?;
    Ok(Lib(std::mem::ManuallyDrop::new(lib), f))
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn load_verified(_f: File, _path: &Path) -> Result<Lib, String> {
    Err("grammar libraries are not loaded on this platform".into())
}

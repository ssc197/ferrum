//! Windows console attachment for a GUI-subsystem binary.
//!
//! A release `ferrum.exe` is linked with `/SUBSYSTEM:WINDOWS` so starting it from Explorer
//! or a shortcut never opens a console window. Started from a terminal for `--script` /
//! `--screenshot` / `--help`, it should still print there: [`attach_parent_console`]
//! attaches to the parent's console, but only when the process has no usable standard
//! error handle already (output redirected to a file or pipe by the parent keeps working
//! untouched).

use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE};

/// Attach to the parent console if stderr is not already connected. Returns true when a
/// console was attached.
pub fn attach_parent_console() -> bool {
    // SAFETY: GetStdHandle has no preconditions.
    let h = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
    if !h.is_null() && h != INVALID_HANDLE_VALUE {
        return false;
    }
    // SAFETY: AttachConsole has no preconditions; failure (no parent console) is harmless.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) != 0 }
}

//! The Ferrum server as a component, from the connection's side:
//! the prompt shown when a host needs a server this computer does not have, and the
//! restart of the bootstrap when its download ends.
//!
//! Everything here is a state change on the UI thread: the probe and the checks run on the
//! bootstrap thread (`host::connect`), the download on its own thread (`components::download`),
//! and the restart is driven by that download's last event and a wake. No timer, no polling.

use crate::host::{Phase, bundle::Found};
use crate::notify::{Level, ToastAction};
use crate::workbench::Workbench;
use serde_json::{Value, json};

/// The sticky notice of a connection that waits for the server.
pub const TOAST: &str = "remote.needsServer";

/// `10.2 MB`: the manifest size in decimal megabytes, one decimal.
pub fn size_text(size: u64) -> String {
    format!("{:.1} MB", size as f64 / 1_000_000.0)
}

fn actions(id: &str, download: bool) -> Vec<ToastAction> {
    let mut v = Vec::new();
    if download {
        v.push(ToastAction::new("Download", "ferrum.components.install", json!({ "id": id, "then": "resumeRemote" })));
    }
    if download {
        v.push(ToastAction::new("Install from File...", "ferrum.components.installFromFile", Value::Null));
    }
    // Cancel closes the remote window, as a failed connect does.
    v.push(ToastAction::new("Cancel", "workbench.action.remote.close", Value::Null));
    v
}

/// Ask the user to download the server for `label` (a host that has none, on a computer that has
/// none). `found` says what this computer had, so the text is true: nothing, a copy that did not
/// match this build's checksum, or a copy that could not be used.
///
/// When this window's own download of the same file is already running (started from Extensions
/// or by an earlier prompt), nothing is asked: the running job gets the follow-up and the
/// connection resumes when it ends. (Each window is its own process with its own downloads.)
pub fn prompt(wb: &mut Workbench, label: &str, id: &str, size: u64, found: Found) {
    if super::attach_resume(wb, id) {
        let text = format!("Ferrum is downloading its server for {label} ({}). It connects when the download is done.", size_text(size));
        wb.toasts.push_keyed(TOAST, Level::Info, &text, actions(id, false), true);
        wb.update_builtin_status();
        return;
    }
    let need = format!("Ferrum needs its server for {label} ({} download).", size_text(size));
    let text = match found {
        Found::Nothing => need,
        Found::Refused => format!("The Ferrum server found on this computer did not match what this build expects, so it was not used. {need}"),
        Found::Unusable => format!("A Ferrum server found on this computer could not be used (the log says why). {need}"),
    };
    wb.toasts.push_keyed(TOAST, Level::Info, &text, actions(id, true), true);
}

/// The download that was to resume the connection ended without the file: `cancelled`, or failed
/// with `reason` (also shown as its own notice). The connection stays as it is, asks again, and
/// says so.
pub fn download_ended(wb: &mut Workbench, id: &str, cancelled: bool, reason: &str) {
    wb.update_builtin_status();
    let Some(r) = wb.host.remote() else { return };
    if !matches!(&r.phase, Phase::NeedsServer(n) if n == id) {
        return;
    }
    let label = r.label();
    let size = super::entry(id).map_or(0, |e| e.size);
    let what = if cancelled { "The download was cancelled.".to_string() } else { format!("The download failed. {reason}").trim_end().to_string() };
    let text = format!("{what} Ferrum still needs its server for {label} ({} download).", size_text(size));
    wb.toasts.push_keyed(TOAST, Level::Warning, &text, actions(id, true), true);
}

/// Is this window's connection waiting for a server to be downloaded?
pub fn waiting_for_server(wb: &Workbench) -> bool {
    matches!(wb.host.remote().map(|r| &r.phase), Some(Phase::NeedsServer(_)))
}

/// Does this window's connection wait for the server `id`?
pub fn waiting_for(wb: &Workbench, id: &str) -> bool {
    matches!(wb.host.remote().map(|r| &r.phase), Some(Phase::NeedsServer(n)) if n == id)
}

/// The menu's "Download Ferrum server": the same download the prompt's button starts.
pub fn download_for_window(wb: &mut Workbench) {
    let Some(Phase::NeedsServer(id)) = wb.host.remote().map(|r| r.phase.clone()) else { return };
    super::download(wb, &id, super::After::ResumeRemote);
    wb.update_builtin_status();
}

/// The server `id` is in the store: start the connection's bootstrap again, if the connection is
/// waiting for exactly that server. Anything else (the window moved on, another host) is left
/// alone.
pub fn resume(wb: &mut Workbench, id: &str) {
    let waker = wb.waker.clone();
    let test_mode = wb.start.test_mode;
    let Some(r) = wb.host.remote_mut() else { return };
    if !matches!(&r.phase, Phase::NeedsServer(n) if n == id) {
        return;
    }
    if crate::host::refused_off(wb, "resume") {
        return;
    }
    let Some(r) = wb.host.remote_mut() else { return };
    log::info!("remote: the server {id} is here; connecting to {} again", r.label());
    crate::host::start(r, &waker, test_mode);
    wb.toasts.dismiss_key(TOAST);
    wb.update_builtin_status();
}

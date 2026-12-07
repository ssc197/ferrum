//! File > Open Folder / Open File / Save As through the system dialog service
//! (`ferrum_platform::dialog`), with the built-in simple dialog (`simple.rs`) as the
//! fallback and as a choice (`files.simpleDialog.enable`).
//!
//! * One system dialog at a time: a second request while one is open is ignored (and the
//!   open one is brought to the front on Windows). The UI keeps running: the dialog lives
//!   on its own thread, its answer arrives through the service's channel and the waker.
//! * While it is open, our own dialogs wait in the queue (none is shown on top) and the
//!   status bar says so ("Waiting for the file dialog", click = cancel it).
//! * Answers go through the same validation as any opened path ([`validate_folder`],
//!   [`validate_open_file`], [`validate_save_target`]) and then the usual flows: Open Folder
//!   -> unsaved-changes prompt -> trust prompt; Open File -> `open_file`; Save As -> the
//!   save pipeline, where [`save_as_confirmation`] avoids a second "replace?" question
//!   after the system dialog asked it, but keeps ours for what only we know (the target
//!   is open with unsaved changes).
//! * Start folder ([`start_dir`]): the active file's folder, else the workspace root, else
//!   the last dialog folder (persisted in `state.json`), else home.
//! * Scripted / headless runs never open a real dialog: a [`FakeBackend`] answers the
//!   script's `dialog pick <path...>` / `dialog cancel` / `dialog unavailable` steps.

pub mod simple;

use crate::docs::DocId;
use crate::notify::Level;
use crate::statusbar::StatusItem;
use crate::workbench::{OpenOptions, Workbench};
use ferrum_gfx::Cx;
use ferrum_platform::dialog::{BackendAnswer, DialogKind, DialogRequest, DialogResult, DialogService, FakeBackend, ParentWindow, RequestError};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const STATUS_ID: &str = "status.fileDialog";

/// What an open dialog is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    OpenFolder,
    OpenFile,
    /// The chat's plus icon: files to attach to the message (several; the answer goes to
    /// the chat, which attaches each as a file chosen from its own list).
    AttachChat,
    SaveAs(DocId),
    /// Install Components from File: one component file.
    InstallComponent,
    /// Install Components from Folder.
    InstallComponentFolder,
    /// Vault: a template's OpenAPI document (Choose File... of the template form; the local
    /// dialog, as Import Keys'; the path goes to the vault service, which reads the file).
    OpenApiDocument,
    /// Vault: Import Connection Keys (one key file; always the local dialog, also in a remote
    /// window, so keys never go to a remote host; the file goes to the vault service).
    ImportKeys,
}

impl Purpose {
    pub fn name(&self) -> &'static str {
        match self {
            Purpose::OpenFolder => "openFolder",
            Purpose::OpenFile => "openFile",
            Purpose::AttachChat => "attachChat",
            Purpose::SaveAs(_) => "saveAs",
            Purpose::InstallComponent => "installComponent",
            Purpose::InstallComponentFolder => "installComponentFolder",
            Purpose::OpenApiDocument => "openApiDocument",
            Purpose::ImportKeys => "importKeys",
        }
    }

    /// Picks a folder.
    pub fn is_folder(&self) -> bool {
        matches!(self, Purpose::OpenFolder | Purpose::InstallComponentFolder)
    }

    /// Picks an existing file.
    pub fn is_file(&self) -> bool {
        matches!(self, Purpose::OpenFile | Purpose::AttachChat | Purpose::InstallComponent | Purpose::ImportKeys | Purpose::OpenApiDocument)
    }

    /// Always the local dialog, whatever host the window is connected to: components are installed
    /// on this computer, and a key file never goes to a remote host.
    fn local_only(&self) -> bool {
        matches!(self, Purpose::InstallComponent | Purpose::InstallComponentFolder | Purpose::ImportKeys | Purpose::OpenApiDocument)
    }
}

/// The workbench's dialog state.
pub struct Dialogs {
    pub service: DialogService,
    /// Scripted / headless runs: the backend the script answers.
    pub fake: Option<Arc<FakeBackend>>,
    pending: Option<(u64, Purpose)>,
    /// Dump-state: the last finished dialog (`{purpose, result, backend, ...}`).
    pub last: Value,
    pub fallbacks: u64,
}

impl Dialogs {
    pub fn new(waker: &crate::workbench::Waker, fake: bool) -> Dialogs {
        let w = waker.clone();
        let waker: ferrum_platform::dialog::Waker = Arc::new(move || w());
        let (backend, fake): (Arc<dyn ferrum_platform::dialog::DialogBackend>, _) = if fake {
            let f = FakeBackend::new();
            (f.clone(), Some(f))
        } else {
            (ferrum_platform::dialog::native_backend(), None)
        };
        Dialogs { service: DialogService::new(backend, waker), fake, pending: None, last: Value::Null, fallbacks: 0 }
    }

    /// A system dialog is open.
    pub fn is_open(&self) -> bool {
        self.service.is_open()
    }

    pub fn pending_purpose(&self) -> Option<Purpose> {
        self.pending.map(|(_, p)| p)
    }

    pub fn dump(&self) -> Value {
        let req = self.service.open_request().map(|r| {
            json!({
                "kind": match &r.kind { DialogKind::OpenFolder => "folder".to_string(), DialogKind::OpenFile { multiple } => format!("file{}", if *multiple { "s" } else { "" }), DialogKind::SaveFile { suggested_name } => format!("save:{suggested_name}") },
                "title": r.title,
                "startDir": r.start_dir.as_ref().map(|d| d.to_string_lossy().into_owned()),
            })
        });
        json!({
            "open": self.is_open(),
            "purpose": self.pending.map(|(_, p)| p.name()),
            "request": req,
            "started": self.service.started,
            "ignored": self.service.ignored,
            "fallbacks": self.fallbacks,
            "last": self.last,
            "fakeWaiting": self.fake.as_ref().is_some_and(|f| f.is_waiting()),
        })
    }
}

// ------------------------------------------------------------------ pure rules

/// Start folder of a dialog: the active file's folder, else the workspace root, else the
/// last dialog folder, else home (each only if it is an existing folder).
pub fn start_dir(active_file: Option<&Path>, workspace: Option<&Path>, last: Option<&Path>, home: Option<&Path>, is_dir: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    let from_file = active_file.and_then(Path::parent);
    [from_file, workspace, last, home].into_iter().flatten().find(|p| p.is_absolute() && is_dir(p)).map(Path::to_path_buf)
}

/// Our own "replace?" question for a Save As target, given what we know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveAsConfirm {
    /// No question: write.
    None,
    /// The file exists and nobody asked yet.
    Overwrite,
    /// The target is open in another (clean) editor that will be closed.
    OpenElsewhere,
    /// The target is open with unsaved changes (only we know): always asked.
    DirtyOpen,
}

/// `native_confirmed`: the system save dialog already asked "replace the existing file?".
pub fn save_as_confirmation(target_exists: bool, open_elsewhere: bool, open_dirty: bool, native_confirmed: bool) -> SaveAsConfirm {
    if open_dirty {
        return SaveAsConfirm::DirtyOpen;
    }
    if native_confirmed && target_exists {
        // The user already agreed to replace the file; a clean editor showing it loses nothing.
        return SaveAsConfirm::None;
    }
    if open_elsewhere {
        return SaveAsConfirm::OpenElsewhere;
    }
    if target_exists { SaveAsConfirm::Overwrite } else { SaveAsConfirm::None }
}

/// Text-level refusal of a picked path (both path styles, so the Windows rules are tested
/// on Linux): control characters; on Windows device paths, pipes, streams, reserved names
/// (`CON`, `NUL`, `COM1`...) and invalid file names.
pub fn path_text_refusal(s: &str, windows: bool) -> Option<String> {
    if s.chars().any(char::is_control) {
        return Some("the path contains control characters".into());
    }
    if windows {
        if let Some(why) = ferrum_platform::winpath::io_refusal(s) {
            return Some(why);
        }
        let name = s.rsplit(['\\', '/']).next().unwrap_or(s);
        if !name.is_empty()
            && let Some(why) = ferrum_platform::winpath::invalid_file_name(name)
        {
            return Some(why.to_string());
        }
    }
    None
}

fn common_checks(p: &Path) -> Result<(), String> {
    if !p.is_absolute() {
        return Err(format!("'{}' is not an absolute path", crate::pathfmt::escape(&p.to_string_lossy())));
    }
    if let Some(why) = path_text_refusal(&p.to_string_lossy(), cfg!(windows)) {
        return Err(format!("'{}' cannot be used: {why}", crate::pathfmt::escape(&p.to_string_lossy())));
    }
    if let Some(why) = ferrum_platform::paths::io_refusal(p) {
        return Err(format!("'{}' cannot be used: {why}", crate::pathfmt::escape(&p.to_string_lossy())));
    }
    Ok(())
}

pub fn validate_folder(p: &Path) -> Result<PathBuf, String> {
    common_checks(p)?;
    match std::fs::metadata(p) {
        Ok(m) if m.is_dir() => Ok(p.to_path_buf()),
        Ok(_) => Err(format!("'{}' is not a folder", crate::pathfmt::escape(&p.to_string_lossy()))),
        Err(e) => Err(format!("'{}': {e}", crate::pathfmt::escape(&p.to_string_lossy()))),
    }
}

pub fn validate_open_file(p: &Path) -> Result<PathBuf, String> {
    common_checks(p)?;
    match std::fs::metadata(p) {
        Ok(m) if m.is_file() => Ok(p.to_path_buf()),
        Ok(m) if m.is_dir() => Err(format!("'{}' is a folder; use File > Open Folder", crate::pathfmt::escape(&p.to_string_lossy()))),
        Ok(m) => Err(format!(
            "'{}' cannot be opened: it is a {}, not a regular file",
            crate::pathfmt::escape(&p.to_string_lossy()),
            ferrum_workspace::safe_read::kind_name(m.file_type())
        )),
        Err(e) => Err(format!("'{}': {e}", crate::pathfmt::escape(&p.to_string_lossy()))),
    }
}

pub fn validate_save_target(p: &Path) -> Result<PathBuf, String> {
    common_checks(p)?;
    let shown = crate::pathfmt::escape(&p.to_string_lossy());
    if p.file_name().is_none() {
        return Err(format!("'{shown}' has no file name"));
    }
    if !p.parent().is_some_and(Path::is_dir) {
        return Err(format!("the folder of '{shown}' does not exist"));
    }
    match std::fs::metadata(p) {
        Ok(m) if m.is_file() => Ok(p.to_path_buf()),
        Ok(m) if m.is_dir() => Err(format!("'{shown}' is a folder")),
        Ok(m) => Err(format!("'{shown}' cannot be written: it is a {}, not a regular file", ferrum_workspace::safe_read::kind_name(m.file_type()))),
        Err(_) => Ok(p.to_path_buf()),
    }
}

// ------------------------------------------------------------------ entry points

fn home() -> Option<PathBuf> {
    dirs::home_dir()
}

fn default_start(wb: &Workbench, doc: Option<DocId>) -> Option<PathBuf> {
    let file = doc.and_then(|d| wb.docs.get(d)).filter(|d| !d.is_virtual()).and_then(|d| d.path().map(Path::to_path_buf)).or_else(|| {
        wb.active_doc_view().and_then(|(d, _)| (!d.is_virtual()).then(|| d.path().map(Path::to_path_buf)).flatten())
    });
    let ws = wb.workspace.as_ref().and_then(|w| w.local_root());
    start_dir(file.as_deref(), ws.as_deref(), wb.store.state.last_dialog_dir.as_deref(), home().as_deref(), &|p| p.is_dir())
}

/// The dialog browses the window's remote host (everything on a remote host but the Save
/// As of a LOCAL file document and Import Keys: keys never go to a remote host).
pub(crate) fn remote_dialog(wb: &Workbench, purpose: Purpose) -> bool {
    wb.host.is_remote()
        && match purpose {
            Purpose::SaveAs(d) => !wb.docs.get(d).is_some_and(|d| d.path().is_some()),
            p => !p.local_only(),
        }
}

pub(crate) fn suggested_name(wb: &Workbench, doc: DocId) -> String {
    match wb.docs.get(doc) {
        Some(d) if d.is_remote() => d.title(),
        Some(d) => match d.path().and_then(Path::file_name) {
            Some(n) => n.to_string_lossy().into_owned(),
            None => format!("{}.txt", d.title()),
        },
        None => String::new(),
    }
}

fn parent_of(cx: &Cx) -> ParentWindow {
    match cx.native_window() {
        Some(ferrum_gfx::NativeWindow::Win32 { hwnd }) => ParentWindow::Win32(hwnd),
        Some(ferrum_gfx::NativeWindow::X11 { window }) => ParentWindow::X11(window),
        _ => ParentWindow::None,
    }
}

/// File > Open Folder... (also the welcome page and the Explorer's empty state).
pub fn open_folder(wb: &mut Workbench, cx: &mut Cx) {
    start(wb, cx, Purpose::OpenFolder);
}

/// File > Open File...
pub fn open_file(wb: &mut Workbench, cx: &mut Cx) {
    start(wb, cx, Purpose::OpenFile);
}

/// Install Components from File... / from Folder... (a local dialog even in a remote window).
pub fn install_component(wb: &mut Workbench, cx: &mut Cx, folder: bool) {
    start(wb, cx, if folder { Purpose::InstallComponentFolder } else { Purpose::InstallComponent });
}

/// Vault: the key file of an import (its answer goes to `vault::import::file_chosen`).
pub fn import_keys(wb: &mut Workbench, cx: &mut Cx) {
    start(wb, cx, Purpose::ImportKeys);
}

/// Vault: a template's OpenAPI document (its answer goes to `vault::forms::file_chosen`).
pub fn openapi_document(wb: &mut Workbench, cx: &mut Cx) {
    start(wb, cx, Purpose::OpenApiDocument);
}

/// Save As (and the first save of an untitled document).
pub fn save_as(wb: &mut Workbench, cx: &mut Cx, doc: DocId) {
    start(wb, cx, Purpose::SaveAs(doc));
}

fn start(wb: &mut Workbench, cx: &mut Cx, purpose: Purpose) {
    let doc = match purpose {
        Purpose::SaveAs(d) => Some(d),
        _ => None,
    };
    let start = default_start(wb, doc);
    if wb.dialogs.is_open() {
        // One system dialog per window: ignore (and bring it to the front where possible).
        let _ = wb.dialogs.service.request(DialogRequest::default());
        log::info!("{} ignored: a file dialog is already open", purpose.name());
        if let Purpose::SaveAs(d) = purpose {
            wb.save_cancelled(d);
        }
        return;
    }
    // A remote (WSL) host: the system dialog cannot browse the distro's Linux paths
    // reliably; the built-in dialog lists them through the server. Save As of a local file
    // document (dropped into a remote window) stays local.
    let remote = remote_dialog(wb, purpose);
    if remote || wb.settings.get_bool("files.simpleDialog.enable") {
        simple::open(wb, cx, purpose, start.as_deref());
        return;
    }
    let (kind, title) = match purpose {
        Purpose::OpenFolder => (DialogKind::OpenFolder, "Open Folder"),
        Purpose::OpenFile => (DialogKind::OpenFile { multiple: true }, "Open File"),
        Purpose::AttachChat => (DialogKind::OpenFile { multiple: true }, "Attach files to the chat"),
        Purpose::SaveAs(d) => (DialogKind::SaveFile { suggested_name: suggested_name(wb, d) }, "Save As"),
        Purpose::InstallComponent => (DialogKind::OpenFile { multiple: false }, "Install Components from File"),
        Purpose::InstallComponentFolder => (DialogKind::OpenFolder, "Install Components from Folder"),
        Purpose::OpenApiDocument => (DialogKind::OpenFile { multiple: false }, "Attach OpenAPI Document"),
        Purpose::ImportKeys => (DialogKind::OpenFile { multiple: false }, "Import Keys"),
    };
    let req = DialogRequest {
        kind,
        title: title.into(),
        start_dir: start.clone(),
        filters: Vec::new(),
        parent: parent_of(cx),
        forbidden_roots: wb.workspace.as_ref().and_then(|w| w.local_root()).map(|r| vec![r]).unwrap_or_default(),
        wsl_windows_picker: wb.settings.get_bool("ferrum.dialogs.wslWindowsPicker"),
    };
    match wb.dialogs.service.request(req) {
        Ok(id) => {
            wb.dialogs.pending = Some((id, purpose));
            wb.status.set(
                StatusItem::new(STATUS_ID, "Waiting for the file dialog")
                    .left(40)
                    .icon(crate::icons::Icon::Files)
                    .command("workbench.action.files.cancelDialog")
                    .tooltip("A system file dialog is open. Click to close it."),
            );
            cx.request_redraw();
        }
        Err(RequestError::Busy) => {}
        Err(RequestError::Spawn(e)) => {
            log::warn!("cannot start the file dialog thread: {e}");
            wb.dialogs.fallbacks += 1;
            simple::open(wb, cx, purpose, start.as_deref());
        }
    }
}

/// Close the open system dialog (status item click, quit). Its purpose is cancelled now.
pub fn cancel_open(wb: &mut Workbench) {
    if !wb.dialogs.is_open() {
        return;
    }
    wb.dialogs.service.cancel();
    let p = wb.dialogs.pending.take().map(|(_, p)| p);
    wb.status.remove(STATUS_ID);
    if let Some(Purpose::SaveAs(d)) = p {
        wb.save_cancelled(d);
    }
    if p == Some(Purpose::OpenApiDocument) {
        crate::vault::forms::file_cancelled(wb);
    }
    wb.dialogs.last = json!({ "purpose": p.map(|p| p.name()), "result": "cancelled", "by": "app" });
}

/// Drain finished dialogs (from `on_wake`). True when something visible changed.
pub fn on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let mut changed = false;
    while let Some(r) = wb.dialogs.service.poll() {
        changed = true;
        let purpose = match wb.dialogs.pending {
            Some((id, p)) if id == r.id => {
                wb.dialogs.pending = None;
                p
            }
            // An answer of a dialog we cancelled / forgot.
            _ => continue,
        };
        wb.status.remove(STATUS_ID);
        route(wb, cx, purpose, r.answer);
    }
    if changed && !wb.dialogs.is_open() && wb.modal.is_none() {
        // Our dialogs that waited behind the system dialog show now.
        wb.advance_modal_queue(cx);
    }
    changed
}

fn route(wb: &mut Workbench, cx: &mut Cx, purpose: Purpose, a: BackendAnswer) {
    let res = match &a.result {
        // the path of a key file is not kept, also not here
        DialogResult::Picked(p) if purpose == Purpose::ImportKeys => json!({ "picked": p.len() }),
        DialogResult::Picked(p) => json!({ "picked": p.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>() }),
        DialogResult::Cancelled => json!("cancelled"),
        DialogResult::Unavailable(w) => json!({ "unavailable": w }),
    };
    wb.dialogs.last = json!({ "purpose": purpose.name(), "result": res, "backend": a.backend, "overwriteConfirmed": a.overwrite_confirmed });
    match a.result {
        DialogResult::Cancelled => {
            if let Purpose::SaveAs(d) = purpose {
                wb.save_cancelled(d);
            }
            if purpose == Purpose::OpenApiDocument {
                crate::vault::forms::file_cancelled(wb);
            }
        }
        DialogResult::Unavailable(why) => {
            log::info!("system file dialog unavailable ({}): {why}; using the built-in dialog", a.backend);
            wb.dialogs.fallbacks += 1;
            let doc = match purpose {
                Purpose::SaveAs(d) => Some(d),
                _ => None,
            };
            if doc.is_some_and(|d| wb.docs.get(d).is_none()) {
                return;
            }
            if purpose == Purpose::AttachChat {
                // the in-app list of the chat
                crate::agent::chat::attach_file(wb, cx);
                return;
            }
            let start = default_start(wb, doc);
            simple::open(wb, cx, purpose, start.as_deref());
        }
        DialogResult::Picked(paths) => {
            // the folder of a key file is not remembered
            if let Some(first) = paths.first().filter(|_| !matches!(purpose, Purpose::ImportKeys | Purpose::OpenApiDocument | Purpose::AttachChat)) {
                let dir = if purpose.is_folder() { Some(first.as_path()) } else { first.parent() };
                if let Some(d) = dir.filter(|d| d.is_dir()) {
                    wb.store.state.last_dialog_dir = Some(d.to_path_buf());
                }
            }
            accept_paths(wb, cx, purpose, paths, a.overwrite_confirmed);
        }
    }
}

/// Act on picked paths (system dialog or simple dialog).
pub fn accept_paths(wb: &mut Workbench, cx: &mut Cx, purpose: Purpose, paths: Vec<PathBuf>, overwrite_confirmed: bool) {
    match purpose {
        Purpose::OpenFolder => {
            let Some(p) = paths.into_iter().next() else { return };
            match validate_folder(&p) {
                Ok(p) => wb.request_open_folder(cx, &p, true),
                Err(e) => wb.notify(Level::Error, &e),
            }
        }
        Purpose::OpenFile => {
            for p in paths.into_iter().take(64) {
                match validate_open_file(&p) {
                    Ok(p) => {
                        wb.open_file(cx, &p, OpenOptions::default());
                    }
                    Err(e) => wb.notify(Level::Error, &e),
                }
            }
        }
        Purpose::AttachChat => attach_chosen(wb, paths),
        Purpose::InstallComponent | Purpose::InstallComponentFolder => {
            // Nothing is looked at here: the install thread checks what was picked.
            let Some(p) = paths.into_iter().next() else { return };
            crate::components::install_from(wb, p, purpose.is_folder());
        }
        Purpose::SaveAs(doc) => {
            if wb.docs.get(doc).is_none() {
                return;
            }
            let Some(p) = paths.into_iter().next() else {
                wb.save_cancelled(doc);
                return;
            };
            match validate_save_target(&p) {
                Ok(p) => wb.save_as_to_confirmed(cx, doc, p, overwrite_confirmed),
                Err(e) => {
                    wb.notify(Level::Error, &e);
                    wb.save_cancelled(doc);
                }
            }
        }
        Purpose::OpenApiDocument => {
            // read by the vault service on a worker (no file IO here); never opened
            if let Some(p) = paths.into_iter().next() {
                crate::vault::forms::file_chosen(wb, cx, p);
            }
        }
        Purpose::ImportKeys => {
            // checked and read once by the vault service (no file IO here; its answers
            // name no path); never opened, never a recent file
            if let Some(p) = paths.into_iter().next() {
                crate::vault::import::file_chosen(wb, cx, p);
            }
        }
    }
    cx.request_redraw();
}

// ------------------------------------------------------------------ the chat's plus icon

/// The system's file dialog for the chat's plus icon: several files, starting in the project
/// folder. False: not available here (the caller opens the chat's own list): an SSH or
/// container window (no path of this computer exists), the built-in dialog chosen in
/// the settings, a folder this computer cannot name, or no dialog thread.
/// A WSL window opens at the distribution's `\\wsl.localhost\<distro>\...` path.
pub fn attach_chat(wb: &mut Workbench, cx: &mut Cx) -> bool {
    if wb.settings.get_bool("files.simpleDialog.enable") {
        return false;
    }
    let start = if wb.host.is_remote() {
        let Some(start) = wsl_start(wb) else { return false };
        Some(start)
    } else {
        wb.workspace.as_ref().and_then(|w| w.local_root()).filter(|r| r.is_dir()).or_else(|| default_start(wb, None))
    };
    if wb.dialogs.is_open() {
        // one system dialog per window: the open one is brought forward
        let _ = wb.dialogs.service.request(DialogRequest::default());
        return true;
    }
    let req = DialogRequest {
        kind: DialogKind::OpenFile { multiple: true },
        title: "Attach files to the chat".into(),
        start_dir: start,
        filters: Vec::new(),
        parent: parent_of(cx),
        forbidden_roots: Vec::new(),
        wsl_windows_picker: wb.settings.get_bool("ferrum.dialogs.wslWindowsPicker"),
    };
    match wb.dialogs.service.request(req) {
        Ok(id) => {
            wb.dialogs.pending = Some((id, Purpose::AttachChat));
            wb.status.set(
                StatusItem::new(STATUS_ID, "Waiting for the file dialog")
                    .left(40)
                    .icon(crate::icons::Icon::Files)
                    .command("workbench.action.files.cancelDialog")
                    .tooltip("A system file dialog is open. Click to close it."),
            );
            cx.request_redraw();
            true
        }
        Err(RequestError::Busy) => true,
        Err(RequestError::Spawn(e)) => {
            log::warn!("cannot start the file dialog thread: {e}");
            wb.dialogs.fallbacks += 1;
            false
        }
    }
}

/// A WSL window's project folder as the Windows path the system dialog starts in.
fn wsl_start(wb: &Workbench) -> Option<PathBuf> {
    let r = wb.host.remote()?;
    if !matches!(r.authority, crate::host::Authority::Wsl(_) | crate::host::Authority::Test(_)) || r.distro.is_empty() {
        return None;
    }
    let root = crate::agent::hostfs::root(wb).and_then(|p| crate::agent::remote::to_remote(&p))?;
    let auto = r.env.as_ref().map(|e| e.automount_root.clone()).filter(|a| !a.is_empty()).unwrap_or_else(|| "/mnt/".into());
    ferrum_remote_proto::path::wsl_to_windows(&root, &r.distro, &auto).map(PathBuf::from)
}

/// What the chat's dialog chose, in the chat: each file is attached as one chosen from the
/// list is (the drop rules). In a WSL window a Windows path becomes the distribution's Linux
/// path (`ferrum_remote_proto::path`); one that is not in that distribution is refused.
fn attach_chosen(wb: &mut Workbench, paths: Vec<PathBuf>) {
    let sel = wb.agent.selected.clone();
    let remote = wb.host.remote().map(|r| (r.distro.clone(), r.env.as_ref().map(|e| e.automount_root.clone()).filter(|a| !a.is_empty()).unwrap_or_else(|| "/mnt/".into()), r.label()));
    let mut mapped = Vec::new();
    for p in paths.into_iter().take(64) {
        let Some((distro, auto, label)) = remote.as_ref() else {
            mapped.push(p);
            continue;
        };
        match ferrum_remote_proto::path::windows_to_wsl(&p.to_string_lossy(), distro, auto) {
            Some(l) => mapped.push(crate::agent::remote::from_remote(&l)),
            None => {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.to_string_lossy().into_owned());
                crate::agent::push_extra(wb, &sel, crate::agent::Extra::Notice(format!("{name} was not attached: it is not a file of {label}.")));
            }
        }
    }
    crate::workbench::views::with_aux_of::<crate::agent::chat::ChatView, _>(wb, crate::agent::VIEW_ID, |v, wb| v.attach_paths(wb, &mapped));
}

/// Register the dialog commands.
pub fn register(wb: &mut Workbench) {
    wb.commands.register(
        crate::commands::Command::new("workbench.action.files.cancelDialog", "Close the Open File Dialog", |wb, cx, _| {
            cancel_open(wb);
            cx.request_redraw();
        })
        .hidden(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_directory_rules() {
        // Absolute on this platform (`/ws` has no drive on Windows, so it is not absolute there).
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let a = |s: &str| PathBuf::from(root).join(s);
        let (ws, src, last, home) = (a("ws"), a("ws/src"), a("last"), a("home/me"));
        let dirs = [ws.clone(), src.clone(), last.clone(), home.clone()];
        let is_dir = |p: &Path| dirs.iter().any(|d| d == p);
        let file = a("ws/src/main.rs");
        let f = Some(file.as_path());
        let (w, l, h) = (Some(ws.as_path()), Some(last.as_path()), Some(home.as_path()));
        assert_eq!(start_dir(f, w, l, h, &is_dir).unwrap(), src, "active file's folder first");
        assert_eq!(start_dir(None, w, l, h, &is_dir).unwrap(), ws);
        assert_eq!(start_dir(None, None, l, h, &is_dir).unwrap(), last);
        assert_eq!(start_dir(None, None, None, h, &is_dir).unwrap(), home);
        let (gone, deleted) = (a("gone/x.rs"), a("deleted"));
        assert_eq!(start_dir(Some(gone.as_path()), None, Some(deleted.as_path()), h, &is_dir).unwrap(), home, "missing folders are skipped");
        assert_eq!(start_dir(Some(Path::new("rel.rs")), None, None, None, &|_| true), None, "relative paths are never a start folder");
        if cfg!(windows) {
            assert_eq!(start_dir(None, Some(Path::new("/ws")), None, None, &|_| true), None, "drive-relative is not absolute");
        }
        assert_eq!(start_dir(None, None, None, None, &is_dir), None);
    }

    #[test]
    fn save_as_double_confirmation_matrix() {
        use SaveAsConfirm::*;
        // (exists, open elsewhere, open dirty, native confirmed) -> our question
        let cases = [
            ((false, false, false, false), None),
            ((false, false, false, true), None),
            ((true, false, false, false), Overwrite),
            ((true, false, false, true), None),
            ((true, true, false, false), OpenElsewhere),
            ((true, true, false, true), None),
            ((false, true, false, false), OpenElsewhere),
            ((false, true, false, true), OpenElsewhere),
            ((true, true, true, false), DirtyOpen),
            ((true, true, true, true), DirtyOpen),
            ((false, true, true, true), DirtyOpen),
            ((false, true, true, false), DirtyOpen),
        ];
        for ((e, o, d, n), want) in cases {
            assert_eq!(save_as_confirmation(e, o, d, n), want, "exists {e} open {o} dirty {d} native {n}");
        }
    }

    #[test]
    fn picked_path_text_rules() {
        assert!(path_text_refusal("/a/b\nc", false).is_some());
        assert!(path_text_refusal("/a/\u{1b}[2J", false).is_some());
        assert!(path_text_refusal("/a/CON", false).is_none(), "CON is a name on Linux");
        for bad in [r"C:\x\CON", r"C:\x\nul.txt", r"\\.\pipe\x", r"C:\x\file.txt:stream", r"C:\x\COM1", r"\\?\GLOBALROOT\Device\x", r"C:\x\a?b", r"C:\x\trailing."] {
            assert!(path_text_refusal(bad, true).is_some(), "{bad}");
        }
        assert!(path_text_refusal(r"C:\Users\me\proj", true).is_none());
        assert!(path_text_refusal(r"\\server\share\x.txt", true).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn validation_refuses_special_files() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("f.txt");
        std::fs::write(&f, "x").unwrap();
        let fifo = d.path().join("fifo");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        assert!(validate_folder(d.path()).is_ok());
        assert!(validate_folder(&f).is_err());
        assert!(validate_open_file(&f).is_ok());
        assert!(validate_open_file(d.path()).is_err());
        assert!(validate_open_file(&fifo).is_err());
        assert!(validate_open_file(Path::new("relative.txt")).is_err());
        assert!(validate_save_target(&f).is_ok());
        assert!(validate_save_target(&d.path().join("new.txt")).is_ok());
        assert!(validate_save_target(&fifo).is_err());
        assert!(validate_save_target(d.path()).is_err());
        assert!(validate_save_target(&d.path().join("missing/new.txt")).is_err());
        assert!(validate_open_file(Path::new("/dev/null")).is_err(), "devices are refused");
    }
}

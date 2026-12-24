//! The built-in ("simple") file dialog: the quick-input path prompt with a live listing.
//!
//! Used when `files.simpleDialog.enable` is true and whenever the system dialog is
//! unavailable. Behaviour (VS Code's simple dialog):
//! * the folder part of the typed text is listed as you type (on a worker thread, capped at
//!   `LIST_CAP` entries; FIFOs / devices are never opened and are left out), folders first
//!   and shown with a trailing separator;
//! * Tab or Right (at the end of the text) completes the highlighted entry; `..` and `~`
//!   work; hidden entries show only when the typed segment starts with a dot;
//! * Open Folder: the first row is the button "Open this folder" (Enter or a click on it picks the typed
//!   folder), Enter on a listed folder picks that folder, a click on one goes into it; Open File / Save As: Enter on a folder
//!   descends into it, on a file picks it (Save As picks the typed name unless you moved
//!   the selection onto a listed file);
//! * Windows: drive letters (`C:` completes to `C:\`), an empty text lists the drives,
//!   UNC roots `\\server\share\` (all path rules are `ferrum_platform::dialog::simple`).
//! * On a remote (WSL) host Open Folder / Open File list the distro's folders through the
//!   server ([`RemoteLister`]: one `ListDir` per typed folder) with Linux path rules; the
//!   answer opens the folder / file on that host. Nothing local is listed or stat'ed.

use super::Purpose;
use crate::icons::Icon;
use crate::quick_input::{QuickInput, QuickItem, QuickMode};
use crate::workbench::{Waker, Workbench};
use ferrum_gfx::Cx;
use ferrum_platform::dialog::simple::{self as sp, Listing, PathStyle};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

const SELECT_ID: &str = "\u{0}select";
/// The name of the row that opens the folder shown in the box.
pub const SELECT_LABEL: &str = "Open this folder";
const UP_ID: &str = "\u{0}up";

/// Background lister: the newest requested folder wins; the thread ends with the dialog.
struct Lister {
    tx: mpsc::Sender<String>,
    rx: mpsc::Receiver<(String, Listing)>,
}

impl Lister {
    fn new(waker: Waker, style: PathStyle) -> Lister {
        let (tx, req_rx) = mpsc::channel::<String>();
        let (res_tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new().name("ferrum-simple-dialog".into()).spawn(move || {
            while let Ok(mut dir) = req_rx.recv() {
                while let Ok(newer) = req_rx.try_recv() {
                    dir = newer;
                }
                let l = if dir.is_empty() && style == PathStyle::Windows {
                    Listing {
                        entries: sp::drive_roots()
                            .into_iter()
                            .map(|p| sp::Entry { name: p.to_string_lossy().trim_end_matches('\\').to_string(), is_dir: true, hidden: false })
                            .collect(),
                        ..Default::default()
                    }
                } else {
                    sp::list_dir(Path::new(&dir), sp::LIST_CAP)
                };
                if res_tx.send((dir, l)).is_err() {
                    break;
                }
                waker();
            }
        });
        if let Err(e) = spawned {
            log::warn!("simple dialog lister: {e}");
        }
        Lister { tx, rx }
    }
}

/// Listing source of a dialog on a remote host: the typed folder through the server.
struct RemoteLister {
    conn: ferrum_remote::Connection,
    waker: Waker,
    /// The folder being listed and its (one-level) tree.
    tree: Option<(String, ferrum_remote::RemoteFileTree)>,
}

impl RemoteLister {
    fn want(&mut self, dir: &str) {
        let t = dir.trim_end_matches('/');
        let Ok(rp) = ferrum_remote::RemotePath::parse(if t.is_empty() { "/" } else { t }) else { return };
        let cfg = ferrum_workspace::tree::FileTreeConfig { exclude_globs: Vec::new(), use_trash: true };
        self.tree = Some((dir.to_string(), ferrum_remote::RemoteFileTree::new(&self.conn, rp, cfg, self.waker.clone())));
    }

    /// The finished listing, once.
    fn poll(&mut self) -> Option<(String, Listing)> {
        let (dir, t) = self.tree.as_mut()?;
        t.poll();
        if t.is_loading() {
            return None;
        }
        let mut entries: Vec<sp::Entry> = t
            .visible_rows()
            .iter()
            .filter(|r| r.depth == 0 && r.more == 0)
            .map(|r| {
                let e = t.entry(r.entry_id);
                sp::Entry { name: e.name.clone(), is_dir: e.is_dir, hidden: e.hidden }
            })
            .collect();
        entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        let truncated = t.visible_rows().iter().any(|r| r.more > 0);
        let error = t.dead();
        let out = (dir.clone(), Listing { entries, truncated, error, ..Default::default() });
        self.tree = None;
        Some(out)
    }
}

/// State of an open simple dialog (lives in `QuickMode::Path`).
pub struct PathDialog {
    pub purpose: Purpose,
    pub style: PathStyle,
    lister: Lister,
    /// The listed folder (normalised) and its listing.
    pub listing: Option<(String, Listing)>,
    requested: Option<String>,
    /// The user moved the selection since the text last changed.
    pub moved: bool,
    home: Option<String>,
    /// Set on a remote host: listings come from the server.
    remote: Option<RemoteLister>,
}

impl PathDialog {
    fn want(&mut self, dir: &str) {
        if self.requested.as_deref() != Some(dir) {
            self.requested = Some(dir.to_string());
            match self.remote.as_mut() {
                Some(r) => r.want(dir),
                None => {
                    let _ = self.lister.tx.send(dir.to_string());
                }
            }
        }
    }

    pub fn is_remote(&self) -> bool {
        self.remote.is_some()
    }

    /// (typed folder part, segment, normalised folder) of `text`.
    pub fn parts(&self, text: &str) -> (String, String, Option<String>) {
        let expanded = sp::expand_tilde(text, self.home.as_deref(), self.style);
        let (dir, seg) = sp::split(&expanded, self.style);
        let norm = if dir.is_empty() && expanded.is_empty() && self.style == PathStyle::Windows { Some(String::new()) } else { sp::normalize_dir(dir, self.style) };
        let (tdir, _) = sp::split(text, self.style);
        (tdir.to_string(), seg.to_string(), norm)
    }

    /// The full path the typed text names (folder normalised + segment).
    pub fn typed_path(&self, text: &str) -> Option<PathBuf> {
        let (_, seg, norm) = self.parts(text);
        let n = norm.filter(|n| !n.is_empty())?;
        Some(PathBuf::from(format!("{n}{seg}")))
    }
}

/// Open the simple dialog for `purpose`, starting in `start`.
pub fn open(wb: &mut Workbench, cx: &mut Cx, purpose: Purpose, start: Option<&Path>) {
    // A remote host: Linux rules, the distro user's home, listings through the server
    // (also Save As of a remote / untitled document: into the distro).
    if super::remote_dialog(wb, purpose) {
        open_remote(wb, cx, purpose);
        return;
    }
    let style = PathStyle::native();
    let sep = style.sep();
    let mut initial = start.map(|p| {
        let s = p.to_string_lossy().into_owned();
        if s.ends_with(sep) { s } else { format!("{s}{sep}") }
    });
    let mut select = None;
    if let Purpose::SaveAs(doc) = purpose {
        let name = super::suggested_name(wb, doc);
        let base = initial.take().unwrap_or_default();
        let stem_end = name.rfind('.').filter(|&i| i > 0).unwrap_or(name.len());
        select = Some(base.len()..base.len() + stem_end);
        initial = Some(format!("{base}{name}"));
    }
    let home = dirs::home_dir().map(|h| h.to_string_lossy().into_owned());
    let dialog = PathDialog { purpose, style, lister: Lister::new(wb.waker.clone(), style), listing: None, requested: None, moved: false, home, remote: None };
    let mut q = QuickInput::new(QuickMode::Path(Box::new(dialog)), "", initial.as_deref().unwrap_or(""));
    q.title = match purpose {
        Purpose::OpenFolder => "Open Folder".into(),
        Purpose::OpenFile | Purpose::AttachChat => "Open File".into(),
        Purpose::SaveAs(_) => "Save As".into(),
        Purpose::InstallComponent => "Install Components from File".into(),
        Purpose::InstallComponentFolder => "Install Components from Folder".into(),
        Purpose::OpenApiDocument => "Attach OpenAPI Document".into(),
        Purpose::ImportKeys => "Import Keys".into(),
    };
    if let Some(r) = select {
        q.input.set_selection(r.start, r.end);
    }
    if let Purpose::SaveAs(doc) = purpose {
        q.hooks.on_cancel = Some(std::rc::Rc::new(move |wb: &mut Workbench| wb.save_cancelled(doc)));
    }
    crate::quick_input::show(wb, q);
    crate::quick_input::refresh(wb);
    cx.request_redraw();
}

fn open_remote(wb: &mut Workbench, cx: &mut Cx, purpose: Purpose) {
    let Some(conn) = wb.host.conn().cloned() else {
        let why = wb.host.offline().unwrap_or_default();
        wb.notify(crate::notify::Level::Warning, &format!("Cannot browse the distribution: {why}"));
        return;
    };
    let home = wb.host.remote().and_then(|r| r.env.as_ref()).map(|e| e.home.display().into_owned());
    // Save As starts in the document's own folder.
    let doc_dir = match purpose {
        Purpose::SaveAs(d) => wb.docs.get(d).and_then(|d| d.remote.as_ref()).and_then(|r| r.parent()).map(|p| p.display().into_owned()),
        _ => None,
    };
    let start = doc_dir
        .or_else(|| wb.workspace.as_ref().and_then(|w| w.root.as_remote().map(|p| p.display().into_owned())))
        .or_else(|| home.clone())
        .unwrap_or_else(|| "/".into());
    let mut initial = if start.ends_with('/') { start } else { format!("{start}/") };
    let mut select = None;
    if let Purpose::SaveAs(doc) = purpose {
        let name = super::suggested_name(wb, doc);
        let stem_end = name.rfind('.').filter(|&i| i > 0).unwrap_or(name.len());
        select = Some(initial.len()..initial.len() + stem_end);
        initial = format!("{initial}{name}");
    }
    let style = PathStyle::Unix;
    let remote = Some(RemoteLister { conn, waker: wb.waker.clone(), tree: None });
    let dialog = PathDialog { purpose, style, lister: Lister::new(wb.waker.clone(), style), listing: None, requested: None, moved: false, home, remote };
    let mut q = QuickInput::new(QuickMode::Path(Box::new(dialog)), "", &initial);
    q.title = match purpose {
        Purpose::OpenFolder => format!("Open Folder ({})", wb.host.label()),
        Purpose::SaveAs(_) => format!("Save As ({})", wb.host.label()),
        _ => format!("Open File ({})", wb.host.label()),
    };
    if let Some(r) = select {
        q.input.set_selection(r.start, r.end);
    }
    if let Purpose::SaveAs(doc) = purpose {
        q.hooks.on_cancel = Some(std::rc::Rc::new(move |wb: &mut Workbench| wb.save_cancelled(doc)));
    }
    crate::quick_input::show(wb, q);
    crate::quick_input::refresh(wb);
    cx.request_redraw();
}

fn entry_item(tdir: &str, e: &sp::Entry, style: PathStyle) -> QuickItem {
    let sep = if e.is_dir { style.sep().to_string() } else { String::new() };
    QuickItem {
        label: format!("{}{sep}", e.name),
        id: format!("{}{}", if e.is_dir { 'd' } else { 'f' }, sp::complete(tdir, &e.name, e.is_dir, style)),
        icon: Some(if e.is_dir { Icon::ChevronRight } else { Icon::Files }),
        ..Default::default()
    }
}

/// Items and message for the current text (called by `quick_input::refresh`).
pub fn items(wb: &mut Workbench, text: &str) -> (Vec<QuickItem>, String) {
    let Some(q) = wb.quick.as_mut() else { return (Vec::new(), String::new()) };
    let QuickMode::Path(d) = &mut q.mode else { return (Vec::new(), String::new()) };
    let (tdir, seg, norm) = d.parts(text);
    let mut v = Vec::new();
    let Some(norm) = norm else {
        return (v, "Type an absolute path (Tab completes).".into());
    };
    d.want(&norm);
    let folder_mode = d.purpose.is_folder();
    if folder_mode {
        let target = d.typed_path(text).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| norm.clone());
        v.push(QuickItem { label: SELECT_LABEL.into(), description: target, id: SELECT_ID.into(), icon: Some(Icon::FolderOpen), button: true, ..Default::default() });
    }
    if !norm.is_empty() && sp::parent_dir(&norm, d.style).is_some() && (seg.is_empty() || "..".starts_with(seg.as_str())) {
        v.push(QuickItem { label: format!("..{}", d.style.sep()), id: UP_ID.into(), icon: Some(Icon::ChevronRight), ..Default::default() });
    }
    let mut msg = String::new();
    match &d.listing {
        Some((dir, l)) if *dir == norm => {
            for e in sp::filter(l, &seg, !folder_mode) {
                v.push(entry_item(&tdir, e, d.style));
            }
            if let Some(err) = &l.error {
                msg = format!("Cannot list this folder: {err}");
            } else if l.truncated {
                msg = format!("Showing the first {} entries of this folder.", l.entries.len());
            }
        }
        _ => msg = "Loading…".into(),
    }
    if msg.is_empty() {
        msg = match d.purpose {
            Purpose::OpenFolder | Purpose::InstallComponentFolder => "Click a folder to go into it. Open this folder (or Enter) opens the one shown.".into(),
            Purpose::OpenFile | Purpose::AttachChat | Purpose::InstallComponent => "Tab completes; Enter opens a file or enters a folder.".into(),
            Purpose::ImportKeys | Purpose::OpenApiDocument => "Tab completes; Enter selects the file or enters a folder.".into(),
            Purpose::SaveAs(_) => "Type a file name; Tab completes; Enter saves.".into(),
        };
    }
    (v, msg)
}

/// Highlight the first listed entry rather than `..` (Enter opens / enters it).
pub fn default_selection(q: &mut QuickInput) {
    if q.items.first().is_some_and(|i| i.id == UP_ID) && q.items.len() > 1 {
        q.selected = 1;
    }
}

/// Background listings (from `on_wake`). True when the open dialog's items changed.
pub fn poll(wb: &mut Workbench) -> bool {
    let Some(q) = wb.quick.as_mut() else { return false };
    let QuickMode::Path(d) = &mut q.mode else { return false };
    let mut got = false;
    if let Some(r) = d.remote.as_mut()
        && let Some((dir, l)) = r.poll()
        && d.requested.as_deref() == Some(dir.as_str())
    {
        d.listing = Some((dir, l));
        got = true;
    }
    while let Ok((dir, l)) = d.lister.rx.try_recv() {
        if d.requested.as_deref() == Some(dir.as_str()) {
            d.listing = Some((dir, l));
            got = true;
        }
    }
    if got {
        q.computed_for = None;
        crate::quick_input::refresh(wb);
    }
    got
}

/// The user moved the selection (arrows / hover-select).
pub fn moved(wb: &mut Workbench) {
    if let Some(q) = wb.quick.as_mut()
        && let QuickMode::Path(d) = &mut q.mode
    {
        d.moved = true;
    }
}

fn set_text(wb: &mut Workbench, t: &str) {
    if let Some(q) = wb.quick.as_mut() {
        q.input.set_text(t);
        if let QuickMode::Path(d) = &mut q.mode {
            d.moved = false;
        }
    }
    crate::quick_input::refresh(wb);
}

fn up_text(d: &PathDialog, text: &str) -> Option<String> {
    let (_, _, norm) = d.parts(text);
    sp::parent_dir(&norm?, d.style)
}

/// Tab / Right: complete the highlighted entry into the text.
pub fn complete(wb: &mut Workbench) {
    let Some(q) = wb.quick.as_ref() else { return };
    let QuickMode::Path(d) = &q.mode else { return };
    let Some(it) = q.selected_item() else { return };
    let text = q.text().to_string();
    let new = if it.id == UP_ID {
        up_text(d, &text)
    } else if it.id == SELECT_ID {
        None
    } else {
        it.id.get(1..).map(str::to_string)
    };
    if let Some(t) = new {
        set_text(wb, &t);
    }
}

fn set_message(wb: &mut Workbench, m: &str) {
    if let Some(q) = wb.quick.as_mut() {
        q.message = m.to_string();
    }
}

/// Enter. `q` was taken out of `wb.quick`; it is put back when the dialog stays open.
pub fn accept(wb: &mut Workbench, cx: &mut Cx, q: QuickInput) {
    let QuickMode::Path(d) = &q.mode else { return };
    let text = q.text().to_string();
    let item = q.selected_item().cloned();
    let purpose = d.purpose;
    let typed = d.typed_path(&text);
    let (_, seg, _) = d.parts(&text);
    let moved = d.moved;
    let up = up_text(d, &text);
    if d.is_remote() {
        accept_remote(wb, cx, q, item, typed, up);
        return;
    }
    // What to do: Some(path) = pick it; None + new text = stay open there.
    enum Next {
        Pick(PathBuf),
        Goto(String),
        Stay(&'static str),
    }
    // Installing a component picks a file or a folder like Open File and Open Folder do.
    let eff = match purpose {
        Purpose::InstallComponent => Purpose::OpenFile,
        Purpose::InstallComponentFolder => Purpose::OpenFolder,
        // an OpenAPI document is chosen like a key file (a local file, its folder not kept)
        Purpose::OpenApiDocument => Purpose::ImportKeys,
        p => p,
    };
    let next = match (&item, eff) {
        (Some(it), _) if it.id == UP_ID => up.map(Next::Goto).unwrap_or(Next::Stay("")),
        (Some(it), Purpose::OpenFolder) if it.id == SELECT_ID => match &typed {
            Some(p) if p.is_dir() => Next::Pick(p.clone()),
            _ => Next::Stay("That is not an existing folder."),
        },
        (Some(it), Purpose::OpenFolder) if it.id.starts_with('d') => Next::Pick(PathBuf::from(&it.id[1..])),
        (Some(it), Purpose::OpenFile | Purpose::ImportKeys) if it.id.starts_with('d') => Next::Goto(it.id[1..].to_string()),
        (Some(it), Purpose::OpenFile | Purpose::ImportKeys) if it.id.starts_with('f') => Next::Pick(PathBuf::from(&it.id[1..])),
        (Some(it), Purpose::SaveAs(_)) if it.id.starts_with('d') || it.id.starts_with('f') => {
            let is_dir = it.id.starts_with('d');
            let name = it.label.trim_end_matches(['/', '\\']);
            if moved || (is_dir && name.eq_ignore_ascii_case(&seg)) {
                if is_dir { Next::Goto(it.id[1..].to_string()) } else { Next::Pick(PathBuf::from(&it.id[1..])) }
            } else if !seg.is_empty() {
                // Save As saves under the typed name unless the selection was moved.
                Next::Pick(typed.clone().unwrap_or_default())
            } else {
                Next::Stay("Type a file name.")
            }
        }
        _ => match (&typed, eff) {
            (Some(p), Purpose::OpenFolder) if p.is_dir() => Next::Pick(p.clone()),
            (Some(p), Purpose::OpenFile | Purpose::ImportKeys) if p.is_file() => Next::Pick(p.clone()),
            (Some(p), Purpose::OpenFile | Purpose::ImportKeys) if p.is_dir() => Next::Goto(format!("{}{}", text, if text.ends_with(['/', '\\']) { "" } else { std::path::MAIN_SEPARATOR_STR })),
            (Some(p), Purpose::SaveAs(_)) if !seg.is_empty() && !p.is_dir() => Next::Pick(p.clone()),
            (Some(_), Purpose::SaveAs(_)) => Next::Stay("Type a file name."),
            (Some(_), Purpose::OpenFile | Purpose::AttachChat | Purpose::InstallComponent | Purpose::ImportKeys | Purpose::OpenApiDocument) => Next::Stay("That file does not exist."),
            (Some(_), Purpose::OpenFolder | Purpose::InstallComponentFolder) => Next::Stay("That is not an existing folder."),
            (None, _) => Next::Stay("Type an absolute path."),
        },
    };
    match next {
        Next::Pick(p) => {
            // The hook would report a cancel: this is an answer.
            let dir = if purpose.is_folder() { Some(p.as_path()) } else { p.parent() };
            // the folder of a key file is not remembered
            if let Some(dir) = dir.filter(|d| d.is_dir() && !matches!(purpose, Purpose::ImportKeys | Purpose::OpenApiDocument)) {
                wb.store.state.last_dialog_dir = Some(dir.to_path_buf());
            }
            drop(q);
            super::accept_paths(wb, cx, purpose, vec![p], false);
        }
        Next::Goto(t) => {
            wb.quick = Some(q);
            set_text(wb, &t);
        }
        Next::Stay(m) => {
            wb.quick = Some(q);
            if !m.is_empty() {
                set_message(wb, m);
            }
        }
    }
    cx.request_redraw();
}

/// Enter in a dialog on a remote host: whether a path is a folder comes from the listing
/// (the server checks again when the folder / file is opened); nothing local is touched.
fn accept_remote(wb: &mut Workbench, cx: &mut Cx, q: QuickInput, item: Option<QuickItem>, typed: Option<PathBuf>, up: Option<String>) {
    let QuickMode::Path(d) = &q.mode else { return };
    let purpose = d.purpose;
    if let Purpose::SaveAs(doc) = purpose {
        // The typed name (or a listed file the selection was moved onto); listed folders are
        // entered. Whether the target exists comes from the listing.
        let text = q.text().to_string();
        let (_, seg, _) = d.parts(&text);
        let listed_file = |name: &str| q.items.iter().any(|it| it.id.starts_with('f') && it.label == name);
        let target = match &item {
            Some(it) if it.id == UP_ID => None,
            Some(it) if it.id.starts_with('d') && (d.moved || it.label.trim_end_matches('/') == seg) => {
                let t = it.id[1..].to_string();
                wb.quick = Some(q);
                set_text(wb, &t);
                return;
            }
            Some(it) if it.id.starts_with('f') && d.moved => Some((it.id[1..].to_string(), true)),
            _ if !seg.is_empty() => typed.as_ref().map(|p| (p.to_string_lossy().into_owned(), listed_file(&seg))),
            _ => None,
        };
        let Some((t, exists)) = target else {
            wb.quick = Some(q);
            if let (Some(it), Some(u)) = (&item, up)
                && it.id == UP_ID
            {
                set_text(wb, &u);
            } else {
                set_message(wb, "Type a file name.");
            }
            return;
        };
        let Some(p) = ferrum_remote::RemotePath::parse(&t).ok().filter(|p| p.is_absolute()) else {
            wb.quick = Some(q);
            set_message(wb, "Type an absolute Linux path.");
            return;
        };
        // An answer, not a cancel.
        let mut q = q;
        q.hooks.on_cancel = None;
        drop(q);
        wb.save_as_to_remote(cx, doc, p, exists);
        cx.request_redraw();
        return;
    }
    let as_remote = |s: &str| {
        let t = s.trim_end_matches('/');
        ferrum_remote::RemotePath::parse(if t.is_empty() { "/" } else { t }).ok().filter(|p| p.is_absolute())
    };
    let pick: Option<ferrum_remote::RemotePath> = match &item {
        Some(it) if it.id == UP_ID => {
            wb.quick = Some(q);
            if let Some(t) = up {
                set_text(wb, &t);
            }
            return;
        }
        Some(it) if it.id == SELECT_ID => typed.as_ref().and_then(|p| as_remote(&p.to_string_lossy())),
        Some(it) if it.id.starts_with('d') && purpose == Purpose::OpenFile => {
            let t = it.id[1..].to_string();
            wb.quick = Some(q);
            set_text(wb, &t);
            return;
        }
        Some(it) if it.id.starts_with('d') || it.id.starts_with('f') => d.typed_path(&it.id[1..]).and_then(|p| as_remote(&p.to_string_lossy())),
        _ => typed.as_ref().and_then(|p| as_remote(&p.to_string_lossy())),
    };
    let Some(p) = pick else {
        wb.quick = Some(q);
        set_message(wb, "Type an absolute Linux path.");
        return;
    };
    drop(q);
    match purpose {
        Purpose::OpenFolder => {
            if let Some(a) = wb.host.remote().map(|r| r.reopen_authority()) {
                wb.switch_host(cx, crate::host::ui::HostTarget::Remote(a, Some(p)));
            }
        }
        // never reached (Import Keys always uses the local dialog); a key file is never opened
        Purpose::ImportKeys | Purpose::OpenApiDocument => {}
        _ => wb.open_host_file(cx, &crate::host::HostPath::Remote(p), crate::workbench::OpenOptions::default()),
    }
    cx.request_redraw();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dialog(style: PathStyle, purpose: Purpose) -> PathDialog {
        let w: Waker = std::sync::Arc::new(|| {});
        PathDialog { purpose, style, lister: Lister::new(w, style), listing: None, requested: None, moved: false, home: Some("/home/me".into()), remote: None }
    }

    #[test]
    fn typed_paths() {
        let d = dialog(PathStyle::Unix, Purpose::OpenFile);
        assert_eq!(d.typed_path("~/src/ma").unwrap(), PathBuf::from("/home/me/src/ma"));
        assert_eq!(d.typed_path("/a/b/../c/x").unwrap(), PathBuf::from("/a/c/x"));
        assert_eq!(d.typed_path("rel/x"), None);
        assert_eq!(d.parts("~/src/ma").0, "~/src/", "completions keep the typed spelling");
        let w = dialog(PathStyle::Windows, Purpose::OpenFolder);
        assert_eq!(w.typed_path(r"c:/Users\me").unwrap(), PathBuf::from(r"C:\Users\me"));
        assert_eq!(w.typed_path(r"\\srv\share\x").unwrap(), PathBuf::from(r"\\srv\share\x"));
        assert_eq!(w.parts("").2.as_deref(), Some(""), "empty text lists the drives");
        assert_eq!(w.parts("C:").2.as_deref(), Some(r"C:\"));
    }

    #[test]
    fn entries_complete_with_separators() {
        let e = sp::Entry { name: "src".into(), is_dir: true, hidden: false };
        let it = entry_item("~/proj/", &e, PathStyle::Unix);
        assert_eq!(it.label, "src/");
        assert_eq!(it.id, "d~/proj/src/");
        let f = sp::Entry { name: "a.rs".into(), is_dir: false, hidden: false };
        assert_eq!(entry_item(r"C:\x\", &f, PathStyle::Windows).id, r"fC:\x\a.rs");
        let drive = sp::Entry { name: "D:".into(), is_dir: true, hidden: false };
        assert_eq!(entry_item("", &drive, PathStyle::Windows).id, r"dD:\");
    }
}

//! Opening, closing, saving files; folders; split groups; session save / restore.
//!
//! **Save pipeline** — every save (Save, Save As, Save All, both autosave modes, the
//! close prompt's Save, quit's Save All) goes through [`Workbench::save_doc`]:
//! skip rules (autosave never touches lossy / read-only / conflicted / deleted documents
//! and never pops a dialog; Save All skips conflicted ones) → `will_save` hooks (format on
//! save with the bounded wait, then trim trailing whitespace / final newline, all through
//! `apply_edits`) → conflict check (manual saves ask Overwrite / Compare / Cancel) →
//! write on a worker → `Saved` event.
//!
//! **Lifecycle** — closing editors, switching folders (Open Folder, Open Recent, folder
//! drop, opening a directory) and quitting share one unsaved-changes flow; nothing closes
//! a dirty buffer unless the user chose Don't Save. Explorer / LSP / git moves and deletes
//! rebind open documents ([`Workbench::files_moved`], [`Workbench::files_deleted`]).

use super::{AfterCloseAll, AfterSave, ClosedEditor, Focus, Workbench, make_workspace};
use crate::docs::bus::{DocEvent, EditOrigin};
use crate::docs::{DocId, SaveFailure};
use crate::editor::{EditorView, ViewId};
use crate::modal::Modal;
use crate::notify::Level;
use crate::tabs::{EditorGroup, Tab};
use ferrum_gfx::Cx;
use ferrum_text::{Buffer, SaveOptions, Selection};
use ferrum_workspace::state::TabState;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How to open a file.
#[derive(Clone, Debug)]
pub struct OpenOptions {
    /// Open as a preview (italic) tab that the next preview replaces.
    pub preview: bool,
    /// 1-based (line, column) to reveal.
    pub goto: Option<(u32, u32)>,
    /// Move keyboard focus to the editor.
    pub focus: bool,
    /// Target group (default: active).
    pub group: Option<usize>,
    /// Scroll position to restore (session).
    pub scroll_top: Option<f32>,
}

impl Default for OpenOptions {
    fn default() -> Self {
        OpenOptions {
            preview: false,
            goto: None,
            focus: true,
            group: None,
            scroll_top: None,
        }
    }
}

/// Byte offset of 1-based (line, character column).
pub fn offset_for_line_col(b: &Buffer, line: u32, col: u32) -> usize {
    let row = line.saturating_sub(1).min(b.max_row());
    let ls = b.line_start(row);
    let le = b.line_end(row);
    if le - ls > 1 << 20 {
        return b.clip_offset(ls + col.saturating_sub(1) as usize).min(le);
    }
    let text = b.line(row);
    let mut off = ls + text.len();
    for (n, (i, _)) in text.char_indices().enumerate() {
        if n + 1 >= col.max(1) as usize {
            off = ls + i;
            break;
        }
    }
    b.clip_offset(off.min(le))
}

/// Why a document is saved: selects the prompts and skip rules of the pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveKind {
    /// Save (ctrl+s).
    Manual,
    /// Save As (always prompts for a path).
    SaveAs,
    /// File: Save All (skips conflicted documents).
    SaveAll,
    /// `files.autoSave` (silent: skips lossy, read-only, conflicted, deleted documents).
    AutoSave,
    /// The Save button of an unsaved-changes prompt (close editor / close all / folder switch / quit).
    ClosePrompt,
}

impl SaveKind {
    fn silent(self) -> bool {
        self == SaveKind::AutoSave
    }
}

/// A save waiting for its `will_save` hooks (format on save).
#[derive(Clone, Debug)]
pub struct SaveRequest {
    pub kind: SaveKind,
    pub opts: SaveOptions,
    /// Save As target.
    pub target: Option<PathBuf>,
    /// Save As target on the window's remote host.
    pub remote_target: Option<ferrum_remote::RemotePath>,
}

/// `file:line:col` -> (path, Some((line, col))).
pub fn parse_path_arg(s: &str) -> (PathBuf, Option<(u32, u32)>) {
    if Path::new(s).exists() {
        return (PathBuf::from(s), None);
    }
    let (p, pos) = crate::quick_input::split_line_suffix(s);
    (PathBuf::from(p), pos)
}

/// Longest the UI waits for shells and language servers to stop at exit.
pub const QUIT_BOUND: Duration = Duration::from_millis(500);

/// The close prompt's detail for a document restored from a previous session that the user
/// has not reviewed (exact text: tests and docs quote it).
pub fn restored_close_detail(title: &str, damaged: bool) -> String {
    let d = if damaged { " The recovery data was damaged: some of the last changes are missing." } else { "" };
    format!("'{title}' was restored from a previous session and is not yet reviewed.{d} Save writes the restored text over the file; Don't Save discards it.")
}

impl Workbench {
    pub(super) fn open_start_paths(&mut self, cx: &mut Cx) {
        // `--remote wsl+<distro> <path>` / `--folder-uri`: the window starts on that host.
        if let Some(r) = self.start.remote.clone() {
            self.switch_host_now(cx, crate::host::ui::HostTarget::Remote(r.authority, r.folder));
            return;
        }
        let args = self.start.paths.clone();
        let mut folder: Option<PathBuf> = None;
        let mut files: Vec<(PathBuf, Option<(u32, u32)>)> = Vec::new();
        for a in &args {
            let (p, pos) = parse_path_arg(a);
            if p.is_dir() {
                if folder.is_none() {
                    folder = Some(p);
                }
            } else {
                files.push((p, pos));
            }
        }
        if folder.is_none() && files.is_empty() && self.start.restore_last {
            folder = self.store.state.recent_folders.first().cloned().filter(|p| p.is_dir());
        }
        if let Some(f) = folder {
            self.open_folder_now(cx, &f, files.is_empty());
        }
        for (p, pos) in files {
            self.open_file(
                cx,
                &p,
                OpenOptions {
                    goto: pos,
                    ..Default::default()
                },
            );
        }
    }

    /// Open `root` as the workspace. Unsaved changes of the current workspace go through
    /// the same prompt as closing every editor (Open Folder, Open Recent, folder drop,
    /// opening a directory).
    pub fn open_folder(&mut self, cx: &mut Cx, root: &Path, restore: bool) {
        self.request_open_folder(cx, root, restore);
    }

    pub fn request_open_folder(&mut self, cx: &mut Cx, root: &Path, restore: bool) {
        if self.host.is_remote() {
            // A local folder in a remote window: back to the local host.
            self.switch_host(cx, crate::host::ui::HostTarget::Local(Some(root.to_path_buf())));
            return;
        }
        let root = crate::docs::normalize_path(root);
        if !root.is_dir() {
            self.notify(Level::Error, &format!("'{}' is not a folder", root.display()));
            return;
        }
        if self.workspace.is_none() {
            // Editors of a folder-less window stay open (nothing is lost).
            self.open_folder_now(cx, &root, restore);
            return;
        }
        self.close_all_then(cx, AfterCloseAll::OpenFolder(root, restore));
    }

    /// Replace the workspace. Only called once nothing unsaved would be lost.
    fn open_folder_now(&mut self, cx: &mut Cx, root: &Path, restore: bool) {
        // A folder inside a WSL distribution (`\\wsl$\<distro>\...`, `\\wsl.localhost\...`, a
        // drive mapped to one): offer (or, by the user's choice, do) a reopen in WSL — from
        // EVERY way a folder opens (command line, session restore, Open Folder / Recent,
        // drops). Not right after "Reopen Folder in Windows" (the user just asked for this).
        if !std::mem::take(&mut self.skip_wsl_prompt) && crate::host::ui::check_unc_open(self, cx, root) {
            return;
        }
        let root = crate::docs::normalize_path(root);
        if !root.is_dir() {
            self.notify(Level::Error, &format!("'{}' is not a folder", root.display()));
            return;
        }
        if self.workspace.is_some() {
            if self.docs.iter().any(|d| d.is_dirty()) {
                // Never force-close a dirty buffer: back to the prompt.
                self.close_all_then(cx, AfterCloseAll::OpenFolder(root, restore));
                return;
            }
            self.save_session();
            self.force_close_all(cx);
        }
        // Servers of the previous folder (or of loose files) never outlive a folder switch:
        // whatever the new folder allows is started again by the next reconcile.
        crate::lsp::stop_all(self, "folder switched");
        crate::agent::stop_all(self, "folder switched");
        // Dialogs about the previous folder (the trust prompt...) never apply to this one.
        self.drop_folder_modals(&crate::host::HostPath::Local(root.clone()));
        crate::trust::set_open_folder(Some(&root));
        let decision = crate::trust::decide_open_folder(&root);
        let trusted = decision == crate::trust::Decision::Trusted;
        self.trust = crate::trust::TrustState { root: Some(crate::host::HostPath::Local(root.clone())), trusted, decided: decision != crate::trust::Decision::Undecided };
        self.settings = crate::trust::load_settings(Some(&root), trusted);
        if let Some(w) = &self.watcher {
            self.settings.watch(w);
        }
        let ws = make_workspace(&root, &self.waker, self.watcher.as_ref(), &self.settings, trusted);
        self.workspace = Some(ws);
        self.store.state.add_recent_folder(&root);
        self.apply_settings(cx);
        self.load_ui_state_workspace();
        if restore {
            self.restore_session(cx);
        }
        let title = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.set_window_title(cx, Some(&title));
        log::info!("opened folder {} ({})", root.display(), if trusted { "trusted" } else { "restricted" });
        self.prompt_trust_if_undecided();
    }

    /// Set the window title (`proj [WSL: Ubuntu] - Ferrum`).
    pub fn set_window_title(&mut self, cx: &mut Cx, folder: Option<&str>) {
        let t = crate::host::ui::window_title(folder, &self.host);
        if t != self.window_title {
            self.window_title = t.clone();
        }
        cx.set_title(&t);
    }

    /// Switch the window to another host (through the unsaved-changes prompt): connect to a
    /// WSL distribution, reopen a folder there, or go back to the local host.
    pub fn switch_host(&mut self, cx: &mut Cx, target: crate::host::ui::HostTarget) {
        self.close_all_then(cx, AfterCloseAll::SwitchHost(target));
    }

    /// [`Workbench::switch_host`] once nothing unsaved would be lost.
    pub(crate) fn switch_host_now(&mut self, cx: &mut Cx, target: crate::host::ui::HostTarget) {
        use crate::host::ui::HostTarget;
        if self.docs.iter().any(|d| d.is_dirty()) {
            self.close_all_then(cx, AfterCloseAll::SwitchHost(target));
            return;
        }
        if self.workspace.is_some() {
            self.save_session();
        }
        self.force_close_all(cx);
        crate::lsp::stop_all(self, "host switched");
        crate::agent::stop_all(self, "host switched");
        // Shells of the old host never outlive the switch.
        for t in crate::terminal::take_terminals(self) {
            drop(t);
        }
        self.workspace = None;
        crate::host::shutdown(&mut self.host);
        self.docs.detach_remote("the window left the remote host");
        self.docs.remote_ident = None;
        self.toasts.dismiss_key(crate::host::ui::TOAST_DISCONNECTED);
        self.toasts.dismiss_key(crate::host::ui::TOAST_FAILED);
        self.toasts.dismiss_key(crate::host::ui::TOAST_MNT);
        self.trust = Default::default();
        crate::trust::set_open_folder(None);
        self.settings = crate::trust::load_settings(None, true);
        if let Some(w) = &self.watcher {
            self.settings.watch(w);
        }
        match target {
            HostTarget::Local(folder) => {
                self.host = crate::host::Host::Local;
                self.set_window_title(cx, None);
                self.apply_settings(cx);
                if let Some(f) = folder {
                    self.open_folder_now(cx, &f, true);
                }
            }
            HostTarget::Remote(authority, folder) => {
                let mut r = crate::host::RemoteHost::new(authority, folder);
                crate::host::start(&mut r, &self.waker, self.start.test_mode);
                self.host = crate::host::Host::Remote(Box::new(r));
                self.set_window_title(cx, None);
                self.apply_settings(cx);
            }
        }
        self.update_builtin_status();
        cx.request_redraw();
    }

    /// Open the REMOTE folder `root` (canonical, a directory: the server said so) as the
    /// workspace. Called by the connection manager once the folder facts are known, also
    /// after a reconnect (`reopen`: the same folder again, services made anew).
    pub(crate) fn open_remote_folder_now(&mut self, cx: &mut Cx, root: ferrum_remote::RemotePath, reopen: bool) {
        let Some(conn) = self.host.conn().cloned() else { return };
        let generation = self.host.generation();
        let host_root = crate::host::HostPath::Remote(root.clone());
        if !reopen {
            self.drop_folder_modals(&host_root);
        }
        crate::trust::set_open_folder(None);
        let decision = crate::trust::decide_remote_folder(self);
        let trusted = decision == crate::trust::Decision::Trusted;
        let was = self.trust.trusted;
        self.trust = crate::trust::TrustState { root: Some(host_root.clone()), trusted, decided: decision != crate::trust::Decision::Undecided };
        // The user layer is local; the workspace layer comes from the server (requested
        // below) and is restricted until the folder is trusted.
        let mut settings = crate::trust::load_settings(None, trusted);
        if reopen && let Some(m) = self.settings.workspace_layer_external().cloned() {
            settings.set_workspace_layer_external(m);
        }
        self.settings = settings;
        if let Some(w) = &self.watcher {
            self.settings.watch(w);
        }
        let ws = super::make_remote_workspace(&conn, generation, &root, &self.waker, &self.settings, trusted);
        self.workspace = Some(ws);
        // Restore the explorer after a reconnect (each folder once its parent is listed).
        let expanded = self.host.remote_mut().map(|r| std::mem::take(&mut r.restore_expanded)).unwrap_or_default();
        if let Some(ws) = self.workspace.as_mut() {
            ws.pending_expand = expanded.into_iter().map(crate::host::HostPath::Remote).collect();
        }
        if let Some(key) = self.host.remote().map(|r| r.key_of(&root)) {
            self.store.state.add_recent_remote_folder(&key);
            self.store.save_in_background();
        }
        crate::host::request_settings(self);
        self.apply_settings(cx);
        if !reopen {
            self.load_ui_state_workspace();
            self.restore_remote_session(cx);
        }
        let title = root.file_name().map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or_else(|| "/".into());
        self.set_window_title(cx, Some(&title));
        log::info!("opened remote folder {} on {} ({})", root.display(), self.host.label(), if trusted { "trusted" } else { "restricted" });
        // (Trust was applied above while building the services, as for a local folder: no
        // "trust changed" notification for opening a folder.)
        let _ = was;
        crate::host::ui::maybe_warn_mnt(self);
        self.prompt_trust_if_undecided();
        self.update_builtin_status();
        cx.request_redraw();
    }

    /// Open (or focus) `path` in an editor. A directory becomes the workspace.
    pub fn open_file(&mut self, cx: &mut Cx, path: &Path, opts: OpenOptions) -> Option<ViewId> {
        if path.is_dir() {
            self.request_open_folder(cx, path, true);
            return None;
        }
        // Explorer, command line, session restore, drops, quick open, language servers:
        // a FIFO, socket or device is refused before anything reads it.
        if let Ok(md) = std::fs::metadata(path)
            && !md.is_file()
        {
            let kind = ferrum_workspace::safe_read::kind_name(md.file_type());
            self.notify(Level::Warning, &format!("'{}' cannot be opened: it is a {kind}, not a regular file.", path.display()));
            return None;
        }
        let doc_id = self.docs.open(path);
        let vid = self.open_doc(cx, doc_id, opts);
        let norm = crate::docs::normalize_path(path);
        self.recent_files.retain(|p| *p != norm);
        self.recent_files.insert(0, norm.clone());
        self.recent_files.truncate(30);
        if let Some(w) = &self.watcher {
            w.watch_file(&norm);
        }
        self.reveal_in_explorer(&norm);
        vid
    }

    /// Show document `doc_id` (file or virtual) in a tab of the target group. A preview
    /// tab is only replaced when its document has no unsaved changes.
    pub fn open_doc(&mut self, cx: &mut Cx, doc_id: DocId, opts: OpenOptions) -> Option<ViewId> {
        crate::lsp::nav::before_jump(self);
        let gi = opts.group.unwrap_or(self.active_group).min(self.groups.len() - 1);
        let existing = self.groups[gi].index_of_doc(doc_id);
        let vid = match existing {
            Some(i) => {
                let g = &mut self.groups[gi];
                g.activate(i);
                if !opts.preview {
                    g.tabs[i].preview = false;
                }
                g.tabs[i].view.id
            }
            None => {
                let vid = self.alloc_view_id();
                let mut view = EditorView::new(vid, doc_id);
                view.goto_on_load = opts.goto;
                view.scroll_on_load = opts.scroll_top;
                if let Some(d) = self.docs.get_mut(doc_id) {
                    d.views += 1;
                }
                let docs = &self.docs;
                let replaceable = |t: &Tab| t.preview && !docs.get(t.view.doc).is_some_and(|d| d.is_dirty() && d.views <= 1);
                let (_, replaced) = self.groups[gi].add(Tab { view, preview: opts.preview }, replaceable);
                if let Some(old) = replaced {
                    self.release_view(old.view);
                }
                vid
            }
        };
        if existing.is_some()
            && let Some(pos) = opts.goto
            && let Some(i) = self.groups[gi].index_of_view(vid)
        {
            self.groups[gi].tabs[i].view.goto_on_load = Some(pos);
        }
        self.apply_pending_view_state(doc_id);
        self.active_group = gi;
        if opts.focus {
            self.focus = Focus::Editor;
        }
        self.reset_blink(cx);
        self.schedule_session_save(cx);
        cx.request_redraw();
        Some(vid)
    }

    pub fn reveal_in_explorer(&mut self, path: &Path) {
        let p = crate::host::HostPath::Local(path.to_path_buf());
        super::views::with_sidebar_of::<crate::explorer::Explorer, _>(self, crate::explorer::ID, |e, wb| {
            e.reveal(wb, &p)
        });
    }

    /// Apply goto / scroll requests of views whose document just became ready.
    pub fn apply_pending_view_state(&mut self, doc_id: DocId) {
        let m = self.m;
        let Some(doc) = self.docs.get(doc_id) else { return };
        if !doc.is_ready() {
            return;
        }
        for g in &mut self.groups {
            for t in &mut g.tabs {
                let v = &mut t.view;
                if v.doc != doc_id {
                    continue;
                }
                if let Some((l, c)) = v.goto_on_load.take() {
                    let off = offset_for_line_col(&doc.buffer, l, c);
                    v.sels.set_single(Selection::cursor(off));
                    if v.scroll_on_load.is_none() {
                        v.reveal(doc, &m, true);
                    }
                }
                if let Some(s) = v.scroll_on_load.take() {
                    v.scroll.jump(s.max(0.0));
                }
                v.sels.clip(&doc.buffer);
            }
        }
    }

    /// A view was removed from its group: drop the document if nobody shows it.
    pub(crate) fn release_view(&mut self, view: EditorView) {
        let doc_id = view.doc;
        // Only file documents can be reopened (virtual documents have no path).
        if let Some(d) = self.docs.get(doc_id)
            && !d.is_virtual()
            && let Some(p) = d.host_path()
        {
            let pos = d.buffer.offset_to_point(view.sels.primary().head);
            self.closed_stack.push(ClosedEditor {
                path: p,
                line: pos.row + 1,
                col: pos.col + 1,
            });
            if self.closed_stack.len() > 30 {
                self.closed_stack.remove(0);
            }
        }
        let remaining = self.docs.get_mut(doc_id).map(|d| {
            d.views = d.views.saturating_sub(1);
            d.views
        });
        if remaining == Some(0) {
            self.drop_doc(doc_id);
        }
    }

    /// Forget a document nobody shows any more (publishes `Closed`).
    pub(crate) fn drop_doc(&mut self, doc_id: DocId) {
        let path = self.docs.get(doc_id).and_then(|d| d.host_path());
        if let Some(p) = path.as_ref().and_then(|p| p.as_local())
            && let Some(w) = &self.watcher
        {
            w.unwatch_file(p);
        }
        // Closed: the journal goes only with a proof (clean as a fact, or "Don't Save").
        self.journal.closed(&self.docs, doc_id);
        self.docs.close(doc_id);
        self.save_requests.remove(&doc_id);
        self.after_save.retain(|(d, _)| *d != doc_id);
        self.overlays.retain(|o| o.doc() != doc_id);
        self.publish(DocEvent::Closed { doc: doc_id, path });
    }

    fn find_view(&self, vid: ViewId) -> Option<(usize, usize)> {
        for (gi, g) in self.groups.iter().enumerate() {
            if let Some(ti) = g.index_of_view(vid) {
                return Some((gi, ti));
            }
        }
        None
    }

    /// Close a view; prompts for unsaved changes unless `force`.
    pub fn close_view(&mut self, cx: &mut Cx, vid: ViewId, force: bool) {
        let Some((gi, ti)) = self.find_view(vid) else { return };
        let doc_id = self.groups[gi].tabs[ti].view.doc;
        let (dirty, last, title) = match self.docs.get(doc_id) {
            Some(d) => (d.is_dirty(), d.views <= 1, d.title()),
            None => (false, true, String::new()),
        };
        if dirty && last && !force {
            // A restored document the user has not reviewed: the prompt says so, and no button
            // that writes it is the default (Enter cancels; Save is an explicit choice).
            let restored = self.journal.is_undecided(doc_id);
            let detail = if restored { restored_close_detail(&title, self.journal.is_undecided_damaged(doc_id)) } else { "Your changes will be lost if you don't save them.".to_string() };
            let m = Modal::new(
                &format!("Do you want to save the changes you made to {title}?"),
                &detail,
                &["Save", "Don't Save", "Cancel"],
                2,
                move |wb, cx, choice| match choice {
                    0 => {
                        wb.after_save.push((doc_id, AfterSave::CloseView(vid)));
                        if !wb.save_doc(cx, doc_id, SaveKind::ClosePrompt) {
                            wb.after_save.retain(|(d, _)| *d != doc_id);
                        }
                    }
                    1 => {
                        // The press that lets this document's recovery data go.
                        wb.journal.dont_save_pressed(&wb.docs, &[doc_id]);
                        wb.close_view(cx, vid, true);
                        // (Consumed by the close; a view that vanished meanwhile: dropped.)
                        wb.journal.expire_presses(&[doc_id]);
                    }
                    _ => {}
                },
            );
            let m = if restored { m } else { m.safe_default(0) };
            self.show_modal(m.irreversible(1).for_doc(doc_id));
            cx.request_redraw();
            return;
        }
        if let Some(t) = self.groups[gi].remove(ti) {
            self.release_view(t.view);
        }
        // Collapse an empty secondary group.
        if self.groups[gi].tabs.is_empty() && self.groups.len() > 1 {
            self.groups.remove(gi);
            self.group_weights.remove(gi.min(self.group_weights.len() - 1));
            self.active_group = self.active_group.min(self.groups.len() - 1);
        }
        self.schedule_session_save(cx);
        cx.request_redraw();
    }

    pub fn close_active(&mut self, cx: &mut Cx) {
        if let Some(v) = self.active_view().map(|v| v.id) {
            self.close_view(cx, v, false);
        }
    }

    /// Close every editor. `force` skips save prompts (only after the user chose Don't Save).
    pub fn close_all(&mut self, cx: &mut Cx, force: bool) {
        if force {
            self.force_close_all(cx);
        } else {
            self.close_all_then(cx, AfterCloseAll::Nothing);
        }
    }

    /// Close every editor through the unsaved-changes prompt, then run `then`.
    pub fn close_all_then(&mut self, cx: &mut Cx, then: AfterCloseAll) {
        let ids: Vec<DocId> = self.docs.iter().filter(|d| d.is_dirty()).map(|d| d.id).collect();
        if ids.is_empty() {
            self.force_close_all(cx);
            self.run_after_close_all(cx, then);
            return;
        }
        let n = ids.len();
        let (detail, restored) = self.dirty_prompt_detail(&ids);
        let m = Modal::new(
            &format!("Do you want to save the changes to {n} file{}?", if n == 1 { "" } else { "s" }),
            &detail,
            &["Save All", "Don't Save", "Cancel"],
            2,
            move |wb, cx, choice| match choice {
                0 => {
                    wb.pending_close_all = Some(then);
                    wb.continue_batch(cx);
                }
                1 => {
                    // The press that lets the listed documents' recovery data go.
                    wb.journal.dont_save_pressed(&wb.docs, &ids);
                    wb.force_close_all(cx);
                    wb.journal.expire_presses(&ids);
                    wb.run_after_close_all(cx, then);
                }
                _ => {}
            },
        );
        // Restored documents not yet reviewed: no default that writes them.
        let m = if restored { m } else { m.safe_default(0) };
        self.show_modal(m.irreversible(1));
        cx.request_redraw();
    }

    /// The detail of a close-all / quit prompt: the unsaved documents, then — listed
    /// separately — those restored from a previous session that the user has not reviewed
    /// (damaged ones marked). Returns whether any restored one is listed.
    fn dirty_prompt_detail(&self, ids: &[DocId]) -> (String, bool) {
        let (mut plain, mut restored) = (Vec::new(), Vec::new());
        for d in ids.iter().filter_map(|id| self.docs.get(*id)) {
            if self.journal.is_undecided(d.id) {
                restored.push(self.dirty_label(d));
            } else {
                plain.push(d.title());
            }
        }
        let mut s = String::new();
        if !plain.is_empty() {
            s.push_str(&format!("{}. Your changes will be lost if you don't save them.", crate::pathfmt::path_list(&plain, 10)));
        }
        if !restored.is_empty() {
            if !s.is_empty() {
                s.push(' ');
            }
            let n = restored.len();
            s.push_str(&format!(
                "Restored from a previous session — not yet reviewed: {}. Saving writes the restored text over the file{}.",
                crate::pathfmt::path_list(&restored, 10),
                if n == 1 { "" } else { "s" }
            ));
        }
        (s, !restored.is_empty())
    }

    fn run_after_close_all(&mut self, cx: &mut Cx, then: AfterCloseAll) {
        match then {
            AfterCloseAll::Nothing => {}
            AfterCloseAll::OpenFolder(root, restore) => self.open_folder_now(cx, &root, restore),
            AfterCloseAll::SwitchHost(t) => self.switch_host_now(cx, t),
        }
    }

    /// Close every editor without asking (the user already decided).
    fn force_close_all(&mut self, cx: &mut Cx) {
        let ids: Vec<ViewId> = self.groups.iter().flat_map(|g| g.tabs.iter().map(|t| t.view.id)).collect();
        for v in ids {
            self.close_view(cx, v, true);
        }
        self.groups.truncate(1);
        self.group_weights = vec![1.0];
        self.active_group = 0;
    }

    pub fn reopen_closed(&mut self, cx: &mut Cx) {
        while let Some(c) = self.closed_stack.pop() {
            if self.docs.by_host_path(&c.path).is_some() {
                continue;
            }
            match &c.path {
                crate::host::HostPath::Local(p) if !p.exists() => continue,
                // A remote file of another host (the window switched) is not reopened here.
                crate::host::HostPath::Remote(_) if !self.host.is_remote() => continue,
                _ => {}
            }
            let p = c.path.clone();
            self.open_host_file(cx, &p, OpenOptions { goto: Some((c.line, c.col)), ..Default::default() });
            return;
        }
    }

    // ------------------------------------------------------------------ file moves / deletes

    /// Files moved on disk (explorer rename / move, LSP rename op): rebind every open
    /// document under `from` to its new path (lookup table, watcher, language) and
    /// publish `Renamed` so extensions close / reopen the URI.
    pub fn files_moved(&mut self, from: &Path, to: &Path) {
        let from_n = crate::docs::normalize_path(from);
        let to_n = crate::docs::normalize_path(to);
        let moved: Vec<(DocId, PathBuf, PathBuf)> = self
            .docs
            .iter()
            .filter(|d| !d.is_virtual())
            .filter_map(|d| {
                let p = d.path()?;
                let rel = if p == from || p == from_n { Some(PathBuf::new()) } else { p.strip_prefix(from).or_else(|_| p.strip_prefix(&from_n)).ok().map(Path::to_path_buf) }?;
                let new = if rel.as_os_str().is_empty() { to_n.clone() } else { to_n.join(rel) };
                Some((d.id, p.to_path_buf(), new))
            })
            .collect();
        for (id, old, new) in moved {
            if let Some(other) = self.docs.by_path(&new)
                && other != id
            {
                log::warn!("not rebinding {}: {} is already open", old.display(), new.display());
                continue;
            }
            let (old_h, new_h) = (crate::host::HostPath::Local(old.clone()), crate::host::HostPath::Local(new.clone()));
            // A document being saved is rebound when its save lands (the save writes the
            // old path): never "clean" at a path that does not hold its text.
            if self.docs.defer_rebind(id, new_h.clone()) {
                log::info!("{} moved while it is being saved: rebound when the save lands", old.display());
                continue;
            }
            self.docs.rebind(id, &new);
            self.finish_local_move(id, &old, &new);
            for c in &mut self.closed_stack {
                if c.path == old_h {
                    c.path = new_h.clone();
                }
            }
            for r in &mut self.recent_files {
                if *r == old {
                    *r = new.clone();
                }
            }
            self.publish(DocEvent::Renamed { doc: id, old: old_h, new: new_h });
        }
    }

    /// The rest of a local move once `id` is bound to `new` (journal, watcher, language).
    fn finish_local_move(&mut self, id: DocId, old: &Path, new: &Path) {
        let ext_changed = old.extension() != new.extension() || old.file_name() != new.file_name();
        self.journal.rebound(&mut self.docs, id);
        if let Some(w) = &self.watcher {
            w.unwatch_file(old);
            w.watch_file(new);
        }
        if ext_changed {
            self.docs.detect_language(id);
        }
    }

    /// A move that waited for the save of `doc` was applied by the store (the document is
    /// bound to its new path now): journal, watcher, language, lists, `Renamed`.
    pub(crate) fn finish_deferred_move(&mut self, doc: DocId, old: crate::host::HostPath) {
        let Some(new) = self.docs.get(doc).and_then(|d| d.host_path()) else { return };
        match (&old, &new) {
            (crate::host::HostPath::Local(o), crate::host::HostPath::Local(n)) => {
                let (o, n) = (o.clone(), n.clone());
                self.finish_local_move(doc, &o, &n);
                for r in &mut self.recent_files {
                    if *r == o {
                        *r = n.clone();
                    }
                }
            }
            _ => {
                self.journal.rebound(&mut self.docs, doc);
                if old.file_name() != new.file_name() {
                    self.docs.detect_language(doc);
                }
            }
        }
        for c in &mut self.closed_stack {
            if c.path == old {
                c.path = new.clone();
            }
        }
        self.publish(DocEvent::Renamed { doc, old, new });
    }

    /// A save of `doc` completed for a path it is no longer bound to (it was renamed /
    /// moved / rebound while being written): it is NOT clean, its journal stays, and the
    /// file written (`saved_to`) is left as it is — never deleted automatically. Told once;
    /// the follow-ups queued on that save (close, quit) stop like after a failed save.
    pub(crate) fn saved_elsewhere(&mut self, cx: &mut Cx, doc: DocId, saved_to: Option<crate::host::HostPath>) {
        self.save_kinds.remove(&doc);
        self.after_save.retain(|(d, _)| *d != doc);
        self.pending_quit = false;
        self.pending_close_all = None;
        let now = self.docs.get(doc).map(|d| d.title()).unwrap_or_default();
        let name = |p: &crate::host::HostPath| p.file_name().unwrap_or_default();
        let to = saved_to.as_ref().map(name).unwrap_or_default();
        let moved = saved_to.as_ref().is_some_and(|p| Some(p) != self.docs.get(doc).and_then(|d| d.host_path()).as_ref());
        let msg = super::saved_elsewhere_message(&to, &now, moved && to != now);
        log::warn!("{msg}");
        self.toasts.push_keyed(&format!("save.elsewhere.{doc}"), Level::Warning, &msg, Vec::new(), true);
        cx.request_redraw();
    }

    /// "Revert File" of `doc` (the command; "Revert Again"): registered as the user's press
    /// for the document AT THIS VERSION (the only one its recovery data may go for), then
    /// the asynchronous re-read (`DocStore::revert`).
    pub fn revert_doc(&mut self, doc: DocId) {
        if !self.docs.get(doc).is_some_and(|d| d.is_file()) {
            return;
        }
        self.toasts.dismiss_key(&format!("revert.stale.{doc}"));
        self.journal.revert_pressed(&self.docs, doc);
        if let Err(why) = self.docs.revert(doc) {
            self.journal.expire_revert(doc);
            self.revert_failed(doc, &why);
        }
    }

    /// Writes that waited for a re-read / revert of their document: run once it landed
    /// (conflict check first, as after a save hook).
    pub(crate) fn run_queued_writes(&mut self, cx: &mut Cx) {
        let ready: Vec<DocId> = self.queued_writes.keys().copied().filter(|d| !self.docs.reload_pending(*d)).collect();
        for id in ready {
            let Some(req) = self.queued_writes.remove(&id) else { continue };
            if self.docs.get(id).is_none() {
                continue;
            }
            if self.docs.get(id).is_some_and(|d| d.conflict) && req.target.is_none() {
                self.ask_conflict(cx, id, req.kind, None, req.opts);
                continue;
            }
            self.write_doc(cx, id, req);
        }
    }

    /// [`Workbench::files_moved`] / [`Workbench::files_deleted`] for a host path.
    pub fn host_files_moved(&mut self, from: &crate::host::HostPath, to: &crate::host::HostPath) {
        match (from, to) {
            (crate::host::HostPath::Local(f), crate::host::HostPath::Local(t)) => self.files_moved(f, t),
            (crate::host::HostPath::Remote(f), crate::host::HostPath::Remote(t)) => self.remote_files_moved(f, t),
            _ => log::warn!("a move between hosts has no documents to rebind"),
        }
    }

    pub fn host_files_deleted(&mut self, path: &crate::host::HostPath) {
        match path {
            crate::host::HostPath::Local(p) => self.files_deleted(p),
            crate::host::HostPath::Remote(r) => self.remote_files_deleted(r),
        }
    }

    /// Remote files moved (explorer rename / move, LSP rename op on the server): rebind every
    /// open remote document under `from` (lookup, watcher, language) and publish `Renamed`.
    pub fn remote_files_moved(&mut self, from: &ferrum_remote::RemotePath, to: &ferrum_remote::RemotePath) {
        use crate::host::HostPath;
        let (from_h, to_h) = (HostPath::Remote(crate::host::path::normalize_remote(from)), HostPath::Remote(crate::host::path::normalize_remote(to)));
        let moved: Vec<(DocId, HostPath, HostPath)> = self
            .docs
            .iter()
            .filter(|d| d.remote.is_some())
            .filter_map(|d| {
                let p = d.host_path()?;
                let new = p.rebase(&from_h, &to_h)?;
                Some((d.id, p, new))
            })
            .collect();
        for (id, old, new) in moved {
            let Some(nr) = new.as_remote().cloned() else { continue };
            if let Some(other) = self.docs.by_remote(&nr)
                && other != id
            {
                log::warn!("not rebinding {}: {} is already open", old.display(), new.display());
                continue;
            }
            // Rebound when its save lands (see `files_moved`).
            if self.docs.defer_rebind(id, new.clone()) {
                continue;
            }
            let ext_changed = old.file_name() != new.file_name();
            self.docs.rebind_remote(id, &nr);
            self.journal.rebound(&mut self.docs, id);
            if ext_changed {
                self.docs.detect_language(id);
            }
            for c in &mut self.closed_stack {
                if c.path == old {
                    c.path = new.clone();
                }
            }
            self.publish(DocEvent::Renamed { doc: id, old, new });
        }
    }

    /// Remote files under `path` were deleted (explorer, LSP delete op): open documents stay
    /// open marked deleted.
    pub fn remote_files_deleted(&mut self, path: &ferrum_remote::RemotePath) {
        let base = crate::host::HostPath::Remote(crate::host::path::normalize_remote(path));
        let ids: Vec<(DocId, crate::host::HostPath)> = self
            .docs
            .iter()
            .filter(|d| !d.deleted_on_disk && d.remote.is_some())
            .filter_map(|d| {
                let p = d.host_path()?;
                p.starts_with(&base).then_some((d.id, p))
            })
            .collect();
        for (id, p) in ids {
            if let Some(d) = self.docs.get_mut(id) {
                d.deleted_on_disk = true;
                d.disk = None;
            }
            self.journal.base_at_risk(&mut self.docs, id);
            self.publish(DocEvent::Deleted { doc: id, path: p });
        }
    }

    /// Files under `path` were deleted: open documents stay open as unsaved buffers marked
    /// deleted (they are never dropped silently); extensions get `Deleted`.
    pub fn files_deleted(&mut self, path: &Path) {
        let ids: Vec<(DocId, PathBuf)> = self
            .docs
            .iter()
            .filter(|d| !d.deleted_on_disk && !d.is_virtual())
            .filter_map(|d| {
                let p = d.path()?;
                (p.starts_with(path) && !p.exists()).then(|| (d.id, p.to_path_buf()))
            })
            .collect();
        for (id, p) in ids {
            if let Some(d) = self.docs.get_mut(id) {
                d.deleted_on_disk = true;
                d.disk = None;
            }
            self.journal.base_at_risk(&mut self.docs, id);
            self.publish(DocEvent::Deleted { doc: id, path: crate::host::HostPath::Local(p) });
        }
    }

    // ------------------------------------------------------------------ saving

    /// Save the active document.
    pub fn save_active(&mut self, cx: &mut Cx, save_as: bool) {
        if let Some(d) = self.active_doc_id() {
            self.save_doc(cx, d, if save_as { SaveKind::SaveAs } else { SaveKind::Manual });
        }
    }

    /// The save pipeline entry point. Returns false when nothing was started (skipped,
    /// refused, not ready); true when the save is writing, waiting for a hook, or
    /// waiting for the user (Save As path, conflict prompt).
    pub fn save_doc(&mut self, cx: &mut Cx, doc_id: DocId, kind: SaveKind) -> bool {
        let Some(doc) = self.docs.get(doc_id) else { return false };
        if !doc.is_ready() {
            return false;
        }
        if doc.is_virtual() {
            if !kind.silent() {
                self.notify(Level::Info, &format!("'{}' is a virtual document and cannot be saved.", doc.title()));
            }
            return false;
        }
        if self.save_requests.contains_key(&doc_id) {
            return true; // already in the pipeline (format on save in flight)
        }
        if kind == SaveKind::SaveAs || !doc.is_file() {
            if kind.silent() {
                return false;
            }
            crate::dialogs::save_as(self, cx, doc_id);
            return true;
        }
        if kind.silent() {
            let p = doc.path().map(Path::to_path_buf);
            let read_only_file = doc.disk_readonly || p.as_deref().and_then(|p| std::fs::metadata(p).ok()).is_some_and(|m| m.permissions().readonly());
            // A document restored from a crash journal is never written before the user keeps it.
            let undecided = self.journal.is_undecided(doc_id);
            // A remote document while its host is unreachable: autosave waits (silently).
            let offline = doc.is_remote() && self.docs.remote_generation().is_none();
            let skip = !doc.is_dirty() || doc.saving.is_some() || doc.buffer.was_lossy() || doc.read_only.is_some() || read_only_file || doc.conflict || doc.deleted_on_disk || undecided || offline;
            // One quiet hint (status bar) instead of silently staying dirty or a recurring toast.
            let why = if !doc.is_dirty() || doc.saving.is_some() {
                None
            } else if undecided {
                Some("it was restored from a previous session (choose Keep first)")
            } else if offline {
                Some("the remote host is not connected")
            } else if read_only_file {
                Some("the file is read-only")
            } else if doc.buffer.was_lossy() {
                Some("the file has undecodable characters")
            } else if doc.conflict {
                Some("the file changed on disk")
            } else if doc.deleted_on_disk {
                Some("the file was deleted on disk")
            } else {
                None
            };
            if let Some(d) = self.docs.get_mut(doc_id) {
                if why.is_some() && d.autosave_skipped.is_none() {
                    log::info!("autosave skips '{}': {}", d.title(), why.unwrap_or_default());
                }
                d.autosave_skipped = why.map(str::to_string);
            }
            if skip {
                return false;
            }
        }
        let Some(doc) = self.docs.get(doc_id) else { return false };
        if doc.conflict {
            if kind == SaveKind::SaveAll {
                let t = doc.title();
                self.notify(Level::Warning, &format!("'{t}' changed on disk; it was not saved. Save it explicitly to compare or overwrite."));
                return false;
            }
            self.ask_conflict(cx, doc_id, kind, None, SaveOptions::new());
            return true;
        }
        self.begin_save(cx, doc_id, SaveRequest { kind, opts: SaveOptions::new(), target: None, remote_target: None })
    }

    /// `will_save` hooks: format on save (deferred: the LSP calls [`Workbench::resume_save`]
    /// when its edits arrive or the bounded wait expires), then the rest of the pipeline.
    fn begin_save(&mut self, cx: &mut Cx, doc_id: DocId, req: SaveRequest) -> bool {
        self.save_requests.insert(doc_id, req);
        if self.test_hold_saves || crate::lsp::format_on_save(self, cx, doc_id) {
            return true;
        }
        self.resume_save(cx, doc_id)
    }

    /// Continue a save after its format-on-save hook: trim / final newline, conflict
    /// check, write.
    pub fn resume_save(&mut self, cx: &mut Cx, doc_id: DocId) -> bool {
        let Some(req) = self.save_requests.remove(&doc_id) else { return false };
        self.save_transforms(doc_id);
        let Some(doc) = self.docs.get(doc_id) else { return false };
        if doc.conflict && req.target.is_none() {
            if req.kind.silent() {
                return false;
            }
            self.ask_conflict(cx, doc_id, req.kind, None, req.opts);
            return true;
        }
        self.write_doc(cx, doc_id, req)
    }

    fn write_doc(&mut self, cx: &mut Cx, doc_id: DocId, req: SaveRequest) -> bool {
        // A re-read or Revert of this document is outstanding: the write
        // WAITS for it to land (then runs, `run_queued_writes`): command order is kept (Revert
        // then Save saves the reverted text) and a revert never lands over a save. Auto-save
        // simply skips (it runs again on the next trigger).
        if self.docs.reload_pending(doc_id) {
            if req.kind.silent() {
                return false;
            }
            self.queued_writes.insert(doc_id, req);
            return true;
        }
        // The Save As target's editor is checked again NOW (it may have become dirty
        // while the save waited after the confirmation, e.g. for format-on-save): a dirty
        // editor there is never closed without asking.
        let other = match (&req.target, &req.remote_target) {
            (Some(p), _) => self.docs.by_path(&crate::docs::normalize_path(p)),
            (None, Some(r)) => self.docs.by_remote(&crate::host::path::normalize_remote(r)),
            _ => None,
        }
        .filter(|o| *o != doc_id && self.docs.get(*o).is_some_and(|d| d.is_dirty()));
        if let Some(o) = other {
            self.ask_replace_dirty_target(cx, doc_id, o, req);
            return true;
        }
        if let Some(p) = req.remote_target.clone() {
            self.bind_save_as_remote(doc_id, &p);
        }
        if let Some(p) = req.target.clone() {
            self.bind_save_as(doc_id, &p);
        }
        self.save_kinds.insert(doc_id, req.kind);
        // A save the user asked for decides a restored document (auto-save never gets here
        // for one; Save All asks first); a damaged original goes once the save is durable.
        self.journal.decide_by_save(doc_id);
        // The journal gets the ops up to the saved state now; the save worker records the
        // save in it (durably) before the rename.
        let hook = self.journal.before_save(&mut self.docs, doc_id);
        match self.docs.start_save(doc_id, None, req.opts, hook) {
            Ok(()) => true,
            Err(e) => {
                self.on_save_failed(cx, doc_id, e);
                false
            }
        }
    }

    /// A Save As about to replace the file of `other`, which has unsaved changes now: ask
    /// (Cancel is the default). Replace discards them (the press) and the save goes on;
    /// Cancel stops the save.
    fn ask_replace_dirty_target(&mut self, cx: &mut Cx, doc_id: DocId, other: DocId, req: SaveRequest) {
        let name = self.docs.get(other).map(|d| crate::pathfmt::middle(&crate::pathfmt::escape(&d.title()), 80)).unwrap_or_default();
        self.show_modal(
            Modal::new(
                &format!("'{name}' is open with unsaved changes. Replace it and discard those changes?"),
                &format!("'{name}' was changed after you chose to save over it. Replacing it discards those changes and closes that editor."),
                &["Replace", "Cancel"],
                1,
                move |wb, cx, c| {
                    if c != 0 || wb.docs.get(doc_id).is_none() {
                        wb.save_cancelled(doc_id);
                        return;
                    }
                    if wb.docs.get(other).is_some() {
                        wb.journal.dont_save_pressed(&wb.docs, &[other]);
                        wb.close_doc_views(other);
                        wb.journal.expire_presses(&[other]);
                    }
                    wb.write_doc(cx, doc_id, req.clone());
                },
            )
            .irreversible(0)
            .for_doc(doc_id),
        );
        cx.request_redraw();
    }

    /// Rebind `doc_id` to its Save As target (the other document open there, if any, was
    /// closed when the user confirmed) and tell subscribers.
    fn bind_save_as(&mut self, doc_id: DocId, p: &Path) {
        let old = self.docs.get(doc_id).and_then(|d| d.path().map(Path::to_path_buf));
        let new = crate::docs::normalize_path(p);
        if old.as_deref() == Some(new.as_path()) {
            return;
        }
        if let Some(other) = self.docs.by_path(&new)
            && other != doc_id
        {
            // Still open (e.g. reopened meanwhile): keep one path <=> one document.
            self.close_doc_views(other);
        }
        self.docs.rebind(doc_id, &new);
        self.journal.rebound(&mut self.docs, doc_id);
        if let Some(d) = self.docs.get_mut(doc_id) {
            d.conflict = false;
            d.disk = None;
            // Nothing is confirmed on disk at the new path until this save completes.
            d.disk_text = None;
        }
        let _ = self.docs.resolve_conflict(doc_id, false);
        if let Some(d) = self.docs.get(doc_id) {
            let lang = self.docs.registry.detect(Some(&new), Some(&d.buffer.line(0)));
            self.docs.set_language(doc_id, lang);
        }
        if let Some(w) = &self.watcher {
            if let Some(o) = &old {
                w.unwatch_file(o);
            }
            w.watch_file(&new);
        }
        match old {
            Some(o) => self.publish(DocEvent::Renamed { doc: doc_id, old: crate::host::HostPath::Local(o), new: crate::host::HostPath::Local(new) }),
            None => self.publish(DocEvent::Opened(doc_id)),
        }
    }

    /// Save As into the remote host: rebind `doc_id` to the remote path `p` (an untitled or
    /// remote document; a local file document never becomes a remote one: refused earlier).
    fn bind_save_as_remote(&mut self, doc_id: DocId, p: &ferrum_remote::RemotePath) {
        use crate::host::HostPath;
        let new = crate::host::path::normalize_remote(p);
        let old = self.docs.get(doc_id).and_then(|d| d.host_path());
        if old.as_ref().and_then(HostPath::as_remote) == Some(&new) {
            return;
        }
        if let Some(other) = self.docs.by_remote(&new)
            && other != doc_id
        {
            self.close_doc_views(other);
        }
        self.docs.bind_remote_new(doc_id, &new);
        self.journal.rebound(&mut self.docs, doc_id);
        if let Some(d) = self.docs.get_mut(doc_id) {
            d.conflict = false;
            d.disk = None;
            d.disk_readonly = false;
            d.save_uncertain = None;
            d.disk_text = None;
        }
        let _ = self.docs.resolve_conflict(doc_id, false);
        if let Some(d) = self.docs.get(doc_id) {
            let name = new.file_name().map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or_default();
            let lang = self.docs.registry.detect(Some(Path::new(&name)), Some(&d.buffer.line(0)));
            self.docs.set_language(doc_id, lang);
        }
        match old {
            Some(o) => self.publish(DocEvent::Renamed { doc: doc_id, old: o, new: HostPath::Remote(new) }),
            None => self.publish(DocEvent::Opened(doc_id)),
        }
    }

    /// Save As to the remote path `p` (the host-aware dialog of a remote window): the same
    /// confirmations as a local Save As. The target must be on the document's own host: a
    /// local file document cannot be saved into the distro (and vice versa) — a clear
    /// message instead.
    pub fn save_as_to_remote(&mut self, cx: &mut Cx, doc_id: DocId, p: ferrum_remote::RemotePath, exists: bool) {
        let target = crate::host::path::normalize_remote(&p);
        let Some(d) = self.docs.get(doc_id) else { return };
        if d.path().is_some() {
            let t = d.title();
            self.notify(Level::Warning, &format!("'{t}' is a Windows file: Save As cannot move it into {}. Copy it in the Explorer, or save it to a Windows folder.", self.host.label()));
            self.save_cancelled(doc_id);
            return;
        }
        if d.remote.as_ref() == Some(&target) {
            self.begin_save(cx, doc_id, SaveRequest { kind: SaveKind::Manual, opts: SaveOptions::new(), target: None, remote_target: None });
            return;
        }
        let other = self.docs.by_remote(&target).filter(|o| *o != doc_id);
        let other_dirty = other.and_then(|o| self.docs.get(o)).is_some_and(|d| d.is_dirty());
        let name = target.file_name().map(|n| crate::pathfmt::middle(&crate::pathfmt::escape(&String::from_utf8_lossy(n)), 80)).unwrap_or_default();
        use crate::dialogs::SaveAsConfirm;
        let ask = crate::dialogs::save_as_confirmation(exists, other.is_some(), other_dirty, false);
        let req = SaveRequest { kind: SaveKind::SaveAs, opts: SaveOptions::new(), target: None, remote_target: Some(target.clone()) };
        if ask != SaveAsConfirm::None {
            let detail = match ask {
                SaveAsConfirm::DirtyOpen => format!("'{name}' is open with unsaved changes. Replacing it discards those changes and closes that editor."),
                SaveAsConfirm::OpenElsewhere => format!("'{name}' is open in another editor, which will be closed."),
                _ => "Replacing it will overwrite its current contents.".to_string(),
            };
            let message = if ask == SaveAsConfirm::DirtyOpen {
                format!("'{name}' is open with unsaved changes. Replace it and discard those changes?")
            } else {
                format!("'{name}' already exists. Do you want to replace it?")
            };
            self.show_modal(Modal::new(&message, &detail, &["Replace", "Cancel"], 1, move |wb, cx, c| {
                if c != 0 {
                    wb.save_cancelled(doc_id);
                    return;
                }
                if let Some(o) = wb.docs.by_remote(&target).filter(|o| *o != doc_id) {
                    wb.close_doc_views(o);
                }
                wb.begin_save(cx, doc_id, req.clone());
            })
            .irreversible(0)
            .for_doc(doc_id));
            cx.request_redraw();
            return;
        }
        self.begin_save(cx, doc_id, req);
    }

    /// Close every view of `doc` without asking (its file is being replaced by another
    /// document the user chose to keep).
    pub(crate) fn close_doc_views(&mut self, doc: DocId) {
        let vids: Vec<ViewId> = self.groups.iter().flat_map(|g| g.tabs.iter().filter(|t| t.view.doc == doc).map(|t| t.view.id)).collect();
        if vids.is_empty() {
            self.drop_doc(doc);
            return;
        }
        for v in vids {
            if let Some((gi, ti)) = self.find_view(v)
                && let Some(t) = self.groups[gi].remove(ti)
            {
                self.release_view(t.view);
            }
        }
        if self.groups.len() > 1 {
            let keep: Vec<bool> = self.groups.iter().map(|g| !g.tabs.is_empty()).collect();
            let mut i = 0;
            self.groups.retain(|_| {
                let k = keep[i] || i == 0;
                i += 1;
                k
            });
            self.group_weights = vec![1.0; self.groups.len()];
            self.active_group = self.active_group.min(self.groups.len() - 1);
        }
    }

    /// Save As to `p` with our own overwrite confirmation (the built-in dialog, scripts).
    pub fn save_as_to(&mut self, cx: &mut Cx, doc_id: DocId, p: PathBuf) {
        self.save_as_to_confirmed(cx, doc_id, p, false);
    }

    /// Save As to `p`: confirm overwriting an existing file — unless the system save dialog
    /// already asked (`native_confirmed`) — and merge with (close) a document already open at
    /// that path. A target open with unsaved changes is always confirmed here (only we know).
    pub fn save_as_to_confirmed(&mut self, cx: &mut Cx, doc_id: DocId, p: PathBuf, native_confirmed: bool) {
        if let Some(d) = self.docs.get(doc_id)
            && d.is_remote()
        {
            let (t, label) = (d.title(), self.host.label());
            let label = if label.is_empty() { "WSL".to_string() } else { label };
            self.notify(Level::Warning, &format!("'{t}' is a file in {label}: Save As can only save it inside {label}. Use the Explorer to copy it to Windows."));
            self.save_cancelled(doc_id);
            return;
        }
        if p.is_dir() {
            self.notify(Level::Error, &format!("'{}' is a folder", p.display()));
            self.save_cancelled(doc_id);
            return;
        }
        let target = crate::docs::normalize_path(&p);
        let own = self.docs.get(doc_id).and_then(|d| d.path().map(Path::to_path_buf));
        if own.as_deref() == Some(target.as_path()) {
            self.begin_save(cx, doc_id, SaveRequest { kind: SaveKind::Manual, opts: SaveOptions::new(), target: None, remote_target: None });
            return;
        }
        let other = self.docs.by_path(&target).filter(|o| *o != doc_id);
        let other_dirty = other.and_then(|o| self.docs.get(o)).is_some_and(|d| d.is_dirty());
        let name = target.file_name().map(|n| crate::pathfmt::middle(&crate::pathfmt::escape(&n.to_string_lossy()), 80)).unwrap_or_default();
        use crate::dialogs::SaveAsConfirm;
        let ask = crate::dialogs::save_as_confirmation(target.exists(), other.is_some(), other_dirty, native_confirmed);
        if ask != SaveAsConfirm::None {
            let detail = match ask {
                SaveAsConfirm::DirtyOpen => format!("'{name}' is open with unsaved changes. Replacing it discards those changes and closes that editor."),
                SaveAsConfirm::OpenElsewhere => format!("'{name}' is open in another editor, which will be closed."),
                _ => "Replacing it will overwrite its current contents.".to_string(),
            };
            // Cancel is the default (Replace is dangerous: a focus move + Enter, or a click).
            let message = if ask == SaveAsConfirm::DirtyOpen {
                format!("'{name}' is open with unsaved changes. Replace it and discard those changes?")
            } else {
                format!("'{name}' already exists. Do you want to replace it?")
            };
            self.show_modal(Modal::new(
                &message,
                &detail,
                &["Replace", "Cancel"],
                1,
                move |wb, cx, c| {
                    if c != 0 {
                        wb.save_cancelled(doc_id);
                        return;
                    }
                    if let Some(o) = wb.docs.by_path(&target).filter(|o| *o != doc_id) {
                        wb.journal.dont_save_pressed(&wb.docs, &[o]); // "Replace" discards its changes
                        wb.close_doc_views(o);
                        wb.journal.expire_presses(&[o]);
                    }
                    wb.begin_save(cx, doc_id, SaveRequest { kind: SaveKind::SaveAs, opts: SaveOptions::new(), target: Some(target), remote_target: None });
                },
            )
            .irreversible(0)
            .for_doc(doc_id));
            cx.request_redraw();
            return;
        }
        // Confirmed by the system dialog (or nothing to replace): a clean editor open at the
        // target is closed by `bind_save_as` (one path <=> one document).
        self.begin_save(cx, doc_id, SaveRequest { kind: SaveKind::SaveAs, opts: SaveOptions::new(), target: Some(target), remote_target: None });
    }

    /// Manual save of a document whose file changed on disk: Overwrite / Compare / Cancel.
    fn ask_conflict(&mut self, cx: &mut Cx, doc_id: DocId, kind: SaveKind, target: Option<PathBuf>, opts: SaveOptions) {
        let title = self.docs.get(doc_id).map(|d| d.title()).unwrap_or_default();
        self.show_modal(Modal::new(
            &format!("'{title}' has changed on disk since you opened it."),
            "Overwrite the file with your version, compare both versions first, or cancel the save.",
            &["Overwrite", "Compare", "Cancel"],
            2,
            move |wb, cx, c| match c {
                0 => {
                    let _ = wb.docs.resolve_conflict(doc_id, false);
                    wb.journal.expire_presses(&[doc_id]);
                    wb.begin_save(cx, doc_id, SaveRequest { kind, opts, target, remote_target: None });
                }
                1 => {
                    wb.compare_with_disk(cx, doc_id);
                    wb.save_cancelled(doc_id);
                }
                _ => wb.save_cancelled(doc_id),
            },
        )
        .safe(1)
        .irreversible(0)
        .for_doc(doc_id));
        cx.request_redraw();
    }

    /// Open a read-only virtual document showing the disk version against the buffer.
    pub fn compare_with_disk(&mut self, cx: &mut Cx, doc_id: DocId) {
        let Some(d) = self.docs.get(doc_id) else { return };
        if let Some(r) = d.remote.clone() {
            // The disk text comes from the server; the view opens when it arrives.
            if d.buffer.len_bytes() > crate::scm::jobs::GUTTER_MAX_BYTES {
                self.notify(Level::Info, "The file is too large to compare.");
                return;
            }
            crate::host::preview::load_for_compare(self, doc_id, &r);
            return;
        }
        let Some(path) = d.path().map(Path::to_path_buf) else { return };
        let mine = d.buffer.text();
        let lang = d.language;
        // Bounded read of the file the user asked to compare (large files: no diff view;
        // regular files only, so a FIFO swapped in cannot block the UI thread).
        if d.buffer.len_bytes() > crate::scm::jobs::GUTTER_MAX_BYTES {
            self.notify(Level::Info, "The file is too large to compare.");
            return;
        }
        let policy = ferrum_workspace::safe_read::ReadPolicy::config().with_max(crate::scm::jobs::GUTTER_MAX_BYTES as u64);
        let disk = match ferrum_workspace::safe_read::read_file(&path, &policy) {
            Ok(b) => String::from_utf8_lossy(&b).into_owned(),
            Err(ferrum_workspace::safe_read::ReadError::NotFound) => String::new(),
            Err(e) => {
                self.notify(Level::Info, &format!("Cannot compare with '{}': {e}.", path.display()));
                return;
            }
        };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.show_compare(cx, &format!("compare:{}", path.display()), &name, &disk, &mine, lang);
    }

    /// Open the "Disk <-> Editor" comparison view of `disk` and `mine`.
    pub(crate) fn show_compare(&mut self, cx: &mut Cx, key: &str, name: &str, disk: &str, mine: &str, lang: &'static ferrum_syntax::Language) {
        let (text, _marks) = crate::scm::diffdoc::build(disk, mine);
        let id = self.docs.open_virtual(key, &format!("{name} (Disk \u{2194} Editor)"), "Comparison");
        let new = ferrum_text::Rope::from(text.as_str());
        if let Err(e) = self.replace_text(id, &new, EditOrigin::Virtual) {
            log::warn!("compare view: {e}");
        }
        self.docs.set_language(id, lang);
        self.docs.mark_clean(id);
        self.open_doc(cx, id, OpenOptions { preview: true, ..Default::default() });
    }

    /// The user cancelled a save (or it was refused): undo the follow-up work queued for it
    /// and stop pending quit / close-all flows.
    pub fn save_cancelled(&mut self, doc_id: DocId) {
        self.save_requests.remove(&doc_id);
        self.queued_writes.remove(&doc_id);
        self.after_save.retain(|(d, _)| *d != doc_id);
        self.pending_quit = false;
        self.pending_close_all = None;
    }

    /// Save-time transforms (trim trailing whitespace, final newline) through the edit path.
    fn save_transforms(&mut self, doc_id: DocId) {
        let (trim, final_nl) = (self.editor.trim_trailing_whitespace, self.editor.insert_final_newline);
        if !trim && !final_nl {
            return;
        }
        let Some(doc) = self.docs.get(doc_id) else { return };
        if doc.large || doc.read_only.is_some() {
            return;
        }
        let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
        if trim {
            for row in 0..doc.buffer.len_lines() as u32 {
                let line = doc.buffer.line(row);
                let t = line.trim_end_matches([' ', '\t']);
                if t.len() < line.len() {
                    let ls = doc.buffer.line_start(row);
                    edits.push((ls + t.len()..ls + line.len(), String::new()));
                }
            }
        }
        let len = doc.buffer.len_bytes();
        if final_nl && len > 0 && doc.buffer.char_before(len) != Some('\n') {
            edits.push((len..len, "\n".into()));
        }
        if edits.is_empty() {
            return;
        }
        let v = doc.buffer.version();
        if let Err(e) = self.apply_edits(doc_id, &edits, EditOrigin::SaveHook, Some(v), super::UndoGroup::Separate) {
            log::warn!("save transforms: {e}");
        }
    }

    /// Bookkeeping after a document was written (`Saved` already published).
    pub(super) fn after_saved(&mut self, cx: &mut Cx, id: DocId) {
        // what Ferrum's own save pipeline wrote is attributed as such in an agent turn's Review
        let silent = self.save_kinds.get(&id).is_some_and(|k| k.silent());
        crate::agent::note_saved(self, id, silent);
        self.save_kinds.remove(&id);
        let todo: Vec<AfterSave> = self.after_save.iter().filter(|(d, _)| *d == id).map(|(_, a)| a.clone()).collect();
        self.after_save.retain(|(d, _)| *d != id);
        for a in todo {
            match a {
                AfterSave::CloseView(v) => self.close_view(cx, v, true),
                AfterSave::Quit | AfterSave::CloseAll => {}
            }
        }
        self.continue_batch(cx);
    }

    /// Quit / close-all "Save All": save the dirty documents one after the other (each
    /// may prompt: Save As path, conflict), then quit / close everything. Any cancel or
    /// failure stops the flow.
    pub fn continue_batch(&mut self, cx: &mut Cx) {
        if !self.pending_quit && self.pending_close_all.is_none() {
            return;
        }
        let busy = self.docs.iter().any(|d| d.saving.is_some()) || !self.save_requests.is_empty() || !self.queued_writes.is_empty() || self.quick.is_some() || self.modal.is_some() || self.dialogs.is_open();
        if busy {
            return;
        }
        let mut dirty: Vec<(bool, DocId)> = self.docs.iter().filter(|d| d.is_dirty()).map(|d| (!d.is_file(), d.id)).collect();
        dirty.sort();
        match dirty.first() {
            Some(&(_, id)) => {
                if !self.save_doc(cx, id, SaveKind::ClosePrompt) {
                    let t = self.docs.get(id).map(|d| d.title()).unwrap_or_default();
                    self.notify(Level::Warning, &format!("'{t}' could not be saved."));
                    self.pending_quit = false;
                    self.pending_close_all = None;
                }
            }
            None => {
                if let Some(then) = self.pending_close_all.take() {
                    self.force_close_all(cx);
                    self.run_after_close_all(cx, then);
                }
                if self.pending_quit {
                    self.quit_now(cx);
                }
            }
        }
    }

    pub(super) fn on_save_failed(&mut self, cx: &mut Cx, doc_id: DocId, e: SaveFailure) {
        let title = self.docs.get(doc_id).map(|d| d.title()).unwrap_or_default();
        let kind = self.save_kinds.remove(&doc_id).unwrap_or(SaveKind::Manual);
        self.pending_quit = false;
        self.pending_close_all = None;
        if kind.silent() {
            // Autosave never pops a dialog.
            self.after_save.retain(|(d, _)| *d != doc_id);
            log::warn!("autosave of '{title}' failed: {e:?}");
            return;
        }
        match e {
            SaveFailure::ReadOnly => {
                self.show_modal(Modal::new(
                    &format!("Failed to save '{title}': the file is read-only."),
                    "Select 'Overwrite' to attempt to remove protection.",
                    &["Overwrite", "Cancel"],
                    1,
                    move |wb, cx, c| {
                        if c == 0 {
                            wb.write_doc(cx, doc_id, SaveRequest { kind, opts: SaveOptions::new().with_overwrite_readonly(true), target: None, remote_target: None });
                        } else {
                            wb.save_cancelled(doc_id);
                        }
                    },
                )
                .irreversible(0)
                .for_doc(doc_id));
            }
            SaveFailure::Lossy => {
                self.show_modal(Modal::new(
                    &format!("'{title}' was opened with invalid characters."),
                    "Saving will replace undecodable bytes with U+FFFD.",
                    &["Save Anyway", "Cancel"],
                    1,
                    move |wb, cx, c| {
                        if c == 0 {
                            wb.write_doc(cx, doc_id, SaveRequest { kind, opts: SaveOptions::new().with_allow_lossy(true), target: None, remote_target: None });
                        } else {
                            wb.save_cancelled(doc_id);
                        }
                    },
                )
                .for_doc(doc_id));
            }
            SaveFailure::Other(msg) => {
                self.after_save.retain(|(d, _)| *d != doc_id);
                self.notify(Level::Error, &format!("Failed to save '{title}': {msg}"));
            }
            // Remote: never a dialog — a toast that does not block typing, with Reconnect.
            SaveFailure::NotConnected(label) => {
                self.after_save.retain(|(d, _)| *d != doc_id);
                crate::host::ui::save_offline(self, &title, &label);
            }
            SaveFailure::RemoteIncomplete { why, maybe_written } => {
                self.after_save.retain(|(d, _)| *d != doc_id);
                let msg = if maybe_written {
                    format!("Saving '{title}' did not complete: {why}. The file may already hold your changes; the editor keeps them and checks the file again when the server answers.")
                } else {
                    format!("Saving '{title}' did not complete: {why}. The file was not changed; your changes are kept.")
                };
                log::warn!("{msg}");
                crate::host::ui::save_incomplete(self, &msg);
            }
        }
        cx.request_redraw();
    }

    /// File: Save All (untitled documents prompt for a path one after the other).
    pub fn save_all_dirty(&mut self, cx: &mut Cx, prompt: bool) {
        let ids: Vec<DocId> = self
            .docs
            .iter()
            .filter(|d| d.is_dirty() && d.saving.is_none() && !d.is_virtual() && d.is_file())
            .map(|d| d.id)
            .collect();
        // Documents restored from a crash and not kept yet are saved only when confirmed.
        let (restored, ids): (Vec<DocId>, Vec<DocId>) = ids.into_iter().partition(|id| self.journal.is_undecided(*id));
        for id in ids {
            self.save_doc(cx, id, SaveKind::SaveAll);
        }
        if !restored.is_empty() {
            let names: Vec<String> = restored.iter().filter_map(|id| self.docs.get(*id).map(|d| d.title())).collect();
            let n = names.len();
            self.show_modal(Modal::new(
                &format!("Also save {n} document{} restored from a previous session?", if n == 1 { "" } else { "s" }),
                &format!("{}. Their restored text has not been kept yet; saving writes it over the file{}.", crate::pathfmt::path_list(&names, 10), if n == 1 { "" } else { "s" }),
                &["Save Them Too", "Skip Them"],
                1,
                move |wb, cx, c| {
                    if c == 0 {
                        for id in restored {
                            wb.journal.decide_by_save(id);
                            wb.save_doc(cx, id, SaveKind::SaveAll);
                        }
                    }
                },
            ));
        }
        let untitled = self.docs.iter().find(|d| d.is_dirty() && !d.is_file()).map(|d| d.id);
        if prompt && let Some(id) = untitled {
            self.save_doc(cx, id, SaveKind::SaveAs);
        }
    }

    /// `files.autoSave` (afterDelay timer, focus change): silent, skips what it must not touch.
    pub fn autosave(&mut self, cx: &mut Cx) {
        let ids: Vec<DocId> = self.docs.iter().filter(|d| d.is_dirty() && d.is_file()).map(|d| d.id).collect();
        for id in ids {
            self.save_doc(cx, id, SaveKind::AutoSave);
        }
    }

    // ------------------------------------------------------------------ quit

    /// A dirty document's name in the save prompts' list of restored documents (a restore
    /// from damaged recovery data is marked).
    fn dirty_label(&self, d: &crate::docs::Document) -> String {
        if self.journal.is_undecided_damaged(d.id) {
            format!("{} (recovery data damaged)", d.title())
        } else {
            d.title()
        }
    }

    pub fn request_quit(&mut self, cx: &mut Cx) {
        // A system file dialog open: close it first (its purpose is cancelled, a Save As
        // stops), then the usual flow.
        crate::dialogs::cancel_open(self);
        let ids: Vec<DocId> = self.docs.iter().filter(|d| d.is_dirty()).map(|d| d.id).collect();
        if ids.is_empty() {
            self.quit_now(cx);
            return;
        }
        // The documents listed (restored, not yet reviewed ones separately, damaged marked).
        let (detail, restored) = self.dirty_prompt_detail(&ids);
        // Unsaved remote documents while their host is unreachable cannot be saved: offer to
        // quit KEEPING their recovery journals (offered again at the next connect). Keeping
        // writes nothing, so it stays the safe default even with restored documents listed.
        let offline_remote = self.docs.remote_generation().is_none() && self.docs.iter().any(|d| d.is_dirty() && d.is_remote());
        if offline_remote {
            let label = self.docs.remote_ident.as_ref().map(|i| i.label.clone()).unwrap_or_else(|| "WSL".into());
            self.show_modal(
                Modal::new(
                    &format!("Do you want to save the changes to {} file(s)?", ids.len()),
                    &format!("{detail} Not connected to {label}: its files cannot be saved now. Quit and keep the changes as recovery data (they are offered again the next time you connect), or discard them."),
                    &["Quit and Keep Changes", "Don't Save", "Cancel"],
                    2,
                    move |wb, cx, c| match c {
                        0 => wb.quit_keep_journals(cx),
                        1 => {
                            // The press that lets the listed documents' recovery data go.
                            wb.journal.dont_save_pressed(&wb.docs, &ids);
                            wb.quit_now(cx)
                        }
                        _ => wb.pending_quit = false,
                    },
                )
                .safe_default(0)
                .irreversible(1),
            );
            cx.request_redraw();
            return;
        }
        let m = Modal::new(
            &format!("Do you want to save the changes to {} file(s)?", ids.len()),
            &detail,
            &["Save All", "Don't Save", "Cancel"],
            2,
            move |wb, cx, c| match c {
                0 => {
                    wb.pending_quit = true;
                    wb.continue_batch(cx);
                }
                1 => {
                    // The press that lets the listed documents' recovery data go.
                    wb.journal.dont_save_pressed(&wb.docs, &ids);
                    wb.quit_now(cx)
                }
                _ => wb.pending_quit = false,
            },
        );
        // Restored documents not yet reviewed: no default that writes them.
        let m = if restored { m } else { m.safe_default(0) };
        self.show_modal(m.irreversible(1));
        cx.request_redraw();
    }

    /// The end of a run nobody attends (`FERRUM_EXIT_AFTER`, the end of a windowed script):
    /// no prompt was answered, so nothing is decided about unsaved work — like the end of a
    /// headless script, journals of unsaved documents stay, except the ones this run created
    /// itself in its own private state folder (`Journal::remove_session_files`).
    pub fn quit_unattended(&mut self, cx: &mut Cx) {
        self.save_session();
        if let Err(e) = self.store.save() {
            log::warn!("saving state: {e:#}");
        }
        self.shutdown_services();
        self.journal.remove_session_files();
        self.quit_requested = true;
        cx.quit();
    }

    /// Quit without deciding about unsaved documents: their journals are flushed and KEPT
    /// (made durable by `shutdown_services`), so the next start (and, for remote documents,
    /// the next connect) offers them again.
    pub fn quit_keep_journals(&mut self, cx: &mut Cx) {
        self.journal.flush(&mut self.docs, true);
        self.save_session();
        if let Err(e) = self.store.save() {
            log::warn!("saving state: {e:#}");
        }
        self.shutdown_services();
        self.quit_requested = true;
        self.keep_journals_at_exit = true;
        cx.quit();
    }

    pub fn quit_now(&mut self, cx: &mut Cx) {
        // The user decided about every unsaved document (or there were none): no journal
        // survives a clean quit.
        self.journal.quit(&mut self.docs);
        self.save_session();
        if let Err(e) = self.store.save() {
            log::warn!("saving state: {e:#}");
        }
        self.shutdown_services();
        self.quit_requested = true;
        cx.quit();
    }

    /// Stop every shell and language server at exit: all concurrently, with ONE overall bound
    /// (`QUIT_BOUND`) on how long the UI waits; whatever is still shutting down then keeps
    /// going on its own detached reaper thread. Returns how long it waited.
    pub fn shutdown_services(&mut self) -> Duration {
        let t0 = Instant::now();
        // Never waits: the dialog thread is detached and its helper / window is closed.
        crate::dialogs::cancel_open(self);
        let terms = crate::terminal::take_terminals(self);
        let mgr = crate::lsp::take_manager(self);
        let agents = crate::agent::begin_shutdown(self);
        let (tx, rx) = crossbeam_channel::unbounded::<()>();
        let mut pending = 0usize;
        for t in terms {
            let tx = tx.clone();
            if std::thread::Builder::new()
                .name("ferrum-quit-term".into())
                .spawn(move || {
                    t.shutdown_blocking(Duration::from_millis(300));
                    let _ = tx.send(());
                })
                .is_ok()
            {
                pending += 1;
            }
        }
        if let Some(mut m) = mgr {
            let tx = tx.clone();
            if std::thread::Builder::new()
                .name("ferrum-quit-lsp".into())
                .spawn(move || {
                    m.shutdown_blocking(Duration::from_millis(1000));
                    let _ = tx.send(());
                })
                .is_ok()
            {
                pending += 1;
            }
        }
        // Meanwhile (the servers and shells are already stopping): whatever is pending is
        // journaled and the writer stops (journals of documents with unsaved changes stay: no
        // decision was made).
        self.journal.shutdown(&mut self.docs);
        let deadline = t0 + QUIT_BOUND;
        for _ in 0..pending {
            if rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).is_err() {
                break;
            }
        }
        crate::agent::finish_shutdown(agents, t0 + ferrum_agent::connection::STOP_BOUND);
        t0.elapsed()
    }

    // ------------------------------------------------------------------ groups

    pub fn split_editor(&mut self, cx: &mut Cx) {
        let Some(view) = self.active_view() else { return };
        let (doc_id, sels, scroll) = (view.doc, view.sels.clone(), view.scroll.value());
        if self.groups.len() >= 3 {
            return;
        }
        let vid = self.alloc_view_id();
        let mut v = EditorView::new(vid, doc_id);
        v.sels = sels;
        v.scroll.jump(scroll);
        if let Some(d) = self.docs.get_mut(doc_id) {
            d.views += 1;
        }
        let mut g = EditorGroup::new();
        g.add(Tab { view: v, preview: false }, |_| false);
        let at = self.active_group + 1;
        self.groups.insert(at, g);
        self.group_weights = vec![1.0; self.groups.len()];
        self.active_group = at;
        self.focus = Focus::Editor;
        cx.request_redraw();
    }

    pub fn focus_group(&mut self, i: usize, cx: &mut Cx) {
        if i < self.groups.len() {
            self.active_group = i;
            self.focus = Focus::Editor;
            self.reset_blink(cx);
        } else if i == self.groups.len() && self.active_view().is_some() {
            self.split_editor(cx);
        }
    }

    // ------------------------------------------------------------------ session

    pub fn schedule_session_save(&mut self, cx: &mut Cx) {
        if !self.headless {
            self.timers.request(cx, std::time::Duration::from_secs(2), super::TIMER_SESSION);
        }
    }

    /// Persist open tabs / layout for the current workspace.
    pub fn save_session(&mut self) {
        if self.workspace.as_ref().is_some_and(|w| w.root.is_remote()) {
            self.save_remote_session();
            self.save_ui_state();
            return;
        }
        let Some(root) = self.workspace.as_ref().and_then(|w| w.local_root()) else {
            self.save_ui_state();
            return;
        };
        let mut tabs = Vec::new();
        let mut active = None;
        for (gi, g) in self.groups.iter().enumerate() {
            for (ti, t) in g.tabs.iter().enumerate() {
                let Some(d) = self.docs.get(t.view.doc) else { continue };
                if d.is_virtual() {
                    continue;
                }
                let Some(p) = d.path() else { continue };
                let head = t.view.sels.primary().head;
                let (line, column) = if d.is_ready() {
                    let pt = d.buffer.offset_to_point(head);
                    let col = d.buffer.slice(d.buffer.line_start(pt.row)..head).chars().count() as u32;
                    (pt.row, col)
                } else {
                    (0, 0)
                };
                if gi == self.active_group && ti == g.active {
                    active = Some(tabs.len());
                }
                tabs.push(TabState {
                    path: p.to_path_buf(),
                    line,
                    column,
                    scroll_top: t.view.scroll.value(),
                    pinned: !t.preview,
                });
            }
        }
        let expanded: Vec<PathBuf> = self
            .workspace
            .as_ref()
            .map(|w| w.tree.expanded_paths().into_iter().filter_map(|p| p.as_local().map(Path::to_path_buf)).collect())
            .unwrap_or_default();
        let ws = self.store.state.workspace_mut(&root);
        ws.open_tabs = tabs;
        ws.active_tab = active;
        ws.expanded_dirs = expanded;
        if !self.headless {
            self.store.state.window = Some(ferrum_workspace::state::WindowState {
                width: self.size.w as u32,
                height: self.size.h as u32,
                ..Default::default()
            });
        }
        self.store.save_in_background();
        self.save_ui_state();
    }

    /// Sessions of a remote folder: the same `TabState`s, keyed in `state.json` by the
    /// folder's remote key (`wsl+Ubuntu:/home/me/proj`); tab paths are the remote keys of the
    /// files (never a local path).
    fn save_remote_session(&mut self) {
        let Some(ws) = self.workspace.as_ref() else { return };
        let Some(r) = self.host.remote() else { return };
        let Some(root) = ws.root.as_remote() else { return };
        let root_key = r.key_of(root);
        let mut tabs = Vec::new();
        let mut active = None;
        for (gi, g) in self.groups.iter().enumerate() {
            for (ti, t) in g.tabs.iter().enumerate() {
                let Some(d) = self.docs.get(t.view.doc) else { continue };
                let Some(rp) = d.remote.as_ref() else { continue };
                let head = t.view.sels.primary().head;
                let (line, column) = if d.is_ready() {
                    let pt = d.buffer.offset_to_point(head);
                    (pt.row, d.buffer.slice(d.buffer.line_start(pt.row)..head).chars().count() as u32)
                } else {
                    (0, 0)
                };
                if gi == self.active_group && ti == g.active {
                    active = Some(tabs.len());
                }
                tabs.push(TabState { path: PathBuf::from(r.key_of(rp)), line, column, scroll_top: t.view.scroll.value(), pinned: !t.preview });
            }
        }
        let expanded: Vec<PathBuf> = ws.tree.expanded_paths().into_iter().filter_map(|p| p.as_remote().map(|x| PathBuf::from(r.key_of(x)))).collect();
        let st = self.store.state.remote_workspace_mut(&root_key);
        st.open_tabs = tabs;
        st.active_tab = active;
        st.expanded_dirs = expanded;
        self.store.save_in_background();
    }

    /// Reopen the tabs of the remote folder's last session (after the folder opened on a
    /// connected host; the documents load through the server).
    pub(crate) fn restore_remote_session(&mut self, cx: &mut Cx) {
        let Some(r) = self.host.remote() else { return };
        let Some(root) = self.workspace.as_ref().and_then(|w| w.root.as_remote().cloned()) else { return };
        let root_key = r.key_of(&root);
        let prefix = format!("{}:", r.key_prefix());
        let Some(st) = self.store.state.remote_workspace(&root_key).cloned() else { return };
        let parse = |k: &std::path::Path| -> Option<ferrum_remote::RemotePath> {
            let k = k.to_str()?.strip_prefix(&prefix)?;
            crate::host::launch::percent_decoded_path(k)
        };
        for d in &st.expanded_dirs {
            if let (Some(p), Some(w)) = (parse(d), self.workspace.as_mut()) {
                w.pending_expand.push(crate::host::HostPath::Remote(p));
            }
        }
        let mut active_vid = None;
        for (i, t) in st.open_tabs.iter().enumerate() {
            let Some(p) = parse(&t.path) else { continue };
            if self.docs.by_remote(&p).is_some() {
                continue;
            }
            let doc = self.docs.open_remote(&p);
            let vid = self.open_doc(cx, doc, OpenOptions { preview: !t.pinned, goto: Some((t.line + 1, t.column + 1)), scroll_top: Some(t.scroll_top), focus: true, group: Some(0) });
            if st.active_tab == Some(i) {
                active_vid = vid;
            }
        }
        if let Some(v) = active_vid
            && let Some(i) = self.groups[0].index_of_view(v)
        {
            self.groups[0].activate(i);
        }
    }

    fn restore_session(&mut self, cx: &mut Cx) {
        let Some(root) = self.workspace.as_ref().and_then(|w| w.local_root()) else { return };
        let Some(ws) = self.store.state.workspace(&root).cloned() else { return };
        for d in &ws.expanded_dirs {
            if let Some(w) = self.workspace.as_mut()
                && d.is_dir()
            {
                w.tree.expand(&crate::host::HostPath::Local(d.clone()));
            }
        }
        let mut active_vid = None;
        for (i, t) in ws.open_tabs.iter().enumerate() {
            if !t.path.is_file() {
                continue;
            }
            let vid = self.open_file(
                cx,
                &t.path,
                OpenOptions {
                    preview: !t.pinned,
                    goto: Some((t.line + 1, t.column + 1)),
                    scroll_top: Some(t.scroll_top),
                    focus: true,
                    group: Some(0),
                },
            );
            if ws.active_tab == Some(i) {
                active_vid = vid;
            }
        }
        if let Some(v) = active_vid
            && let Some(i) = self.groups[0].index_of_view(v)
        {
            self.groups[0].activate(i);
        }
    }

    fn ui_state_path() -> PathBuf {
        ferrum_workspace::settings::config_dir().join("ui-state.json")
    }

    fn read_ui_state() -> Value {
        ferrum_workspace::safe_read::read_to_string(&Self::ui_state_path(), &ferrum_workspace::safe_read::ReadPolicy::config())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_else(|| json!({}))
    }

    fn save_ui_state(&self) {
        let mut v = Self::read_ui_state();
        let layout = json!({
            "sidebarWidth": self.sidebar.size,
            "sidebarVisible": self.sidebar.visible,
            "panelHeight": self.panel.size,
            "panelVisible": self.panel.visible,
            "activePanel": self.panel.active_id(),
            "auxiliaryBarWidth": self.aux.size,
            "auxiliaryBarVisible": self.aux.visible,
        });
        if let Some(obj) = v.as_object_mut() {
            obj.insert("recentCommands".into(), json!(self.recent_commands));
            if let Some(ws) = &self.workspace {
                let key = crate::host::ui::trust_key(&self.host, &ws.root);
                let entry = obj.entry("workspaces").or_insert_with(|| json!({}));
                if let Some(e) = entry.as_object_mut() {
                    e.insert(
                        key,
                        json!({
                            "layout": layout,
                            "recentFiles": if ws.root.is_remote() { Vec::new() } else { self.recent_files.iter().take(20).map(|p| p.to_string_lossy()).collect::<Vec<_>>() },
                        }),
                    );
                }
            } else {
                obj.insert("layout".into(), layout);
            }
        }
        let path = Self::ui_state_path();
        if let Ok(text) = serde_json::to_string_pretty(&v)
            && let Err(e) = ferrum_workspace::util::write_atomic(&path, text.as_bytes())
        {
            log::warn!("saving {}: {e}", path.display());
        }
    }

    pub(super) fn load_ui_state_global(&mut self) {
        let v = Self::read_ui_state();
        if let Some(a) = v.get("recentCommands").and_then(Value::as_array) {
            self.recent_commands = a.iter().filter_map(|s| s.as_str().map(String::from)).collect();
        }
        if let Some(l) = v.get("layout") {
            self.apply_layout_state(l);
        }
    }

    pub(crate) fn load_ui_state_workspace(&mut self) {
        let Some(ws) = self.workspace.as_ref() else { return };
        let root = crate::host::ui::trust_key(&self.host, &ws.root);
        let v = Self::read_ui_state();
        let Some(w) = v.get("workspaces").and_then(|w| w.get(&root)).cloned() else { return };
        if let Some(l) = w.get("layout") {
            self.apply_layout_state(l);
        }
        if let Some(a) = w.get("recentFiles").and_then(Value::as_array) {
            self.recent_files = a
                .iter()
                .filter_map(|s| s.as_str().map(PathBuf::from))
                .filter(|p| p.is_file())
                .collect();
        }
    }

    fn apply_layout_state(&mut self, l: &Value) {
        if let Some(w) = l.get("sidebarWidth").and_then(Value::as_f64) {
            self.sidebar.size = (w as f32).clamp(120.0, 1200.0);
        }
        if let Some(b) = l.get("sidebarVisible").and_then(Value::as_bool) {
            self.sidebar.visible = b;
        }
        if let Some(h) = l.get("panelHeight").and_then(Value::as_f64) {
            self.panel.size = (h as f32).clamp(80.0, 2000.0);
        }
        if let Some(b) = l.get("panelVisible").and_then(Value::as_bool) {
            self.panel.visible = b;
        }
        if let Some(w) = l.get("auxiliaryBarWidth").and_then(Value::as_f64) {
            self.aux.size = (w as f32).clamp(220.0, 1600.0);
        }
        if let Some(b) = l.get("auxiliaryBarVisible").and_then(Value::as_bool) {
            self.aux.visible = b;
        }
        if let Some(id) = l.get("activePanel").and_then(Value::as_str)
            && let Some(i) = self.panel.index_of(id)
        {
            self.panel.active = i;
        }
    }
}

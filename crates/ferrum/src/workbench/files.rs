//! Opening, closing, saving files; folders; split groups; session save / restore.
//!
//! **Save pipeline** — every save (Save, Save As, Save All, both autosave modes, the
//! close prompt's Save, quit's Save All) goes through [`Workbench::save_doc`], which puts a
//! request on the document's **operation lane** (`docs::lane`): the request carries only the
//! intent. When it reaches the head of the lane ([`Workbench::prepare_save`]) it is prepared
//! from the document as it is THEN: skip rules (autosave never touches lossy / read-only /
//! conflicted / deleted documents and never pops a dialog; Save All skips conflicted ones)
//! → `will_save` participants (format on save with the bounded wait, then trim trailing
//! whitespace / final newline, all through `apply_edits`) → conflict check (manual saves
//! ask Overwrite / Compare / Cancel) → Save As rebind → the journal's saved-record slot →
//! write on a worker (which checks the file's identity before writing and before the
//! rename into place) → `Saved` event. Reverts, re-reads and renames of the file are
//! requests on the same lane: one operation at a time, in order.
//!
//! **Lifecycle** — closing editors, switching folders (Open Folder, Open Recent, folder
//! drop, opening a directory) and quitting share one unsaved-changes flow; nothing closes
//! a dirty buffer unless the user chose Don't Save. Explorer / LSP / git moves and deletes
//! rebind open documents ([`Workbench::files_moved`], [`Workbench::files_deleted`]).

use super::{AfterCloseAll, AfterSave, ClosedEditor, Focus, Workbench, make_workspace};
use crate::docs::bus::{DocEvent, EditOrigin};
use crate::docs::lane::{MoveExec, MoveRequest, Req, SaveReq, Token};
use crate::docs::{DocId, SaveFailure};
use crate::host::HostPath;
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
/// A file operation of the script executor finished (`to`: a rename's target; `None`: a
/// delete).
pub struct ScriptOpDone {
    pub from: HostPath,
    pub to: Option<HostPath>,
    pub result: Result<(), String>,
}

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

pub use crate::docs::lane::SaveKind;

/// A lane operation running longer than this is shown in the status bar.
pub const LANE_STATUS_AFTER: Duration = Duration::from_millis(800);

/// How long quit waits for saves still being written before it asks (Wait / Quit Anyway).
pub const QUIT_SAVE_WAIT: Duration = Duration::from_secs(4);

/// The identity of a path in the move book: its parent canonical, its own name as given
/// (the file may not exist any more / yet; a symlink is the link, not its target).
pub fn move_key(p: &HostPath) -> HostPath {
    match p {
        HostPath::Local(l) => HostPath::Local(match (l.parent(), l.file_name()) {
            (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => crate::docs::normalize_path(parent).join(name),
            _ => crate::docs::normalize_path(l),
        }),
        HostPath::Remote(r) => HostPath::Remote(crate::host::path::normalize_remote(r)),
    }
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

/// The close prompt's detail for a recovered copy the user opened (exact text: tests and
/// docs quote it).
pub fn recovered_copy_close_detail(title: &str) -> String {
    format!("'{title}' is a recovered copy of unsaved changes from a previous session. Save writes it to a file; Don't Save discards it and deletes its recovery data — the only place this text is kept.")
}

/// The recovered copies in a close-all / quit prompt.
pub fn recovered_copies_detail(names: &[String]) -> String {
    let n = names.len();
    format!(
        "Recovered {} from a previous session: {}. Don't Save discards {} and deletes {} recovery data — the only place {} text is kept.",
        if n == 1 { "copy" } else { "copies" },
        crate::pathfmt::path_list(names, 10),
        if n == 1 { "it" } else { "them" },
        if n == 1 { "its" } else { "their" },
        if n == 1 { "this" } else { "their" }
    )
}

/// The `path` of a pane tab in the saved window state (`ferrum-pane:settings`: never a
/// file path, which is absolute).
const PANE_PATH_PREFIX: &str = "ferrum-pane:";

impl Workbench {
    pub(crate) fn open_start_paths(&mut self, cx: &mut Cx) {
        // `--remote wsl+<distro> <path>` / `--folder-uri`: the window starts on that host.
        // `--join <link>`: an empty window joins the session in place.
        // `--open-url <ferrum://...>`: the join prompt with the link (never a join by itself).
        if let Some(u) = self.start.open_url.take() {
            match u {
                crate::collab::url::UrlArg::Join(link) => crate::collab::commands::prompt_join_with(self, cx, Some(link)),
                crate::collab::url::UrlArg::Refused(why) => self.notify(crate::notify::Level::Error, why),
                crate::collab::url::UrlArg::Off => self.notify_feature_off(crate::features::Feature::Collaboration),
            }
            return;
        }
        if let Some(link) = self.start.join.take() {
            crate::collab::guest::start_join(self, cx, &link);
            return;
        }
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
    pub(crate) fn open_folder_now(&mut self, cx: &mut Cx, root: &Path, restore: bool) {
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
        // Agent Mode opens the folder light: dormant services, the
        // user settings layer only, no session restore, no tabs closed (none are on screen;
        // dirty documents of the previous folder stay with their journal).
        let agent = self.mode == crate::agent_mode::WindowMode::Agent;
        if self.workspace.is_some() && !agent {
            if self.docs.iter().any(|d| d.is_dirty()) {
                // Never force-close a dirty buffer: back to the prompt.
                self.close_all_then(cx, AfterCloseAll::OpenFolder(root, restore));
                return;
            }
            self.save_session();
            crate::collab::window_closing(self);
            self.force_close_all(cx);
        }
        // Servers of the previous folder (or of loose files) never outlive a folder switch:
        // whatever the new folder allows is started again by the next reconcile.
        crate::lsp::stop_all(self, "folder switched");
        crate::agent::stop_all(self, "folder switched");
        crate::agent::history::folder_left(self);
        // Dialogs about the previous folder (the trust prompt...) never apply to this one.
        self.drop_folder_modals(&crate::host::HostPath::Local(root.clone()));
        crate::trust::set_open_folder(Some(&root));
        // (a scratch folder of Agent Mode: never trusted, never prompted; agents allowed)
        self.trust = crate::trust::TrustState::of_local_folder(&root);
        let trusted = self.trust.trusted;
        // Agent Mode loads no workspace settings layer until Open in Editor.
        self.settings = if agent { crate::trust::load_settings(None, true) } else { crate::trust::load_settings(Some(&root), trusted) };
        // No watcher yet (it could not be created): try again for this folder.
        self.try_start_watcher();
        if let Some(w) = &self.watcher {
            self.settings.watch(w);
        }
        let ws = if agent {
            super::Workspace::dormant(crate::host::HostPath::Local(root.clone()), 0)
        } else {
            make_workspace(&root, &self.waker, self.watcher.as_ref(), &self.settings, trusted)
        };
        self.workspace = Some(ws);
        // the scratch folders of terminal chats that never ran, left: removed when empty
        crate::agent::termchat::release_scratch(self, false);
        self.store.state.add_recent_folder(&root);
        self.apply_settings(cx);
        if agent {
            crate::agent_mode::light::opened(self, cx);
        } else {
            self.load_ui_state_workspace();
            if restore {
                self.restore_session(cx);
            }
            self.am.restored.insert(crate::host::HostPath::Local(root.clone()));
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

    /// Remote development is off and `target` is a remote host: nothing may start (no thread, no
    /// socket, no child). A collaboration guest window is a Collaboration matter and not refused.
    fn remote_refused(&self, target: &crate::host::ui::HostTarget) -> bool {
        use crate::host::{Authority, ui::HostTarget};
        let remote = matches!(target, HostTarget::Remote(a, _) if !matches!(a, Authority::Collab(_)));
        let refused = remote && !self.features.on(crate::features::Feature::Remote);
        if refused {
            log::info!("Remote development is turned off: the connection was not started");
        }
        refused
    }

    /// Switch the window to another host (through the unsaved-changes prompt): connect to a
    /// WSL distribution, reopen a folder there, or go back to the local host.
    pub fn switch_host(&mut self, cx: &mut Cx, target: crate::host::ui::HostTarget) {
        self.switch_host_noted(cx, target, false);
    }

    /// [`Workbench::switch_host`]; `from_settings`: the settings turned Remote off, and the window
    /// says so when the switch completes (never if the prompt is cancelled).
    pub(crate) fn switch_host_noted(&mut self, cx: &mut Cx, target: crate::host::ui::HostTarget, from_settings: bool) {
        if self.remote_refused(&target) {
            return;
        }
        self.close_all_then(cx, AfterCloseAll::SwitchHost(target, from_settings));
    }

    /// [`Workbench::switch_host`] once nothing unsaved would be lost.
    pub(crate) fn switch_host_now(&mut self, cx: &mut Cx, target: crate::host::ui::HostTarget) {
        self.switch_host_now_noted(cx, target, false);
    }

    fn switch_host_now_noted(&mut self, cx: &mut Cx, target: crate::host::ui::HostTarget, from_settings: bool) {
        use crate::host::ui::HostTarget;
        if self.remote_refused(&target) {
            return;
        }
        if self.docs.iter().any(|d| d.is_dirty()) {
            self.close_all_then(cx, AfterCloseAll::SwitchHost(target, from_settings));
            return;
        }
        if self.workspace.is_some() {
            self.save_session();
        }
        // The session of this window ends with its folder.
        crate::collab::window_closing(self);
        self.force_close_all(cx);
        crate::lsp::stop_all(self, "host switched");
        crate::agent::stop_all(self, "host switched");
        crate::agent::history::folder_left(self);
        // Shells of the old host never outlive the switch.
        for t in crate::terminal::take_terminals(self) {
            drop(t);
        }
        self.workspace = None;
        // Language servers asked for, being fetched for or being sent to the old host: while
        // it is still the window's host, so what is said names it.
        crate::components::language_servers::host_switched(self);
        crate::host::shutdown(&mut self.host);
        crate::lsp::host_left(self);
        self.docs.detach_remote("the window left the remote host");
        self.docs.remote_ident = None;
        self.docs.collab = None;
        self.toasts.dismiss_key(crate::host::ui::TOAST_DISCONNECTED);
        self.toasts.dismiss_key(crate::host::ui::TOAST_FAILED);
        self.toasts.dismiss_key(crate::host::ui::TOAST_MNT);
        // The prompt for the old window's server: nothing here waits for it any more.
        self.toasts.dismiss_key(crate::components::server::TOAST);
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
        // a scratch folder of Agent Mode on that host (the server's fact, protocol 15): never
        // trusted, never prompted, agents allowed
        let scratch = !self.host.is_collab() && self.host.remote().and_then(|r| r.facts.as_ref()).is_some_and(|f| f.scratch && f.canonical == root);
        let decision = if scratch { crate::trust::Decision::Untrusted } else { crate::trust::decide_remote_folder(self) };
        let trusted = decision == crate::trust::Decision::Trusted;
        let was = self.trust.trusted;
        self.trust = crate::trust::TrustState { root: Some(host_root.clone()), trusted, decided: decision != crate::trust::Decision::Undecided, scratch };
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
        let agent = self.mode == crate::agent_mode::WindowMode::Agent;
        let ws = if agent { super::Workspace::dormant(host_root.clone(), generation) } else { super::make_remote_workspace(&conn, generation, &root, &self.waker, &self.settings, trusted) };
        self.workspace = Some(ws);
        // Restore the explorer after a reconnect (each folder once its parent is listed).
        let expanded = self.host.remote_mut().map(|r| std::mem::take(&mut r.restore_expanded)).unwrap_or_default();
        if let Some(ws) = self.workspace.as_mut() {
            ws.pending_expand = expanded.into_iter().map(crate::host::HostPath::Remote).collect();
        }
        // A guest writes no recent-folder entry and no session.
        if let Some(key) = self.host.remote().filter(|r| !r.is_collab()).map(|r| r.key_of(&root)) {
            self.store.state.add_recent_remote_folder(&key);
            self.store.save_in_background();
        }
        if !agent {
            crate::host::request_settings(self);
        }
        self.apply_settings(cx);
        if agent {
            crate::agent_mode::light::opened(self, cx);
        } else if !reopen && !self.host.is_collab() {
            self.load_ui_state_workspace();
            self.restore_remote_session(cx);
            self.am.restored.insert(host_root.clone());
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
        let md = self.docs.fs().metadata(path);
        if md.as_ref().is_ok_and(|m| m.is_dir()) {
            self.request_open_folder(cx, path, true);
            return None;
        }
        // Explorer, command line, session restore, drops, quick open, language servers:
        // a FIFO, socket or device is refused before anything reads it.
        if md.is_ok_and(|m| !m.is_file()) {
            let kind = std::fs::metadata(path).map_or("special file", |md| ferrum_workspace::safe_read::kind_name(md.file_type()));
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
            // The system refused the watch (its watch limit, a removed mount): told once;
            // the file is checked when the window regains focus.
            if !w.is_watched(&norm) && norm.parent().is_some_and(|d| self.docs.fs().metadata(d).is_ok()) {
                self.watching_unavailable();
            }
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
                g.tabs[i].id()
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
                let replaceable = |t: &Tab| t.preview && !t.doc().and_then(|d| docs.get(d)).is_some_and(|d| d.is_dirty() && d.views <= 1);
                let (_, replaced) = self.groups[gi].add(Tab::new(view, opts.preview), replaceable);
                if let Some(v) = replaced.and_then(Tab::into_view) {
                    self.release_view(v);
                }
                vid
            }
        };
        if existing.is_some()
            && let Some(pos) = opts.goto
            && let Some(i) = self.groups[gi].index_of_view(vid)
            && let Some(v) = self.groups[gi].tabs[i].view_mut()
        {
            v.goto_on_load = Some(pos);
        }
        self.apply_pending_view_state(doc_id);
        // A loaded document given a tab (the load itself asks otherwise): its grammar group.
        crate::components::grammar_prompt::document_shown(self, doc_id);
        self.active_group = gi;
        if opts.focus {
            self.focus = Focus::Editor;
        }
        self.reset_blink(cx);
        self.schedule_session_save(cx);
        cx.request_redraw();
        Some(vid)
    }

    /// Give `doc` a tab without activating it or moving the focus (a document a
    /// collaboration guest made dirty while the host had no tab for it).
    pub fn open_doc_background(&mut self, doc_id: DocId) {
        if self.groups.iter().any(|g| g.index_of_doc(doc_id).is_some()) || self.groups.is_empty() {
            return;
        }
        let gi = self.active_group.min(self.groups.len() - 1);
        let vid = self.alloc_view_id();
        let view = EditorView::new(vid, doc_id);
        if let Some(d) = self.docs.get_mut(doc_id) {
            d.views += 1;
        }
        self.groups[gi].add_inactive(Tab::new(view, false));
        self.apply_pending_view_state(doc_id);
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
                let Some(v) = t.view_mut() else { continue };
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
        // Folds remembered for this file (same text).
        self.restore_folds(doc_id);
    }

    /// A view was removed from its group: drop the document if nobody shows it.
    pub(crate) fn release_view(&mut self, view: EditorView) {
        let doc_id = view.doc;
        self.remember_view_folds(&view);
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
        self.fold_doc_closed(doc_id);
        let path = self.docs.get(doc_id).and_then(|d| d.host_path());
        if let Some(p) = path.as_ref().and_then(|p| p.as_local())
            && let Some(w) = &self.watcher
        {
            w.unwatch_file(p);
        }
        // Closed: the journal goes only with a proof (clean as a fact, or "Don't Save").
        self.journal.closed(&self.docs, doc_id);
        // Its lane is cancelled explicitly: whatever was queued does not run (the close was
        // the user's decision, or came after the save it waited for); a write already on its
        // way lands on disk by itself. Moves that waited for this lane go on without it.
        let cancelled = self.docs.cancel_lane(doc_id);
        if cancelled.iter().any(Req::is_explicit_save) {
            log::info!("document {doc_id} closed: a save of it that had not started was cancelled");
        }
        self.moves.forget_doc(doc_id);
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
        let Some(doc_id) = self.groups[gi].tabs[ti].doc() else {
            // A pane (the Settings editor): never dirty, closes at once.
            self.groups[gi].remove(ti);
            self.collapse_empty_group(gi);
            self.schedule_session_save(cx);
            cx.request_redraw();
            return;
        };
        let (dirty, last, title) = match self.docs.get(doc_id) {
            Some(d) => (d.is_dirty(), d.views <= 1, d.title()),
            None => (false, true, String::new()),
        };
        // A save of this document is running or queued: the close waits for it — a queued
        // save is never abandoned silently. If the save fails the editor stays open.
        if !force && last && self.docs.save_pending(doc_id) {
            if !self.after_save.contains(&(doc_id, AfterSave::CloseView(vid))) {
                self.after_save.push((doc_id, AfterSave::CloseView(vid)));
            }
            return;
        }
        if dirty && last && !force {
            // A restored document the user has not reviewed: the prompt says so, and no button
            // that writes it is the default (Enter cancels; Save is an explicit choice).
            let restored = self.journal.is_undecided(doc_id);
            // An opened recovered copy: Don't Save deletes the only place its text is
            // kept (its recovery data) — said, and never the default.
            let copy = self.journal.copy_key_of(doc_id).is_some();
            let detail = if restored {
                restored_close_detail(&title, self.journal.is_undecided_damaged(doc_id))
            } else if copy {
                recovered_copy_close_detail(&title)
            } else {
                "Your changes will be lost if you don't save them.".to_string()
            };
            let restored = restored || copy;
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
        if let Some(v) = self.groups[gi].remove(ti).and_then(Tab::into_view) {
            self.release_view(v);
        }
        self.collapse_empty_group(gi);
        self.schedule_session_save(cx);
        cx.request_redraw();
    }

    /// Collapse group `gi` when it is empty and not the only one.
    fn collapse_empty_group(&mut self, gi: usize) {
        if self.groups.get(gi).is_some_and(|g| g.tabs.is_empty()) && self.groups.len() > 1 {
            self.groups.remove(gi);
            self.group_weights.remove(gi.min(self.group_weights.len() - 1));
            self.active_group = self.active_group.min(self.groups.len() - 1);
        }
    }

    pub fn close_active(&mut self, cx: &mut Cx) {
        // The active tab, an editor or a pane.
        if let Some(v) = self.groups.get(self.active_group).and_then(|g| g.active_tab()).map(|t| t.id()) {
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
        let (mut plain, mut restored, mut copies) = (Vec::new(), Vec::new(), Vec::new());
        for d in ids.iter().filter_map(|id| self.docs.get(*id)) {
            if self.journal.is_undecided(d.id) {
                restored.push(self.dirty_label(d));
            } else if self.journal.copy_key_of(d.id).is_some() {
                copies.push(d.title());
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
        // Recovered copies the user opened, listed separately: Don't Save deletes each
        // one's recovery data (the only place its text is kept).
        if !copies.is_empty() {
            if !s.is_empty() {
                s.push(' ');
            }
            s.push_str(&recovered_copies_detail(&copies));
        }
        (s, !restored.is_empty() || !copies.is_empty())
    }

    fn run_after_close_all(&mut self, cx: &mut Cx, then: AfterCloseAll) {
        match then {
            AfterCloseAll::Nothing => {}
            AfterCloseAll::OpenFolder(root, restore) => self.open_folder_now(cx, &root, restore),
            AfterCloseAll::SwitchHost(t, from_settings) => {
                let local = matches!(t, crate::host::ui::HostTarget::Local(None));
                // What this switch ends is read now, while it is still running.
                // (Turned on again meanwhile: nothing was turned off.)
                let note = (from_settings && local && !self.features.on(crate::features::Feature::Remote)).then(|| crate::features::remote_off_notice(self)).flatten();
                self.switch_host_now_noted(cx, t, from_settings);
                if !self.host.is_remote() && let Some(note) = note {
                    self.notify(Level::Info, &note);
                }
            }
        }
    }

    /// Close every editor without asking (the user already decided).
    fn force_close_all(&mut self, cx: &mut Cx) {
        let ids: Vec<ViewId> = self.groups.iter().flat_map(|g| g.tabs.iter().map(|t| t.id())).collect();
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

    /// Ask for a rename / move of `from` to `to` (explorer, language server, script). Open
    /// documents bound to `from` or below it get a Rebind on their lanes: the rename of the
    /// file on disk waits until everything before it on those lanes is done (a save being
    /// written finishes writing the name it was prepared for) — then `exec` performs it and
    /// the documents are rebound ([`Workbench::host_files_moved`]). A second rename of the
    /// same file while the first still waits composes with it (a -> b, b -> c = a -> c).
    /// With no open document involved (or idle lanes) the move starts at once.
    ///
    /// The second request composes only when it names the file being moved —
    /// its source name (still on disk), or its target name while NOTHING else is at that
    /// name — for the same documents and the same executor. A different file that sits at the
    /// target name is its own, independent move; a request that names the moving file in
    /// any other way is refused (`None`), and the user is told.
    pub fn request_move(&mut self, cx: &mut Cx, from: &HostPath, to: &HostPath, exec: MoveExec) -> Option<u64> {
        let (from, to) = (move_key(from), move_key(to));
        // Is `from` the target of a waiting move, and is another file at that name now?
        let waiting_target = self.moves.moves.iter().any(|m| !m.started && !m.delete && m.to == from);
        let on_disk = match &from {
            HostPath::Local(p) => self.docs.fs().symlink_metadata(p).is_ok(),
            // (A remote name cannot be looked at here without a round trip: a document
            // bound to it says a file is there.)
            HostPath::Remote(_) => self.docs.iter().any(|d| d.host_path().as_ref() == Some(&from)),
        };
        let names_moved = waiting_target && !on_disk;
        let docs: Vec<DocId> = self
            .docs
            .iter()
            .filter(|d| !d.is_virtual())
            .filter(|d| {
                let actual = d.host_path().is_some_and(|p| p.starts_with(&from));
                // The name a waiting move will give a document counts only when the request
                // means that document (nothing else has the name).
                actual || (!(waiting_target && on_disk) && self.projected_path(d).is_some_and(|p| p.starts_with(&from)))
            })
            .map(|d| d.id)
            .collect();
        // What is being deleted (or lies under it, or contains it) is not renamed.
        if self.moves.moves.iter().any(|m| m.delete && (from.starts_with(&m.from) || m.from.starts_with(&from) || to.starts_with(&m.from))) {
            let name = crate::pathfmt::middle(&crate::pathfmt::escape(&from.file_name().unwrap_or_default()), 60);
            self.notify(Level::Warning, &format!("'{name}' is being deleted; it was not renamed."));
            return None;
        }
        // The target name belongs to ANOTHER open editor (of a file that is gone, or not
        // saved yet): the moved documents could not be bound to it (one path, one document)
        // and would stay at a name whose file moved away (found by the model test: their
        // next save then re-created the old name). Refused; nothing is renamed.
        // (Also an editor that a rename still waiting will bring to that name.)
        if self.docs.iter().any(|d| !d.is_virtual() && !docs.contains(&d.id) && (d.host_path().is_some_and(|p| p.starts_with(&to)) || self.projected_path(d).is_some_and(|p| p.starts_with(&to)))) {
            let name = crate::pathfmt::middle(&crate::pathfmt::escape(&to.file_name().unwrap_or_default()), 60);
            self.notify(Level::Warning, &format!("'{name}' is open in another editor; close that editor first. Nothing was renamed."));
            return None;
        }
        // A Save As that is still waiting (also held by format on save) will write a file at
        // the source or the target: the rename would take that file away, or bring another
        // file to the name the user chose (the moved document could not be
        // bound to the target and its next save re-created the old name). Refused.
        if let Some((_, t)) = self.docs.pending_save_as_targets().into_iter().map(|(d, t)| (d, move_key(&t))).find(|(_, t)| t.starts_with(&to) || t.starts_with(&from)) {
            let name = crate::pathfmt::middle(&crate::pathfmt::escape(&t.file_name().unwrap_or_default()), 60);
            self.notify(Level::Warning, &format!("'{name}' is about to be written by a Save As that has not finished; nothing was renamed. Try again when it is done."));
            return None;
        }
        let ticket = match self.moves.request(from.clone(), to, exec, docs.clone(), names_moved) {
            MoveRequest::New(t) => {
                for d in docs {
                    self.docs.request(d, Req::Rebind { ticket: t });
                }
                Some(t)
            }
            MoveRequest::Composed(t) => Some(t),
            MoveRequest::Refused => {
                let name = crate::pathfmt::middle(&crate::pathfmt::escape(&from.file_name().unwrap_or_default()), 60);
                self.notify(Level::Warning, &format!("'{name}' is still being renamed or deleted by an earlier request; it was not renamed again. Try again when that is done."));
                None
            }
        };
        self.pump_lanes(cx);
        ticket
    }

    /// The path `d` will be bound to once the moves already waiting are done.
    fn projected_path(&self, d: &crate::docs::Document) -> Option<HostPath> {
        let mut p = d.host_path()?;
        for m in &self.moves.moves {
            if m.docs.contains(&d.id)
                && let Some(n) = p.rebase(&m.from, &m.to)
            {
                p = n;
            }
        }
        Some(p)
    }

    /// The lane of `doc` reached the Rebind of move `ticket`.
    pub(crate) fn move_ready(&mut self, doc: DocId, ticket: u64) {
        if self.moves.get(ticket).is_some() {
            self.moves.lane_ready(ticket, doc);
        } else {
            self.docs.finish_rebind(doc, ticket); // (the move is already over)
        }
    }

    /// The move `ticket` was started by its executor (a language server's job asks).
    pub fn move_started(&self, ticket: u64) -> bool {
        self.moves.get(ticket).is_none_or(|m| m.started)
    }

    /// Perform the moves whose lanes are all ready. Returns whether any was started.
    fn start_ready_moves(&mut self) -> bool {
        let ready = self.moves.take_startable();
        let any = !ready.is_empty();
        for m in ready {
            if m.delete {
                self.perform_delete(&m.from, m.exec);
                continue;
            }
            if m.from == m.to {
                self.move_failed(&m.from); // renamed back before it started: nothing to do
                continue;
            }
            // The target name is NOW the binding of another open editor (a
            // rename that was to take it away failed or was cancelled meanwhile): the moved
            // documents could not follow their file (one path, one document) and their next
            // save would write the old name again. Not performed; the user is told.
            if self.docs.iter().any(|d| !d.is_virtual() && !m.docs.contains(&d.id) && d.host_path().is_some_and(|p| p.starts_with(&m.to))) {
                let (f, t) = (crate::pathfmt::escape(&m.from.file_name().unwrap_or_default()), crate::pathfmt::escape(&m.to.file_name().unwrap_or_default()));
                self.notify(Level::Warning, &format!("'{f}' was not renamed to '{t}': '{t}' is open in another editor. Close that editor first, then rename again."));
                self.move_failed(&m.from);
                continue;
            }
            match m.exec {
                MoveExec::Lsp => {} // its job runs the file operation (`move_started`)
                MoveExec::Tree => {
                    let name = m.to.file_name().unwrap_or_default();
                    let id = self.workspace.as_mut().map_or(0, |ws| ws.tree.rename(&m.from, &name));
                    if id == 0 {
                        self.move_failed(&m.from);
                    }
                }
                MoveExec::Script => match (&m.from, &m.to) {
                    (HostPath::Local(f), HostPath::Local(t)) => {
                        // Through the effects seam (production: performed right here).
                        let (fx, tx, f, t, from, to) = (self.docs.effects().clone(), self.script_ops.0.clone(), f.clone(), t.clone(), m.from.clone(), m.to.clone());
                        self.docs.effects().run_inline(
                            "ferrum-script-move",
                            Box::new(move || {
                                let result = fx.fs().rename_noreplace(&f, &t).map_err(|e| e.to_string());
                                let _ = tx.send(ScriptOpDone { from, to: Some(to), result });
                            }),
                        );
                        self.drain_script_ops();
                    }
                    _ => self.move_failed(&m.from),
                },
            }
        }
        any
    }

    /// The started move of `from` ended (`host_files_moved` rebound its documents, or it
    /// failed): its documents' lanes go on.
    fn move_ended(&mut self, from: &HostPath) {
        let Some(t) = self.moves.started_from(&move_key(from)) else { return };
        // A delete that ended — also one that FAILED because another program had already
        // taken the file away: its documents whose file is not there are marked deleted,
        // whether or not they ever had a file (found by the model test: a document bound by
        // a refused Save As, never written; the auto-save queued behind the failed delete
        // created the file the user had just asked to delete).
        if self.moves.get(t).is_some_and(|m| m.delete)
            && let HostPath::Local(p) = from
        {
            let p = p.clone();
            self.files_deleted(&p);
        }
        if let Some(m) = self.moves.finish(t) {
            for d in m.docs {
                // Watcher events about the file were not acted on while it was being moved
                // (and nobody watched the new name): one stat decides — gone: marked
                // deleted; not the file the document believes: read again.
                self.docs.recheck_after_move(d);
                self.docs.finish_rebind(d, t);
            }
        }
        cancel_note(self);
    }

    /// A rename / move that was started failed: nothing is rebound; the lanes go on.
    pub fn move_failed(&mut self, from: &HostPath) {
        self.move_ended(from);
    }

    /// A waiting move is given up before it started (its job ended): removed.
    pub fn cancel_move(&mut self, ticket: u64) {
        if let Some(m) = self.moves.finish(ticket) {
            for d in m.docs {
                // Watcher events about the file were not acted on while its rename waited
                // at the head of the lane (found by the model test: a file deleted by
                // another program meanwhile was never marked deleted): one stat decides.
                self.docs.recheck_after_move(d);
                self.docs.cancel_rebind(d, ticket);
            }
        }
    }

    /// The executor's part of a delete whose lanes are all ready.
    fn perform_delete(&mut self, path: &HostPath, exec: MoveExec) {
        let trash = self.settings.get_bool("files.enableTrash");
        match exec {
            MoveExec::Tree => {
                let id = self.workspace.as_mut().map_or(0, |ws| if trash { ws.tree.delete(path) } else { ws.tree.delete_permanently(path) });
                if id == 0 {
                    self.move_failed(path);
                }
            }
            // A language server's delete: its edit job runs the file operation (to the trash,
            // contained in the workspace) once it sees the move started (`move_started`).
            MoveExec::Lsp => {}
            MoveExec::Script => match path {
                HostPath::Local(p) => {
                    let (fx, tx, p, from) = (self.docs.effects().clone(), self.script_ops.0.clone(), p.clone(), path.clone());
                    self.docs.effects().run_inline(
                        "ferrum-script-delete",
                        Box::new(move || {
                            let result = fx.fs().remove_all(&p).map_err(|e| e.to_string());
                            let _ = tx.send(ScriptOpDone { from, to: None, result });
                        }),
                    );
                    self.drain_script_ops();
                }
                HostPath::Remote(_) => self.move_failed(path),
            },
        }
    }

    /// The script executor's file operations that finished: the documents are rebound /
    /// marked deleted and the lanes go on, or the failure is said. Returns whether any did.
    pub(crate) fn drain_script_ops(&mut self) -> bool {
        let mut any = false;
        while let Ok(d) = self.script_ops.1.try_recv() {
            any = true;
            match (d.result, d.to) {
                (Ok(()), Some(to)) => self.host_files_moved(&d.from, &to),
                (Ok(()), None) => self.host_files_deleted(&d.from),
                (Err(e), to) => {
                    let what = if to.is_some() { "Rename" } else { "Delete" };
                    self.notify(Level::Error, &format!("{what} failed for {}: {e}", crate::pathfmt::escape(&d.from.display())));
                    self.move_failed(&d.from);
                }
            }
        }
        any
    }

    /// Delete `path` (a file, or a folder with everything below it) through Ferrum: the
    /// explorer's Delete after its confirmation, a script. `exec`: who removes it from the
    /// disk (`Tree`: the explorer's file tree, to the trash when `trash`; `Script`: directly).
    ///
    /// A delete is a LANE operation like a rename. The pending saves of every
    /// open document under `path` are cancelled now (the user confirmed the delete: a save
    /// asked for before it must not bring the file back) — except a write already past its
    /// point of no return, which the delete waits for; then the file is removed and the
    /// documents stay open, marked deleted, with their text (VS Code: an open editor of a
    /// deleted file keeps its content; saving it creates the file again).
    pub fn request_delete(&mut self, cx: &mut Cx, path: &HostPath, exec: MoveExec) -> Option<u64> {
        let path = move_key(path);
        // The documents at the path now — and those a rename that is waiting or in flight
        // will bring there (found by the model test: a folder renamed a moment ago and then
        // deleted under its new name; the documents' pending saves re-created it).
        let docs: Vec<DocId> = self
            .docs
            .iter()
            .filter(|d| !d.is_virtual())
            .filter(|d| d.host_path().is_some_and(|p| p.starts_with(&path)) || self.projected_path(d).is_some_and(|p| p.starts_with(&path)))
            .map(|d| d.id)
            .collect();
        let ticket = match self.moves.request_delete(path.clone(), exec, docs.clone()) {
            MoveRequest::New(t) => t,
            _ => {
                let name = crate::pathfmt::middle(&crate::pathfmt::escape(&path.file_name().unwrap_or_default()), 60);
                self.notify(Level::Warning, &format!("'{name}' is still being renamed or deleted by an earlier request; it was not deleted. Try again when that is done."));
                return None;
            }
        };
        for d in docs {
            if self.docs.cancel_saves(d) {
                self.save_requests.remove(&d);
            }
            self.save_kinds.remove(&d);
            self.after_save.retain(|(x, _)| *x != d);
            self.docs.request(d, Req::Rebind { ticket });
            // A quit / close-all that was saving everything stops (found by the model
            // test: its "Save All" was pressed before the delete and would have saved the
            // document — bringing the deleted file back): the user quits again and decides.
            self.pending_quit = false;
            self.quit_decided = false;
            self.pending_close_all = None;
            self.status.remove("status.quitting");
        }
        self.pump_lanes(cx);
        Some(ticket)
    }

    /// Files moved on disk (explorer rename / move, LSP rename op): rebind every open
    /// document under `from` to its new path (lookup table, watcher, language) and
    /// publish `Renamed` so extensions close / reopen the URI.
    pub fn files_moved(&mut self, from: &Path, to: &Path) {
        let from_n = crate::docs::normalize_path(from);
        let to_n = crate::docs::normalize_path(to);
        let from_k = match move_key(&HostPath::Local(from.to_path_buf())) {
            HostPath::Local(p) => p,
            HostPath::Remote(_) => from_n.clone(),
        };
        // A move of the move book rebinds ITS documents only (found by the model test: a
        // document that was Saved As onto the old name while the rename was being performed
        // was taken along to the new name).
        let of_move: Option<Vec<DocId>> = self.moves.started_from(&HostPath::Local(from_k.clone())).and_then(|t| self.moves.get(t)).map(|m| m.docs.clone());
        let moved: Vec<(DocId, PathBuf, PathBuf)> = self
            .docs
            .iter()
            .filter(|d| !d.is_virtual() && of_move.as_ref().is_none_or(|m| m.contains(&d.id)))
            .filter_map(|d| {
                let p = d.path()?;
                let rel = if p == from || p == from_n || p == from_k {
                    Some(PathBuf::new())
                } else {
                    p.strip_prefix(from).or_else(|_| p.strip_prefix(&from_n)).or_else(|_| p.strip_prefix(&from_k)).ok().map(Path::to_path_buf)
                }?;
                let new = if rel.as_os_str().is_empty() { to_n.clone() } else { to_n.join(rel) };
                Some((d.id, p.to_path_buf(), new))
            })
            .collect();
        for (id, old, new) in moved {
            if let Some(other) = self.docs.by_path(&new)
                && other != id
            {
                // One path, one document: it cannot follow its file. It is not left looking
                // bound to a name whose file is gone: marked deleted (auto-save
                // skips it; an explicit Save creates the old name again), and the user is told.
                log::warn!("not rebinding {}: {} is already open", old.display(), new.display());
                let gone = self.docs.fs().symlink_metadata(&old).is_err();
                if gone && let Some(d) = self.docs.get_mut(id).filter(|d| !d.deleted_on_disk) {
                    d.deleted_on_disk = true;
                    let (o, n) = (crate::pathfmt::escape(&old.file_name().unwrap_or_default().to_string_lossy()), crate::pathfmt::escape(&new.file_name().unwrap_or_default().to_string_lossy()));
                    self.notify(Level::Warning, &format!("'{o}' was moved to '{n}', which is open in another editor; the editor of '{o}' now shows a deleted file."));
                }
                continue;
            }
            let (old_h, new_h) = (HostPath::Local(old.clone()), HostPath::Local(new.clone()));
            self.docs.rebind(id, &new);
            self.finish_local_move(id, &old, &new);
            // Marked deleted at the old name meanwhile (a cancel that came after the rename
            // was done on disk): the file is here — one look decides.
            if self.docs.get(id).is_some_and(|d| d.deleted_on_disk) {
                self.docs.recheck_file(&new);
            }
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
    /// for the document AT THIS VERSION (the only one its recovery data may go for), then a
    /// Revert on its lane (`DocStore::revert`). A document without unsaved changes is simply
    /// read again (nothing to discard: no press).
    pub fn revert_doc(&mut self, cx: &mut Cx, doc: DocId) {
        if !self.docs.get(doc).is_some_and(|d| d.is_file()) {
            return;
        }
        if self.docs.get(doc).is_some_and(|d| d.collab) {
            self.notify(Level::Info, "Only the host can revert a shared file.");
            return;
        }
        self.toasts.dismiss_key(&format!("revert.stale.{doc}"));
        // Revert File ALWAYS reads the file — also for a document without
        // unsaved changes (no press then: nothing of the user's is discarded): what lands
        // replaces the buffer when the file's text differs from it, whatever the stamps say.
        // The press is registered for the document at THIS version whether or not it has
        // unsaved changes now (found by the model test: a save still in flight can make
        // exactly this text "unsaved" when it lands; the Revert then discards it — by this
        // press — and its recovery data must go with it, not stay as a leftover). A revert
        // that discards nothing forgets the press (`StoreEvent::RevertSkipped`).
        self.journal.revert_pressed(&self.docs, doc);
        // An owed re-read (it failed) is tried again first: a Revert that turns out stale
        // (typed since) reads nothing.
        self.docs.retry_reread(doc);
        if let Err(why) = self.docs.revert(doc) {
            self.journal.expire_revert(doc);
            self.revert_failed(doc, &why);
        }
        self.pump_lanes(cx);
    }

    /// A lane operation running longer than [`LANE_STATUS_AFTER`] is shown in the status bar
    /// ("Saving 'a.txt'…", a rename waiting for it; click: cancel). Event-driven: one
    /// one-shot timer, armed only while an operation runs; nothing when the lanes are empty.
    /// `due`: the timer fired.
    pub(crate) fn lane_status(&mut self, cx: &mut Cx, due: bool) {
        let ids = self.docs.lane_docs();
        if ids.is_empty() && self.moves.is_empty() {
            if self.lane_status_shown {
                self.status.remove("status.lane");
                self.lane_status_shown = false;
            }
            if cx.has_timer(super::TIMER_LANE_STATUS) {
                self.timers.cancel(cx, super::TIMER_LANE_STATUS);
            }
            return;
        }
        if !due && !self.lane_status_shown {
            if !cx.has_timer(super::TIMER_LANE_STATUS) {
                self.timers.request(cx, LANE_STATUS_AFTER, super::TIMER_LANE_STATUS);
            }
            return;
        }
        let mut parts: Vec<String> = Vec::new();
        for id in ids.iter().take(3) {
            let (Some(d), Some(l)) = (self.docs.get(*id), self.docs.lane(*id)) else { continue };
            let Some(h) = &l.head else { continue };
            let t = crate::pathfmt::middle(&crate::pathfmt::escape(&d.title()), 40);
            parts.push(match (&h.req, h.phase) {
                (Req::Save(_), _) => format!("Saving '{t}'\u{2026}"),
                (Req::Rebind { .. }, _) => format!("Renaming '{t}'\u{2026}"),
                (Req::Load, _) => format!("Opening '{t}'\u{2026}"),
                _ => format!("Reading '{t}'\u{2026}"),
            });
        }
        if let Some(m) = self.moves.moves.iter().find(|m| !m.started) {
            parts.push(format!("rename to '{}' waits for it", crate::pathfmt::middle(&crate::pathfmt::escape(&m.to.file_name().unwrap_or_default()), 40)));
        }
        if parts.is_empty() {
            return;
        }
        let more = ids.len().saturating_sub(3);
        let mut text = parts.join(", ");
        if more > 0 {
            text.push_str(&format!(" (+{more})"));
        }
        self.status.set(
            crate::statusbar::StatusItem::new("status.lane", text)
                .left(40)
                .command("workbench.action.files.cancelPendingOperations")
                .tooltip("File operations in progress. Click to cancel them (unsaved changes stay in the editor and in the recovery data)."),
        );
        self.lane_status_shown = true;
    }

    /// Cancel every running / queued file operation (the status bar item of a long-running
    /// one): nothing is marked saved for a cancelled save; documents keep their text and
    /// their recovery data; the user is told what did not run.
    pub fn cancel_pending_operations(&mut self, cx: &mut Cx) {
        let (mut names, mut reverts) = (Vec::new(), Vec::new());
        for id in self.docs.lane_docs() {
            // (A first load cannot be cancelled: the document would stay empty.)
            if self.docs.lane(id).and_then(|l| l.head.as_ref()).is_some_and(|h| h.req == Req::Load) {
                continue;
            }
            // A write is cancelled through its commit gate. Past its point of
            // no return it is NOT cancelled (it stays the head and is reported as saved when
            // it lands) — never called "not saved" while its text is, or is becoming, the file.
            // A rename / delete that has STARTED on disk is not cancelled either (found by
            // the model test: with its Rebind dropped from the head, a save started and
            // wrote the old name while the file was being renamed): only what waits behind.
            let moving = self.docs.lane(id).and_then(|l| l.head.as_ref()).is_some_and(|h| matches!(h.req, Req::Rebind { ticket } if self.moves.get(ticket).is_some_and(|m| m.started)));
            let reqs = if moving { self.docs.cancel_queued(id) } else { self.docs.cancel_lane(id) };
            let completing = self.docs.lane(id).is_some_and(|l| l.head.as_ref().is_some_and(|h| h.req.is_save()));
            if let Some((token, _)) = self.save_requests.remove(&id) {
                self.docs.finish_op(id, token);
            }
            if !completing {
                self.save_kinds.remove(&id);
            }
            self.after_save.retain(|(d, _)| *d != id);
            self.journal.expire_revert(id);
            let t = self.docs.get(id).map(|d| d.title()).unwrap_or_default();
            // (A queued save behind a write that completes with exactly the text the
            // document has now leaves nothing unsaved: not "not saved".)
            let covered = completing && self.docs.get(id).is_some_and(|d| d.saving == Some(d.buffer.state_ids().0));
            if reqs.iter().any(|r| r.is_save()) && !covered {
                names.push(t.clone());
            }
            if reqs.iter().any(|r| matches!(r, Req::Revert { .. })) {
                reverts.push(t);
            }
        }
        let waiting: Vec<(u64, String)> = self
            .moves
            .moves
            .iter()
            .filter(|m| !m.started)
            .map(|m| {
                let from = crate::pathfmt::escape(&m.from.file_name().unwrap_or_default());
                (m.ticket, if m.delete { format!("'{from}' was not deleted") } else { format!("'{from}' was not renamed to '{}'", crate::pathfmt::escape(&m.to.file_name().unwrap_or_default())) })
            })
            .collect();
        for (t, _) in &waiting {
            self.cancel_move(*t);
        }
        self.pending_quit = false;
        self.quit_decided = false;
        self.pending_close_all = None;
        self.status.remove("status.quitting");
        // What did NOT run, said exactly (a cancelled rename is named too).
        let mut parts: Vec<String> = Vec::new();
        if !names.is_empty() {
            parts.push(format!("{} {} not saved", crate::pathfmt::path_list(&names, 5), if names.len() == 1 { "was" } else { "were" }));
        }
        if !reverts.is_empty() {
            parts.push(format!("{} {} not reverted", crate::pathfmt::path_list(&reverts, 5), if reverts.len() == 1 { "was" } else { "were" }));
        }
        parts.extend(waiting.into_iter().map(|w| w.1));
        if !parts.is_empty() {
            self.notify(Level::Warning, &format!("Cancelled: {}. Your changes are kept.", parts.join("; ")));
        }
        self.lane_status(cx, false);
        cx.request_redraw();
    }

    /// Hand the lanes' events to the workbench until nothing more starts: a save that
    /// reached the head is prepared, a move whose lanes are ready is performed. Called
    /// after every request and after every poll; costs nothing when no lane exists.
    pub(crate) fn pump_lanes(&mut self, cx: &mut Cx) {
        for _ in 0..64 {
            let evs = self.docs.pump();
            let mut progressed = !evs.is_empty();
            if progressed {
                cx.request_redraw();
            }
            for ev in evs {
                self.handle_doc_event(ev, cx);
            }
            if !self.moves.is_empty() {
                progressed |= self.start_ready_moves();
            }
            if !progressed {
                break;
            }
        }
        // (Arms the one-shot "long-running operation" timer while something runs.)
        self.lane_status(cx, false);
        // A quit / close-all that waited for a rename or delete goes on.
        if (self.pending_quit || self.pending_close_all.is_some()) && self.moves.is_empty() && !self.docs.any_save_pending() {
            self.continue_batch(cx);
        }
    }

    /// A save at the head of the lane ended without running and without a question (an
    /// auto-save with nothing to do): what waited for it goes on — an editor that was being
    /// closed closes now through the normal path (it asks if the document is unsaved).
    fn save_not_run(&mut self, cx: &mut Cx, doc_id: DocId) {
        crate::collab::session::save_finished(self, doc_id, Some("The host did not save the file.".into()));
        if self.docs.save_pending(doc_id) {
            return; // another save of it is still to come
        }
        let todo: Vec<AfterSave> = self.after_save.iter().filter(|(d, _)| *d == doc_id).map(|(_, a)| a.clone()).collect();
        self.after_save.retain(|(d, _)| *d != doc_id);
        for a in todo {
            if let AfterSave::CloseView(v) = a {
                self.close_view(cx, v, false);
            }
        }
    }

    /// [`Workbench::files_moved`] / [`Workbench::files_deleted`] for a host path.
    pub fn host_files_moved(&mut self, from: &crate::host::HostPath, to: &crate::host::HostPath) {
        match (from, to) {
            (crate::host::HostPath::Local(f), crate::host::HostPath::Local(t)) => self.files_moved(f, t),
            (crate::host::HostPath::Remote(f), crate::host::HostPath::Remote(t)) => self.remote_files_moved(f, t),
            _ => log::warn!("a move between hosts has no documents to rebind"),
        }
        // The move book's entry (if this was a requested move): its lanes go on.
        self.move_ended(from);
    }

    pub fn host_files_deleted(&mut self, path: &crate::host::HostPath) {
        match path {
            crate::host::HostPath::Local(p) => {
                // The documents of a delete the user asked for are marked deleted even when
                // a file is at the name again by now (found by the model test: another
                // program re-created the file before the completion was delivered; the
                // auto-save queued behind the delete then wrote the document there).
                let asked: Vec<DocId> = self.moves.started_from(&move_key(path)).and_then(|t| self.moves.get(t)).filter(|m| m.delete).map(|m| m.docs.clone()).unwrap_or_default();
                self.files_deleted_of(p, &asked);
            }
            crate::host::HostPath::Remote(r) => self.remote_files_deleted(r),
        }
        // The move book's entry (if this was a requested delete): its lanes go on.
        self.move_ended(path);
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
            }
            self.journal.base_at_risk(&mut self.docs, id);
            self.publish(DocEvent::Deleted { doc: id, path: p });
        }
    }

    /// Files under `path` were deleted: open documents stay open as unsaved buffers marked
    /// deleted (they are never dropped silently); extensions get `Deleted`.
    pub fn files_deleted(&mut self, path: &Path) {
        self.files_deleted_of(path, &[]);
    }

    /// [`Self::files_deleted`]; `asked`: documents of a delete through Ferrum that was
    /// performed (marked whether or not a file is at the name again).
    fn files_deleted_of(&mut self, path: &Path, asked: &[DocId]) {
        let ids: Vec<(DocId, PathBuf)> = self
            .docs
            .iter()
            // (Not a document whose own rename is in progress: the old name going away is
            // that rename; its completion looks at the file again.)
            .filter(|d| !d.deleted_on_disk && !d.is_virtual() && (!self.docs.rebinding(d.id) || self.deleting(d.id)))
            .filter_map(|d| {
                let p = d.path()?;
                (p.starts_with(path) && (asked.contains(&d.id) || self.docs.fs().symlink_metadata(p).is_err())).then(|| (d.id, p.to_path_buf()))
            })
            .collect();
        for (id, p) in ids {
            if let Some(d) = self.docs.get_mut(id) {
                d.deleted_on_disk = true;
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

    /// The save pipeline entry point: the user's (or auto-save's) INTENT goes on the
    /// document's lane. Returns false when nothing was requested (not ready, virtual, an
    /// auto-save that has nothing to do); true when the save is queued, being prepared or
    /// written, or waiting for the user (Save As path, conflict prompt).
    pub fn save_doc(&mut self, cx: &mut Cx, doc_id: DocId, kind: SaveKind) -> bool {
        let Some(doc) = self.docs.get(doc_id) else { return false };
        if !doc.is_ready() {
            return false;
        }
        if doc.collab {
            return self.collab_guest_save(doc_id, kind);
        }
        if doc.is_virtual() {
            if !kind.silent() {
                self.notify(Level::Info, &format!("'{}' is a virtual document and cannot be saved.", doc.title()));
            }
            return false;
        }
        if kind == SaveKind::SaveAs || !doc.is_file() {
            if kind.silent() {
                return false;
            }
            crate::dialogs::save_as(self, cx, doc_id);
            return true;
        }
        // Auto-save with nothing to do never queues an operation (decided again, from the
        // document as it is then, when the save reaches the head of the lane).
        if kind.silent() && self.autosave_skips(doc_id) {
            return false;
        }
        self.request_save(cx, doc_id, SaveReq::new(kind))
    }

    /// Put a save on the document's lane and let the lane go on (an idle lane prepares and
    /// starts it within this call).
    /// The window regained focus: re-reads of changed files that failed are tried again
    /// (never a timer).
    pub(crate) fn window_focused_files(&mut self, cx: &mut Cx) {
        self.docs.retry_failed_rereads();
        // Files nobody watches (no watcher, or a watch the system refused): checked now.
        self.recheck_unwatched_docs();
        self.pump_lanes(cx);
    }

    pub fn request_save(&mut self, cx: &mut Cx, doc_id: DocId, req: SaveReq) -> bool {
        // A re-read of this document's changed file that failed is tried first (the save's
        // own identity check then sees the file as it is).
        if !req.kind.silent() {
            self.docs.retry_reread(doc_id);
        }
        let r = self.docs.request(doc_id, Req::Save(req));
        self.pump_lanes(cx);
        r != crate::docs::lane::Pushed::Dropped
    }

    /// A collaboration guest's save: the host saves; the guest's own
    /// auto-save is ignored for session documents; Save As is the host's only.
    fn collab_guest_save(&mut self, doc_id: DocId, kind: SaveKind) -> bool {
        if kind.silent() {
            return false;
        }
        if kind == SaveKind::SaveAs {
            self.notify(Level::Info, "Only the host can save a shared file under another name.");
            return false;
        }
        if self.docs.collab_save(doc_id) {
            return true;
        }
        if kind != SaveKind::SaveAll {
            self.notify(Level::Info, crate::collab::docs::READ_ONLY);
        }
        false
    }

    /// The skip rules of auto-save for the document as it is NOW (one quiet hint in the
    /// status bar instead of silently staying dirty or a recurring toast).
    fn autosave_skips(&mut self, doc_id: DocId) -> bool {
        let Some(doc) = self.docs.get(doc_id) else { return true };
        let p = doc.path().map(Path::to_path_buf);
        let read_only_file = doc.disk_readonly || p.as_deref().and_then(|p| self.docs.fs().metadata(p).ok()).is_some_and(|m| m.readonly);
        // A document restored from a crash journal is never written before the user keeps it.
        let undecided = self.journal.is_undecided(doc_id);
        // A remote document while its host is unreachable: autosave waits (silently).
        let offline = doc.is_remote() && self.docs.remote_generation().is_none();
        let skip = !doc.is_dirty() || !doc.is_file() || doc.buffer.was_lossy() || doc.read_only.is_some() || read_only_file || doc.conflict || doc.deleted_on_disk || undecided || offline;
        let why = if !doc.is_dirty() {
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
        skip
    }

    /// A save reached the HEAD of its document's lane: prepare it from the document as it is
    /// now. Skip rules, then the `will_save` participants: format on save (deferred: the
    /// LSP calls [`Workbench::resume_save`] when its edits arrive or the bounded wait
    /// expires), then the rest ([`Workbench::resume_save`]).
    pub(crate) fn prepare_save(&mut self, cx: &mut Cx, doc_id: DocId, token: Token, req: SaveReq) {
        if self.docs.get(doc_id).is_none() {
            return;
        }
        if req.kind.silent() && self.autosave_skips(doc_id) {
            self.docs.finish_op(doc_id, token);
            self.save_not_run(cx, doc_id);
            return;
        }
        if !doc_is_file(self.docs.get(doc_id)) && !req.is_save_as() {
            self.docs.finish_op(doc_id, token);
            self.save_not_run(cx, doc_id);
            return;
        }
        if self.docs.get(doc_id).is_some_and(|d| d.conflict) && !req.overwrite && !req.is_save_as() {
            self.docs.finish_op(doc_id, token);
            if req.kind == SaveKind::SaveAll {
                let t = doc_title(self.docs.get(doc_id));
                self.notify(Level::Warning, &format!("'{t}' changed on disk; it was not saved. Save it explicitly to compare or overwrite."));
            } else if !req.kind.silent() {
                self.ask_conflict(cx, doc_id, req.kind, req.opts);
            }
            return;
        }
        self.save_requests.insert(doc_id, (token, req));
        // Agent Mode: no language server exists, so no format on save
        if self.test_hold_saves || (self.mode != crate::agent_mode::WindowMode::Agent && crate::lsp::format_on_save(self, cx, doc_id)) {
            return;
        }
        self.resume_save(cx, doc_id);
    }

    /// Continue the save at the head of the lane after its format-on-save participant: trim
    /// / final newline, conflict check, write.
    pub fn resume_save(&mut self, cx: &mut Cx, doc_id: DocId) -> bool {
        let Some((token, req)) = self.save_requests.remove(&doc_id) else { return false };
        if !self.docs.is_head(doc_id, token) {
            return false; // cancelled while the participant ran
        }
        let v0 = self.docs.get(doc_id).map_or(0, |d| d.buffer.version());
        self.save_transforms(doc_id);
        let v1 = self.docs.get(doc_id).map_or(0, |d| d.buffer.version());
        if v1 != v0 {
            // The participants' edits are part of this Save: a Revert pressed before them
            // (waiting behind this save) still counts.
            self.docs.participants_ran(doc_id, v0, v1);
            self.journal.retarget_revert(doc_id, v0, v1);
        }
        let Some(doc) = self.docs.get(doc_id) else { return false };
        if doc.conflict && !req.overwrite && !req.is_save_as() {
            // Changed on disk while the participants ran.
            self.docs.finish_op(doc_id, token);
            if req.kind.silent() {
                return false;
            }
            self.ask_conflict(cx, doc_id, req.kind, req.opts);
            return true;
        }
        self.write_doc(cx, doc_id, token, req)
    }

    fn write_doc(&mut self, cx: &mut Cx, doc_id: DocId, token: Token, req: SaveReq) -> bool {
        // The Save As target's editor is checked NOW (it may have become dirty since
        // the confirmation): a dirty editor there is never closed without asking.
        let other = match (&req.target, &req.remote_target) {
            (Some(p), _) => self.docs.by_path(&crate::docs::normalize_path(p)),
            (None, Some(r)) => self.docs.by_remote(&crate::host::path::normalize_remote(r)),
            _ => None,
        }
        .filter(|o| *o != doc_id && self.docs.get(*o).is_some_and(|d| d.is_dirty()));
        if let Some(o) = other {
            self.docs.finish_op(doc_id, token);
            self.ask_replace_dirty_target(cx, doc_id, o, req);
            return true;
        }
        // The Save As target is being renamed / deleted through Ferrum NOW (a move asked for
        // while this save waited): the same refusal as when Save As was chosen — checked again
        // here, right before the document is bound to it.
        let target = req.target.clone().map(HostPath::Local).or_else(|| req.remote_target.clone().map(HostPath::Remote));
        if let Some(key) = target.map(|t| move_key(&t))
            && self.moves.moves.iter().any(|m| key.starts_with(&m.from) || key.starts_with(&m.to))
        {
            self.docs.finish_op(doc_id, token);
            let name = crate::pathfmt::middle(&crate::pathfmt::escape(&key.file_name().unwrap_or_default()), 60);
            self.notify(Level::Warning, &format!("'{name}' is being renamed or deleted; nothing was saved there. Choose Save As again when that is done."));
            self.save_cancelled(doc_id);
            return false;
        }
        if let Some(p) = req.remote_target.clone() {
            self.bind_save_as_remote(doc_id, &p);
        }
        if let Some(p) = req.target.clone() {
            // (The file the user chose to replace there, if any.)
            let there = req.overwrite_of.flatten().map(|s| crate::docs::DiskStamp { mtime: s.mtime, len: s.len, id: s.id });
            self.bind_save_as(doc_id, &p, there);
        }
        self.save_kinds.insert(doc_id, req.kind);
        // A save the user asked for decides a restored document (auto-save never gets here
        // for one; Save All asks first); a damaged original goes once the save is durable.
        self.journal.decide_by_save(doc_id);
        // The journal gets the ops up to the saved state now; the save worker records the
        // save in it (durably, in this save's own slot) before the rename.
        let hook = self.journal.before_save(&mut self.docs, doc_id);
        match self.docs.start_write(doc_id, token, req.opts, hook, req.overwrite, req.overwrite_of) {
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
    fn ask_replace_dirty_target(&mut self, cx: &mut Cx, doc_id: DocId, other: DocId, req: SaveReq) {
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
                    wb.request_save(cx, doc_id, req.clone());
                },
            )
            .irreversible(0)
            .for_doc(doc_id),
        );
        cx.request_redraw();
    }

    /// Rebind `doc_id` to its Save As target (the other document open there, if any, was
    /// closed when the user confirmed) and tell subscribers.
    fn bind_save_as(&mut self, doc_id: DocId, p: &Path, there: Option<crate::docs::DiskStamp>) {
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
            // Nothing is confirmed on disk at the new path until this save completes: the
            // document has unsaved changes there (found by the model test: a Save As whose
            // write was cancelled or failed left it "clean" at a path without its text).
            d.disk_text = None;
            d.buffer.mark_unsaved();
        }
        let _ = self.docs.resolve_conflict(doc_id, false);
        // A file the user chose to replace is there: until the save lands the document
        // believes "no file" and the file differs from it — the "changed on disk" state
        // (if this save is cancelled or fails, the next one asks before replacing it).
        // (Also a file that APPEARED there since the user chose the name — found by the model
        // test: a folder rename brought one — which this save will not replace: it asks.)
        let there = there.or_else(|| self.docs.fs().metadata(&new).ok().filter(|m| !m.is_dir()).map(|m| crate::docs::DiskStamp { mtime: m.mtime, len: m.len, id: m.id }));
        if let (Some(d), Some(s)) = (self.docs.get_mut(doc_id), there) {
            d.conflict = true;
            d.disk_now = Some(s);
        }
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
            d.buffer.mark_unsaved();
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
            self.request_save(cx, doc_id, SaveReq::new(SaveKind::Manual));
            return;
        }
        let other = self.docs.by_remote(&target).filter(|o| *o != doc_id);
        let other_dirty = other.and_then(|o| self.docs.get(o)).is_some_and(|d| d.is_dirty());
        let name = target.file_name().map(|n| crate::pathfmt::middle(&crate::pathfmt::escape(&String::from_utf8_lossy(n)), 80)).unwrap_or_default();
        use crate::dialogs::SaveAsConfirm;
        let ask = crate::dialogs::save_as_confirmation(exists, other.is_some(), other_dirty, false);
        let req = SaveReq { remote_target: Some(target.clone()), overwrite: exists, ..SaveReq::new(SaveKind::SaveAs) };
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
                wb.request_save(cx, doc_id, req.clone());
            })
            .irreversible(0)
            .for_doc(doc_id));
            cx.request_redraw();
            return;
        }
        self.request_save(cx, doc_id, req);
    }

    /// Close every view of `doc` without asking (its file is being replaced by another
    /// document the user chose to keep).
    pub(crate) fn close_doc_views(&mut self, doc: DocId) {
        let vids: Vec<ViewId> = self.groups.iter().flat_map(|g| g.tabs.iter().filter(|t| t.doc() == Some(doc)).map(|t| t.id())).collect();
        if vids.is_empty() {
            self.drop_doc(doc);
            return;
        }
        for v in vids {
            if let Some((gi, ti)) = self.find_view(v)
                && let Some(v) = self.groups[gi].remove(ti).and_then(Tab::into_view)
            {
                self.release_view(v);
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
        if self.docs.fs().metadata(&p).is_ok_and(|m| m.is_dir()) {
            self.notify(Level::Error, &format!("'{}' is a folder", p.display()));
            self.save_cancelled(doc_id);
            return;
        }
        let target = crate::docs::normalize_path(&p);
        let own = self.docs.get(doc_id).and_then(|d| d.path().map(Path::to_path_buf));
        if own.as_deref() == Some(target.as_path()) {
            self.request_save(cx, doc_id, SaveReq::new(SaveKind::Manual));
            return;
        }
        // The name chosen is being renamed / deleted through Ferrum (or lies under a folder
        // that is, or is the name a waiting rename gives a file): refused until that is done
        // (found by the model test: the file just written by the Save As was taken away by
        // the rename asked for earlier, and the document stayed at a name without a file).
        let key = move_key(&HostPath::Local(target.clone()));
        if self.moves.moves.iter().any(|m| key.starts_with(&m.from) || key.starts_with(&m.to)) {
            let name = crate::pathfmt::middle(&crate::pathfmt::escape(&key.file_name().unwrap_or_default()), 60);
            self.notify(Level::Warning, &format!("'{name}' is being renamed or deleted; nothing was saved there. Choose Save As again when that is done."));
            self.save_cancelled(doc_id);
            return;
        }
        // The user confirmed replacing what is there (our dialog below, or the system's):
        // a file that only APPEARS there later is never replaced without asking.
        // What is there NOW is what the user is asked about (and what a "Replace" is bound
        // to: a different file there when the save runs asks again).
        let shown = self.docs.fs().metadata(&target).ok().map(|m| ferrum_text::FileStamp::of_meta(&m));
        let exists = shown.is_some() || self.docs.fs().symlink_metadata(&target).is_ok();
        let other = self.docs.by_path(&target).filter(|o| *o != doc_id);
        let other_dirty = other.and_then(|o| self.docs.get(o)).is_some_and(|d| d.is_dirty());
        let name = target.file_name().map(|n| crate::pathfmt::middle(&crate::pathfmt::escape(&n.to_string_lossy()), 80)).unwrap_or_default();
        use crate::dialogs::SaveAsConfirm;
        let ask = crate::dialogs::save_as_confirmation(exists, other.is_some(), other_dirty, native_confirmed);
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
                    wb.request_save(cx, doc_id, SaveReq { target: Some(target), overwrite: true, overwrite_of: Some(shown), ..SaveReq::new(SaveKind::SaveAs) });
                },
            )
            .irreversible(0)
            .for_doc(doc_id));
            cx.request_redraw();
            return;
        }
        // Confirmed by the system dialog (or nothing to replace): a clean editor open at the
        // target is closed by `bind_save_as` (one path <=> one document).
        self.request_save(cx, doc_id, SaveReq { target: Some(target), overwrite: exists, overwrite_of: Some(shown), ..SaveReq::new(SaveKind::SaveAs) });
    }

    /// Manual save of a document whose file changed on disk: Overwrite / Compare / Cancel.
    fn ask_conflict(&mut self, cx: &mut Cx, doc_id: DocId, kind: SaveKind, opts: SaveOptions) {
        let title = self.docs.get(doc_id).map(|d| d.title()).unwrap_or_default();
        let asked_at = self.docs.get(doc_id).map(|d| d.path_gen);
        // The file was found GONE (deleted or moved away): the question says so, and its
        // "Save" creates the file — never replaces one that appears meanwhile.
        let gone = self.docs.get(doc_id).is_some_and(|d| d.conflict && d.disk_now.is_none());
        // What the question is about: the file observed now (an answer binds to it).
        let told = self.docs.get(doc_id).and_then(|d| d.disk_now);
        let (message, detail, first) = if gone {
            (format!("'{title}' was deleted on disk since you opened it."), "Save your version to create the file again, compare it with the empty file first, or cancel the save.", "Save")
        } else {
            (format!("'{title}' has changed on disk since you opened it."), "Overwrite the file with your version, compare both versions first, or cancel the save.", "Overwrite")
        };
        self.show_modal(Modal::new(
            &message,
            detail,
            &[first, "Compare", "Cancel"],
            2,
            move |wb, cx, c| match c {
                // The question was about the file the document was bound to THEN (found by
                // the model test: a Save As queued behind the save gave the document another
                // file while the question was open; "Overwrite" then flagged the new file
                // "changed on disk"): answered for another file, it is no answer.
                _ if wb.docs.get(doc_id).map(|d| d.path_gen) != asked_at => {
                    if c == 0 {
                        let now = wb.docs.get(doc_id).map(|d| d.title()).unwrap_or_default();
                        wb.notify(Level::Warning, &format!("'{}' was not saved: it was renamed or saved under another name while the question was open. Save again.", crate::pathfmt::escape(&now)));
                    }
                    wb.save_cancelled(doc_id);
                }
                0 => {
                    wb.journal.expire_presses(&[doc_id]);
                    // Overwrite: the save (prepared anew at the head of the lane) replaces
                    // the file the user was TOLD about — the one observed when the question
                    // was asked; if another file is there by then (also one
                    // observed after the question), it asks again. The "changed on disk"
                    // state ends when that save lands.
                    // Told "deleted" (no file observed): the save creates the file and never
                    // replaces one another program creates before it is written — that file
                    // gets its own question (it was "whatever is there").
                    // The "changed on disk" state ended meanwhile (a re-read found the file
                    // the document believes): an ordinary guarded save.
                    let req = match wb.docs.get(doc_id) {
                        Some(d) if d.conflict => SaveReq { opts, overwrite: true, overwrite_of: Some(told.map(|s| s.file_stamp())), ..SaveReq::new(kind) },
                        _ => SaveReq { opts, ..SaveReq::new(kind) },
                    };
                    wb.request_save(cx, doc_id, req);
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

    /// "Learn More" of "Unable to watch for file changes": a read-only page explaining it.
    pub fn show_file_watching_help(&mut self, cx: &mut Cx) {
        let text = "File watching\n\
\n\
Ferrum asks the operating system to report changes that other programs make to the files\n\
you have open and to the folders shown in the Explorer. The system refused (on Linux the\n\
usual cause is the per-user limit of inotify instances or watches: other editors, IDEs and\n\
tools use them too; a removed network mount also ends its watches).\n\
\n\
Meanwhile:\n\
- open files are compared with the files on disk whenever the Ferrum window regains focus;\n\
  a changed file is read again and a deleted one is marked deleted;\n\
- saving is unaffected: every save checks the file on disk first and asks before replacing\n\
  a file another program changed;\n\
- the Explorer may not show new or removed files until you refresh it.\n\
\n\
Ferrum tries to start watching again when you open a folder or the window regains focus.\n\
\n\
Raising the Linux limits (as root; lasts until reboot, put the same lines in\n\
/etc/sysctl.d/ to keep them):\n\
  sysctl fs.inotify.max_user_instances=1024\n\
  sysctl fs.inotify.max_user_watches=524288\n";
        let id = self.docs.open_virtual("help:file-watching", "File Watching", "Help");
        let new = ferrum_text::Rope::from(text);
        if let Err(e) = self.replace_text(id, &new, EditOrigin::Virtual) {
            log::warn!("file watching help: {e}");
        }
        self.docs.mark_clean(id);
        self.open_doc(cx, id, OpenOptions { preview: true, ..Default::default() });
    }

    /// "Open Copy" of a notification about a document whose text could not be placed on
    /// disk: the document's text as it is now, in a new untitled editor (the document itself
    /// is not touched).
    pub fn open_unsaved_copy(&mut self, cx: &mut Cx, doc: DocId) {
        let Some(d) = self.docs.get(doc).filter(|d| d.is_ready()) else { return };
        let text = d.buffer.text();
        let id = self.docs.new_untitled();
        self.journal.loaded(&mut self.docs, id);
        self.open_doc(cx, id, OpenOptions::default());
        if let Err(e) = self.apply_edits(id, &[(0..0, text)], EditOrigin::Command, None, super::UndoGroup::Separate) {
            log::warn!("open copy: {e}");
        }
        cx.request_redraw();
    }

    /// The user cancelled a save (or it was refused): undo the follow-up work queued for it
    /// and stop pending quit / close-all flows.
    pub fn save_cancelled(&mut self, doc_id: DocId) {
        if let Some((token, _)) = self.save_requests.remove(&doc_id) {
            self.docs.finish_op(doc_id, token);
        }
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
        crate::collab::session::save_finished(self, id, None);
        // what Ferrum's own save pipeline wrote is attributed as such in an agent turn's Review
        let silent = self.save_kinds.get(&id).is_some_and(|k| k.silent());
        crate::agent::note_saved(self, id, silent);
        self.save_kinds.remove(&id);
        let todo: Vec<AfterSave> = self.after_save.iter().filter(|(d, _)| *d == id).map(|(_, a)| a.clone()).collect();
        self.after_save.retain(|(d, _)| *d != id);
        for a in todo {
            match a {
                // (Typed since the save was prepared: the close asks again.)
                AfterSave::CloseView(v) => {
                    let dirty = self.docs.get(id).is_some_and(|d| d.is_dirty());
                    self.close_view(cx, v, !dirty)
                }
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
        // (A rename / delete through Ferrum that waits or is being performed: asked for by
        // the user, done before the window goes.)
        let busy = self.docs.any_save_pending() || !self.save_requests.is_empty() || !self.moves.is_empty() || self.quick.is_some() || self.modal.is_some() || self.dialogs.is_open();
        if busy {
            return;
        }
        if self.quit_decided {
            // "Don't Save" at quit (or a quit with nothing unsaved) waited for a write that
            // was already on its way. A document that has unsaved changes NOW which the
            // user did not decide about (found by the model test: type, Save, Undo, quit —
            // the landed save made the undone text "unsaved") is asked about first.
            if self.docs.iter().any(|d| d.is_dirty() && !self.journal.has_press(d.id)) {
                self.pending_quit = false;
                self.quit_decided = false;
                self.status.remove("status.quitting");
                self.request_quit(cx);
            } else {
                self.quit_now(cx);
            }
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
        crate::collab::session::save_finished(self, doc_id, Some(crate::collab::session::save_failure_text(&title, &e)));
        let kind = self.save_kinds.remove(&doc_id).unwrap_or(SaveKind::Manual);
        // "Changed on disk" found by the save's own check asks like any conflict: a pending
        // quit / close-all goes on when the user answers (Overwrite) or stops (Cancel).
        // (A document without unsaved changes has nothing to overwrite the file with: it is
        // simply read again — the store already asked for that.)
        let dirty = self.docs.get(doc_id).is_some_and(|d| d.is_dirty());
        let asks = matches!(e, SaveFailure::Changed { written: false, .. }) && !kind.silent() && dirty;
        if !asks {
            self.pending_quit = false;
            self.quit_decided = false;
            self.pending_close_all = None;
        }
        // The file may no longer be the one the recovery data applies to (a write in place
        // that failed half-way): the journal makes itself independent of it.
        if matches!(e, SaveFailure::Other(_)) {
            self.journal.base_at_risk(&mut self.docs, doc_id);
        }
        if kind.silent() {
            // Autosave never pops a dialog.
            self.after_save.retain(|(d, _)| *d != doc_id);
            log::warn!("autosave of '{title}' failed: {e:?}");
            if matches!(e, SaveFailure::Changed { .. })
                && let Some(d) = self.docs.get_mut(doc_id)
            {
                d.autosave_skipped = Some("the file changed on disk".into());
            }
            return;
        }
        match e {
            // The file is not the one the document last saw (found by the save's worker
            // before it wrote anything): the normal "changed on disk" question.
            SaveFailure::Changed { .. } if !dirty => {
                self.after_save.retain(|(d, _)| *d != doc_id);
                log::info!("'{title}' changed on disk and has no unsaved changes: read again instead of saved");
            }
            SaveFailure::Changed { written: false, .. } => {
                if let Some(d) = self.docs.get_mut(doc_id) {
                    d.conflict = true;
                }
                self.journal.base_at_risk(&mut self.docs, doc_id);
                self.ask_conflict(cx, doc_id, kind, SaveOptions::new());
            }
            // It changed (or was replaced / renamed away) WHILE the save was being written:
            // the file was not touched and nothing was left next to it. The text of the save
            // is the document's own (still unsaved, protected by its recovery data in the
            // state folder); the store reads the file again, which puts the document in the
            // normal "changed on disk" state.
            SaveFailure::Changed { written: true, .. } => {
                self.after_save.retain(|(d, _)| *d != doc_id);
                self.journal.base_at_risk(&mut self.docs, doc_id);
                let msg = super::save_changed_message(&title);
                log::warn!("{msg}");
                self.toasts.push_keyed(
                    &format!("save.changed.{doc_id}"),
                    Level::Warning,
                    &msg,
                    vec![
                        crate::notify::ToastAction::new("Compare", "workbench.files.action.compareWithSaved", serde_json::json!({"doc": doc_id})),
                        crate::notify::ToastAction::new("Open Copy", "workbench.action.files.openUnsavedCopy", serde_json::json!({"doc": doc_id})),
                    ],
                    true,
                );
            }
            // Cancelled by the user before its point of no return (already said).
            SaveFailure::Cancelled => {
                self.after_save.retain(|(d, _)| *d != doc_id);
            }
            SaveFailure::ReadOnly => {
                self.show_modal(Modal::new(
                    &format!("Failed to save '{title}': the file is read-only."),
                    "Select 'Overwrite' to attempt to remove protection.",
                    &["Overwrite", "Cancel"],
                    1,
                    move |wb, cx, c| {
                        if c == 0 {
                            wb.request_save(cx, doc_id, SaveReq { opts: SaveOptions::new().with_overwrite_readonly(true), ..SaveReq::new(kind) });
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
                            wb.request_save(cx, doc_id, SaveReq { opts: SaveOptions::new().with_allow_lossy(true), ..SaveReq::new(kind) });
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
            .filter(|d| (d.is_dirty() || d.collab && d.collab_dirty) && !d.is_virtual() && d.is_file())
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
        if self.quitting() {
            return; // the user decided about the unsaved documents
        }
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
        self.quit_decided = false;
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
                    wb.timers.request(cx, QUIT_SAVE_WAIT, super::TIMER_QUIT_WAIT);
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

    /// SIGTERM / SIGINT / SIGHUP (`ferrum_platform::signals`): no question can be asked, so unsaved
    /// work is neither saved nor dropped: the journals are made durable and KEPT (offered at the next
    /// start, like after a crash but without losing the last second), the session is saved, the
    /// services stop. A write already on its way is let land first (an exit mid-write would leave
    /// neither file); the wait ends with the bounded `QUIT_SAVE_WAIT`.
    pub fn quit_on_signal(&mut self, cx: &mut Cx) {
        crate::dialogs::cancel_open(self);
        if self.docs.any_writing() || !self.moves.is_empty() {
            if !self.signal_quit {
                self.signal_quit = true;
                self.docs.cancel_queued_all();
                self.timers.request(cx, QUIT_SAVE_WAIT, super::TIMER_QUIT_WAIT);
                log::info!("termination signal: waiting for a write to land");
            }
            return;
        }
        log::info!("termination signal: quitting, keeping the recovery journals");
        self.signal_quit = false;
        self.signal_exit = true;
        self.quit_keep_journals(cx);
    }

    /// Quit is waiting for saves that do not finish (a hung mount, a stopped WSL server): say
    /// what is still being written and offer Wait / Quit Anyway. Quitting is safe: unsaved
    /// work is in the recovery data and is offered at the next start. Wait is the default;
    /// Quit Anyway needs a deliberate focus move.
    pub(crate) fn quit_wait_expired(&mut self, cx: &mut Cx) {
        if self.signal_quit {
            // the bounded wait of a termination signal is over: what is still being written stays
            // in the recovery data (as with Quit Anyway)
            self.signal_quit = false;
            self.signal_exit = true;
            for d in self.docs.lane_docs() {
                self.docs.cancel_lane(d);
            }
            self.quit_keep_journals(cx);
            return;
        }
        if !self.pending_quit {
            return;
        }
        if self.modal.is_some() || self.quick.is_some() || self.dialogs.is_open() {
            // The user is answering a question of the flow: not stuck. Look again later.
            self.timers.request(cx, QUIT_SAVE_WAIT, super::TIMER_QUIT_WAIT);
            return;
        }
        let names: Vec<String> = self.docs.lane_docs().into_iter().filter_map(|d| self.docs.get(d).map(|d| d.title())).collect();
        if names.is_empty() {
            if !self.moves.is_empty() {
                // (a rename / delete of files no open document is bound to: look again later)
                self.timers.request(cx, QUIT_SAVE_WAIT, super::TIMER_QUIT_WAIT);
            }
            self.continue_batch(cx);
            return;
        }
        let n = names.len();
        self.show_modal(
            Modal::new(
                &format!("Still saving {n} file{}.", if n == 1 { "" } else { "s" }),
                &format!("{} {} not finished yet. Wait, or quit now: unsaved changes stay in the recovery data and are offered again at the next start.", crate::pathfmt::path_list(&names, 10), if n == 1 { "is" } else { "are" }),
                &["Wait", "Quit Anyway"],
                0,
                move |wb, cx, c| {
                    if c == 1 {
                        wb.pending_quit = false;
                        wb.quit_decided = false;
                        for d in wb.docs.lane_docs() {
                            wb.docs.cancel_lane(d);
                        }
                        wb.quit_keep_journals(cx);
                    } else if wb.pending_quit {
                        wb.timers.request(cx, QUIT_SAVE_WAIT, super::TIMER_QUIT_WAIT);
                        wb.continue_batch(cx);
                    }
                },
            )
            .safe_default(0)
            .irreversible(1),
        );
        cx.request_redraw();
    }

    pub fn quit_now(&mut self, cx: &mut Cx) {
        // A write already on its way is never killed half-way by the exit (an in-place write
        // would leave neither the old nor the new file): quit when it landed, bounded by
        // the same Wait / Quit Anyway question.
        // (Also a rename / delete through Ferrum that waits or is being performed — found by
        // the model test, the quit went while the rename's completion was on
        // its way, the document still bound to the old name and "saved" there.)
        if self.docs.any_writing() || !self.moves.is_empty() {
            // Only what is being written lands; the saves queued behind it (a second save,
            // a Save As) do not start any more: the user decided (found by the model test:
            // a queued Save As went on after "Don't Save"). A rename / delete the user asked
            // for is still done: the quit waits for it too (`continue_batch`).
            self.docs.cancel_queued_all();
            // (A save still being prepared — waiting for its formatter — ends here too.)
            for (doc, (token, _)) in std::mem::take(&mut self.save_requests) {
                self.docs.finish_op(doc, token);
            }
            self.after_save.clear();
            self.pending_quit = true;
            self.quit_decided = true;
            self.timers.request(cx, QUIT_SAVE_WAIT, super::TIMER_QUIT_WAIT);
            // The user decided; the window says it is quitting and takes no
            // more edits (`Workbench::quitting`) while the write lands.
            let what = if self.docs.any_writing() { "a save" } else { "a rename" };
            self.status.set(crate::statusbar::StatusItem::new("status.quitting", format!("Quitting\u{2026} finishing {what}")).left(41).tooltip("Ferrum quits as soon as the file being written is complete. Editing is off meanwhile."));
            cx.request_redraw();
            return;
        }
        self.pending_quit = false;
        self.quit_decided = false;
        self.status.remove("status.quitting");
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

    /// The user answered the quit prompt and the quit only waits for a write that was
    /// already on its way: no more edits are taken (they would be journaled after the
    /// decision and offered at the next start next to what was just discarded).
    pub fn quitting(&self) -> bool {
        self.quit_decided && self.pending_quit
    }

    /// The head of the lane of `doc` is the Rebind of a DELETE (the file is being removed).
    fn deleting(&self, doc: DocId) -> bool {
        self.docs.lane(doc).and_then(|l| l.head.as_ref()).is_some_and(|h| matches!(h.req, Req::Rebind { ticket } if self.moves.get(ticket).is_some_and(|m| m.delete)))
    }

    /// Stop every shell and language server at exit: all concurrently, with ONE overall bound
    /// (`QUIT_BOUND`) on how long the UI waits; whatever is still shutting down then keeps
    /// going on its own detached reaper thread. Returns how long it waited.
    pub fn shutdown_services(&mut self) -> Duration {
        let t0 = Instant::now();
        // A collaboration session ends with the window (guests are told).
        crate::collab::window_closing(self);
        // Never waits: the dialog thread is detached and its helper / window is closed.
        crate::dialogs::cancel_open(self);
        let mut terms = crate::terminal::take_terminals(self);
        // the terminal agents' programs stop with the shells (hangup, kill, joined in the bound)
        terms.extend(crate::agent::termchat::take_terminals(self));
        // and the scratch folders made for chats that never ran, when empty
        crate::agent::termchat::release_scratch(self, true);
        let mgr = crate::lsp::take_manager(self);
        let agents = crate::agent::begin_shutdown(self);
        // the chat index's last writes (a terminal chat's title on quit) reach the disk within the bound
        let history = crate::agent::history::quit_flush(self);
        let (tx, rx) = crossbeam_channel::unbounded::<()>();
        let mut pending = 0usize;
        if let Some(done) = history {
            let tx = tx.clone();
            if std::thread::Builder::new()
                .name("ferrum-quit-history".into())
                .spawn(move || {
                    let _ = done.recv();
                    let _ = tx.send(());
                })
                .is_ok()
            {
                pending += 1;
            }
        }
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
        // The window's ssh control master stops with it (a local socket request; bounded too).
        if let Some(l) = self.host.remote_mut().and_then(|r| r.ssh.take()) {
            let tx = tx.clone();
            if std::thread::Builder::new()
                .name("ferrum-quit-ssh".into())
                .spawn(move || {
                    l.exit_master();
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
        g.add(Tab::new(v, false), |_| false);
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
        // Agent Mode shows no tabs and no explorer: the IDE's session of the folder was
        // saved on the switch to Agent Mode and is not overwritten.
        if self.host.is_collab() || self.mode == crate::agent_mode::WindowMode::Agent {
            return;
        }
        let folds_before = self.store.state.folds.clone();
        self.save_folds();
        if self.workspace.as_ref().is_some_and(|w| w.root.is_remote()) {
            self.save_remote_session();
            self.save_ui_state();
            return;
        }
        let Some(root) = self.workspace.as_ref().and_then(|w| w.local_root()) else {
            if self.store.state.folds != folds_before {
                self.store.save_in_background();
            }
            self.save_ui_state();
            return;
        };
        let mut tabs = Vec::new();
        let mut active = None;
        for (gi, g) in self.groups.iter().enumerate() {
            for (ti, t) in g.tabs.iter().enumerate() {
                if let Some(kind) = t.pane_kind() {
                    // A pane (the Settings editor) is restored as its kind.
                    if gi == self.active_group && ti == g.active {
                        active = Some(tabs.len());
                    }
                    tabs.push(TabState { path: PathBuf::from(format!("{PANE_PATH_PREFIX}{kind}")), pinned: true, ..Default::default() });
                    continue;
                }
                let Some(view) = t.view() else { continue };
                let Some(d) = self.docs.get(view.doc) else { continue };
                if d.is_virtual() {
                    continue;
                }
                let Some(p) = d.path() else { continue };
                let head = view.sels.primary().head;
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
                    scroll_top: view.scroll.value(),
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
                let Some(view) = t.view() else { continue };
                let Some(d) = self.docs.get(view.doc) else { continue };
                let Some(rp) = d.remote.as_ref() else { continue };
                let head = view.sels.primary().head;
                let (line, column) = if d.is_ready() {
                    let pt = d.buffer.offset_to_point(head);
                    (pt.row, d.buffer.slice(d.buffer.line_start(pt.row)..head).chars().count() as u32)
                } else {
                    (0, 0)
                };
                if gi == self.active_group && ti == g.active {
                    active = Some(tabs.len());
                }
                tabs.push(TabState { path: PathBuf::from(r.key_of(rp)), line, column, scroll_top: view.scroll.value(), pinned: !t.preview });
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

    pub(crate) fn restore_session(&mut self, cx: &mut Cx) {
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
            if t.path.to_str() == Some(&format!("{PANE_PATH_PREFIX}{}", crate::settings_ui::PANE_ID)) {
                crate::settings_ui::open(self, cx, crate::settings_ui::schema_view::Scope::User, None);
                if ws.active_tab == Some(i) {
                    active_vid = super::pane::find_pane(self, crate::settings_ui::PANE_ID).map(|(gi, ti)| self.groups[gi].tabs[ti].id());
                }
                continue;
            }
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

    /// Write `ui-state.json`'s `agentMode` object: the nav's width,
    /// visibility and grouping, collapsed sections. Global, not per workspace.
    pub(crate) fn save_agent_mode_state(&self, state: Value) {
        let mut v = Self::read_ui_state();
        if let Some(obj) = v.as_object_mut() {
            obj.insert("agentMode".into(), state);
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
        crate::agent_mode::nav::load_state(self, &v);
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
        // VS Code's per-workspace layout: a folder without a saved layout starts with the
        // Secondary Side Bar (chat) hidden, whatever the previous folder / empty window had.
        let saved_aux = v.get("workspaces").and_then(|w| w.get(&root)).and_then(|w| w.get("layout")).and_then(|l| l.get("auxiliaryBarVisible")).and_then(Value::as_bool);
        // (A bar with no view is never restored as visible.)
        self.aux.visible = saved_aux.unwrap_or(false) && !self.aux.views.is_empty();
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
            self.aux.visible = b && !self.aux.views.is_empty();
        }
        if let Some(id) = l.get("activePanel").and_then(Value::as_str)
            && let Some(i) = self.panel.index_of(id)
        {
            self.panel.active = i;
        }
    }
}

/// (Hook for the end of a move: nothing to say — kept for symmetry with cancel.)
fn cancel_note(_wb: &mut Workbench) {}

fn doc_is_file(d: Option<&crate::docs::Document>) -> bool {
    d.is_some_and(|d| d.is_file())
}

fn doc_title(d: Option<&crate::docs::Document>) -> String {
    d.map(|d| d.title()).unwrap_or_default()
}

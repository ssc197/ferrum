//! Workbench commands (files, views, layout, pickers, preferences).

use super::{Command, CommandRegistry};
use crate::explorer::{self, Explorer};
use crate::notify::Level;
use crate::quick_input::{self, QuickItem};
use crate::workbench::views::with_sidebar_of;
use crate::workbench::{Focus, OpenOptions, Workbench};
use ferrum_gfx::Cx;
use serde_json::Value;
use crate::host::HostPath;
use std::path::{Path, PathBuf};

fn arg_path(wb: &Workbench, a: &Value) -> Option<HostPath> {
    if let Some(p) = a.get("path").and_then(Value::as_str) {
        return wb.host_path_arg(p);
    }
    if wb.focus == Focus::Sidebar
        && let Some(i) = wb.sidebar.index_of(explorer::ID)
        && wb.sidebar.active == i
    {
        // Selected explorer entry (read without taking the view out).
        return None;
    }
    wb.active_doc_view().and_then(|(d, _)| d.host_path())
}

fn explorer_path(wb: &mut Workbench, a: &Value) -> Option<HostPath> {
    arg_path(wb, a).or_else(|| with_sidebar_of::<Explorer, _>(wb, explorer::ID, |e, _| e.selected_path()).flatten())
}

/// Where this machine's file manager finds `p`: the path itself for a local file, the
/// `\\wsl.localhost\<distribution>` path for a file of a WSL window (Windows only; `Err`: a
/// name Windows cannot spell). `None`: nowhere (an SSH host, a container).
pub(crate) fn reveal_target(wb: &Workbench, p: &HostPath) -> Option<Result<PathBuf, String>> {
    let distro = wb.host.remote().filter(|r| matches!(r.authority, crate::host::Authority::Wsl(_))).map(|r| r.distro.as_str());
    reveal_plan(cfg!(windows), distro, p)
}

fn reveal_plan(windows: bool, wsl_distro: Option<&str>, p: &HostPath) -> Option<Result<PathBuf, String>> {
    match (p, wsl_distro) {
        (HostPath::Local(l), _) => Some(Ok(l.clone())),
        (HostPath::Remote(r), Some(d)) if windows && !d.is_empty() => Some(ferrum_platform::open::wsl_unc(d, &r.display()).map(PathBuf::from)),
        _ => None,
    }
}

fn with_explorer(wb: &mut Workbench, f: impl FnOnce(&mut Explorer, &mut Workbench)) {
    with_sidebar_of::<Explorer, _>(wb, explorer::ID, f);
}

pub(crate) fn open_settings_file(wb: &mut Workbench, cx: &mut Cx, path: PathBuf, template: &str) {
    if !path.exists() {
        if let Some(p) = path.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        if let Err(e) = std::fs::write(&path, template) {
            wb.notify(Level::Error, &format!("Cannot create {}: {e}", path.display()));
            return;
        }
    }
    wb.open_file(cx, &path, OpenOptions::default());
}

fn toggle_panel_view(wb: &mut Workbench, cx: &mut Cx, id: &str) {
    let Some(i) = wb.panel.index_of(id) else {
        wb.notify(Level::Info, &format!("'{id}' is not available yet."));
        return;
    };
    if wb.panel.visible && wb.panel.active == i && wb.focus == Focus::Panel {
        wb.panel.visible = false;
        wb.focus_editor(cx);
    } else {
        wb.panel.active = i;
        wb.focus_panel(cx);
    }
}

fn show_sidebar_view(wb: &mut Workbench, cx: &mut Cx, id: &str) {
    match wb.sidebar.index_of(id) {
        Some(i) => {
            wb.sidebar.active = i;
            wb.focus_sidebar(cx);
        }
        None => wb.notify(Level::Info, "This view is not available yet."),
    }
}

fn zoom(wb: &mut Workbench, cx: &mut Cx, delta: f32) {
    wb.zoom_level = if delta == 0.0 { 0.0 } else { (wb.zoom_level + delta).clamp(-5.0, 8.0) };
    wb.recompute_metrics(cx);
    cx.text().clear_cache();
}

fn eol_picker(wb: &mut Workbench) {
    let items = vec![
        QuickItem { label: "LF".into(), id: "lf".into(), ..Default::default() },
        QuickItem { label: "CRLF".into(), id: "crlf".into(), ..Default::default() },
    ];
    quick_input::open_pick(wb, "Select End of Line Sequence", items, |wb, _cx, it| {
        let le = if it.id == "crlf" { ferrum_text::LineEnding::Crlf } else { ferrum_text::LineEnding::Lf };
        if let Some(id) = wb.active_doc_id()
            && let Some(d) = wb.docs.get_mut(id)
        {
            d.buffer.set_line_ending(le);
        }
    });
}

fn indentation_picker(wb: &mut Workbench) {
    let mut items = vec![
        QuickItem { label: "Indent Using Spaces".into(), id: "spaces".into(), ..Default::default() },
        QuickItem { label: "Indent Using Tabs".into(), id: "tabs".into(), ..Default::default() },
    ];
    for n in [2, 4, 8] {
        items.push(QuickItem {
            label: format!("Tab Size: {n}"),
            id: format!("size{n}"),
            ..Default::default()
        });
    }
    quick_input::open_pick(wb, "Select Action", items, |wb, _cx, it| {
        let Some(id) = wb.active_doc_id() else { return };
        let Some(d) = wb.docs.get_mut(id) else { return };
        let b = &mut d.buffer;
        match it.id.as_str() {
            "spaces" => b.indent = ferrum_text::IndentStyle::Spaces(b.tab_width),
            "tabs" => b.indent = ferrum_text::IndentStyle::Tabs,
            s => {
                if let Some(n) = s.strip_prefix("size").and_then(|n| n.parse::<u32>().ok()) {
                    b.tab_width = n;
                    if let ferrum_text::IndentStyle::Spaces(_) = b.indent {
                        b.indent = ferrum_text::IndentStyle::Spaces(n);
                    }
                }
            }
        }
    });
}

/// A folder of the recent list: what the Open Recent picker and the welcome page
/// show. Local folders first, then remote ones, each newest first
/// (the state keeps the two lists apart, with no time to merge them by).
#[derive(Clone, Debug, PartialEq)]
pub struct RecentEntry {
    /// The folder's name.
    pub name: String,
    /// The folder that holds it (`/work` for `/work/alpha`).
    pub parent: String,
    /// The picker's description: the path, with the remote host in brackets.
    pub description: String,
    /// "WSL", "SSH" or "Container" for a remote folder.
    pub tag: Option<&'static str>,
    /// What [`open_recent`] takes.
    pub id: String,
}

/// The tag of a remote key's authority (`wsl+Ubuntu` -> "WSL").
fn remote_tag(auth: &str) -> &'static str {
    match auth.split_once('+').map(|x| x.0) {
        Some("ssh-remote") => "SSH",
        Some("attached-container") => "Container",
        _ => "WSL",
    }
}

pub fn recent_entries(wb: &Workbench) -> Vec<RecentEntry> {
    let mut out: Vec<RecentEntry> = wb
        .store
        .state
        .recent_folders
        .iter()
        .map(|p| RecentEntry {
            name: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.to_string_lossy().into_owned()),
            parent: p.parent().map(|q| q.to_string_lossy().into_owned()).unwrap_or_default(),
            description: p.to_string_lossy().into_owned(),
            tag: None,
            id: p.to_string_lossy().into_owned(),
        })
        .collect();
    // Remote folders: "proj  ~/proj [WSL: Ubuntu]" (VS Code's recent list).
    // (Remote development off: no remote entry in Open Recent or on the welcome page.)
    let remote = wb.features.on(crate::features::Feature::Remote);
    for k in wb.store.state.recent_remote_folders.iter().filter(|_| remote) {
        let Some((auth, path)) = crate::trust::split_remote_key(k) else { continue };
        let label = crate::host::Authority::label_of_prefix(auth);
        let trimmed = path.trim_end_matches('/');
        let name = trimmed.rsplit('/').find(|s| !s.is_empty()).unwrap_or("/").to_string();
        let parent = match trimmed.rfind('/') {
            Some(0) => "/".to_string(),
            Some(i) => trimmed[..i].to_string(),
            None => String::new(),
        };
        out.push(RecentEntry { name, parent, description: format!("{path} [{label}]"), tag: Some(remote_tag(auth)), id: format!("\u{0}{k}") });
    }
    out
}

/// Open a [`RecentEntry`] by its id, as the picker does.
pub fn open_recent(wb: &mut Workbench, cx: &mut Cx, id: &str) {
    if let Some(k) = id.strip_prefix('\u{0}') {
        if let Some((auth, path)) = crate::trust::split_remote_key(k)
            && let Some(a) = crate::host::Authority::parse(auth)
            && let Some(p) = crate::host::launch::percent_decoded_path(path)
        {
            wb.switch_host(cx, crate::host::ui::HostTarget::Remote(a, Some(p)));
        }
        return;
    }
    let p = PathBuf::from(id);
    wb.open_folder(cx, &p, true);
}

fn recent_picker(wb: &mut Workbench) {
    let items: Vec<QuickItem> = recent_entries(wb)
        .into_iter()
        .map(|e| QuickItem {
            label: e.name,
            description: e.description,
            icon: Some(if e.tag.is_some() { crate::icons::Icon::Remote } else { crate::icons::Icon::Files }),
            id: e.id,
            ..Default::default()
        })
        .collect();
    quick_input::open_pick(wb, "Select a folder to open", items, |wb, cx, it| open_recent(wb, cx, &it.id));
}

fn copy_path(wb: &mut Workbench, cx: &mut Cx, a: &Value, relative: bool) {
    let Some(p) = explorer_path(wb, a) else { return };
    let s = match (&wb.workspace, relative) {
        (Some(ws), true) => p.relative_to(&ws.root).filter(|r| !r.is_empty()).unwrap_or_else(|| p.display()),
        _ => p.display(),
    };
    cx.clipboard_set(s);
}

/// Explorer delete. `files.enableTrash` / `explorer.confirmDelete` come from the
/// trust-aware settings (user layer while the folder is untrusted) and the dialog states
/// the mode that will actually be used; a permanent delete always asks.
fn delete_file(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    let Some(p) = explorer_path(wb, a) else { return };
    let name = p.file_name().map(|n| crate::pathfmt::middle(&crate::pathfmt::escape(&n), 80)).unwrap_or_default();
    let trash = wb.settings.get_bool("files.enableTrash");
    // Folder or file: what the tree listed (never a local disk call for a remote path).
    let dir = wb.workspace.as_ref().and_then(|w| w.tree.entry_is_dir(&p)).or_else(|| p.as_local().map(Path::is_dir)).unwrap_or(false);
    let doit = move |wb: &mut Workbench, cx: &mut Cx| {
        wb.request_delete(cx, &p, crate::docs::lane::MoveExec::Tree);
    };
    let what = if dir { format!("'{name}' and its contents") } else { format!("'{name}'") };
    if trash && !wb.editor.confirm_delete {
        doit(wb, cx);
        return;
    }
    let (msg, detail, button) = if trash {
        (
            format!("Are you sure you want to delete {what}?"),
            "You can restore it from the Trash.".to_string(),
            "Move to Trash",
        )
    } else {
        (
            format!("Are you sure you want to permanently delete {what}?"),
            "Trash is disabled (files.enableTrash): this cannot be undone.".to_string(),
            "Delete Permanently",
        )
    };
    let m = crate::modal::Modal::new(&msg, &detail, &[button, "Cancel"], 1, move |wb, cx, c| {
        if c == 0 {
            doit(wb, cx);
        }
    });
    // Moving to the trash is recoverable (the safe default, as in VS Code); a permanent
    // delete is dangerous: Cancel is the default and it needs a focus move + Enter.
    wb.show_modal(if trash { m.safe_default(0) } else { m.irreversible(0) });
}

pub fn register(r: &mut CommandRegistry) {
    let c = |id: &str, title: &str, cat: &str, h: fn(&mut Workbench, &mut Cx, &Value)| {
        let cmd = Command::new(id, title, h);
        if cat.is_empty() { cmd } else { cmd.category(cat) }
    };
    // Quick input.
    r.register(c("workbench.action.showCommands", "Show All Commands", "", |wb, _, _| quick_input::open_commands(wb)));
    // An optional string argument prefills the input (VS Code's `quickOpen` query).
    r.register(c("workbench.action.quickOpen", "Go to File...", "", |wb, _, args| quick_input::open_files(wb, args.as_str().unwrap_or(""))));
    r.register(c("breadcrumbs.focusAndSelect", "Focus and Select Breadcrumbs", "", |wb, cx, _| {
        wb.run_command(cx, "workbench.action.gotoSymbol", &Value::Null);
    }));
    r.register(c("workbench.action.gotoLine", "Go to Line/Column...", "", |wb, _, _| quick_input::open_goto_line(wb)));
    r.register(c("workbench.action.selectTheme", "Color Theme", "Preferences", |wb, _, _| quick_input::open_themes(wb)));
    r.register(c("workbench.action.editor.changeLanguageMode", "Change Language Mode", "", |wb, _, _| {
        if wb.active_view().is_some() {
            quick_input::open_languages(wb)
        }
    }));
    r.register(c("workbench.action.editor.changeEOL", "Change End of Line Sequence", "", |wb, _, _| eol_picker(wb)));
    r.register(Command::new("ferrum.toggleEOL", "Toggle End of Line Sequence (LF/CRLF)", |wb, _, _| {
        if let Some(id) = wb.active_doc_id()
            && let Some(d) = wb.docs.get_mut(id)
            && d.is_ready()
        {
            let next = match d.buffer.line_ending() {
                ferrum_text::LineEnding::Lf => ferrum_text::LineEnding::Crlf,
                ferrum_text::LineEnding::Crlf => ferrum_text::LineEnding::Lf,
            };
            d.buffer.set_line_ending(next);
        }
    }));
    r.register(c("editor.action.changeIndentation", "Change Indentation", "", |wb, _, _| indentation_picker(wb)));
    r.register(c("workbench.action.editor.changeEncoding", "Change File Encoding", "", |wb, _, _| {
        wb.notify(Level::Info, "Changing the encoding is not supported yet; files are saved in their original encoding.");
    }));
    r.register(c("workbench.action.openRecent", "Open Recent...", "File", |wb, _, _| recent_picker(wb)));
    // Files.
    r.register(c("workbench.action.files.newUntitledFile", "New Untitled Text File", "File", |wb, cx, _| {
        let id = wb.docs.new_untitled();
        wb.journal.loaded(&mut wb.docs, id);
        let vid = wb.alloc_view_id();
        if let Some(d) = wb.docs.get_mut(id) {
            d.views += 1;
        }
        let g = wb.active_group;
        wb.groups[g].add(crate::tabs::Tab::new(crate::editor::EditorView::new(vid, id), false), |_| false);
        wb.focus = Focus::Editor;
        wb.reset_blink(cx);
    }));
    // System dialogs (or the built-in simple dialog), see `dialogs`.
    r.register(c("workbench.action.files.openFile", "Open File...", "File", |wb, cx, _| crate::dialogs::open_file(wb, cx)));
    r.register(c("workbench.action.files.openFolder", "Open Folder...", "File", |wb, cx, _| crate::dialogs::open_folder(wb, cx)));
    r.register(c("workbench.action.files.save", "Save", "File", |wb, cx, _| wb.save_active(cx, false)));
    r.register(c("workbench.action.files.saveAs", "Save As...", "File", |wb, cx, _| wb.save_active(cx, true)));
    r.register(c("workbench.action.files.saveAll", "Save All", "File", |wb, cx, _| wb.save_all_dirty(cx, true)));
    r.register(c("workbench.action.files.revert", "Revert File", "File", |wb, cx, args| {
        // The file is re-read; the document becomes the file's text (and clean) only when
        // that read lands for the document as it was at this press. A read that cannot
        // happen leaves it dirty, and says so. `{"doc": id}`: "Revert Again" of a document.
        let doc = args.get("doc").and_then(Value::as_u64).map(|d| d as crate::docs::DocId).or_else(|| wb.active_doc_id());
        if let Some(id) = doc {
            wb.revert_doc(cx, id);
        }
    }));
    // The actions of the "changed on disk" notifications (`{"doc": id}`; else the active one).
    r.register(c("workbench.files.action.compareWithSaved", "Compare Active File with Saved", "File", |wb, cx, args| {
        let doc = args.get("doc").and_then(Value::as_u64).map(|d| d as crate::docs::DocId).or_else(|| wb.active_doc_id());
        if let Some(id) = doc {
            wb.compare_with_disk(cx, id);
        }
    }));
    // "Retry" of the "could not re-read" notification: read the file again now.
    r.register(c("workbench.files.action.rereadFromDisk", "Read the File Again from Disk", "File", |wb, cx, args| {
        let doc = args.get("doc").and_then(Value::as_u64).map(|d| d as crate::docs::DocId).or_else(|| wb.active_doc_id());
        if let Some(id) = doc {
            wb.toasts.dismiss_key(&format!("disk.reread.{id}"));
            wb.docs.check_external_doc(id);
            wb.pump_lanes(cx);
        }
    }));
    r.register(c("workbench.action.files.fileWatchingHelp", "File Watching: Learn More", "File", |wb, cx, _| wb.show_file_watching_help(cx)));
    r.register(c("workbench.action.files.openUnsavedCopy", "Open Unsaved Changes as a Copy", "File", |wb, cx, args| {
        let doc = args.get("doc").and_then(Value::as_u64).map(|d| d as crate::docs::DocId).or_else(|| wb.active_doc_id());
        if let Some(id) = doc {
            wb.open_unsaved_copy(cx, id);
        }
    }));
    r.register(c("workbench.action.files.cancelPendingOperations","Cancel Pending File Operations", "File", |wb, cx, _| wb.cancel_pending_operations(cx)));
    r.register(c("workbench.action.toggleAutoSave", "Toggle Auto Save", "File", |wb, _, _| {
        let next = if wb.editor.auto_save == "off" { "afterDelay" } else { "off" };
        if let Err(e) = wb.settings.set_user("files.autoSave", Value::String(next.into())) {
            wb.notify(Level::Error, &format!("Could not update settings: {e:#}"));
        } else {
            wb.editor.auto_save = next.into();
        }
    }));
    r.register(c("workbench.action.closeActiveEditor", "Close Editor", "View", |wb, cx, _| wb.close_active(cx)));
    r.register(c("workbench.action.closeAllEditors", "Close All Editors", "View", |wb, cx, _| wb.close_all(cx, false)));
    r.register(c("workbench.action.closeOtherEditors", "Close Other Editors in Group", "View", |wb, cx, _| {
        let g = &wb.groups[wb.active_group];
        let keep = g.active_tab().map(|t| t.id());
        let ids: Vec<_> = g.tabs.iter().map(|t| t.id()).filter(|id| Some(*id) != keep).collect();
        for id in ids {
            wb.close_view(cx, id, false);
        }
    }));
    r.register(c("workbench.action.closeUnmodifiedEditors", "Close Saved Editors in Group", "View", |wb, cx, _| {
        let ids: Vec<_> = wb.groups[wb.active_group]
            .tabs
            .iter()
            .filter(|t| !t.doc().and_then(|d| wb.docs.get(d)).is_some_and(|d| d.is_dirty()))
            .map(|t| t.id())
            .collect();
        for id in ids {
            wb.close_view(cx, id, false);
        }
    }));
    r.register(c("workbench.action.reopenClosedEditor", "Reopen Closed Editor", "View", |wb, cx, _| wb.reopen_closed(cx)));
    r.register(c("workbench.action.keepEditor", "Keep Editor", "View", |wb, _, _| {
        let g = wb.active_group;
        if let Some(t) = wb.groups[g].active_tab_mut() {
            t.preview = false;
        }
    }));
    r.register(c("workbench.action.nextEditor", "Open Next Editor", "View", |wb, cx, _| {
        let g = &mut wb.groups[wb.active_group];
        if !g.tabs.is_empty() {
            let n = (g.active + 1) % g.tabs.len();
            g.activate(n);
        }
        wb.reset_blink(cx);
    }));
    r.register(c("workbench.action.previousEditor", "Open Previous Editor", "View", |wb, cx, _| {
        let g = &mut wb.groups[wb.active_group];
        if !g.tabs.is_empty() {
            let n = (g.active + g.tabs.len() - 1) % g.tabs.len();
            g.activate(n);
        }
        wb.reset_blink(cx);
    }));
    for (id, title) in [
        ("workbench.action.openNextRecentlyUsedEditorInGroup", "Open Next Recently Used Editor in Group"),
        ("workbench.action.openPreviousRecentlyUsedEditorInGroup", "Open Previous Recently Used Editor in Group"),
    ] {
        r.register(Command::new(id, title, |wb, cx, _| {
            let g = &mut wb.groups[wb.active_group];
            if let Some(&vid) = g.mru.get(1)
                && let Some(i) = g.index_of_view(vid)
            {
                g.activate(i);
            }
            wb.reset_blink(cx);
        }).category("View"));
    }
    r.register(c("workbench.action.splitEditor", "Split Editor", "View", |wb, cx, _| wb.split_editor(cx)));
    r.register(c("workbench.action.focusFirstEditorGroup", "Focus First Editor Group", "View", |wb, cx, _| wb.focus_group(0, cx)));
    r.register(c("workbench.action.focusSecondEditorGroup", "Focus Second Editor Group", "View", |wb, cx, _| wb.focus_group(1, cx)));
    r.register(c("workbench.action.focusThirdEditorGroup", "Focus Third Editor Group", "View", |wb, cx, _| wb.focus_group(2, cx)));
    r.register(c("workbench.action.focusLeftGroup", "Focus Left Editor Group", "View", |wb, cx, _| {
        let i = wb.active_group.saturating_sub(1);
        wb.focus_group(i, cx)
    }));
    r.register(c("workbench.action.focusRightGroup", "Focus Right Editor Group", "View", |wb, cx, _| {
        let i = (wb.active_group + 1).min(wb.groups.len() - 1);
        wb.focus_group(i, cx)
    }));
    r.register(c("workbench.action.focusActiveEditorGroup", "Focus Active Editor Group", "View", |wb, cx, _| wb.focus_editor(cx)));
    r.register(c("workbench.action.focusSideBar", "Focus into Primary Side Bar", "View", |wb, cx, _| wb.focus_sidebar(cx)));
    // Layout.
    r.register(c("workbench.action.toggleSidebarVisibility", "Toggle Primary Side Bar Visibility", "View", |wb, cx, _| {
        if crate::agent_mode::is_agent(wb) {
            // Agent Mode: the chat list
            crate::agent_mode::nav::toggle(wb, cx);
            return;
        }
        wb.sidebar.visible = !wb.sidebar.visible;
        if !wb.sidebar.visible && wb.focus == Focus::Sidebar {
            wb.focus_editor(cx);
        }
    }));
    // F6 / Shift+F6: title bar, activity bar, side bar, editor, panel,
    // secondary side bar, status bar.
    r.register(c("workbench.action.focusNextPart", "Focus Next Part", "View", |wb, cx, _| crate::workbench::chrome_focus::cycle(wb, cx, true)));
    r.register(c("workbench.action.focusPreviousPart", "Focus Previous Part", "View", |wb, cx, _| crate::workbench::chrome_focus::cycle(wb, cx, false)));
    r.register(c("workbench.action.togglePanel", "Toggle Panel Visibility", "View", |wb, cx, _| {
        wb.panel.visible = !wb.panel.visible;
        if wb.panel.visible {
            wb.focus_panel(cx);
        } else if wb.focus == Focus::Panel {
            wb.focus_editor(cx);
        }
    }));
    r.register(c("workbench.action.toggleMaximizedPanel", "Toggle Maximized Panel", "View", |wb, _, _| {
        wb.panel_maximized = !wb.panel_maximized;
        wb.panel.visible = true;
    }));
    r.register(c("workbench.action.output.toggleOutput", "Toggle Output", "View", |wb, cx, _| toggle_panel_view(wb, cx, crate::output::ID)));
    // Go Back and Go Forward: core. The history is recorded for every window (`lsp::nav::observe`
    // runs after each event); only the language-server jumps add to it.
    r.register(c("workbench.action.navigateBack", "Go Back", "Go", |wb, cx, _| crate::lsp::nav::navigate(wb, cx, true)));
    r.register(c("workbench.action.navigateForward", "Go Forward", "Go", |wb, cx, _| crate::lsp::nav::navigate(wb, cx, false)));
    // The secondary side bar's layout commands: core (Agents only adds the chat view).
    r.register(
        Command::new("workbench.action.toggleAuxiliaryBar", "Toggle Secondary Side Bar Visibility", |wb, cx, _| {
            // (Nothing to show while the bar has no view: Agents off.)
            if wb.mode == crate::agent_mode::WindowMode::Agent || wb.aux.views.is_empty() {
                return;
            }
            wb.aux.visible = !wb.aux.visible;
            if wb.aux.visible {
                wb.focus_aux(cx);
                if wb.features.on(crate::features::Feature::Agents) {
                    crate::agent::ensure_detect(wb, false);
                }
            } else if wb.focus == Focus::Aux {
                wb.focus_editor(cx);
            }
        })
        .category("View"),
    );
    r.register(Command::new("workbench.action.focusAuxiliaryBar", "Focus into Secondary Side Bar", |wb, cx, _| {
        if !wb.aux.views.is_empty() {
            wb.focus_aux(cx);
        }
    }).category("View"));
    // The Problems panel is the language servers' (it is registered by `lsp::install`): the
    // command goes with it, so with Language servers off it is not offered.
    r.begin_feature(crate::features::Feature::LanguageServers);
    r.register(c("workbench.actions.view.problems", "Focus on Problems View", "View", |wb, cx, _| toggle_panel_view(wb, cx, "workbench.panel.markers")));
    r.end_feature();
    r.register(c("workbench.view.explorer", "Show Explorer", "View", |wb, cx, _| show_sidebar_view(wb, cx, explorer::ID)));
    r.register(c("workbench.action.zoomIn", "Zoom In", "View", |wb, cx, _| zoom(wb, cx, 1.0)));
    r.register(c("workbench.action.zoomOut", "Zoom Out", "View", |wb, cx, _| zoom(wb, cx, -1.0)));
    r.register(c("workbench.action.zoomReset", "Reset Zoom", "View", |wb, cx, _| zoom(wb, cx, 0.0)));
    // Preferences.
    r.register(c("workbench.action.openSettingsJson", "Open User Settings (JSON)", "Preferences", |wb, cx, _| {
        let p = wb.settings.user_path().to_path_buf();
        open_settings_file(wb, cx, p, "{\n    \n}\n");
    }));
    // `workbench.action.openSettings` and the Settings editor's commands: `settings_ui`.
    crate::settings_ui::register(r);
    r.register(c("workbench.action.openGlobalKeybindingsFile", "Open Keyboard Shortcuts (JSON)", "Preferences", |wb, cx, _| {
        let p = crate::workbench::keybindings_path();
        open_settings_file(wb, cx, p, "// Place your key bindings in this file to override the defaults\n[\n]\n");
    }));
    r.register(c("workbench.action.quit", "Quit", "File", |wb, cx, _| wb.request_quit(cx)));
    r.register(c("workbench.action.newWindow", "New Window", "File", |wb, _, _| new_window(wb)));
    r.register(c("workbench.action.showAboutDialog", "About", "Help", |wb, _, _| {
        let line = crate::renderer::about_line(wb.renderer.info);
        wb.notify(Level::Info, &format!("Ferrum {} - a native code editor. {line}", env!("CARGO_PKG_VERSION")));
    }));
    r.register(c("notifications.clearAll", "Clear All Notifications", "Notifications", |wb, _, _| wb.toasts.clear()));
    r.register(c("notifications.hideToasts", "Hide Notification Toasts", "Notifications", |wb, _, _| wb.toasts.clear()));
    r.register(c("notifications.focusToasts", "Focus Notification Toast", "Notifications", |wb, cx, _| {
        wb.toasts.focused = wb.toasts.focusable().first().copied();
        cx.request_redraw();
    }));
    // Explorer / lists.
    r.register(Command::new("list.focusUp", "List Focus Up", |wb, _, _| with_explorer(wb, |e, wb| e.move_focus(wb, -1))).hidden());
    r.register(Command::new("list.focusDown", "List Focus Down", |wb, _, _| with_explorer(wb, |e, wb| e.move_focus(wb, 1))).hidden());
    r.register(Command::new("list.focusPageUp", "List Page Up", |wb, _, _| with_explorer(wb, |e, wb| {
        let n = e.page_rows();
        e.move_focus(wb, -n)
    })).hidden());
    r.register(Command::new("list.focusPageDown", "List Page Down", |wb, _, _| with_explorer(wb, |e, wb| {
        let n = e.page_rows();
        e.move_focus(wb, n)
    })).hidden());
    r.register(Command::new("list.focusFirst", "List Focus First", |wb, _, _| with_explorer(wb, |e, wb| e.focus_edge(wb, false))).hidden());
    r.register(Command::new("list.focusLast", "List Focus Last", |wb, _, _| with_explorer(wb, |e, wb| e.focus_edge(wb, true))).hidden());
    r.register(Command::new("list.collapse", "List Collapse", |wb, _, _| with_explorer(wb, |e, wb| e.collapse(wb))).hidden());
    r.register(Command::new("list.expand", "List Expand", |wb, _, _| with_explorer(wb, |e, wb| e.expand(wb))).hidden());
    r.register(Command::new("list.toggleExpand", "List Toggle Expand", |wb, _, _| with_explorer(wb, |e, wb| e.toggle(wb))).hidden());
    r.register(Command::new("list.select", "List Select", |wb, cx, _| {
        with_sidebar_of::<Explorer, _>(wb, explorer::ID, |e, wb| e.select(wb, cx));
    }).hidden());
    r.register(c("explorer.newFile", "New File...", "File", |wb, cx, a| {
        let at = a.get("path").and_then(Value::as_str).and_then(|p| wb.host_path_arg(p));
        wb.focus_sidebar(cx);
        if let Some(i) = wb.sidebar.index_of(explorer::ID) {
            wb.sidebar.active = i;
        }
        with_explorer(wb, |e, wb| e.start_new(wb, false, at.as_ref()));
    }));
    r.register(c("explorer.newFolder", "New Folder...", "File", |wb, cx, a| {
        let at = a.get("path").and_then(Value::as_str).and_then(|p| wb.host_path_arg(p));
        wb.focus_sidebar(cx);
        with_explorer(wb, |e, wb| e.start_new(wb, true, at.as_ref()));
    }));
    r.register(c("renameFile", "Rename", "Explorer", |wb, cx, a| {
        let at = a.get("path").and_then(Value::as_str).and_then(|p| wb.host_path_arg(p));
        wb.focus_sidebar(cx);
        with_explorer(wb, |e, wb| e.start_rename(wb, at.as_ref()));
    }));
    r.register(c("deleteFile", "Delete", "Explorer", delete_file));
    r.register(c("copyFilePath", "Copy Path of Active File", "File", |wb, cx, a| copy_path(wb, cx, a, false)));
    r.register(c("copyRelativeFilePath", "Copy Relative Path of Active File", "File", |wb, cx, a| copy_path(wb, cx, a, true)));
    r.register(c("revealFileInOS", "Reveal in File Manager", "File", |wb, _, a| {
        let Some(p) = explorer_path(wb, a) else { return };
        // Unix: `xdg-open <dir>`; Windows: ShellExecuteW on a folder, Explorer's own program
        // with the file selected for a file (never a shell).
        let shown = match reveal_target(wb, &p) {
            Some(Ok(target)) => ferrum_platform::open::reveal(&target).map_err(|e| e.to_string()),
            Some(Err(e)) => Err(e),
            // a file of an SSH host or a container has no place in this machine's file manager
            None => return,
        };
        if let Err(e) = shown {
            wb.notify(Level::Error, &format!("Could not open file manager: {e}"));
        }
    }));
    r.register(c("workbench.files.action.collapseExplorerFolders", "Collapse Folders in Explorer", "File", |wb, _, _| {
        if let Some(ws) = wb.workspace.as_mut() {
            for p in ws.tree.expanded_paths() {
                ws.tree.collapse(&p);
            }
        }
    }));
    r.register(c("workbench.files.action.refreshFilesExplorer", "Refresh Explorer", "File", |wb, _, _| {
        if let Some(ws) = wb.workspace.as_mut() {
            ws.tree.refresh_all();
            ws.finder.refresh();
        }
    }));
    r.register(c("workbench.files.action.showActiveFileInExplorer", "Reveal Active File in Explorer View", "File", |wb, cx, _| {
        if let Some(p) = wb.active_doc_view().and_then(|(d, _)| d.path().map(Path::to_path_buf)) {
            wb.sidebar.visible = true;
            if let Some(i) = wb.sidebar.index_of(explorer::ID) {
                wb.sidebar.active = i;
            }
            wb.reveal_in_explorer(&p);
            wb.focus_sidebar(cx);
        }
    }));
}

/// A run that only records a new window instead of starting one: headless, or a windowed
/// script (`test_mode`). A scripted run never starts an ordinary window: that child would be an
/// interactive window with the OS key store, outliving the test. No environment marker is
/// passed to a child instead (it would open an environment path into an interactive window).
pub(crate) fn records_new_windows(headless: bool, test_mode: bool) -> bool {
    headless || test_mode
}

/// File > New Window: start this same program again with an empty window (VS Code opens a
/// new local window with no folder, also from a remote window). The new process is not a
/// child we supervise: it outlives this window. Scripted runs only record it.
fn new_window(wb: &mut Workbench) {
    if records_new_windows(wb.headless, wb.commands.test_mode) {
        wb.new_windows_requested += 1;
        return;
    }
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            wb.notify(Level::Error, &format!("Could not open a new window: {e}"));
            return;
        }
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--new-window").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    match ferrum_platform::process::spawn_detached(&mut cmd) {
        // Reap it whenever it exits so it never lingers as a zombie of this window.
        Ok(mut child) => {
            let _ = std::thread::Builder::new().name("new-window-reap".into()).spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => wb.notify(Level::Error, &format!("Could not open a new window: {e}")),
    }
}

#[cfg(test)]
mod reveal_tests {
    use super::*;
    use ferrum_remote::RemotePath;

    #[test]
    fn a_wsl_file_is_shown_through_windows_and_other_hosts_files_nowhere() {
        let local = HostPath::Local(PathBuf::from("/home/me/a.txt"));
        let remote = HostPath::Remote(RemotePath::from_bytes(b"/home/me/kt/a.png".to_vec()).unwrap());
        assert_eq!(reveal_plan(false, None, &local), Some(Ok(PathBuf::from("/home/me/a.txt"))));
        assert_eq!(reveal_plan(true, Some("Ubuntu"), &remote), Some(Ok(PathBuf::from(r"\\wsl.localhost\Ubuntu\home\me\kt\a.png"))));
        // an SSH host or a container (no distribution), a distribution not known yet, not Windows
        assert_eq!(reveal_plan(true, None, &remote), None);
        assert_eq!(reveal_plan(true, Some(""), &remote), None);
        assert_eq!(reveal_plan(false, Some("Ubuntu"), &remote), None);
        // a name Windows cannot spell is said, not opened as another file
        let odd = HostPath::Remote(RemotePath::from_bytes(b"/home/me/a:b".to_vec()).unwrap());
        assert!(matches!(reveal_plan(true, Some("Ubuntu"), &odd), Some(Err(_))));
    }
}

#[cfg(test)]
mod new_window_tests {
    /// A scripted run never starts an ordinary window (File > New Window, Agent Mode's Open in
    /// New Window, a collaboration join): headless or a windowed script, it records the request.
    /// Only a window a user runs spawns one.
    #[test]
    fn a_scripted_run_records_a_new_window_and_spawns_none() {
        assert!(super::records_new_windows(true, false), "headless");
        assert!(super::records_new_windows(false, true), "a windowed script");
        assert!(super::records_new_windows(true, true));
        assert!(!super::records_new_windows(false, false), "a window a user runs");
    }
}

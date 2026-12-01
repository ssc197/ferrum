//! The light folder open of Agent Mode and the dormant / wake transitions of the
//! workspace services.
//!
//! A light open is `Workbench::open_folder_now` / `open_remote_folder_now` with a dormant
//! workspace, the user settings layer only and no session restore (the branch is in those
//! functions, so the trust decision, its prompt, the recent-folder entry and the window
//! title stay one code path). This module holds what differs: waking the services for the
//! IDE and putting them back to sleep.

use crate::workbench::Workbench;
use ferrum_gfx::Cx;

/// The folder was opened light (Agent Mode).
pub fn opened(wb: &mut Workbench) {
    if let Some(ws) = &wb.workspace {
        log::info!("agent mode: opened {} with dormant services", ws.root.display());
    }
}

/// Open in Editor, steps 2 to 5: the workspace settings layer,
/// the live tree / finder / git (each on its own threads), per-document syntax, the
/// language-server gate (`lsp::reconcile` looks at the mode; its `reconcile_needed` stayed
/// set, so the next wake sees every document).
pub fn wake(wb: &mut Workbench, cx: &mut Cx) {
    let trusted = wb.is_trusted();
    let root = wb.workspace.as_ref().map(|w| w.root.clone());
    match &root {
        Some(crate::host::HostPath::Local(root)) => {
            // 2. the workspace settings layer (restricted until trusted, as on a folder open)
            wb.settings = crate::trust::load_settings(Some(root), trusted);
            if let Some(w) = &wb.watcher {
                wb.settings.watch(w);
            }
            wb.apply_settings(cx);
            // 3. the services
            if wb.workspace.as_ref().is_some_and(|w| w.is_dormant()) {
                let ws = crate::workbench::make_workspace(root, &wb.waker, wb.watcher.as_ref(), &wb.settings, trusted);
                wb.workspace = Some(ws);
            }
        }
        Some(crate::host::HostPath::Remote(root)) => {
            if let Some(conn) = wb.host.conn().cloned()
                && wb.workspace.as_ref().is_some_and(|w| w.is_dormant())
            {
                let generation = wb.host.generation();
                let ws = crate::workbench::make_remote_workspace(&conn, generation, root, &wb.waker, &wb.settings, trusted);
                wb.workspace = Some(ws);
            }
            // 2. the workspace layer comes from the server
            crate::host::request_settings(wb);
            wb.apply_settings(cx);
        }
        None => {}
    }
    // 4. per-document syntax: each loaded document with a grammar gets its parse
    wb.docs.set_syntax_enabled(true);
    // 5. language servers: the gate opens with the mode (already `Ide` here)
    crate::lsp::trust_changed(wb, false);
}

/// Back to Agent Mode: the language servers stop, the
/// services become dormant (threads end, watches are released), the workspace settings
/// layer is dropped, syntax threads and the folding worker end, clean documents without a
/// tab that the agent service does not keep are closed.
pub fn sleep(wb: &mut Workbench, cx: &mut Cx) {
    crate::lsp::stop_all(wb, "agent mode");
    if let Some(ws) = wb.workspace.as_mut() {
        ws.go_dormant();
    }
    if let (Some(w), Some(p)) = (&wb.watcher, wb.settings.workspace_path()) {
        w.unwatch_file(p);
    }
    wb.settings = crate::trust::load_settings(None, true);
    if let Some(w) = &wb.watcher {
        wb.settings.watch(w);
    }
    wb.apply_settings(cx);
    wb.docs.set_syntax_enabled(false);
    wb.folding.stop_worker();
    crate::scm::stop_gutter(wb);
    // Clean file documents without a view that the agent service does not keep.
    let unused: Vec<crate::docs::DocId> = wb
        .docs
        .iter()
        .filter(|d| d.views == 0 && d.is_file() && !d.is_dirty() && !wb.agent.kept.contains(&d.id))
        .map(|d| d.id)
        .collect();
    for id in unused {
        wb.drop_doc(id);
    }
}

/// Agent Mode's light open of a local folder as the window's project:
/// the agents of the previous folder stop, the trust decision and its prompt,
/// dormant services, the user settings layer only. Documents stay as they are (none is on
/// screen; a dirty one keeps its journal).
pub fn open_project(wb: &mut Workbench, cx: &mut Cx, root: &std::path::Path) {
    if wb.host.is_remote() {
        wb.switch_host(cx, crate::host::ui::HostTarget::Local(Some(root.to_path_buf())));
        return;
    }
    wb.open_folder_now(cx, root, false);
}

/// The window leaves its project (a new chat without a project): the agents stop, no
/// folder, no workspace settings, no trust state.
pub fn close_project(wb: &mut Workbench, cx: &mut Cx) {
    if wb.workspace.is_none() {
        return;
    }
    if wb.host.is_remote() {
        wb.switch_host(cx, crate::host::ui::HostTarget::Local(None));
        return;
    }
    crate::lsp::stop_all(wb, "folder closed");
    crate::agent::stop_all(wb, "folder closed");
    wb.workspace = None;
    wb.trust = Default::default();
    crate::trust::set_open_folder(None);
    wb.settings = crate::trust::load_settings(None, true);
    if let Some(w) = &wb.watcher {
        wb.settings.watch(w);
    }
    wb.apply_settings(cx);
    wb.set_window_title(cx, None);
    log::info!("agent mode: the project was closed for a chat without a project");
}

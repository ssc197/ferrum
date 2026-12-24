//! Explorer side bar view over the host's file tree (`host::services::HostTree`: local or
//! inside WSL): virtualised rows, indent guides, twisties, preview/pinned opening, inline
//! rename / new file, context menu. Paths are `HostPath`s; while the host is unreachable the
//! view says so instead of showing the last listing.

use crate::host::HostPath;
use crate::icons::{self, Icon};
use crate::keymap::ContextKeys;
use crate::menu::MenuEntry;
use crate::workbench::views::SidebarView;
use crate::workbench::{OpenOptions, Workbench};
use ferrum_gfx::ui::{ScrollMetrics, Scrollbar, TextInput, TextInputStyle, visible_range};
use ferrum_gfx::{Cx, Event, FontId, Key, MouseButton, Point, Rect, Scene, TextStyle};
use serde_json::{Value, json};
use std::any::Any;

pub const ID: &str = "workbench.view.explorer";

#[derive(Clone, Debug, PartialEq)]
enum EditKind {
    Rename(HostPath),
    NewFile(HostPath),
    NewFolder(HostPath),
}

struct InlineEdit {
    kind: EditKind,
    input: TextInput,
}

pub struct Explorer {
    selected: Option<HostPath>,
    /// More selected items (Ctrl+click), dragged together with `selected`.
    extra: Vec<HostPath>,
    /// A left press on a row: where, and its path (a drag starts once the pointer moved).
    press: Option<(Point, HostPath)>,
    scroll: f32,
    hover: Option<usize>,
    rows_rect: Rect,
    row_h: f32,
    edit: Option<InlineEdit>,
    pending_reveal: Option<HostPath>,
    scrollbar: Scrollbar,
    focused: bool,
    /// The row that taking the focus selected (the first one) while nothing was: not a choice
    /// of the user, so a header click's New File / New Folder still goes to the root.
    auto_selected: Option<HostPath>,
    header_rect: Rect,
    action_rects: Vec<(Rect, &'static str)>,
    collapsed: bool,
    /// The "Open Folder" button of the empty state (no folder open).
    open_folder_button: Option<Rect>,
    /// The new-name row as painted: (the name box, its icon, the icon is a folder's).
    edit_row: Option<(Rect, Rect, bool)>,
    /// Geometry of the rows painted last (for `dump-state`): name, shown label, twistie,
    /// icon, label right edge.
    geom: Vec<RowGeom>,
}

struct RowGeom {
    name: String,
    shown: String,
    twistie: Option<Rect>,
    /// The file-type mark (files) or the twistie box (folders).
    icon: Rect,
    label: Rect,
    /// The row's highlight rect.
    rect: Rect,
    /// The file-type mark group (files only).
    mark: Option<&'static str>,
}

impl Default for Explorer {
    fn default() -> Self {
        Self::new()
    }
}

impl Explorer {
    pub fn new() -> Explorer {
        Explorer {
            selected: None,
            extra: Vec::new(),
            press: None,
            scroll: 0.0,
            hover: None,
            rows_rect: Rect::ZERO,
            row_h: 22.0,
            edit: None,
            pending_reveal: None,
            open_folder_button: None,
            edit_row: None,
            scrollbar: Scrollbar::vertical(),
            focused: false,
            header_rect: Rect::ZERO,
            action_rects: Vec::new(),
            auto_selected: None,
            collapsed: false,
            geom: Vec::new(),
        }
    }

    fn rows_len(wb: &Workbench) -> usize {
        if wb.host.offline().is_some() {
            return 0;
        }
        wb.workspace.as_ref().map(|w| w.tree.visible_rows().len()).unwrap_or(0)
    }

    fn row_path(wb: &Workbench, i: usize) -> Option<(HostPath, bool, bool)> {
        let ws = wb.workspace.as_ref()?;
        let row = ws.tree.visible_rows().get(i)?;
        if row.more > 0 {
            return None;
        }
        Some((ws.tree.entry_path(row.entry_id), row.is_dir, row.expanded))
    }

    /// The directory whose "N more…" row is row `i`.
    fn more_row_dir(wb: &Workbench, i: usize) -> Option<HostPath> {
        let ws = wb.workspace.as_ref()?;
        let row = ws.tree.visible_rows().get(i)?;
        (row.more > 0).then(|| ws.tree.entry_path(row.entry_id))
    }

    fn selected_index(&self, wb: &Workbench) -> Option<usize> {
        let ws = wb.workspace.as_ref()?;
        ws.tree.row_index(self.selected.as_ref()?)
    }

    /// Select (and scroll to) `path` once it is visible.
    pub fn reveal(&mut self, wb: &mut Workbench, path: &HostPath) {
        let Some(ws) = wb.workspace.as_mut() else { return };
        if !path.starts_with(&ws.root) {
            return;
        }
        ws.tree.reveal(path);
        self.set_selected(Some(path.clone()));
        self.pending_reveal = Some(path.clone());
        self.try_scroll_reveal(wb);
    }

    fn try_scroll_reveal(&mut self, wb: &Workbench) {
        let Some(p) = self.pending_reveal.clone() else { return };
        let Some(ws) = wb.workspace.as_ref() else { return };
        if let Some(i) = ws.tree.row_index(&p) {
            let vh = self.rows_rect.h.max(self.row_h);
            self.scroll = ferrum_gfx::ui::scroll_to_reveal(self.scroll, vh, self.row_h, i);
            self.pending_reveal = None;
        }
    }

    fn ensure_selected_visible(&mut self, wb: &Workbench) {
        if let Some(i) = self.selected_index(wb) {
            let vh = self.rows_rect.h.max(self.row_h);
            self.scroll = ferrum_gfx::ui::scroll_to_reveal(self.scroll, vh, self.row_h, i);
        }
    }

    pub fn move_focus(&mut self, wb: &mut Workbench, delta: i64) {
        let n = Self::rows_len(wb);
        if n == 0 {
            return;
        }
        let cur = self.selected_index(wb).map(|i| i as i64).unwrap_or(-1);
        let mut next = (cur + delta).clamp(0, n as i64 - 1);
        // Step over "N more…" rows (they are not entries).
        let step = if delta < 0 { -1 } else { 1 };
        while Self::row_path(wb, next as usize).is_none() && (0..n as i64).contains(&(next + step)) {
            next += step;
        }
        if let Some((p, ..)) = Self::row_path(wb, next as usize) {
            self.set_selected(Some(p));
        }
        self.ensure_selected_visible(wb);
    }

    pub fn focus_edge(&mut self, wb: &mut Workbench, last: bool) {
        let n = Self::rows_len(wb);
        if n == 0 {
            return;
        }
        let i = if last { n - 1 } else { 0 };
        if let Some((p, ..)) = Self::row_path(wb, i) {
            self.set_selected(Some(p));
        }
        self.ensure_selected_visible(wb);
    }

    pub fn page_rows(&self) -> i64 {
        ((self.rows_rect.h / self.row_h).floor() as i64).max(1)
    }

    /// Left arrow: collapse, or go to the parent.
    pub fn collapse(&mut self, wb: &mut Workbench) {
        self.auto_selected = None;
        let Some(i) = self.selected_index(wb) else { return };
        let Some((p, is_dir, expanded)) = Self::row_path(wb, i) else { return };
        if is_dir && expanded {
            if let Some(ws) = wb.workspace.as_mut() {
                ws.tree.collapse(&p);
            }
        } else if let Some(parent) = p.parent()
            && wb.workspace.as_ref().is_some_and(|w| parent != w.root)
        {
            self.set_selected(Some(parent));
            self.ensure_selected_visible(wb);
        }
    }

    /// Right arrow: expand, or go to the first child.
    pub fn expand(&mut self, wb: &mut Workbench) {
        self.auto_selected = None;
        let Some(i) = self.selected_index(wb) else { return };
        let Some((p, is_dir, expanded)) = Self::row_path(wb, i) else { return };
        if !is_dir {
            return;
        }
        if !expanded {
            if let Some(ws) = wb.workspace.as_mut() {
                ws.tree.expand(&p);
            }
        } else {
            self.move_focus(wb, 1);
        }
    }

    pub fn toggle(&mut self, wb: &mut Workbench) {
        self.auto_selected = None;
        let Some(i) = self.selected_index(wb) else { return };
        if let Some((p, true, _)) = Self::row_path(wb, i)
            && let Some(ws) = wb.workspace.as_mut()
        {
            ws.tree.toggle(&p);
        }
    }

    /// Enter: open the file (pinned) or toggle the folder.
    pub fn select(&mut self, wb: &mut Workbench, cx: &mut Cx) {
        self.auto_selected = None;
        let Some(i) = self.selected_index(wb) else { return };
        let Some((p, is_dir, _)) = Self::row_path(wb, i) else { return };
        if is_dir {
            if let Some(ws) = wb.workspace.as_mut() {
                ws.tree.toggle(&p);
            }
        } else {
            wb.open_host_file(cx, &p, OpenOptions { preview: false, focus: true, ..Default::default() });
        }
    }

    /// The selection changed by the user or by an action: it is no longer the one
    /// `on_focus` made on its own (`auto_selected`).
    fn set_selected(&mut self, p: Option<HostPath>) {
        self.selected = p;
        self.auto_selected = None;
    }

    pub fn selected_path(&self) -> Option<HostPath> {
        self.selected.clone()
    }

    /// Directory new entries go into: the selected folder, else the selected file's parent.
    /// (Whether a path is a folder comes from the tree, never from the local disk.)
    fn target_dir(&self, wb: &Workbench, explicit: Option<&HostPath>) -> Option<HostPath> {
        let ws = wb.workspace.as_ref()?;
        // a selection the Explorer made by itself on focus is not a choice: the root
        // (one rule for the header icon and the commands)
        let own = self.selected.is_some() && self.selected == self.auto_selected;
        let p = explicit.cloned().or_else(|| if own { None } else { self.selected.clone() });
        match p {
            Some(p) if p == ws.root || ws.tree.entry_is_dir(&p) == Some(true) => Some(p),
            Some(p) if !p.starts_with(&ws.root) => Some(ws.root.clone()),
            Some(p) => p.parent(),
            None => Some(ws.root.clone()),
        }
    }

    pub fn start_new(&mut self, wb: &mut Workbench, folder: bool, at: Option<&HostPath>) {
        let Some(dir) = self.target_dir(wb, at) else { return };
        // the name row is painted in the expanded section only
        self.collapsed = false;
        if let Some(ws) = wb.workspace.as_mut()
            && dir != ws.root
        {
            ws.tree.expand(&dir);
        }
        let mut input = TextInput::new();
        input.set_focused(true);
        self.edit = Some(InlineEdit {
            kind: if folder {
                EditKind::NewFolder(dir)
            } else {
                EditKind::NewFile(dir)
            },
            input,
        });
        self.focused = true;
    }

    pub fn start_rename(&mut self, wb: &mut Workbench, at: Option<&HostPath>) {
        self.auto_selected = None;
        let Some(p) = at.cloned().or_else(|| self.selected.clone()) else {
            return;
        };
        let _ = wb;
        let name = p.file_name().unwrap_or_default();
        let mut input = TextInput::new();
        input.set_text(name.clone());
        // Select the stem like VS Code.
        let stem = name.rfind('.').filter(|&i| i > 0).unwrap_or(name.len());
        input.set_selection(0, stem);
        input.set_focused(true);
        self.set_selected(Some(p.clone()));
        self.edit = Some(InlineEdit {
            kind: EditKind::Rename(p),
            input,
        });
    }

    fn commit_edit(&mut self, wb: &mut Workbench, cx: &mut Cx) {
        let Some(e) = self.edit.take() else { return };
        let name = e.input.text().trim().to_string();
        if name.is_empty() || name.contains('/') && matches!(e.kind, EditKind::Rename(_)) {
            return;
        }
        let Some(ws) = wb.workspace.as_mut() else { return };
        match e.kind {
            EditKind::Rename(p) => {
                if p.file_name().is_some_and(|n| n == name) {
                    return;
                }
                // Through the move book: the rename on disk waits for a save of the file that
                // is being written (the documents' lanes), then the tree performs it.
                if let Some(parent) = p.parent() {
                    let to = parent.join(&name);
                    self.set_selected(Some(to.clone()));
                    wb.request_move(cx, &p, &to, crate::docs::lane::MoveExec::Tree);
                }
            }
            EditKind::NewFile(dir) => {
                let path = dir.join(&name);
                ws.tree.create_file(&path);
                self.set_selected(Some(path.clone()));
                wb.pending_open_after_create = Some(path);
            }
            EditKind::NewFolder(dir) => {
                let path = dir.join(&name);
                ws.tree.create_dir(&path);
                self.set_selected(Some(path));
            }
        }
        cx.request_redraw();
    }

    fn context_menu(&self, wb: &mut Workbench, pos: Point, path: Option<HostPath>) {
        let arg = |p: &Option<HostPath>| match p {
            Some(p) => json!({ "path": p.to_arg() }),
            None => Value::Null,
        };
        let a = arg(&path);
        let mut entries = vec![
            MenuEntry::with_args("New File...", "explorer.newFile", a.clone()),
            MenuEntry::with_args("New Folder...", "explorer.newFolder", a.clone()),
        ];
        // A file of an SSH host or a container has no place in this machine's file manager; a
        // file of a WSL distribution has one on Windows.
        let wsl = cfg!(windows) && wb.host.remote().is_some_and(|r| matches!(r.authority, crate::host::Authority::Wsl(_)) && !r.distro.is_empty());
        let here = match &path {
            Some(p) => crate::commands::workbench_cmds::reveal_target(wb, p).is_some(),
            None => !wb.host.is_remote() || wsl,
        };
        if here {
            entries.push(MenuEntry::with_args("Reveal in File Manager", "revealFileInOS", a.clone()));
        }
        entries.extend([
            MenuEntry::Separator,
            MenuEntry::with_args("Copy Path", "copyFilePath", a.clone()),
            MenuEntry::with_args("Copy Relative Path", "copyRelativeFilePath", a.clone()),
        ]);
        if path.is_some() {
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::with_args("Rename...", "renameFile", a.clone()));
            entries.push(MenuEntry::with_args("Delete", "deleteFile", a));
        }
        wb.open_context_menu(pos, entries);
    }

    /// The workspace-root row: the upper-cased folder name, 11 px
    /// semibold, no fill; a chevron only while collapsed; the four actions while the
    /// explorer is hovered or focused.
    fn paint_header(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, r: Rect, active: bool) {
        let th = &wb.theme;
        let m = &wb.m;
        self.header_rect = r;
        self.action_rects.clear();
        let name = match wb.workspace.as_ref() {
            Some(w) => {
                let n = w.root.file_name().unwrap_or_else(|| "/".into()).to_uppercase();
                // VS Code: "PROJ [WSL: UBUNTU]".
                let label = wb.host.short_label();
                if label.is_empty() { n } else { format!("{n} [{}]", label.to_uppercase()) }
            }
            None if wb.host.is_remote() => "No folder opened".into(),
            None => "No folder opened".into(),
        };
        let x = r.x + m.px(16.0);
        if self.collapsed {
            let is = m.px(12.0);
            icons::draw(scene, Icon::ChevronRight, Rect::new(r.x + m.px(3.0), r.y + (r.h - is) * 0.5, is, is), th.icon_subtle);
        }
        let actions = wb.workspace.is_some() && wb.host.offline().is_none();
        let mut right = r.right() - m.px(8.0);
        if actions {
            for (icon, cmd) in [
                (Icon::Collapse, "workbench.files.action.collapseExplorerFolders"),
                (Icon::Refresh, "workbench.files.action.refreshFilesExplorer"),
                (Icon::NewFolder, "explorer.newFolder"),
                (Icon::NewFile, "explorer.newFile"),
            ] {
                let b = Rect::new(right - m.px(20.0), r.y + ((r.h - m.px(20.0)) * 0.5).round(), m.px(20.0), m.px(20.0));
                if active {
                    let hot = wb.pointer.is_some_and(|p| b.contains(p));
                    icons::draw(scene, icon, b.inset(m.px(3.0)), if hot { th.fg } else { th.icon_subtle });
                }
                self.action_rects.push((b, cmd));
                right -= m.px(22.0);
            }
        }
        let st = TextStyle::color(th.desc_fg);
        let l = cx.text().shape_line(&name, FontId::UI_SEMIBOLD, m.px(11.0), &[(0..name.len(), st)]);
        scene.push_clip(Rect::new(r.x, r.y, (if active && actions { right } else { r.right() } - r.x).max(0.0), r.h));
        scene.draw_text_line(&l, Point::new(x, r.y), r.h);
        scene.pop_clip();
    }
}

impl SidebarView for Explorer {
    fn id(&self) -> &'static str {
        ID
    }
    fn title(&self) -> String {
        "Explorer".into()
    }
    fn icon(&self) -> Icon {
        Icon::Files
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn on_focus(&mut self, wb: &mut Workbench, focused: bool) {
        self.focused = focused;
        if focused && self.selected.is_none() {
            self.focus_edge(wb, false);
            self.auto_selected = self.selected.clone();
        }
        if !focused && self.edit.is_some() {
            self.edit = None;
        }
    }

    fn context_keys(&self, focused: bool, keys: &mut ContextKeys) {
        keys.set("explorerViewletVisible", true);
        if focused {
            keys.set("listFocus", self.edit.is_none());
            keys.set("filesExplorerFocus", self.edit.is_none());
            keys.set("explorerViewletFocus", true);
            if self.edit.is_some() {
                keys.set("inputFocus", true);
            }
        }
    }

    fn on_wake(&mut self, wb: &mut Workbench, _cx: &mut Cx) -> bool {
        if self.pending_reveal.is_some() {
            self.try_scroll_reveal(wb);
            return true;
        }
        false
    }

    fn tooltip_at(&mut self, wb: &Workbench, pos: Point) -> Option<crate::tooltip::Target> {
        use crate::tooltip::{Place, Target};
        if self.header_rect.contains(pos) {
            let (r, cmd) = self.action_rects.iter().find(|(r, _)| r.contains(pos))?;
            let t = match *cmd {
                "workbench.files.action.collapseExplorerFolders" => "Collapse Folders in Explorer",
                "workbench.files.action.refreshFilesExplorer" => "Refresh Explorer",
                "explorer.newFolder" => "New Folder...",
                _ => "New File...",
            };
            return Some(Target::new(*r, t, Place::Below));
        }
        if self.edit.is_some() || !self.rows_rect.contains(pos) || self.collapsed {
            return None;
        }
        let vi = ((pos.y - self.rows_rect.y + self.scroll) / self.row_h) as usize;
        let (path, _, _) = Self::row_path(wb, vi)?;
        let y = self.rows_rect.y + vi as f32 * self.row_h - self.scroll;
        let row = Rect::new(self.rows_rect.x, y, self.rows_rect.w, self.row_h).intersect(&self.rows_rect);
        Some(Target::new(row, path.display(), Place::Below))
    }

    fn dump_state(&self) -> Value {
        json!({
            "selected": self.selected.as_ref().map(|p| p.display()),
            "multi": self.extra.iter().map(|p| p.display()).collect::<Vec<_>>(),
            "editing": self.edit.as_ref().map(|e| e.input.text().to_string()),
            "scroll": self.scroll,
            "rowsRect": [self.rows_rect.x, self.rows_rect.y, self.rows_rect.w, self.rows_rect.h],
            "rowH": self.row_h,
            "rows": self.geom.iter().map(|g| json!({
                "name": g.name,
                "shown": g.shown,
                "twistie": g.twistie.map(|r| json!([r.x, r.y, r.w, r.h])),
                "icon": [g.icon.x, g.icon.y, g.icon.w, g.icon.h],
                "label": [g.label.x, g.label.y, g.label.w, g.label.h],
                "rect": [g.rect.x, g.rect.y, g.rect.w, g.rect.h],
                "mark": g.mark,
            })).collect::<Vec<_>>(),
            "collapsed": self.collapsed,
            "headerActions": self.action_rects.iter().map(|(r, c)| json!({"command": c, "rect": [r.x, r.y, r.w, r.h]})).collect::<Vec<_>>(),
            "openFolderButton": self.open_folder_button.map(|r| json!([r.x, r.y, r.w, r.h])),
            "editRow": self.edit_row.map(|(b, i, folder)| json!({"box": [b.x, b.y, b.w, b.h], "icon": [i.x, i.y, i.w, i.h], "folder": folder})),
        })
    }

    fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, focused: bool) {
        self.focused = focused;
        let m = wb.m;
        let row_h = m.row_h;
        self.row_h = row_h;
        let (header, body) = rect.split_top(row_h);
        // VS Code's `workbench.tree.renderIndentGuides: onHover`, and the root row's actions:
        // while the explorer is hovered or focused.
        let active = focused || self.hover.is_some() || wb.pointer.is_some_and(|p| header.contains(p));
        self.paint_header(wb, scene, cx, header, active);
        let th = &wb.theme;
        self.rows_rect = body;
        self.open_folder_button = None;
        // The host is unreachable (connecting, disconnected): say so, show no stale rows.
        if let Some(why) = wb.host.offline() {
            let l = cx.text().shape(&why, FontId::UI, m.ui, th.sidebar_fg);
            scene.push_clip(body);
            scene.draw_text_line(&l, Point::new(body.x + m.px(16.0), body.y + m.px(8.0)), m.px(22.0));
            scene.pop_clip();
            let reconnect = crate::host::ui::reconnect_offered(wb) && wb.host.remote().is_some_and(|r| matches!(r.phase, crate::host::Phase::Disconnected(_) | crate::host::Phase::Failed(_)));
            if reconnect {
                let b = Rect::new(body.x + m.px(16.0), body.y + m.px(38.0), (body.w - m.px(32.0)).max(m.px(80.0)), m.px(30.0));
                scene.fill_rounded(b, m.px(8.0), th.button_bg);
                let bl = cx.text().shape("Reconnect", FontId::UI, m.ui, th.button_fg);
                scene.draw_text_line(&bl, Point::new(b.x + (b.w - bl.width()) * 0.5, b.y), b.h);
                self.open_folder_button = Some(b);
            }
            return;
        }
        let Some(ws) = wb.workspace.as_ref() else {
            // VS Code's empty state: a line of text and an "Open Folder" button.
            let l = cx.text().shape("You have not yet opened a folder.", FontId::UI, m.ui, th.sidebar_fg);
            scene.draw_text_line(&l, Point::new(body.x + m.px(16.0), body.y + m.px(8.0)), m.px(22.0));
            let b = Rect::new(body.x + m.px(16.0), body.y + m.px(38.0), (body.w - m.px(32.0)).max(m.px(80.0)), m.px(30.0));
            scene.fill_rounded(b, m.px(8.0), th.button_bg);
            let bl = cx.text().shape("Open Folder", FontId::UI, m.ui, th.button_fg);
            scene.draw_text_line(&bl, Point::new(b.x + (b.w - bl.width()) * 0.5, b.y), b.h);
            self.open_folder_button = Some(b);
            return;
        };
        if self.collapsed {
            return;
        }
        let rows = ws.tree.visible_rows();
        let edit_insert: Option<(usize, usize)> = match &self.edit {
            Some(InlineEdit {
                kind: EditKind::NewFile(d) | EditKind::NewFolder(d),
                ..
            }) => {
                if d == &ws.root {
                    Some((0, 0))
                } else {
                    ws.tree.row_index(d).map(|i| (i + 1, rows[i].depth + 1))
                }
            }
            _ => None,
        };
        let n = rows.len() + usize::from(edit_insert.is_some());
        let content_h = n as f32 * row_h;
        self.scroll = self.scroll.clamp(0.0, (content_h - body.h).max(0.0));
        let range = visible_range(self.scroll, body.h, row_h, n, 1);
        // The highlight rect is inset 8 px from the panel's edges
        // (radius 6), content starts 8 px inside it; 14 px per depth; a 12 px twistie box
        // (the chevron, or a file's mark), 6 px, the name.
        let inset = m.px(8.0);
        let indent = m.px(14.0);
        let twistie = m.px(12.0);
        let base_x = body.x + inset * 2.0;
        let radius = m.px(6.0);
        scene.push_clip(body);
        let sel_idx = self.selected.as_ref().and_then(|p| ws.tree.row_index(p));
        let mut labels = Vec::new();
        self.geom.clear();
        self.edit_row = None;
        for vi in range.clone() {
            let y = body.y + vi as f32 * row_h - self.scroll;
            let hl = Rect::new(body.x + inset, y, (body.w - 2.0 * inset).max(0.0), row_h);
            // Map visual index to tree row (skipping the inline "new" row).
            let (ri, is_edit_row) = match edit_insert {
                Some((at, _)) if vi == at => (usize::MAX, true),
                Some((at, _)) if vi > at => (vi - 1, false),
                _ => (vi, false),
            };
            if is_edit_row {
                // The row of a sibling at this depth: the generic file or folder icon in the twistie
                // box, and the name box starting where the siblings' names start.
                let depth = edit_insert.map(|e| e.1).unwrap_or(0);
                let ix = base_x + depth as f32 * indent;
                let x = ix + twistie + m.px(6.0);
                if let Some(e) = self.edit.as_mut() {
                    let folder = matches!(e.kind, EditKind::NewFolder(_));
                    let ir = Rect::new(ix, y + ((row_h - twistie) * 0.5).round(), twistie, twistie);
                    icons::draw(scene, if folder { Icon::Folder } else { Icon::File }, ir, th.icon_subtle);
                    e.input.style = input_style(wb, &m);
                    let br = Rect::new(x, y + m.px(2.0), (hl.right() - x).max(0.0), row_h - m.px(4.0));
                    e.input.paint(scene, cx, br);
                    self.edit_row = Some((br, ir, folder));
                }
                continue;
            }
            let Some(row) = rows.get(ri) else { continue };
            if row.more > 0 {
                if self.hover == Some(vi) {
                    scene.fill_rounded(hl, radius, th.list_hover_bg);
                }
                let x = base_x + row.depth as f32 * indent + twistie + m.px(6.0);
                let l = cx.text().shape(&format!("{} more…", row.more), FontId::UI, m.ui, th.desc_fg);
                labels.push((l, Point::new(x, y)));
                continue;
            }
            let entry = ws.tree.entry(row.entry_id);
            let selected = sel_idx == Some(ri) || (!self.extra.is_empty() && Self::row_path(wb, vi).is_some_and(|(p, _, _)| self.extra.contains(&p)));
            if selected {
                scene.fill_rounded(hl, radius, if focused { th.list_active_bg } else { th.list_inactive_bg });
                if focused && sel_idx == Some(ri) {
                    // the keyboard focus ring: 1 px inside the row
                    scene.border(hl, 1.0, radius, th.list_focus_outline);
                }
            } else if self.hover == Some(vi) {
                scene.fill_rounded(hl, radius, th.list_hover_bg);
            }
            // Indent guides, while the explorer is hovered or focused.
            if active {
                for d in 0..row.depth {
                    let gx = (base_x + d as f32 * indent + twistie * 0.5).round();
                    scene.fill_rect(Rect::new(gx, y, 1.0, row_h), th.tree_indent_guide);
                }
            }
            let x = base_x + row.depth as f32 * indent;
            let tw = Rect::new(x, y + ((row_h - twistie) * 0.5).round(), twistie, twistie);
            let mut mark = None;
            if row.is_dir {
                let cs = m.px(8.0);
                icons::draw(
                    scene,
                    if row.expanded { Icon::ChevronDown } else { Icon::ChevronRight },
                    Rect::new(tw.x + (twistie - cs) * 0.5, tw.y + (twistie - cs) * 0.5, cs, cs),
                    th.icon_subtle,
                );
            } else {
                // The file-type mark: a 6 x 6 square, radius 2, centred in the twistie box.
                let g = crate::filemark::group(&entry.name, None);
                let s6 = m.px(6.0);
                scene.fill_rounded(Rect::new((tw.x + (twistie - s6) * 0.5).round(), (tw.y + (twistie - s6) * 0.5).round(), s6, s6), m.px(2.0), th.file_marks[g.index()]);
                mark = Some(g.name());
            }
            let deco = wb.file_decorations.iter().find_map(|d| d.decoration(&entry.path));
            let mut fg = if selected && focused {
                th.list_active_fg
            } else if row.is_dir && row.depth == 0 {
                th.fg
            } else {
                th.sidebar_fg
            };
            if let Some(c) = deco.as_ref().and_then(|d| d.color) {
                fg = c;
            }
            if entry.is_ignored || deco.as_ref().is_some_and(|d| d.faded) {
                fg = fg.fade(0.55);
            }
            let renaming = matches!(&self.edit, Some(InlineEdit { kind: EditKind::Rename(p), .. }) if *p == entry.path);
            let lx = x + twistie + m.px(6.0);
            if renaming {
                if let Some(e) = self.edit.as_mut() {
                    e.input.style = input_style(wb, &m);
                    e.input.paint(scene, cx, Rect::new(lx - m.px(4.0), y + m.px(2.0), (hl.right() - lx + m.px(4.0)).max(0.0), row_h - m.px(4.0)));
                }
                continue;
            }
            // Right column: the decoration letter (or a folder's dot) and the loading mark
            // never overlap the name; the name gets an ellipsis where it would run into them.
            let mut right = hl.right() - m.px(8.0);
            if row.loading {
                let l = cx.text().shape("…", FontId::UI, m.ui, th.desc_fg);
                right -= l.width();
                labels.push((l, Point::new(right, y)));
                right -= m.px(6.0);
            }
            match deco.as_ref().and_then(|d| d.badge.clone()) {
                Some(badge) => {
                    let b = cx.text().shape(&badge, FontId::UI_MEDIUM, m.px(11.0), fg);
                    right -= b.width();
                    labels.push((b, Point::new(right, y)));
                    right -= m.px(8.0);
                }
                None if row.is_dir && deco.as_ref().is_some_and(|d| d.color.is_some()) => {
                    // A folder with changes below it: a 5 px dot.
                    let d5 = m.px(5.0);
                    scene.fill_rounded(Rect::new(right - d5, y + ((row_h - d5) * 0.5).round(), d5, d5), d5 * 0.5, fg);
                    right -= d5 + m.px(8.0);
                }
                None => {}
            }
            let label = ellipsize(cx, &entry.name, m.ui, (right - lx).max(m.px(16.0)), fg);
            self.geom.push(RowGeom {
                name: entry.name.clone(),
                shown: label.text().to_string(),
                twistie: row.is_dir.then_some(tw),
                icon: tw,
                label: Rect::new(lx, y, label.width(), row_h),
                rect: hl,
                mark,
            });
            labels.push((label, Point::new(lx, y)));
        }
        for (l, p) in &labels {
            scene.draw_text_line(l, *p, row_h);
        }
        scene.pop_clip();
        // Scrollbar (shown on hover like VS Code; always visible here when scrollable).
        let track = Rect::new(body.right() - m.px(10.0), body.y, m.px(10.0), body.h);
        let sm = ScrollMetrics {
            viewport: body.h,
            content: content_h,
            offset: self.scroll,
        };
        let style = crate::editor::paint_style(th);
        self.scrollbar.paint(scene, track, sm, &style);
        if self.scroll > 0.5 && th.scrollbar_shadow.a > 0.0 {
            scene.push_clip(body);
            scene.shadow(Rect::new(body.x - 10.0, body.y - 6.0, body.w + 20.0, 6.0), 6.0, th.scrollbar_shadow);
            scene.pop_clip();
        }
    }

    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, rect: Rect) -> bool {
        // Inline edit gets keys first.
        if let Some(e) = self.edit.as_mut() {
            if let Event::KeyDown { key: Key::Escape, .. } = ev {
                self.edit = None;
                cx.request_redraw();
                return true;
            }
            let r = e.input.event(ev, cx);
            if r.submitted {
                self.commit_edit(wb, cx);
                return true;
            }
            if r.handled {
                return true;
            }
            if let Event::MouseDown { pos, .. } = ev
                && !e.input.rect().contains(*pos)
            {
                // Click elsewhere commits (VS Code behaviour).
                self.commit_edit(wb, cx);
            }
        }
        let m = wb.m;
        let row_h = self.row_h;
        let track = Rect::new(self.rows_rect.right() - m.px(10.0), self.rows_rect.y, m.px(10.0), self.rows_rect.h);
        let n = Self::rows_len(wb) as f32;
        let sm = ScrollMetrics {
            viewport: self.rows_rect.h,
            content: n * row_h,
            offset: self.scroll,
        };
        let style = crate::editor::paint_style(&wb.theme);
        match ev {
            Event::MouseMove { pos, .. } => {
                if let Some(off) = self.scrollbar.mouse_move(*pos, track, sm, &style) {
                    self.scroll = off;
                    cx.request_redraw();
                    return true;
                }
                // a press on a row that moved: a drag of the selection (onto the chat: it is
                // attached as context)
                if let Some((at, p)) = self.press.clone()
                    && wb.mouse_down
                    && wb.file_drag.is_none()
                    && (pos.x - at.x).abs().max((pos.y - at.y).abs()) > 6.0
                {
                    let mut items: Vec<HostPath> = if Some(&p) == self.selected.as_ref() || self.extra.contains(&p) {
                        self.selected.iter().chain(self.extra.iter()).cloned().collect()
                    } else {
                        vec![p]
                    };
                    items.dedup();
                    wb.file_drag = Some(items.iter().map(crate::agent::hostfs::agent_path).collect());
                    cx.request_redraw();
                }
                let h = if self.rows_rect.contains(*pos) {
                    Some(((pos.y - self.rows_rect.y + self.scroll) / row_h) as usize)
                } else {
                    None
                };
                if h != self.hover {
                    self.hover = h;
                    cx.request_redraw();
                }
                false
            }
            Event::MouseLeave => {
                self.hover = None;
                cx.request_redraw();
                false
            }
            Event::MouseUp { .. } => {
                self.press = None;
                if let Some(paths) = wb.file_drag.take() {
                    if crate::agent::chat::is_drop_target(wb) {
                        crate::agent::chat::attach_dropped(wb, paths);
                    }
                    cx.request_redraw();
                    return true;
                }
                if self.scrollbar.mouse_up() {
                    cx.request_redraw();
                    return true;
                }
                false
            }
            Event::Scroll { delta, pos, .. } if rect.contains(*pos) => {
                let max = (n * row_h - self.rows_rect.h).max(0.0);
                self.scroll = (self.scroll + delta.y).clamp(0.0, max);
                cx.request_redraw();
                true
            }
            Event::MouseDown {
                button,
                pos,
                click_count,
                ..
            } => {
                if let Some(off) = self.scrollbar.mouse_down(*pos, track, sm, &style) {
                    self.scroll = off;
                    cx.request_redraw();
                    return true;
                }
                if *button == MouseButton::Left && self.open_folder_button.is_some_and(|b| b.contains(*pos)) {
                    if wb.host.offline().is_some() {
                        wb.run_command(cx, "ferrum.remote.reconnect", &Value::Null);
                        return true;
                    }
                    if wb.workspace.is_none() {
                        wb.run_command(cx, "workbench.action.files.openFolder", &Value::Null);
                        return true;
                    }
                }
                if self.header_rect.contains(*pos) {
                    if let Some((_, cmd)) = self.action_rects.iter().find(|(r, _)| r.contains(*pos)) {
                        let cmd = *cmd;
                        match cmd {
                            // This view is taken out of the workbench while it handles the click, so the
                            // commands (which look the Explorer up) would find nothing: do it here.
                            "explorer.newFile" | "explorer.newFolder" => {
                                wb.focus_sidebar(cx);
                                self.start_new(wb, cmd == "explorer.newFolder", None);
                            }
                            _ => {
                                wb.run_command(cx, cmd, &Value::Null);
                            }
                        }
                    } else {
                        self.collapsed = !self.collapsed;
                    }
                    cx.request_redraw();
                    return true;
                }
                if !self.rows_rect.contains(*pos) {
                    return false;
                }
                self.auto_selected = None;
                let vi = ((pos.y - self.rows_rect.y + self.scroll) / row_h) as usize;
                if *button == MouseButton::Left
                    && let Some(dir) = Self::more_row_dir(wb, vi)
                {
                    if let Some(ws) = wb.workspace.as_mut() {
                        ws.tree.load_more(&dir);
                    }
                    cx.request_redraw();
                    return true;
                }
                let hit = Self::row_path(wb, vi);
                let ctrl = matches!(ev, Event::MouseDown { mods, .. } if mods.ctrl);
                match button {
                    MouseButton::Left => {
                        let Some((p, is_dir, _)) = hit else {
                            self.set_selected(None);
                            self.extra.clear();
                            cx.request_redraw();
                            return true;
                        };
                        self.press = Some((*pos, p.clone()));
                        if ctrl {
                            // Ctrl+click: add to / remove from the selection (nothing opens)
                            if self.selected.as_ref() == Some(&p) {
                                let next = self.extra.pop();
                                self.set_selected(next);
                            } else if let Some(i) = self.extra.iter().position(|x| *x == p) {
                                self.extra.remove(i);
                            } else if let Some(s) = self.selected.replace(p) {
                                self.extra.push(s);
                            }
                            cx.request_redraw();
                            return true;
                        }
                        // a plain click on one of several selected items keeps them (a drag
                        // of all of them may follow)
                        if !self.extra.contains(&p) && self.selected.as_ref() != Some(&p) {
                            self.extra.clear();
                        }
                        self.set_selected(Some(p.clone()));
                        if is_dir {
                            if let Some(ws) = wb.workspace.as_mut() {
                                ws.tree.toggle(&p);
                            }
                        } else {
                            let preview = *click_count < 2;
                            wb.open_host_file(
                                cx,
                                &p,
                                OpenOptions {
                                    preview,
                                    focus: !preview,
                                    ..Default::default()
                                },
                            );
                        }
                        cx.request_redraw();
                        true
                    }
                    MouseButton::Right => {
                        let path = hit.map(|h| h.0);
                        if path.is_some() {
                            self.set_selected(path.clone());
                        }
                        self.context_menu(wb, *pos, path);
                        cx.request_redraw();
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }
}

/// `text` shaped to fit `max_w`: cut with a trailing `…` when it does not.
fn ellipsize(cx: &mut Cx, text: &str, fs: f32, max_w: f32, fg: ferrum_gfx::Color) -> std::sync::Arc<ferrum_gfx::ShapedLine> {
    let full = cx.text().shape(text, FontId::UI, fs, fg);
    if full.width() <= max_w {
        return full;
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let s: String = chars[..mid].iter().collect::<String>() + "\u{2026}";
        if cx.text().shape(&s, FontId::UI, fs, fg).width() <= max_w { lo = mid } else { hi = mid - 1 }
    }
    let s: String = chars[..lo].iter().collect::<String>() + "\u{2026}";
    cx.text().shape(&s, FontId::UI, fs, fg)
}

fn input_style(wb: &Workbench, m: &crate::workbench::Metrics) -> TextInputStyle {
    let th = &wb.theme;
    TextInputStyle {
        font: FontId::UI,
        font_size: m.ui,
        text: th.input_fg,
        placeholder: th.input_placeholder,
        background: th.input_bg,
        border: th.focus_border,
        focus_border: th.focus_border,
        selection: th.text_selection,
        caret: th.input_fg,
        radius: m.px(6.0),
        padding: m.px(4.0),
    }
}

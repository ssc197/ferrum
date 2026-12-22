//! Custom menu bar (File, Edit, Selection, View, Go, Terminal, Help) and popup menus
//! (dropdowns and context menus). Items are commands; labels show keybindings.

use crate::theme::UiTheme;
use crate::workbench::Metrics;
use ferrum_gfx::{Cx, FontId, Point, Rect, Scene};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub enum MenuEntry {
    Item {
        label: String,
        command: String,
        args: Value,
        /// Explicit keybinding label (else looked up from the keymap).
        key: Option<String>,
    },
    Separator,
}

impl MenuEntry {
    pub fn item(label: &str, command: &str) -> MenuEntry {
        MenuEntry::Item {
            label: label.to_string(),
            command: command.to_string(),
            args: Value::Null,
            key: None,
        }
    }
    pub fn with_args(label: &str, command: &str, args: Value) -> MenuEntry {
        MenuEntry::Item {
            label: label.to_string(),
            command: command.to_string(),
            args,
            key: None,
        }
    }
    pub fn is_item(&self) -> bool {
        matches!(self, MenuEntry::Item { .. })
    }
}

pub struct MenuDef {
    pub title: &'static str,
    pub entries: Vec<MenuEntry>,
}

fn it(l: &str, c: &str) -> MenuEntry {
    MenuEntry::item(l, c)
}
const SEP: MenuEntry = MenuEntry::Separator;

/// `entries` without the items whose command does not exist (its feature is off), and without
/// the separators that leave: none first, none last, never two in a row. Runs when a menu opens.
pub fn available_entries(entries: Vec<MenuEntry>, exists: &dyn Fn(&str) -> bool) -> Vec<MenuEntry> {
    let mut out: Vec<MenuEntry> = Vec::with_capacity(entries.len());
    for e in entries {
        match &e {
            MenuEntry::Item { command, .. } if !exists(command) => continue,
            MenuEntry::Separator if matches!(out.last(), None | Some(MenuEntry::Separator)) => continue,
            _ => out.push(e),
        }
    }
    while matches!(out.last(), Some(MenuEntry::Separator)) {
        out.pop();
    }
    out
}

/// The application menu bar.
pub fn menubar() -> Vec<MenuDef> {
    vec![
        MenuDef {
            title: "File",
            entries: vec![
                it("New Text File", "workbench.action.files.newUntitledFile"),
                it("New Window", "workbench.action.newWindow"),
                SEP,
                it("Open File...", "workbench.action.files.openFile"),
                it("Open Folder...", "workbench.action.files.openFolder"),
                it("Open Recent...", "workbench.action.openRecent"),
                SEP,
                it("Save", "workbench.action.files.save"),
                it("Save As...", "workbench.action.files.saveAs"),
                it("Save All", "workbench.action.files.saveAll"),
                SEP,
                it("Auto Save", "workbench.action.toggleAutoSave"),
                it("Preferences: Settings", "workbench.action.openSettings"),
                it("Preferences: Settings (JSON)", "workbench.action.openSettingsJson"),
                it("Preferences: Keyboard Shortcuts (JSON)", "workbench.action.openGlobalKeybindingsFile"),
                it("Preferences: Color Theme", "workbench.action.selectTheme"),
                SEP,
                it("Revert File", "workbench.action.files.revert"),
                it("Close Editor", "workbench.action.closeActiveEditor"),
                it("Close All Editors", "workbench.action.closeAllEditors"),
                SEP,
                it("Exit", "workbench.action.quit"),
            ],
        },
        MenuDef {
            title: "Edit",
            entries: vec![
                it("Undo", "undo"),
                it("Redo", "redo"),
                SEP,
                it("Cut", "editor.action.clipboardCutAction"),
                it("Copy", "editor.action.clipboardCopyAction"),
                it("Paste", "editor.action.clipboardPasteAction"),
                SEP,
                it("Find", "actions.find"),
                it("Replace", "editor.action.startFindReplaceAction"),
                SEP,
                it("Toggle Line Comment", "editor.action.commentLine"),
                it("Toggle Block Comment", "editor.action.blockComment"),
                it("Trim Trailing Whitespace", "editor.action.trimTrailingWhitespace"),
            ],
        },
        MenuDef {
            title: "Selection",
            entries: vec![
                it("Select All", "editor.action.selectAll"),
                it("Expand Line Selection", "expandLineSelection"),
                SEP,
                it("Copy Line Up", "editor.action.copyLinesUpAction"),
                it("Copy Line Down", "editor.action.copyLinesDownAction"),
                it("Move Line Up", "editor.action.moveLinesUpAction"),
                it("Move Line Down", "editor.action.moveLinesDownAction"),
                SEP,
                it("Add Cursor Above", "editor.action.insertCursorAbove"),
                it("Add Cursor Below", "editor.action.insertCursorBelow"),
                it("Add Cursors to Line Ends", "editor.action.insertCursorAtEndOfEachLineSelected"),
                it("Add Next Occurrence", "editor.action.addSelectionToNextFindMatch"),
                it("Select All Occurrences", "editor.action.selectHighlights"),
            ],
        },
        MenuDef {
            title: "View",
            entries: vec![
                it("Command Palette...", "workbench.action.showCommands"),
                SEP,
                it("Explorer", "workbench.view.explorer"),
                it("Search", "workbench.view.search"),
                it("Source Control", "workbench.view.scm"),
                it("Extensions", "workbench.view.extensions"),
                SEP,
                it("Output", "workbench.action.output.toggleOutput"),
                it("Terminal", "workbench.action.terminal.toggleTerminal"),
                SEP,
                it("Toggle Primary Side Bar", "workbench.action.toggleSidebarVisibility"),
                it("Toggle Panel", "workbench.action.togglePanel"),
                it("Toggle Word Wrap", "editor.action.toggleWordWrap"),
                it("Toggle Minimap", "editor.action.toggleMinimap"),
                SEP,
                it("Zoom In", "workbench.action.zoomIn"),
                it("Zoom Out", "workbench.action.zoomOut"),
                it("Reset Zoom", "workbench.action.zoomReset"),
                SEP,
                it("Split Editor Right", "workbench.action.splitEditor"),
            ],
        },
        MenuDef {
            title: "Go",
            entries: vec![
                it("Go to File...", "workbench.action.quickOpen"),
                it("Go to Line/Column...", "workbench.action.gotoLine"),
                it("Go to Bracket", "editor.action.jumpToBracket"),
                SEP,
                it("Next Editor", "workbench.action.nextEditor"),
                it("Previous Editor", "workbench.action.previousEditor"),
                it("Focus First Editor Group", "workbench.action.focusFirstEditorGroup"),
                it("Focus Second Editor Group", "workbench.action.focusSecondEditorGroup"),
            ],
        },
        MenuDef {
            title: "Terminal",
            entries: vec![
                it("New Terminal", "workbench.action.terminal.new"),
                it("New Terminal with Vault", crate::vault::terminals::NEW_COMMAND),
                it("Toggle Terminal", "workbench.action.terminal.toggleTerminal"),
            ],
        },
        MenuDef {
            title: "Help",
            entries: vec![
                it("Show All Commands", "workbench.action.showCommands"),
                it("Keyboard Shortcuts Reference", "workbench.action.openGlobalKeybindingsFile"),
                SEP,
                it("Show Logs", "workbench.action.output.toggleOutput"),
                it("About", "workbench.action.showAboutDialog"),
            ],
        },
    ]
}

/// The corner radius of popup menus, at zoom 1.
const MENU_RADIUS: f32 = 10.0;

/// An open popup menu (dropdown or context menu).
pub struct PopupMenu {
    pub entries: Vec<MenuEntry>,
    /// Top-left anchor.
    pub origin: Point,
    pub selected: Option<usize>,
    pub rect: Rect,
    rows: Vec<(Rect, usize)>,
    /// Resolved keybinding labels (same order as `entries`).
    pub keys: Vec<Option<String>>,
    /// Entries drawn with a check mark (a toggle that is on).
    pub checked: Vec<usize>,
    /// Entries shown dimmed that do nothing when chosen (indexes into `entries`).
    pub disabled: Vec<usize>,
}

impl PopupMenu {
    pub fn new(entries: Vec<MenuEntry>, origin: Point, keys: Vec<Option<String>>) -> PopupMenu {
        PopupMenu {
            entries,
            origin,
            selected: None,
            rect: Rect::ZERO,
            rows: Vec::new(),
            keys,
            checked: Vec::new(),
            disabled: Vec::new(),
        }
    }

    pub fn hit(&self, p: Point) -> Option<usize> {
        self.rows.iter().find(|(r, _)| r.contains(p)).map(|(_, i)| *i)
    }

    pub fn move_selection(&mut self, down: bool) {
        let n = self.entries.len();
        if n == 0 {
            return;
        }
        let mut i = self.selected.unwrap_or(if down { n - 1 } else { 0 });
        for _ in 0..n {
            i = if down { (i + 1) % n } else { (i + n - 1) % n };
            if self.entries[i].is_item() && !self.disabled.contains(&i) {
                self.selected = Some(i);
                return;
            }
        }
    }

    pub fn selected_entry(&self) -> Option<&MenuEntry> {
        self.selected.filter(|i| !self.disabled.contains(i)).and_then(|i| self.entries.get(i))
    }

    /// Radius 10, padding 6, rows of `menu_row_h` (radius 6, padding
    /// 0 10), the keybinding at the right in `ferrum.text.subtle`, separators 1 px with 4 px
    /// above and below, elevation 1. A menu with checked entries keeps a 16 px check column.
    pub fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, area: Rect, th: &UiTheme, m: &Metrics) {
        self.rows.clear();
        let row_h = m.menu_row_h;
        let sep_h = m.px(9.0);
        let pad = m.px(6.0);
        let row_pad = m.px(10.0);
        let check_w = if self.checked.is_empty() { 0.0 } else { m.px(16.0) + m.px(6.0) };
        let fs = m.ui;
        let mut label_w: f32 = 0.0;
        let mut key_w: f32 = 0.0;
        let mut shaped = Vec::with_capacity(self.entries.len());
        for (i, e) in self.entries.iter().enumerate() {
            if let MenuEntry::Item { label, .. } = e {
                let l = cx.text().shape(label, FontId::UI, fs, th.menu_fg);
                label_w = label_w.max(l.width());
                let k = self.keys.get(i).cloned().flatten().map(|k| cx.text().shape(&k, FontId::UI, m.px(12.0), th.text_subtle));
                if let Some(k) = &k {
                    key_w = key_w.max(k.width());
                }
                shaped.push(Some((l, k)));
            } else {
                shaped.push(None);
            }
        }
        let gap = if key_w > 0.0 { m.px(32.0) } else { 0.0 };
        let w = (pad * 2.0 + row_pad * 2.0 + check_w + label_w + gap + key_w).ceil().max(m.px(200.0));
        let h: f32 = self.entries.iter().map(|e| if e.is_item() { row_h } else { sep_h }).sum::<f32>() + pad * 2.0;
        let mut x = self.origin.x;
        let mut y = self.origin.y;
        if x + w > area.right() {
            x = (area.right() - w).max(area.x);
        }
        if y + h > area.bottom() {
            y = (area.bottom() - h).max(area.y);
        }
        let r = Rect::new(x.round(), y.round(), w, h);
        self.rect = r;
        scene.push_layer();
        crate::view_kit::popup_box(scene, th, m, r, MENU_RADIUS * m.zoom, th.menu_bg, th.menu_border, 1);
        let mut yy = r.y + pad;
        for (i, e) in self.entries.iter().enumerate() {
            match e {
                MenuEntry::Separator => {
                    scene.fill_rect(Rect::new(r.x + pad + row_pad, yy + m.px(4.0), r.w - (pad + row_pad) * 2.0, 1.0), th.menu_separator);
                    yy += sep_h;
                }
                MenuEntry::Item { .. } => {
                    let rr = Rect::new(r.x + pad, yy, r.w - pad * 2.0, row_h);
                    let off = self.disabled.contains(&i);
                    let sel = self.selected == Some(i) && !off;
                    if sel {
                        scene.fill_rounded(rr, m.px(6.0), th.menu_sel_bg);
                    }
                    let fg = if sel { th.menu_sel_fg } else if off { th.menu_fg.fade(0.45) } else { th.menu_fg };
                    if let Some(Some((l, k))) = shaped.get(i) {
                        scene.draw_text_color(l, Point::new(rr.x + row_pad + check_w, yy + l.baseline_in(row_h)), fg);
                        if let Some(k) = k {
                            let kx = rr.right() - row_pad - k.width();
                            scene.draw_text_color(k, Point::new(kx.round(), yy + k.baseline_in(row_h)), th.text_subtle);
                        }
                    }
                    if self.checked.contains(&i) {
                        let s = m.px(12.0);
                        let c = Rect::new(rr.x + row_pad + (m.px(16.0) - s) * 0.5, yy + (row_h - s) * 0.5, s, s);
                        scene.line(Point::new(c.x + s * 0.1, c.y + s * 0.55), Point::new(c.x + s * 0.4, c.y + s * 0.82), 1.5, fg);
                        scene.line(Point::new(c.x + s * 0.4, c.y + s * 0.82), Point::new(c.x + s * 0.92, c.y + s * 0.2), 1.5, fg);
                    }
                    self.rows.push((rr, i));
                    yy += row_h;
                }
            }
        }
        scene.pop_layer();
    }

    /// Painted rects for scripted tests: the box, its corner radius and each item row.
    pub fn dump(&self, m: &Metrics) -> serde_json::Value {
        let j = |r: Rect| serde_json::json!([r.x, r.y, r.w, r.h]);
        serde_json::json!({
            "rect": j(self.rect),
            "radius": MENU_RADIUS * m.zoom,
            "rows": self.rows.iter().map(|(r, _)| j(*r)).collect::<Vec<_>>(),
            "disabled": self.disabled,
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn missing_commands_leave_no_dangling_separator() {
        use super::*;
        let all = vec![SEP, it("A", "a"), SEP, it("B", "b"), SEP, it("C", "c"), SEP, it("D", "d"), SEP];
        let only = |ids: &'static [&'static str]| move |c: &str| ids.contains(&c);
        let labels = |v: &[MenuEntry]| v.iter().map(|e| match e { MenuEntry::Item { label, .. } => label.clone(), MenuEntry::Separator => "-".into() }).collect::<Vec<_>>();
        assert_eq!(labels(&available_entries(all.clone(), &only(&["a", "b", "c", "d"]))), ["A", "-", "B", "-", "C", "-", "D"]);
        assert_eq!(labels(&available_entries(all.clone(), &only(&["a", "c"]))), ["A", "-", "C"]);
        assert_eq!(labels(&available_entries(all.clone(), &only(&["b"]))), ["B"]);
        assert!(available_entries(all, &only(&[])).is_empty());
    }
}

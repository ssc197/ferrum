//! Custom menu bar (File, Edit, Selection, View, Go, Terminal, Help) and popup menus
//! (dropdowns and context menus). Items are commands; labels show keybindings.

use crate::theme::UiTheme;
use crate::workbench::Metrics;
use ferrum_gfx::{Cx, FontId, Point, Rect, RectStyle, Scene};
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
            if self.entries[i].is_item() {
                self.selected = Some(i);
                return;
            }
        }
    }

    pub fn selected_entry(&self) -> Option<&MenuEntry> {
        self.selected.and_then(|i| self.entries.get(i))
    }

    pub fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, area: Rect, th: &UiTheme, m: &Metrics) {
        self.rows.clear();
        let row_h = m.px(26.0);
        let sep_h = m.px(9.0);
        let pad_x = m.px(26.0);
        let fs = m.ui;
        let mut label_w: f32 = 0.0;
        let mut key_w: f32 = 0.0;
        let mut shaped = Vec::with_capacity(self.entries.len());
        for (i, e) in self.entries.iter().enumerate() {
            if let MenuEntry::Item { label, .. } = e {
                let l = cx.text().shape(label, FontId::UI, fs, th.menu_fg);
                label_w = label_w.max(l.width());
                let k = self.keys.get(i).cloned().flatten().map(|k| {
                    cx.text().shape(&k, FontId::UI, fs, th.menu_fg.fade(0.75))
                });
                if let Some(k) = &k {
                    key_w = key_w.max(k.width());
                }
                shaped.push(Some((l, k)));
            } else {
                shaped.push(None);
            }
        }
        let w = (pad_x + label_w + m.px(40.0) + key_w + pad_x * 0.6).max(m.px(220.0));
        let h: f32 = self
            .entries
            .iter()
            .map(|e| if e.is_item() { row_h } else { sep_h })
            .sum::<f32>()
            + m.px(8.0);
        let mut x = self.origin.x;
        let mut y = self.origin.y;
        if x + w > area.right() {
            x = (area.right() - w).max(area.x);
        }
        if y + h > area.bottom() {
            y = (area.bottom() - h).max(area.y);
        }
        let r = Rect::new(x, y, w, h);
        self.rect = r;
        scene.push_layer();
        scene.shadow_rounded(r.translate(Point::new(0.0, 2.0)), 5.0, m.px(10.0), th.shadow);
        scene.rect(
            r,
            RectStyle {
                fill: th.menu_bg,
                border_color: th.menu_border,
                border_width: 1.0,
                radius: 5.0,
            },
        );
        let mut yy = r.y + m.px(4.0);
        for (i, e) in self.entries.iter().enumerate() {
            match e {
                MenuEntry::Separator => {
                    scene.fill_rect(
                        Rect::new(r.x + m.px(10.0), yy + sep_h * 0.5, r.w - m.px(20.0), 1.0),
                        th.menu_separator,
                    );
                    yy += sep_h;
                }
                MenuEntry::Item { .. } => {
                    let rr = Rect::new(r.x + m.px(4.0), yy, r.w - m.px(8.0), row_h);
                    let sel = self.selected == Some(i);
                    if sel {
                        scene.fill_rounded(rr, 3.0, th.menu_sel_bg);
                    }
                    if let Some(Some((l, k))) = shaped.get(i) {
                        let fg = if sel { th.menu_sel_fg } else { th.menu_fg };
                        scene.draw_text_color(l, Point::new(r.x + pad_x, yy + l.baseline_in(row_h)), fg);
                        if let Some(k) = k {
                            let kx = r.right() - pad_x * 0.6 - k.width();
                            scene.draw_text_color(k, Point::new(kx, yy + k.baseline_in(row_h)), fg.fade(0.8));
                        }
                    }
                    if self.checked.contains(&i) {
                        let fg = if sel { th.menu_sel_fg } else { th.menu_fg };
                        let s = m.px(12.0);
                        let c = Rect::new(r.x + (pad_x - s) * 0.5, yy + (row_h - s) * 0.5, s, s);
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
}

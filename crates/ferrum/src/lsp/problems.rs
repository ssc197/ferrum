//! Problems panel (`workbench.panel.markers`): diagnostics grouped by file.

use super::state::{LspState, severity_of};
use crate::icons::{self, Icon};
use crate::keymap::ContextKeys;
use crate::workbench::views::PanelView;
use crate::workbench::{OpenOptions, Workbench};
use ferrum_gfx::{Cx, Event, FontId, Key, MouseButton, Point, Rect, Scene, TextStyle};
use serde_json::{Value, json};
use std::any::Any;
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

pub const ID: &str = "workbench.panel.markers";

#[derive(Clone, Debug)]
pub enum Row {
    File { norm: String, path: Option<PathBuf>, label: String, dir: String, count: usize, collapsed: bool },
    Diag { path: Option<PathBuf>, severity: u8, message: String, source: String, line: u32, col: u32 },
}

pub struct ProblemsView {
    lsp: Rc<RefCell<LspState>>,
    selected: usize,
    scroll: f32,
    hover: Option<usize>,
    collapsed: HashSet<String>,
    row_h: f32,
    rect: Rect,
    rows: Vec<Row>,
    /// What `rows` was built from; rebuilt (sorted, cloned) only when it changes.
    key: Option<RowsKey>,
    collapsed_rev: u64,
    /// Times the rows were rebuilt (dump-state `/panelViews/.../rebuilds`).
    rebuilds: u64,
}

#[derive(PartialEq, Eq)]
struct RowsKey {
    problems_version: u64,
    collapsed_rev: u64,
    root: Option<PathBuf>,
    tracked_docs: usize,
}

impl ProblemsView {
    pub fn new(lsp: Rc<RefCell<LspState>>) -> ProblemsView {
        ProblemsView { lsp, selected: 0, scroll: 0.0, hover: None, collapsed: HashSet::new(), row_h: 22.0, rect: Rect::ZERO, rows: Vec::new(), key: None, collapsed_rev: 0, rebuilds: 0 }
    }

    fn open_row(&mut self, wb: &mut Workbench, cx: &mut Cx, i: usize) {
        match self.rows.get(i).cloned() {
            Some(Row::Diag { path: Some(p), line, col, .. }) => {
                wb.open_file(cx, &p, OpenOptions { goto: Some((line, col)), ..Default::default() });
            }
            Some(Row::File { norm, .. }) => {
                if !self.collapsed.remove(&norm) {
                    self.collapsed.insert(norm);
                }
                self.collapsed_rev += 1;
            }
            _ => {}
        }
    }

    fn ensure_visible(&mut self) {
        let y = self.selected as f32 * self.row_h;
        if y < self.scroll {
            self.scroll = y;
        } else if y + self.row_h > self.scroll + self.rect.h {
            self.scroll = y + self.row_h - self.rect.h;
        }
    }
}

/// Every problem as panel rows (files sorted by path, problems by position).
pub fn rows(wb: &Workbench, s: &LspState, collapsed: &HashSet<String>) -> Vec<Row> {
    let root = wb.workspace.as_ref().and_then(|w| w.local_root());
    let mut files: Vec<(&String, &super::state::FileDiags)> = s.files.iter().collect();
    files.sort_by(|a, b| a.1.path.cmp(&b.1.path));
    let mut out = Vec::new();
    for (norm, f) in files {
        let count = f.items.iter().filter(|x| severity_of(x) < 4).count();
        if count == 0 {
            continue;
        }
        let (label, dir) = match &f.path {
            Some(p) => {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let parent = p.parent().map(|d| match &root {
                    Some(r) => d.strip_prefix(r).map(|x| x.to_string_lossy().into_owned()).unwrap_or_else(|_| d.to_string_lossy().into_owned()),
                    None => d.to_string_lossy().into_owned(),
                });
                (name, parent.unwrap_or_default())
            }
            None => (f.uri.as_str().to_string(), String::new()),
        };
        let is_collapsed = collapsed.contains(norm);
        out.push(Row::File { norm: norm.clone(), path: f.path.clone(), label, dir, count, collapsed: is_collapsed });
        if is_collapsed {
            continue;
        }
        // Prefer live (edit-mapped) positions of open documents.
        let open = s.doc_by_norm(norm).and_then(|id| Some((s.docs.get(&id)?, wb.docs.get(id)?)));
        let mut items: Vec<(u32, u32, u8, String, String)> = match open {
            Some((t, d)) => t
                .diags
                .iter()
                .filter(|x| x.severity < 4)
                .map(|x| {
                    let b = &d.buffer;
                    let row = b.row_of(x.range.start);
                    let col = b.slice(b.line_start(row)..x.range.start).chars().count() as u32;
                    let src = source_label(x.source.as_deref(), x.code.as_deref());
                    (row + 1, col + 1, x.severity, x.message.clone(), src)
                })
                .collect(),
            None => f
                .items
                .iter()
                .filter(|x| severity_of(x) < 4)
                .map(|x| {
                    let src = source_label(x.source.as_deref(), super::state::code_str(x).as_deref());
                    (x.range.start.line + 1, x.range.start.character + 1, severity_of(x), x.message.clone(), src)
                })
                .collect(),
        };
        items.sort_by_key(|a| (a.0, a.1, a.2));
        for (line, col, severity, message, source) in items {
            out.push(Row::Diag { path: f.path.clone(), severity, message, source, line, col });
        }
    }
    out
}

fn source_label(source: Option<&str>, code: Option<&str>) -> String {
    match (source, code) {
        (Some(s), Some(c)) => format!("{s}({c})"),
        (Some(s), None) => s.to_string(),
        (None, Some(c)) => format!("({c})"),
        (None, None) => String::new(),
    }
}

pub fn dump(wb: &Workbench, s: &LspState) -> Value {
    let rows = rows(wb, s, &HashSet::new());
    Value::Array(
        rows.iter()
            .filter_map(|r| match r {
                Row::Diag { path, severity, message, source, line, col } => Some(json!({
                    "file": path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()),
                    "severity": severity, "message": message, "source": source, "line": line, "col": col,
                })),
                _ => None,
            })
            .collect(),
    )
}

impl PanelView for ProblemsView {
    fn id(&self) -> &'static str {
        ID
    }
    fn title(&self) -> String {
        let n: usize = self.lsp.try_borrow().map(|s| {
            let (e, w, i) = s.counts();
            e + w + i
        }).unwrap_or(0);
        if n > 0 { format!("Problems ({n})") } else { "Problems".into() }
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn context_keys(&self, focused: bool, keys: &mut ContextKeys) {
        keys.set("problemsViewFocus", focused);
    }

    fn dump_state(&self) -> Value {
        json!({ "rows": self.rows.len(), "selected": self.selected, "rebuilds": self.rebuilds })
    }

    fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, focused: bool) {
        let th = wb.theme.clone();
        let m = wb.m;
        self.rect = rect;
        self.row_h = m.px(22.0);
        {
            let Ok(s) = self.lsp.try_borrow() else { return };
            let key = RowsKey {
                problems_version: s.problems_version,
                collapsed_rev: self.collapsed_rev,
                root: wb.workspace.as_ref().and_then(|w| w.local_root()),
                tracked_docs: s.docs.len(),
            };
            if self.key.as_ref() != Some(&key) {
                self.rows = rows(wb, &s, &self.collapsed);
                self.key = Some(key);
                self.rebuilds += 1;
            }
        }
        if self.rows.is_empty() {
            let l = cx.text().shape("No problems have been detected in the workspace.", FontId::UI, m.ui, th.desc_fg);
            scene.draw_text_line(&l, Point::new(rect.x + m.px(20.0), rect.y + m.px(6.0)), self.row_h);
            return;
        }
        self.selected = self.selected.min(self.rows.len() - 1);
        let max = (self.rows.len() as f32 * self.row_h - rect.h + m.px(4.0)).max(0.0);
        self.scroll = self.scroll.clamp(0.0, max);
        let colors = self.lsp.try_borrow().map(|s| s.colors.clone()).unwrap_or_default();
        scene.push_clip(rect);
        let first = (self.scroll / self.row_h).floor() as usize;
        let n_vis = (rect.h / self.row_h).ceil() as usize + 1;
        for i in first..(first + n_vis).min(self.rows.len()) {
            let y = rect.y + i as f32 * self.row_h - self.scroll;
            let rr = Rect::new(rect.x, y, rect.w, self.row_h);
            if i == self.selected {
                scene.fill_rect(rr, if focused { th.list_active_bg } else { th.list_inactive_bg });
                if focused {
                    scene.stroke_rect(rr, 1.0, th.list_focus_outline);
                }
            } else if self.hover == Some(i) {
                scene.fill_rect(rr, th.list_hover_bg);
            }
            let fg = if i == self.selected && focused { th.list_active_fg } else { th.sidebar_fg.lerp(th.fg, 0.5) };
            let icon_s = m.px(16.0);
            match &self.rows[i] {
                Row::File { label, dir, count, collapsed, .. } => {
                    let mut x = rect.x + m.px(8.0);
                    let chev = if *collapsed { Icon::ChevronRight } else { Icon::ChevronDown };
                    icons::draw(scene, chev, Rect::new(x, y + (self.row_h - icon_s) * 0.5, icon_s, icon_s), th.icon_fg);
                    x += icon_s + m.px(4.0);
                    let l = cx.text().shape_line(label, FontId::UI, m.ui, &[(0..label.len(), TextStyle::color(fg).bold())]);
                    scene.draw_text_line(&l, Point::new(x, y), self.row_h);
                    x += l.width() + m.px(8.0);
                    if !dir.is_empty() {
                        let d = cx.text().shape(dir, FontId::UI, m.ui_small, th.desc_fg);
                        scene.draw_text_line(&d, Point::new(x, y), self.row_h);
                        x += d.width() + m.px(8.0);
                    }
                    let badge = count.to_string();
                    let bl = cx.text().shape(&badge, FontId::UI, m.ui_small, th.badge_fg);
                    let bw = (bl.width() + m.px(10.0)).max(m.px(18.0));
                    let br = Rect::new(x, y + (self.row_h - m.px(16.0)) * 0.5, bw, m.px(16.0));
                    scene.fill_rounded(br, br.h * 0.5, th.badge_bg);
                    scene.draw_text_line(&bl, Point::new(br.x + (bw - bl.width()) * 0.5, br.y), br.h);
                }
                Row::Diag { severity, message, source, line, col, .. } => {
                    let mut x = rect.x + m.px(30.0);
                    let icon = match severity {
                        1 => Icon::Error,
                        2 => Icon::Warning,
                        _ => Icon::Info,
                    };
                    icons::draw(scene, icon, Rect::new(x, y + (self.row_h - icon_s) * 0.5, icon_s, icon_s), colors.severity(*severity));
                    x += icon_s + m.px(6.0);
                    let msg = message.lines().next().unwrap_or("");
                    let msg: String = msg.chars().take(300).collect();
                    let l = cx.text().shape(&msg, FontId::UI, m.ui, fg);
                    scene.draw_text_line(&l, Point::new(x, y), self.row_h);
                    x += l.width() + m.px(8.0);
                    let tail = if source.is_empty() { format!("[Ln {line}, Col {col}]") } else { format!("{source} [Ln {line}, Col {col}]") };
                    let t = cx.text().shape(&tail, FontId::UI, m.ui, th.desc_fg);
                    scene.draw_text_line(&t, Point::new(x, y), self.row_h);
                }
            }
        }
        scene.pop_clip();
    }

    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, rect: Rect) -> bool {
        let row_at = |this: &Self, p: Point| -> Option<usize> {
            if !rect.contains(p) {
                return None;
            }
            let i = ((p.y - rect.y + this.scroll) / this.row_h).floor() as usize;
            (i < this.rows.len()).then_some(i)
        };
        match ev {
            Event::MouseMove { pos, .. } => {
                let h = row_at(self, *pos);
                if h != self.hover {
                    self.hover = h;
                    cx.request_redraw();
                }
                false
            }
            Event::MouseDown { button: MouseButton::Left, pos, .. } => {
                if let Some(i) = row_at(self, *pos) {
                    self.selected = i;
                    self.open_row(wb, cx, i);
                    cx.request_redraw();
                    return true;
                }
                rect.contains(*pos)
            }
            Event::Scroll { delta, pos, .. } if rect.contains(*pos) => {
                self.scroll = (self.scroll + delta.y).max(0.0);
                cx.request_redraw();
                true
            }
            Event::KeyDown { key, .. } => {
                let n = self.rows.len();
                if n == 0 {
                    return false;
                }
                match key {
                    Key::Down => self.selected = (self.selected + 1).min(n - 1),
                    Key::Up => self.selected = self.selected.saturating_sub(1),
                    Key::PageDown => self.selected = (self.selected + 10).min(n - 1),
                    Key::PageUp => self.selected = self.selected.saturating_sub(10),
                    Key::Home => self.selected = 0,
                    Key::End => self.selected = n - 1,
                    Key::Enter | Key::Space => {
                        let i = self.selected;
                        self.open_row(wb, cx, i);
                    }
                    Key::Left | Key::Right => {
                        if let Some(Row::File { norm, .. }) = self.rows.get(self.selected).cloned() {
                            if *key == Key::Left {
                                self.collapsed.insert(norm);
                            } else {
                                self.collapsed.remove(&norm);
                            }
                            self.collapsed_rev += 1;
                        }
                    }
                    _ => return false,
                }
                self.ensure_visible();
                cx.request_redraw();
                true
            }
            _ => false,
        }
    }
}

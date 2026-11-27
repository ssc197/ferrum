//! Editor groups and the tab strip (preview tabs, dirty dot, close, overflow scroll,
//! drag reorder).

use crate::docs::DocStore;
use crate::editor::{EditorView, ViewId};
use crate::icons::{self, Icon};
use crate::theme::UiTheme;
use crate::workbench::Metrics;
use ferrum_gfx::{Cx, FontId, Point, Rect, Scene, TextStyle};

pub struct Tab {
    pub view: EditorView,
    /// Preview (italic) tabs are replaced by the next preview open.
    pub preview: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabHit {
    Tab(usize),
    Close(usize),
    Split,
    Strip,
}

/// The title a tab shows for `doc`: its name, then what the editor knows is wrong with its
/// file — "(deleted)", or "(could not re-read)": the file changed on disk and reading it
/// again failed, so the editor may not show its current contents (marked at
/// the first failure; it goes when a read lands).
pub fn tab_title(docs: &DocStore, doc: crate::docs::DocId) -> String {
    docs.get(doc)
        .map(|d| {
            // (A failed re-read is the newer fact: the file is there again, unreadable.)
            if docs.reread_failure(doc).is_some() {
                format!("{} (could not re-read)", d.title())
            } else if d.deleted_on_disk {
                format!("{} (deleted)", d.title())
            } else {
                d.title()
            }
        })
        .unwrap_or_default()
}

#[derive(Default)]
pub struct EditorGroup {
    pub tabs: Vec<Tab>,
    pub active: usize,
    /// Most recently used first.
    pub mru: Vec<ViewId>,
    pub tab_scroll: f32,
    pub rect: Rect,
    pub strip: Rect,
    pub body: Rect,
    tab_rects: Vec<Rect>,
    close_rects: Vec<Rect>,
    split_rect: Rect,
    pub hover: Option<TabHit>,
    /// Tab being dragged: (index, press x).
    pub drag: Option<(usize, f32)>,
    content_w: f32,
}

impl EditorGroup {
    pub fn new() -> EditorGroup {
        EditorGroup::default()
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }
    pub fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active)
    }
    pub fn active_view(&self) -> Option<&EditorView> {
        self.active_tab().map(|t| &t.view)
    }
    pub fn active_view_mut(&mut self) -> Option<&mut EditorView> {
        self.active_tab_mut().map(|t| &mut t.view)
    }

    pub fn index_of_view(&self, id: ViewId) -> Option<usize> {
        self.tabs.iter().position(|t| t.view.id == id)
    }
    pub fn index_of_doc(&self, doc: crate::docs::DocId) -> Option<usize> {
        self.tabs.iter().position(|t| t.view.doc == doc)
    }

    pub fn activate(&mut self, i: usize) {
        if i < self.tabs.len() {
            self.active = i;
            let id = self.tabs[i].view.id;
            self.mru.retain(|v| *v != id);
            self.mru.insert(0, id);
            self.ensure_active_visible();
        }
    }

    /// Insert a tab after the active one (or replace the existing preview tab when
    /// `replaceable` allows it; the workbench never lets a preview tab whose document
    /// has unsaved changes be replaced). Returns the index; the replaced preview tab (if
    /// any) is returned for cleanup.
    pub fn add(&mut self, tab: Tab, replaceable: impl Fn(&Tab) -> bool) -> (usize, Option<Tab>) {
        let mut replaced = None;
        let idx = if tab.preview
            && let Some(p) = self.tabs.iter().position(|t| t.preview && replaceable(t))
        {
            let old = std::mem::replace(&mut self.tabs[p], tab);
            self.mru.retain(|v| *v != old.view.id);
            replaced = Some(old);
            p
        } else {
            let at = if self.tabs.is_empty() { 0 } else { self.active + 1 };
            self.tabs.insert(at.min(self.tabs.len()), tab);
            at.min(self.tabs.len() - 1)
        };
        self.activate(idx);
        (idx, replaced)
    }

    /// Remove tab `i`; activates the most recently used remaining tab.
    pub fn remove(&mut self, i: usize) -> Option<Tab> {
        if i >= self.tabs.len() {
            return None;
        }
        let t = self.tabs.remove(i);
        self.mru.retain(|v| *v != t.view.id);
        if self.tabs.is_empty() {
            self.active = 0;
        } else {
            let next = self
                .mru
                .iter()
                .find_map(|id| self.index_of_view(*id))
                .unwrap_or(i.min(self.tabs.len() - 1));
            self.activate(next);
        }
        Some(t)
    }

    pub fn ensure_active_visible(&mut self) {
        if let Some(r) = self.tab_rects.get(self.active).copied() {
            let left = r.x - self.strip.x + self.tab_scroll;
            let right = left + r.w;
            let avail = (self.strip.w - self.split_rect.w).max(1.0);
            if left < self.tab_scroll {
                self.tab_scroll = left;
            } else if right > self.tab_scroll + avail {
                self.tab_scroll = right - avail;
            }
        }
    }

    pub fn scroll_tabs(&mut self, d: f32) {
        let avail = (self.strip.w - self.split_rect.w).max(1.0);
        self.tab_scroll = (self.tab_scroll + d).clamp(0.0, (self.content_w - avail).max(0.0));
    }

    pub fn hit(&self, p: Point) -> Option<TabHit> {
        if !self.strip.contains(p) {
            return None;
        }
        if self.split_rect.contains(p) {
            return Some(TabHit::Split);
        }
        for (i, r) in self.close_rects.iter().enumerate() {
            if r.contains(p) {
                return Some(TabHit::Close(i));
            }
        }
        for (i, r) in self.tab_rects.iter().enumerate() {
            if r.contains(p) && r.x >= self.strip.x - 1.0 {
                return Some(TabHit::Tab(i));
            }
        }
        Some(TabHit::Strip)
    }

    /// The close button of tab `i` as last painted.
    pub fn close_rect(&self, i: usize) -> Option<Rect> {
        self.close_rects.get(i).copied()
    }

    /// The Split Editor button of the group toolbar as last painted.
    pub fn split_button(&self) -> Rect {
        self.split_rect
    }

    /// The rect of tab `i` as last painted (decorations drawn over the strip).
    pub fn tab_rect(&self, i: usize) -> Option<Rect> {
        self.tab_rects.get(i).copied()
    }

    /// Index a dragged tab should move to for pointer x.
    pub fn drop_index(&self, x: f32) -> usize {
        for (i, r) in self.tab_rects.iter().enumerate() {
            if x < r.x + r.w * 0.5 {
                return i;
            }
        }
        self.tab_rects.len().saturating_sub(1)
    }

    pub fn paint_strip(
        &mut self,
        scene: &mut Scene,
        cx: &mut Cx,
        docs: &DocStore,
        th: &UiTheme,
        m: &Metrics,
        focused_group: bool,
    ) {
        let strip = self.strip;
        self.tab_rects.clear();
        self.close_rects.clear();
        scene.fill_rect(strip, th.tabs_bg);
        let split_w = m.px(30.0);
        self.split_rect = Rect::new(strip.right() - split_w, strip.y, split_w, strip.h);
        let tabs_area = Rect::new(strip.x, strip.y, strip.w - split_w, strip.h);
        // Titles (disambiguate equal names with the parent directory).
        let titles: Vec<String> = self
            .tabs
            .iter()
            .map(|t| tab_title(docs, t.view.doc))
            .collect();
        let pad = m.px(12.0);
        let close_w = m.px(28.0);
        let mut x = strip.x - self.tab_scroll;
        let mut shaped = Vec::with_capacity(self.tabs.len());
        for (i, t) in self.tabs.iter().enumerate() {
            let active = i == self.active;
            let fg = if active {
                if focused_group { th.tab_active_fg } else { th.tab_unfocused_active_fg }
            } else {
                th.tab_inactive_fg
            };
            let mut st = TextStyle::color(fg);
            st.italic = t.preview;
            let title = &titles[i];
            let label = cx.text().shape_line(title, FontId::UI, m.ui, &[(0..title.len(), st)]);
            let dup = titles.iter().filter(|o| *o == title).count() > 1;
            let desc = if dup {
                docs.get(t.view.doc)
                    .and_then(|d| d.path())
                    .and_then(|p| p.parent())
                    .and_then(|p| p.file_name())
                    .map(|n| {
                        cx.text().shape(
                            &n.to_string_lossy(),
                            FontId::UI,
                            m.ui_small + 1.0,
                            th.tab_inactive_fg.fade(0.9),
                        )
                    })
            } else {
                None
            };
            let w = pad + label.width() + desc.as_ref().map(|d| d.width() + m.px(6.0)).unwrap_or(0.0) + close_w + m.px(4.0);
            let w = w.max(m.px(80.0)).round();
            self.tab_rects.push(Rect::new(x, strip.y, w, strip.h));
            shaped.push((label, desc));
            x += w;
        }
        self.content_w = x + self.tab_scroll - strip.x;
        scene.push_clip(tabs_area);
        for (i, t) in self.tabs.iter().enumerate() {
            let r = self.tab_rects[i];
            let active = i == self.active;
            let hovered = matches!(self.hover, Some(TabHit::Tab(h)) | Some(TabHit::Close(h)) if h == i);
            let bg = if active {
                th.tab_active_bg
            } else if hovered {
                th.tab_hover_bg
            } else {
                th.tab_inactive_bg
            };
            scene.fill_rect(r, bg);
            if active && focused_group {
                scene.fill_rect(Rect::new(r.x, r.y, r.w, 1.0), th.tab_active_border_top);
            }
            scene.fill_rect(Rect::new(r.right() - 1.0, r.y, 1.0, r.h), th.tab_border);
            if !active {
                scene.fill_rect(Rect::new(r.x, r.bottom() - 1.0, r.w, 1.0), th.tab_border);
            }
            let (label, desc) = &shaped[i];
            scene.draw_text_line(label, Point::new(r.x + pad, r.y), r.h);
            if let Some(d) = desc {
                scene.draw_text_line(d, Point::new(r.x + pad + label.width() + m.px(6.0), r.y), r.h);
            }
            let cr = Rect::new(r.right() - close_w, r.y + (r.h - m.px(20.0)) * 0.5, m.px(20.0), m.px(20.0));
            self.close_rects.push(cr);
            let dirty = docs.get(t.view.doc).is_some_and(|d| d.is_dirty());
            let close_hover = self.hover == Some(TabHit::Close(i));
            if close_hover {
                scene.fill_rounded(cr, 3.0, th.status_hover_bg);
            }
            let ic = if active { th.tab_active_fg } else { th.tab_inactive_fg };
            if dirty && !close_hover {
                icons::draw(scene, Icon::Dot, cr.inset(m.px(3.0)), ic);
            } else if active || hovered {
                icons::draw(scene, Icon::Close, cr.inset(m.px(4.0)), ic);
            }
        }
        // Fill the remaining strip bottom border.
        let end = self.tab_rects.last().map(|r| r.right()).unwrap_or(strip.x);
        if end < tabs_area.right() {
            scene.fill_rect(Rect::new(end, strip.bottom() - 1.0, tabs_area.right() - end, 1.0), th.tab_border);
        }
        scene.pop_clip();
        scene.fill_rect(Rect::new(self.split_rect.x, strip.bottom() - 1.0, split_w, 1.0), th.tab_border);
        if self.hover == Some(TabHit::Split) {
            scene.fill_rounded(self.split_rect.inset(m.px(4.0)), 3.0, th.status_hover_bg);
        }
        icons::draw(scene, Icon::SplitRight, self.split_rect.inset(m.px(8.0)), th.icon_fg);
        // Overflow hint: a thin shadow when scrolled.
        if self.tab_scroll > 0.5 {
            scene.push_clip(tabs_area);
            scene.shadow(Rect::new(strip.x - 6.0, strip.y, 6.0, strip.h), 5.0, th.scrollbar_shadow);
            scene.pop_clip();
        }
    }
}

//! Editor groups and the tab strip (preview tabs, dirty dot, close, overflow scroll,
//! drag reorder).

use crate::docs::DocStore;
use crate::editor::{EditorView, ViewId};
use crate::icons::{self, Icon};
use crate::theme::UiTheme;
use crate::workbench::Metrics;
use ferrum_gfx::{Cx, FontId, Point, Rect, Scene, TextStyle};

/// What a tab shows: a text editor, or a pane: the Settings editor).
pub enum TabContent {
    /// Boxed: an editor view is large and panes are rare.
    Editor(Box<EditorView>),
    Pane {
        /// The tab's id in the group's most-recently-used list.
        id: ViewId,
        /// `EditorPane::id` ("settings"), known while the pane is taken out to run.
        kind: &'static str,
        title: String,
        /// `None` while the pane runs (`pane::with_pane`).
        pane: Option<Box<dyn crate::workbench::pane::EditorPane>>,
    },
}

pub struct Tab {
    pub content: TabContent,
    /// Preview (italic) tabs are replaced by the next preview open (never a pane).
    pub preview: bool,
}

impl Tab {
    /// A text editor tab.
    pub fn new(view: EditorView, preview: bool) -> Tab {
        Tab { content: TabContent::Editor(Box::new(view)), preview }
    }

    /// A pane tab (never preview).
    pub fn pane(id: ViewId, pane: Box<dyn crate::workbench::pane::EditorPane>) -> Tab {
        let (kind, title) = (pane.id(), pane.title());
        Tab { content: TabContent::Pane { id, kind, title, pane: Some(pane) }, preview: false }
    }

    /// The text editor of an editor tab.
    pub fn view(&self) -> Option<&EditorView> {
        match &self.content {
            TabContent::Editor(v) => Some(v),
            TabContent::Pane { .. } => None,
        }
    }
    pub fn view_mut(&mut self) -> Option<&mut EditorView> {
        match &mut self.content {
            TabContent::Editor(v) => Some(v),
            TabContent::Pane { .. } => None,
        }
    }
    pub fn into_view(self) -> Option<EditorView> {
        match self.content {
            TabContent::Editor(v) => Some(*v),
            TabContent::Pane { .. } => None,
        }
    }

    pub fn id(&self) -> ViewId {
        match &self.content {
            TabContent::Editor(v) => v.id,
            TabContent::Pane { id, .. } => *id,
        }
    }

    /// The document of an editor tab.
    pub fn doc(&self) -> Option<crate::docs::DocId> {
        self.view().map(|v| v.doc)
    }

    /// The pane kind of a pane tab ("settings").
    pub fn pane_kind(&self) -> Option<&'static str> {
        match &self.content {
            TabContent::Pane { kind, .. } => Some(kind),
            TabContent::Editor(_) => None,
        }
    }

    /// "editor" or the pane kind (dump-state `/editorGroups/i/tabs/j/kind`).
    pub fn kind_name(&self) -> &'static str {
        self.pane_kind().unwrap_or("editor")
    }

    pub fn title(&self, docs: &DocStore) -> String {
        match &self.content {
            TabContent::Editor(v) => tab_title(docs, v.doc),
            TabContent::Pane { title, .. } => title.clone(),
        }
    }

    pub(crate) fn take_pane(&mut self) -> Option<Box<dyn crate::workbench::pane::EditorPane>> {
        match &mut self.content {
            TabContent::Pane { pane, .. } => pane.take(),
            TabContent::Editor(_) => None,
        }
    }
    pub(crate) fn put_pane(&mut self, p: Box<dyn crate::workbench::pane::EditorPane>) {
        if let TabContent::Pane { pane, title, .. } = &mut self.content {
            *title = p.title();
            *pane = Some(p);
        }
    }
    pub(crate) fn is_empty_pane_slot(&self) -> bool {
        matches!(&self.content, TabContent::Pane { pane: None, .. })
    }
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
    /// Collaboration presence dots: per document, the participants whose

    /// active file it is, in participant order (`collab::presence::refresh_tab_dots`).
    pub presence: Vec<(crate::docs::DocId, Vec<(u8, ferrum_gfx::Color)>)>,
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
        self.active_tab().and_then(|t| t.view())
    }
    pub fn active_view_mut(&mut self) -> Option<&mut EditorView> {
        self.active_tab_mut().and_then(|t| t.view_mut())
    }

    pub fn index_of_view(&self, id: ViewId) -> Option<usize> {
        self.tabs.iter().position(|t| t.id() == id)
    }
    pub fn index_of_doc(&self, doc: crate::docs::DocId) -> Option<usize> {
        self.tabs.iter().position(|t| t.doc() == Some(doc))
    }

    pub fn activate(&mut self, i: usize) {
        if i < self.tabs.len() {
            self.active = i;
            let id = self.tabs[i].id();
            self.mru.retain(|v| *v != id);
            self.mru.insert(0, id);
            self.ensure_active_visible();
        }
    }

    /// Append a tab without activating it (an empty group shows it).
    pub fn add_inactive(&mut self, tab: Tab) {
        let id = tab.id();
        self.tabs.push(tab);
        if self.tabs.len() == 1 {
            self.activate(0);
        } else {
            self.mru.push(id);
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
            self.mru.retain(|v| *v != old.id());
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
        self.mru.retain(|v| *v != t.id());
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

    /// The tab strip: on the panel's own fill, a 1 px
    /// `editorGroupHeader.tabsBorder` along the bottom; tabs sit on that line, the first
    /// 8 px in, 2 px apart, `tab_h` high with rounded top corners; the active tab has a
    /// 2 px underline (`tab.activeBorder` in the focused group, `tab.unfocusedActiveBorder`
    /// elsewhere).
    #[allow(clippy::too_many_arguments)]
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
        let bottom_line = th.get("editorGroupHeader.tabsBorder", th.panel_divider);
        let split = m.px(28.0);
        let margin = m.px(6.0);
        self.split_rect = Rect::new(strip.right() - margin - split, strip.y + ((strip.h - split) * 0.5).round(), split, split);
        let tabs_area = Rect::new(strip.x, strip.y, (self.split_rect.x - margin - strip.x).max(0.0), strip.h);
        let titles: Vec<String> = self.tabs.iter().map(|t| t.title(docs)).collect();
        let pad = m.px(12.0);
        let close_s = m.px(16.0);
        let close_gap = m.px(10.0);
        let tab_h = m.tab_h.min(strip.h);
        let tab_y = strip.bottom() - tab_h;
        let first_x = strip.x + m.px(8.0);
        let mut x = first_x - self.tab_scroll;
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
                t.doc()
                    .and_then(|d| docs.get(d))
                    .and_then(|d| d.path())
                    .and_then(|p| p.parent())
                    .and_then(|p| p.file_name())
                    .map(|n| cx.text().shape(&n.to_string_lossy(), FontId::UI, m.px(12.0), th.text_subtle))
            } else {
                None
            };
            let w = pad + label.width() + desc.as_ref().map(|d| d.width() + m.px(6.0)).unwrap_or(0.0) + t.doc().map_or(0.0, |d| self.dots_width(d, cx, th, m)) + close_gap + close_s + pad;
            let w = w.max(m.px(72.0)).round();
            self.tab_rects.push(Rect::new(x.round(), tab_y, w, tab_h));
            shaped.push((label, desc));
            x += w + m.px(2.0);
        }
        self.content_w = (x - m.px(2.0) + self.tab_scroll - strip.x).max(0.0);
        scene.fill_rect(Rect::new(strip.x, strip.bottom() - 1.0, strip.w, 1.0), bottom_line);
        scene.push_clip(tabs_area);
        let radius = m.px(8.0);
        for (i, t) in self.tabs.iter().enumerate() {
            let r = self.tab_rects[i];
            let active = i == self.active;
            let hovered = matches!(self.hover, Some(TabHit::Tab(h)) | Some(TabHit::Close(h)) if h == i);
            let bg = if active {
                Some(th.tab_active_bg)
            } else if hovered {
                Some(th.tab_hover_bg)
            } else {
                None
            };
            if let Some(bg) = bg.filter(|c| c.a > 0.0) {
                // Top corners rounded: a rounded fill 8 px taller, clipped to the tab.
                scene.push_clip(r);
                scene.fill_rounded(Rect::new(r.x, r.y, r.w, r.h + radius), radius, bg);
                scene.pop_clip();
            }
            if active {
                // A theme that marks the active tab on top (`tab.activeBorderTop`, as the
                // Oxide and Dark themes and most VS Code themes do) gets that colour as the
                // underline: the strip has no top border to draw it on.
                let visible = |c: ferrum_gfx::Color| c.a > 0.0;
                let c = if focused_group {
                    Some(th.get("tab.activeBorder", th.cursor)).filter(|c| visible(*c)).unwrap_or(th.tab_active_border_top)
                } else {
                    Some(th.get("tab.unfocusedActiveBorder", th.icon_subtle))
                        .filter(|c| visible(*c))
                        .or_else(|| Some(th.get("tab.unfocusedActiveBorderTop", th.icon_subtle)).filter(|c| visible(*c)))
                        .unwrap_or(th.icon_subtle)
                };
                let u = m.px(2.0);
                scene.fill_rounded(Rect::new(r.x + pad, strip.bottom() - u, (r.w - 2.0 * pad).max(0.0), u), u * 0.5, c);
            }
            let (label, desc) = &shaped[i];
            scene.draw_text_line(label, Point::new(r.x + pad, r.y), r.h);
            let mut lx = r.x + pad + label.width();
            if let Some(d) = desc {
                scene.draw_text_line(d, Point::new(lx + m.px(6.0), r.y), r.h);
                lx += m.px(6.0) + d.width();
            }
            if let Some(d) = t.doc() {
                lx = self.paint_dots(scene, cx, th, m, d, lx, r);
            }
            let cr = Rect::new((lx + close_gap).round(), (r.y + (r.h - close_s) * 0.5).round(), close_s, close_s);
            self.close_rects.push(cr);
            let dirty = t.doc().and_then(|d| docs.get(d)).is_some_and(|d| d.shows_dirty());
            let close_hover = self.hover == Some(TabHit::Close(i));
            if close_hover {
                scene.fill_rounded(cr, m.px(4.0), th.fg.with_alpha(0.08));
            }
            if dirty && !close_hover && !hovered {
                // A 6 px dot instead of the cross until hovered.
                let d = m.px(6.0);
                scene.fill_rounded(Rect::new(cr.x + (cr.w - d) * 0.5, cr.y + (cr.h - d) * 0.5, d, d), d * 0.5, th.line_number_active);
            } else if active || hovered {
                let c = if close_hover { th.fg } else { th.icon_subtle };
                icons::draw(scene, Icon::Close, cr.inset(m.px(4.0)), c);
            }
        }
        scene.pop_clip();
        if self.hover == Some(TabHit::Split) {
            scene.fill_rounded(self.split_rect, m.px(6.0), crate::workbench::paint::toolbar_hover(th));
        }
        icons::draw(scene, Icon::SplitRight, self.split_rect.inset(m.px(7.0)), th.icon_subtle);
        // Overflow hint: a 1 px divider at the left edge while scrolled (no shadow in the
        // base layer).
        if self.tab_scroll > 0.5 {
            scene.fill_rect(Rect::new(strip.x, tab_y, 1.0, tab_h), th.panel_divider);
        }
    }

    /// The presence dots of `doc`'s tab: (shown colours, "+n" beyond three).
    fn dots_of(&self, doc: crate::docs::DocId) -> (Vec<ferrum_gfx::Color>, usize) {
        match self.presence.iter().find(|p| p.0 == doc) {
            Some((_, v)) => (v.iter().take(3).map(|x| x.1).collect(), v.len().saturating_sub(3)),
            None => (Vec::new(), 0),
        }
    }

    fn more_label(cx: &mut Cx, th: &UiTheme, m: &Metrics, more: usize) -> std::sync::Arc<ferrum_gfx::ShapedLine> {
        cx.text().shape(&format!("+{more}"), FontId::UI, m.px(11.0), th.text_subtle)
    }

    /// The width the dots take after the label: 6 px, then 6 px circles 2 px apart, then
    /// "+n".

    fn dots_width(&self, doc: crate::docs::DocId, cx: &mut Cx, th: &UiTheme, m: &Metrics) -> f32 {
        let (dots, more) = self.dots_of(doc);
        if dots.is_empty() {
            return 0.0;
        }
        let n = dots.len() as f32;
        let mut w = m.px(6.0) + n * m.px(6.0) + (n - 1.0) * m.px(2.0);
        if more > 0 {
            w += m.px(4.0) + Self::more_label(cx, th, m, more).width();
        }
        w
    }

    /// Paint the dots of `doc`'s tab from `x`; returns the x after them.
    #[allow(clippy::too_many_arguments)]
    fn paint_dots(&self, scene: &mut Scene, cx: &mut Cx, th: &UiTheme, m: &Metrics, doc: crate::docs::DocId, x: f32, r: Rect) -> f32 {
        let (dots, more) = self.dots_of(doc);
        if dots.is_empty() {
            return x;
        }
        let d = m.px(6.0);
        let mut x = x + m.px(6.0);
        let y = (r.y + (r.h - d) * 0.5).round();
        for c in dots {
            scene.fill_rounded(Rect::new(x.round(), y, d, d), d * 0.5, c);
            x += d + m.px(2.0);
        }
        x -= m.px(2.0);
        if more > 0 {
            let l = Self::more_label(cx, th, m, more);
            scene.draw_text_line(&l, Point::new(x + m.px(4.0), r.y), r.h);
            x += m.px(4.0) + l.width();
        }
        x
    }

    /// The tabs as last painted, for dump-state: rect, title, active.
    pub fn tab_dump(&self, docs: &DocStore) -> Vec<serde_json::Value> {
        self.tabs
            .iter()
            .enumerate()
            .map(|(i, t)| {
                serde_json::json!({
                    "rect": self.tab_rects.get(i).map(|r| [r.x, r.y, r.w, r.h]),
                    "close": self.close_rects.get(i).map(|r| [r.x, r.y, r.w, r.h]),
                    "title": t.title(docs),
                    "active": i == self.active,
                    "preview": t.preview,
                    "kind": t.kind_name(),
                    "presence": t.doc().and_then(|d| self.presence.iter().find(|p| p.0 == d)).map(|p| p.1.iter().map(|x| x.0).collect::<Vec<_>>()).unwrap_or_default(),
                })
            })
            .collect()
    }
}

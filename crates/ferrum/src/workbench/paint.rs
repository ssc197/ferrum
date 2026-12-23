//! Layout and painting of the workbench chrome.

use super::{Focus, Hit, UI_SEMIBOLD, WbDrag, Workbench};
use crate::editor::{PaintInput, paint_editor};
use crate::icons::{self, Icon};
use ferrum_gfx::{Color, Cx, FontId, Point, Rect, Scene};

#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub titlebar: Rect,
    pub activity: Rect,
    pub sidebar: Rect,
    pub sidebar_content: Rect,
    pub sidebar_sash: Rect,
    /// The Secondary Side Bar (right), its content below the title row, its sash.
    pub aux: Rect,
    pub aux_content: Rect,
    pub aux_sash: Rect,
    pub editor_area: Rect,
    pub panel: Rect,
    pub panel_content: Rect,
    pub panel_sash: Rect,
    pub status: Rect,
    /// Agent Mode's side pane (empty when closed).
    pub pane: Rect,
    pub groups: Vec<Rect>,
    pub group_sashes: Vec<Rect>,
}

/// `toolbar.hoverBackground`: hover of title-bar and toolbar buttons (VS Code's defaults
/// dark #5a5d5e50, light #b8b8b850 when a theme lacks it).
pub fn toolbar_hover(th: &crate::theme::UiTheme) -> Color {
    th.get("toolbar.hoverBackground", Color::rgba(if th.dark { 0x5a5d5e50 } else { 0xb8b8b850 }))
}

/// The gap between floating panels and the window edge.
pub const GAP: f32 = 8.0;
/// The gap in a window narrower than 600 px.
pub const GAP_NARROW: f32 = 4.0;
/// Floating panels' corner radius.
pub const PANEL_RADIUS: f32 = 12.0;
/// The activity column's width.
pub const ACTIVITY_W: f32 = 44.0;
/// Minimum widths of the side bar and the secondary side bar.
pub const SIDEBAR_MIN: f32 = 170.0;
pub const AUX_MIN: f32 = 320.0;

impl Workbench {
    /// The gap between floating panels and at the window's edges:
    /// 8 px, 4 px in a window narrower than 600.
    pub fn gap(&self) -> f32 {
        if self.size.w < 600.0 { self.m.px(GAP_NARROW) } else { self.m.px(GAP) }
    }

    pub fn compute_layout(&mut self) {
        if self.mode == crate::agent_mode::WindowMode::Agent {
            // The chat is the window: every other region is empty.
            self.layout = crate::agent_mode::layout::compute(self);
            for g in &mut self.groups {
                g.rect = Rect::ZERO;
                g.strip = Rect::ZERO;
                g.body = Rect::ZERO;
            }
            return;
        }
        let m = self.m;
        let gap = self.gap();
        let full = Rect::new(0.0, 0.0, self.size.w, self.size.h);
        let (title, rest) = full.split_top(m.title_h.min(full.h));
        let (main, status) = rest.split_bottom(m.status_h.min(rest.h));
        // Left to right: EDGE, the activity column, GAP, side bar, GAP, editor area, GAP,
        // secondary side bar, EDGE. A hidden region gives up its width and one GAP.
        let activity = Rect::new(main.x + gap, main.y, m.px(ACTIVITY_W), main.h);
        let mut l = Layout {
            titlebar: title,
            activity,
            status,
            ..Default::default()
        };
        let left = activity.right() + gap;
        let rest = Rect::new(left, main.y, (main.right() - gap - left).max(0.0), main.h);
        let head = m.panel_header_h;
        let rest = if self.sidebar.visible && !self.sidebar.views.is_empty() {
            let w = self.sidebar.size.clamp(SIDEBAR_MIN, (rest.w - 200.0 - gap).max(SIDEBAR_MIN)).round();
            let sb = Rect::new(rest.x, rest.y, w, rest.h);
            l.sidebar = sb;
            l.sidebar_content = Rect::new(sb.x, sb.y + head, sb.w, (sb.h - head).max(0.0));
            l.sidebar_sash = Rect::new(sb.right(), sb.y, gap, sb.h);
            Rect::new(sb.right() + gap, rest.y, (rest.w - w - gap).max(0.0), rest.h)
        } else {
            rest
        };
        let rest = if self.aux.visible && !self.aux.views.is_empty() {
            let w = self.aux.size.clamp(AUX_MIN, (rest.w - 200.0 - gap).max(AUX_MIN)).min(rest.w * 0.75).round();
            let ab = Rect::new(rest.right() - w, rest.y, w, rest.h);
            l.aux = ab;
            l.aux_content = Rect::new(ab.x, ab.y + head, ab.w, (ab.h - head).max(0.0));
            l.aux_sash = Rect::new(ab.x - gap, ab.y, gap, ab.h);
            Rect::new(rest.x, rest.y, (rest.w - w - gap).max(0.0), rest.h)
        } else {
            rest
        };
        let editor_area = if self.panel.visible {
            let h = if self.panel_maximized {
                rest.h - m.tab_strip_h - gap
            } else {
                self.panel.size.clamp(80.0, (rest.h - 100.0 - gap).max(80.0))
            };
            let h = h.round().max(0.0);
            let p = Rect::new(rest.x, rest.bottom() - h, rest.w, h);
            l.panel = p;
            l.panel_content = Rect::new(p.x, p.y + head, p.w, (p.h - head).max(0.0));
            l.panel_sash = Rect::new(p.x, p.y - gap, p.w, gap);
            Rect::new(rest.x, rest.y, rest.w, (rest.h - h - gap).max(0.0))
        } else {
            rest
        };
        l.editor_area = editor_area;
        // Editor groups are separate panels, GAP apart.
        let n = self.group_weights.len().max(1);
        let avail = (editor_area.w - gap * (n as f32 - 1.0)).max(0.0);
        let total: f32 = self.group_weights.iter().sum::<f32>().max(0.001);
        let mut x = editor_area.x;
        for (i, w) in self.group_weights.iter().enumerate() {
            let gw = if i + 1 == self.group_weights.len() {
                (editor_area.right() - x).max(0.0)
            } else {
                (avail * w / total).round()
            };
            if i > 0 {
                l.group_sashes.push(Rect::new(x - gap, editor_area.y, gap, editor_area.h));
            }
            l.groups.push(Rect::new(x, editor_area.y, gw, editor_area.h));
            x += gw + gap;
        }
        let strip_h = m.tab_strip_h;
        // The breadcrumb row sits between the strip and the body when shown.
        let crumbs: Vec<bool> = (0..self.groups.len()).map(|i| super::breadcrumbs::shown(self, i)).collect();
        // The follow bar pushes the strip and the body down.
        let bars: Vec<f32> = (0..self.groups.len()).map(|i| crate::collab::follow::bar_height(self, i)).collect();
        for (i, g) in self.groups.iter_mut().enumerate() {
            let r = l.groups.get(i).copied().unwrap_or(Rect::ZERO);
            let top = bars[i] + strip_h + if crumbs[i] { m.breadcrumb_h } else { 0.0 };
            g.rect = r;
            g.strip = Rect::new(r.x, r.y + bars[i], r.w, strip_h.min((r.h - bars[i]).max(0.0)));
            g.body = Rect::new(r.x, r.y + top, r.w, (r.h - top).max(0.0));
        }
        self.layout = l;
    }

    /// The activity bar's view buttons: `activity_btn` squares centred
    /// in the column, the first 6 px below the title bar, `activity_gap` apart.
    pub fn activity_button(&self, i: usize) -> Rect {
        let m = self.m;
        let a = self.layout.activity;
        let b = m.activity_btn;
        Rect::new((a.x + (a.w - b) * 0.5).round(), a.y + m.px(6.0) + i as f32 * (b + m.activity_gap), b, b)
    }

    /// The Manage (gear) button at the bottom of the activity column, 6 px above the status bar.
    pub fn activity_manage_button(&self) -> Rect {
        let m = self.m;
        let a = self.layout.activity;
        let b = m.activity_btn;
        Rect::new((a.x + (a.w - b) * 0.5).round(), a.bottom() - m.px(6.0) - b, b, b)
    }

    /// What activity-bar slot `slot` shows: `Ok(view index)` of the side bar, or `Err(k)`, the
    /// k-th placeholder (Search, Source Control) after the views. The views keep their
    /// registration order except Agent Customizations, which is second, directly under the
    /// Explorer.
    pub fn activity_slot_view(&self, slot: usize) -> Result<usize, usize> {
        let n = self.sidebar.views.len();
        let mut order: Vec<usize> = (0..n).collect();
        let at = crate::agent::customize::ACTIVITY_SLOT;
        if let Some(i) = self.sidebar.index_of(crate::agent::customize::VIEW_ID)
            && i > at
        {
            order.remove(i);
            order.insert(at, i);
        }
        order.get(slot).copied().ok_or(slot.saturating_sub(n))
    }

    /// The number of activity-bar view buttons (real views and placeholders).
    pub fn activity_count(&self) -> usize {
        let placeholders = ["workbench.view.search", "workbench.view.scm"].iter().filter(|id| self.sidebar.index_of(id).is_none()).count();
        self.sidebar.views.len() + placeholders
    }

    /// The side bar title row's "Views and More Actions..." button: 22 x 22, 10 px from the right.
    pub fn sidebar_more_button(&self) -> Rect {
        let m = self.m;
        let s = self.layout.sidebar;
        let b = m.px(22.0);
        Rect::new(s.right() - m.px(10.0) - b, s.y + ((m.panel_header_h - b) * 0.5).round(), b, b)
    }

    pub fn paint(&mut self, scene: &mut Scene, cx: &mut Cx) {
        let _pg = crate::agent_mode::PhaseGuard::new("paint");
        let t0 = std::time::Instant::now();
        // thread CPU of the paint and of its regions (measurements: bench-type-busy)
        let cpu = ferrum_platform::process::thread_cpu_ns;
        let c0 = cpu();
        self.frame_count += 1;
        self.update_builtin_status();
        self.compute_layout();
        self.hits.clear();
        self.breadcrumbs.clear();
        let th = self.theme.clone();
        let m = self.m;
        // The frame: the title bar, the activity column, the status
        // bar and the gaps are the clear colour; the regions float on it as panels.
        scene.clear_color = th.frame_bg;
        // The window decoration follows the colour theme (not the desktop's, which may differ).
        if self.window_theme_dark != Some(th.dark) {
            self.window_theme_dark = Some(th.dark);
            cx.set_window_theme(th.dark);
        }
        // The first-run page instead of the workbench.
        if crate::agent_mode::firstrun::shown(self) {
            crate::agent_mode::firstrun::paint(self, scene, cx, &th);
            return;
        }
        let l = self.layout.clone();
        let radius = m.px(PANEL_RADIUS);

        let agent = self.mode == crate::agent_mode::WindowMode::Agent;
        if agent {
            self.paint_agent_title_bar(scene, cx, &th);
        } else {
            self.paint_title_bar(scene, cx, &th);
            self.paint_activity_bar(scene, &th);
        }

        // ---- side bar (Agent Mode: the navigation)
        if agent {
            crate::agent_mode::nav::paint(self, scene, cx, &th);
        } else if l.sidebar.w > 0.0 {
            crate::view_kit::panel(scene, l.sidebar, th.sidebar_bg);
            let title_r = Rect::new(l.sidebar.x, l.sidebar.y, l.sidebar.w, m.panel_header_h);
            // Sentence case: "Explorer", not "EXPLORER".
            let title = self.sidebar.views.get(self.sidebar.active).and_then(|v| v.as_ref()).map(|v| v.title()).unwrap_or_default();
            let more = self.sidebar_more_button();
            scene.push_clip(Rect::new(title_r.x, title_r.y, (more.x - title_r.x).max(0.0), title_r.h));
            let tl = cx.text().shape(&title, UI_SEMIBOLD, m.px(12.0), th.sidebar_title_fg);
            scene.draw_text_line(&tl, Point::new(title_r.x + m.px(14.0), title_r.y), title_r.h);
            scene.pop_clip();
            icons::draw(scene, Icon::Ellipsis, more.inset(m.px(3.0)), th.icon_subtle);
            let focused = self.focus == Focus::Sidebar && self.quick.is_none();
            let content = l.sidebar_content;
            let ai = self.sidebar.active;
            scene.push_clip(l.sidebar);
            super::views::with_sidebar(self, ai, |v, wb| v.paint(wb, scene, cx, content, focused));
            scene.pop_clip();
            crate::view_kit::panel_finish(scene, l.sidebar, radius, th.frame_bg, th.panel_outline);
        }

        // ---- editor groups
        let ce0 = cpu();
        // Expanded folding chevrons on screen need fresh ranges (computed off this thread).
        if self.editor.folding && self.editor.folding_controls != super::FoldingControls::Never {
            let always = self.editor.folding_controls == super::FoldingControls::Always;
            let want: Vec<crate::docs::DocId> = self.groups.iter().filter_map(|g| g.active_view()).filter(|v| always || v.gutter_hover).map(|v| v.doc).collect();
            for d in want {
                self.want_fold_ranges(d);
            }
        }
        let exts = std::mem::take(&mut self.extensions);
        super::welcome::begin_frame(self);
        // Agent Mode: no editor on screen (no layout, rasterisation or minimap of a tab).
        let painted_groups = if agent { 0 } else { self.groups.len() };
        for gi in 0..painted_groups {
            let focused_group = gi == self.active_group;
            let g_rect = self.groups[gi].rect;
            crate::view_kit::panel(scene, g_rect, th.editor_bg);
            if self.groups[gi].tabs.is_empty() {
                self.paint_welcome(scene, cx, gi, g_rect);
                continue;
            }
            {
                let g = &mut self.groups[gi];
                g.paint_strip(scene, cx, &self.docs, &th, &m, focused_group && self.focus == Focus::Editor);
            }
            crate::agent::follow::paint_group_chrome(self, gi, scene, cx);
            crate::collab::follow::paint_bar(self, gi, scene, cx);
            // A pane tab (the Settings editor) paints itself below the tab strip.
            if self.groups[gi].active_tab().is_some_and(|t| t.pane_kind().is_some()) {
                let (strip, gr) = (self.groups[gi].strip, self.groups[gi].rect);
                let body = Rect::new(gr.x, strip.bottom(), gr.w, (gr.bottom() - strip.bottom()).max(0.0));
                let focused = focused_group && self.focus == Focus::Editor && self.window_focused && self.quick.is_none() && self.modal.is_none();
                let ti = self.groups[gi].active;
                scene.push_clip(body);
                super::pane::with_pane(self, gi, ti, |p, wb| p.paint(wb, scene, cx, body, focused));
                scene.pop_clip();
                continue;
            }
            if super::breadcrumbs::shown(self, gi) {
                let (strip, body) = (self.groups[gi].strip, self.groups[gi].body);
                let row = Rect::new(strip.x, strip.bottom(), strip.w, (body.y - strip.bottom()).max(0.0));
                super::breadcrumbs::paint(self, gi, scene, cx, row, &th);
            }
            let body = self.groups[gi].body;
            // Other participants' carets in this group's document.
            let remote = self.groups[gi].active_view().map(|v| crate::collab::presence::carets(self, v.doc)).unwrap_or_default();
            let local_caret = crate::collab::ui::local_caret(self);
            let editor_focused = focused_group
                && self.focus == Focus::Editor
                && self.window_focused
                && self.quick.is_none()
                && self.modal.is_none();
            let g = &mut self.groups[gi];
            let Some(view) = g.active_view_mut() else { continue };
            let caret_focus = editor_focused && view.find.focus == crate::editor::find::FindFocus::None;
            if let Some(doc) = self.docs.get_mut(view.doc) {
                let inp = PaintInput {
                    theme: &th,
                    m: &m,
                    focused: caret_focus,
                    caret_on: self.blink.on,
                    exts: &exts,
                    settings: &self.editor,
                    fold_ranges: if self.editor.folding { self.folding.docs.get(&view.doc).map(|r| r.ranges.as_slice()) } else { None },
                    remote: &remote,
                    local_caret,
                };
                scene.push_clip(body);
                paint_editor(view, doc, scene, cx, body, &inp);
                scene.pop_clip();
                if view.find.visible {
                    view.find.input.set_focused(editor_focused && view.find.focus == crate::editor::find::FindFocus::Find);
                    view.find.replace.set_focused(editor_focused && view.find.focus == crate::editor::find::FindFocus::Replace);
                    let area = Rect::new(body.x, body.y, body.w, body.h);
                    view.find.paint(scene, cx, area, &th, &m);
                }
            }
        }
        super::welcome::end_frame(self, cx);
        // Editor groups are separate panels (no `editorGroup.border` line between them).
        for g in self.groups.iter().take(painted_groups) {
            crate::view_kit::panel_finish(scene, g.rect, radius, th.frame_bg, th.panel_outline);
        }
        crate::collab::follow::paint_outline(self, scene);
        self.extensions = exts;
        let ce1 = cpu();
        if !agent {
            self.paint_overlays(scene, cx);
        }

        // ---- panel (Agent Mode: the sign-in sheet, painted in the centre below)
        if l.panel.h > 0.0 && !agent {
            self.paint_panel(scene, cx, &l);
        }

        // ---- secondary side bar (Chat)
        let ca0 = cpu();
        if l.aux.w > 0.0 && agent && crate::agent_mode::pages::paint(self, scene, cx, &th, l.aux) {
            // a page in the centre; the chat behind it is not laid out
        } else if l.aux.w > 0.0 {
            // Agent Mode: the centre is Hearth, so the composer and cards read as raised
            // surfaces
            crate::view_kit::panel(scene, l.aux, if agent { th.editor_bg } else { th.sidebar_bg });
            let focused = self.focus == Focus::Aux && self.quick.is_none();
            let ai = self.aux.active;
            let (outer, content) = (l.aux, l.aux_content);
            scene.push_clip(outer);
            super::views::with_aux(self, ai, |v, wb| {
                // The view paints its own title row (title + actions) above `content`.
                v.paint(wb, scene, cx, content, focused)
            });
            if agent {
                crate::agent_mode::pane::paint_sheet(self, scene, cx, &th);
            }
            scene.pop_clip();
            crate::view_kit::panel_finish(scene, l.aux, radius, th.frame_bg, th.panel_outline);
        }
        if agent {
            crate::agent_mode::pane::paint(self, scene, cx, &th);
        }
        let ca1 = cpu();

        // ---- status bar
        // On the frame: no fill, no top border.
        // The left group starts at the side bar's left edge + 2 (EDGE + 2 without a side bar).
        let left_x = if l.sidebar.w > 0.0 { l.sidebar.x } else { l.activity.x } + m.px(2.0);
        if !agent {
            let cmds = &self.commands;
            self.status.paint(scene, cx, l.status, left_x, &th, &m, Color::TRANSPARENT, &|c| cmds.exists(c));
        }
        super::chrome_focus::paint_ring(self, scene);

        // ---- sash highlight
        let sash_hit = match self.drag {
            Some(WbDrag::Sash { hit, .. }) => Some(hit),
            _ => self.hover.filter(|h| matches!(h, Hit::SidebarSash | Hit::AuxSash | Hit::PanelSash | Hit::GroupSash(_))),
        };
        if let Some(h) = sash_hit {
            let r = match h {
                Hit::SidebarSash => l.sidebar_sash,
                Hit::AuxSash => l.aux_sash,
                Hit::PanelSash => l.panel_sash,
                Hit::GroupSash(i) => l.group_sashes.get(i).copied().unwrap_or(Rect::ZERO),
                _ => Rect::ZERO,
            };
            // A 2 px bar centred in the gap, 24 px shorter than the gap, radius 1.
            let t = m.px(2.0);
            let bar = if h == Hit::PanelSash {
                Rect::new(r.x + m.px(12.0), (r.y + (r.h - t) * 0.5).round(), (r.w - m.px(24.0)).max(0.0), t)
            } else {
                Rect::new((r.x + (r.w - t) * 0.5).round(), r.y + m.px(12.0), t, (r.h - m.px(24.0)).max(0.0))
            };
            scene.push_layer();
            scene.fill_rounded(bar, t * 0.5, th.sash_hover);
            scene.pop_layer();
        }
        if l.sidebar.w > 0.0 {
            self.hits.push(l.sidebar_sash, Hit::SidebarSash);
        }
        if l.panel.h > 0.0 {
            self.hits.push(l.panel_sash, Hit::PanelSash);
        }
        if l.aux.w > 0.0 {
            self.hits.push(l.aux_sash, Hit::AuxSash);
        }
        for (i, r) in l.group_sashes.iter().enumerate() {
            self.hits.push(*r, Hit::GroupSash(i + 1));
        }

        // ---- popups
        let full = Rect::new(0.0, 0.0, self.size.w, self.size.h);
        let toast_area = Rect::new(0.0, 0.0, self.size.w, if agent { self.size.h - self.gap() } else { l.status.y });
        self.toasts.paint(scene, cx, toast_area, &th, &m);
        if let Some((_, menu)) = self.menu_open.as_mut() {
            menu.paint(scene, cx, full, &th, &m);
        }
        if let Some(menu) = self.context_menu.as_mut() {
            menu.paint(scene, cx, full, &th, &m);
        }
        crate::dropdown::sync(self);
        if let Some(d) = self.dropdown.as_mut() {
            d.paint(scene, cx, full, &th, &m);
        }
        crate::collab::ui::paint_popover(self, scene, cx);
        if let Some(q) = self.quick.as_mut() {
            // Top y = 6: the box covers the command centre.
            q.paint(scene, cx, full, l.titlebar.y + m.px(6.0), &th, &m);
        }
        if let Some(md) = self.modal.as_mut() {
            md.paint(scene, cx, full, &th, &m);
        }
        self.paint_tooltip(scene, cx);
        self.keep_syntax();
        if !self.first_frame_done {
            self.first_frame_done = true;
            let msg = format!(
                "first frame painted {:?} after process start (workbench init {:?} ago)",
                crate::applog::since_start(),
                self.started.elapsed()
            );
            log::info!("{msg}");
            if std::env::var_os("FERRUM_LOG_STARTUP").is_some() {
                eprintln!("ferrum: {msg}");
            }
        }
        if let Some(k) = self.key_probe.take() {
            self.latency_samples.push(k.elapsed());
            if self.latency_samples.len() > 1000 {
                self.latency_samples.remove(0);
            }
        }
        log::trace!("paint {:?}", t0.elapsed());
        let d = |a: Option<u64>, b: Option<u64>| b.zip(a).map(|(b, a)| b.saturating_sub(a)).unwrap_or(0);
        crate::agent::perf::PAINT_CPU.set(crate::agent::perf::PaintCpu { total_ns: d(c0, cpu()), editor_ns: d(ce0, ce1), aux_ns: d(ca0, ca1) });
    }

    /// Syntax trees for the documents painted this frame and the [`KEEP_RECENT`] painted
    /// last before them; every other document's tree and parser thread are released (a
    /// parked document painted again is reparsed, its cached colours shown meanwhile).
    ///
    /// [`KEEP_RECENT`]: crate::docs::syntax::KEEP_RECENT
    fn keep_syntax(&mut self) {
        let painted = crate::docs::syntax::take_painted();
        for &id in &painted {
            self.docs.unpark_syntax(id);
        }
        let recent = &mut self.syntax_recent;
        recent.retain(|id| !painted.contains(id));
        recent.truncate(crate::docs::syntax::KEEP_RECENT);
        let mut keep = painted;
        keep.extend(recent.iter().copied());
        self.docs.park_syntax(|id| keep.contains(&id));
        *recent = keep;
    }

    /// The title bar's controls at its right end, left to right: the
    /// Chat button (26 px high: a 14 px icon and "Chat", icon only below 900 px), 12 px, then
    /// (`workbench.layoutControl.enabled`, default true) Toggle Primary Side Bar, Toggle
    /// Panel, Toggle Secondary Side Bar: 22 px buttons 10 px apart, 12 px from the edge.
    pub fn title_controls(&self) -> Vec<(Rect, Hit)> {
        if self.mode == crate::agent_mode::WindowMode::Agent {
            return crate::agent_mode::layout::title_controls(self);
        }
        let m = self.m;
        let t = self.layout.titlebar;
        if t.w <= 0.0 {
            return Vec::new();
        }
        let b = m.px(22.0);
        let y = (t.y + (t.h - b) * 0.5).round();
        let mut right = t.right() - m.px(12.0);
        let mut out = Vec::new();
        let layout = self.settings.value("workbench.layoutControl.enabled").as_bool().unwrap_or(true);
        if layout {
            for i in (0..3u8).rev() {
                // No secondary side bar toggle while the bar has no view at all.
                if i == 2 && self.aux.views.is_empty() {
                    continue;
                }
                out.push((Rect::new((right - b).round(), y, b, b), Hit::TitleLayout(i)));
                right -= b + m.px(10.0);
            }
            right += m.px(10.0) - m.px(12.0);
        }
        let ch = m.px(26.0);
        // The Chat button belongs to Agents: with Agents off there is none and the Share button
        // takes its place.
        let agents = self.features.on(crate::features::Feature::Agents);
        let cw = match self.chat_label_w() {
            Some(lw) if agents => m.px(10.0) + m.px(14.0) + m.px(6.0) + lw + m.px(10.0),
            _ if agents => ch,
            _ => 0.0,
        };
        // Without the Chat button the Share button keeps the 12 px gap to the layout buttons
        // that the Chat button has, not that gap plus the 8 px between the two.
        let share_gap = if agents { m.px(8.0) } else { 0.0 };
        if agents {
            out.push((Rect::new((right - cw).round(), (t.y + (t.h - ch) * 0.5).round(), cw.round(), ch), Hit::TitleChat));
        }
        // The Share button, 8 px left of Chat.
        let mut left = (right - cw).round();
        if self.features.on(crate::features::Feature::Collaboration) && crate::collab::ui::share_visible(self) {
            let sw = crate::collab::ui::share_width(self);
            let x = left - share_gap - sw;
            // The command centre and the menu bar come first: no Share button where it would leave
            // the command centre under its 220 px (Back / Forward included, as the Agent mode
            // button's rule below) -- the order is Agent mode, Share, the command centre, then the menus.
            let nav = if self.title_nav_shown() { title_nav_w(&m) } else { 0.0 };
            let fits = self.title_paint.menus_end.is_none_or(|e| x.round() - m.px(12.0) - (e + m.px(12.0)) - nav >= m.px(220.0));
            if fits {
                out.push((Rect::new(x.round(), (t.y + (t.h - ch) * 0.5).round(), sw.round(), ch), Hit::TitleShare));
                left = x.round();
            }
        }
        // The avatar stack: where the Share button is (guest) or left of it.
        if let Some(aw) = crate::collab::ui::avatars_width(self).filter(|_| self.features.on(crate::features::Feature::Collaboration)) {
            let ah = m.px(24.0);
            out.push((Rect::new((left - m.px(8.0) - aw).round(), (t.y + (t.h - ah) * 0.5).round(), aw.round(), ah), Hit::TitleAvatars));
        }
        out.reverse();
        // The "Agent mode" button: the leftmost of the right controls,
        // 8 px from the avatars, Share or Chat; dropped while it would leave the command centre
        // under its 220 px, Back / Forward included (until the menus have been painted once there is no measure: dropped).
        // Last in the list, so the other controls keep their places in it.
        if agents && let Some(menus_end) = self.title_paint.menus_end {
            let lw = self.title_paint.agent_label_w.unwrap_or(self.m.px(70.0));
            let w = (m.px(10.0) + m.px(14.0) + m.px(6.0) + lw + m.px(10.0)).round();
            let left = out.iter().map(|(r, _)| r.x).fold(right - cw, f32::min);
            let x = (left - m.px(8.0) - w).round();
            // (the command centre gives the Back / Forward width of its room to them while they are shown)
            let nav = if self.title_nav_shown() { title_nav_w(&m) } else { 0.0 };
            if x - m.px(12.0) - (menus_end + m.px(12.0)) - nav >= m.px(220.0) {
                out.push((Rect::new(x, (t.y + (t.h - ch) * 0.5).round(), w, ch), Hit::TitleAgentMode));
            }
        }
        out
    }

    /// The width of the Chat button's label, or `None` when the button is icon only (a window
    /// narrower than 900 px).
    fn chat_label_w(&self) -> Option<f32> {
        if self.size.w < 900.0 {
            return None;
        }
        Some(self.title_paint.chat_label_w.unwrap_or(self.m.px(28.0)))
    }

    /// The menu titles' rects (label + 7 px each side, 26 high, the first label 18 px after
    /// the mark) and labels.
    fn menu_title_rects(&self, cx: &mut Cx) -> Vec<(Rect, std::sync::Arc<ferrum_gfx::ShapedLine>)> {
        let m = self.m;
        let t = self.layout.titlebar;
        let th = &self.theme;
        let mut x = t.x + m.px(50.0) - m.px(7.0);
        let h = m.px(26.0);
        let y = (t.y + (t.h - h) * 0.5).round();
        let mut out = Vec::new();
        for (i, title) in self.menu_titles.iter().enumerate() {
            let open = self.menu_open.as_ref().is_some_and(|(mi, _)| *mi == i);
            let hot = open || self.hover == Some(Hit::MenuTitle(i));
            let lbl = cx.text().shape(title, FontId::UI, m.ui, if hot { th.fg } else { th.title_fg });
            let r = Rect::new(x.round(), y, (lbl.width() + m.px(14.0)).round(), h);
            x = r.right();
            out.push((r, lbl));
        }
        out
    }

    /// The command centre's text: `<folder> — Search files, commands, symbols`.
    fn command_center_text(&self) -> String {
        let folder = self.workspace.as_ref().and_then(|w| w.root.file_name()).map(|n| match self.host.remote() {
            // A collaboration guest: `proj — Alex's session`.
            Some(r) if r.is_collab() && !r.distro.is_empty() => format!("{n} — {}'s session", r.distro),
            Some(_) => format!("{n} [{}]", self.host.label()),
            None => n,
        });
        match folder {
            Some(f) => format!("{f} — Search files, commands, symbols"),
            None => "Search files, commands, symbols".into(),
        }
    }

    /// A key label written with spaces (`Ctrl+P` → `Ctrl P`), as the command centre shows it.
    pub fn spaced_key(&self, command: &str) -> Option<String> {
        self.keymap.label_for(command).map(|k| k.replace('+', " "))
    }

    /// The title bar: the mark, the menu titles, the command centre (or
    /// the window title), the Chat button and the layout controls. It is the frame: no fill.
    fn paint_title_bar(&mut self, scene: &mut Scene, cx: &mut Cx, th: &crate::theme::UiTheme) {
        let m = self.m;
        let t = self.layout.titlebar;
        if t.h <= 0.0 {
            return;
        }
        // The mark: 18 x 18 at x 14, an exact-size image (sharp at every
        // zoom and scale; the pixel-grid drawing when it is exactly 16 physical pixels).
        let ms = m.px(18.0);
        let logo = Rect::new(t.x + m.px(14.0), t.y + ((t.h - ms) * 0.5).round(), ms, ms);
        let mark_px = (logo.w * cx.scale_factor()).round().max(1.0) as u32;
        scene.image(logo, &crate::brand::image(crate::brand::title_mark(mark_px), mark_px));
        let hover_bg = toolbar_hover(th);
        let menus = self.menu_title_rects(cx);
        // Where the whole menu bar would end: the controls on its right (Share, Agent mode) are
        // shown only while they leave it its room, so it is measured before they are placed.
        let menus_full_end = menus.last().map_or(logo.right(), |(r, _)| r.right());
        // ---- right controls: Chat, then the layout controls
        let label = cx.text().shape("Chat", FontId::UI, m.px(12.0), th.fg);
        self.title_paint.chat_label_w = Some(label.width().ceil());
        let label = cx.text().shape("Agent mode", FontId::UI, m.px(12.0), th.fg);
        self.title_paint.agent_label_w = Some(label.width().ceil());
        self.title_paint.menus_end = Some(menus_full_end);
        let controls = self.title_controls();
        let controls_x = controls.iter().map(|(r, _)| r.x).fold(t.right(), f32::min);
        // The menu bar: whole titles only, and never into the controls (a window too narrow for
        // all of them shows the first ones; the rest stay in the command palette and on Alt).
        let menu_limit = controls_x - m.px(12.0);
        let mut menus_end = logo.right();
        self.title_paint.menus.clear();
        for (i, (r, lbl)) in menus.iter().enumerate() {
            if r.right() > menu_limit {
                break;
            }
            let open = self.menu_open.as_ref().is_some_and(|(mi, _)| *mi == i);
            if open || self.hover == Some(Hit::MenuTitle(i)) {
                scene.fill_rounded(*r, m.px(6.0), hover_bg);
            }
            scene.draw_text_line(lbl, Point::new(r.x + m.px(7.0), r.y), r.h);
            self.hits.push(*r, Hit::MenuTitle(i));
            self.title_paint.menus.push(*r);
            menus_end = r.right();
        }
        let subtle = th.text_subtle;
        for (r, hit) in &controls {
            let hovered = self.hover == Some(*hit);
            if *hit == Hit::TitleShare {
                crate::collab::ui::paint_share(self, scene, cx, *r, hovered);
            } else if *hit == Hit::TitleAvatars {
                crate::collab::ui::paint_avatars(self, scene, cx, *r);
            } else if *hit == Hit::TitleAgentMode {
                if hovered {
                    scene.fill_rounded(*r, m.px(8.0), hover_bg);
                }
                let fg = if hovered { th.fg } else { th.desc_fg };
                let isz = m.px(14.0);
                let ix = r.x + m.px(10.0);
                icons::draw(scene, Icon::Chat, Rect::new(ix, r.y + ((r.h - isz) * 0.5).round(), isz, isz), fg);
                let l = cx.text().shape("Agent mode", FontId::UI, m.px(12.0), fg);
                scene.draw_text_line(&l, Point::new(ix + isz + m.px(6.0), r.y), r.h);
            } else if *hit == Hit::TitleChat {
                let shown = self.aux.visible;
                if shown {
                    scene.fill_rounded(*r, m.px(8.0), th.surface_active);
                } else if hovered {
                    scene.fill_rounded(*r, m.px(8.0), hover_bg);
                }
                let fg = if shown || hovered { th.fg } else { th.desc_fg };
                let isz = m.px(14.0);
                let with_label = r.w > m.px(26.0);
                let ix = if with_label { r.x + m.px(10.0) } else { r.x + (r.w - isz) * 0.5 };
                icons::draw(scene, Icon::Chat, Rect::new(ix, r.y + ((r.h - isz) * 0.5).round(), isz, isz), fg);
                if with_label {
                    let l = cx.text().shape("Chat", FontId::UI, m.px(12.0), fg);
                    scene.draw_text_line(&l, Point::new(ix + isz + m.px(6.0), r.y), r.h);
                }
                // The attention badge: a 7 px warning dot at the top right (the count is in
                // the tooltip and the status bar).
                if crate::agent::attention_count(self) > 0 {
                    let d = m.px(7.0);
                    scene.fill_rounded(Rect::new(r.right() - d - m.px(2.0), r.y + m.px(2.0), d, d), d * 0.5, th.state_warning);
                }
            } else {
                if hovered {
                    scene.fill_rounded(*r, m.px(6.0), hover_bg);
                }
                let icon = match hit {
                    Hit::TitleLayout(0) => Icon::LayoutSidebarLeft(self.sidebar.visible),
                    Hit::TitleLayout(1) => Icon::LayoutPanel(self.panel.visible),
                    _ => Icon::LayoutSidebarRight(self.aux.visible),
                };
                let isz = m.px(15.0);
                let ir = Rect::new((r.x + (r.w - isz) * 0.5).round(), (r.y + (r.h - isz) * 0.5).round(), isz, isz);
                icons::draw(scene, icon, ir, if hovered { th.fg } else { subtle });
            }
            self.hits.push(*r, *hit);
        }
        // ---- the command centre, or the window title where it does not fit
        let gap = m.px(12.0);
        let (free_l, free_r) = (menus_end + gap, controls_x - gap);
        let free = free_r - free_l;
        let enabled = self.settings.value("window.commandCenter").as_bool().unwrap_or(true);
        self.title_paint.command_center = None;
        self.title_paint.title_text = false;
        self.title_paint.nav = None;
        if enabled && free >= m.px(220.0) {
            // Back / Forward left of the centre whenever the centre is shown: they keep their
            // width ([`title_nav_w`]) and the centre shrinks (its text is ellipsized).
            let nav_w = title_nav_w(&m);
            let nav = self.title_nav_shown();
            let reserve = if nav { nav_w } else { 0.0 };
            let w = (free - reserve).min(m.px(420.0)).round();
            let h = m.px(26.0);
            let x = ((t.x + (t.w - w) * 0.5).max(free_l + reserve).min(free_r - w)).round();
            if nav {
                self.paint_title_nav(scene, th, x - m.px(6.0));
            }
            let r = Rect::new(x, (t.y + (t.h - h) * 0.5).round(), w, h);
            let hovered = self.hover == Some(Hit::CommandCenter);
            scene.rect(
                r,
                ferrum_gfx::RectStyle { fill: if hovered { th.surface_active } else { th.surface_raised }, border_color: th.input_border, border_width: 1.0, radius: m.px(8.0) },
            );
            let pad = m.px(10.0);
            let isz = m.px(13.0);
            icons::draw(scene, Icon::Search, Rect::new(r.x + pad, (r.y + (r.h - isz) * 0.5).round(), isz, isz), subtle);
            let mut text_r = r.right() - pad;
            if let Some(k) = self.spaced_key("workbench.action.quickOpen") {
                let kl = cx.text().shape(&k, FontId::UI, m.px(12.0), subtle);
                text_r -= kl.width();
                scene.draw_text_line(&kl, Point::new(text_r, r.y), r.h);
                text_r -= m.px(12.0);
            }
            let text = self.command_center_text();
            let tx = r.x + pad + isz + m.px(8.0);
            let tl = crate::view_kit::ellipsize(cx, &text, FontId::UI, m.px(12.0), (text_r - tx).max(0.0), subtle);
            scene.draw_text_line(&tl, Point::new(tx, r.y), r.h);
            self.hits.push(r, Hit::CommandCenter);
            self.title_paint.command_center = Some(r);
            self.title_paint.command_center_text = text;
        } else if free > 0.0 {
            let title = self.window_title();
            let tl = cx.text().shape(&title, FontId::UI, m.ui, subtle);
            let tx = (t.x + (t.w - tl.width()) * 0.5).max(free_l);
            scene.push_clip(Rect::new(free_l, t.y, free, t.h));
            scene.draw_text_line(&tl, Point::new(tx, t.y), t.h);
            scene.pop_clip();
            self.title_paint.title_text = true;
        }
    }

    /// Back / Forward are an IDE control: shown while there is an editor area (Agent Mode
    /// gives the editor area an empty rect).
    fn title_nav_shown(&self) -> bool {
        self.layout.editor_area.w > 0.0 && self.layout.editor_area.h > 0.0
    }

    /// Back and Forward (VS Code's `navigateBack` / `navigateForward` buttons), 22 px,
    /// 4 px apart, ending at `right`. Enabled from the history as it is now: no timer.
    fn paint_title_nav(&mut self, scene: &mut Scene, th: &crate::theme::UiTheme, right: f32) {
        let m = self.m;
        let t = self.layout.titlebar;
        let b = m.px(22.0);
        let y = (t.y + (t.h - b) * 0.5).round();
        let fwd = Rect::new((right - b).round(), y, b, b);
        let back = Rect::new((fwd.x - m.px(4.0) - b).round(), y, b, b);
        let on = [crate::lsp::nav::can_navigate(self, true), crate::lsp::nav::can_navigate(self, false)];
        let isz = m.px(16.0);
        for (i, (r, icon)) in [(back, Icon::ArrowLeft), (fwd, Icon::ArrowRight)].into_iter().enumerate() {
            let hit = Hit::TitleNav(i as u8);
            let hovered = on[i] && self.hover == Some(hit);
            if hovered {
                scene.fill_rounded(r, m.px(6.0), toolbar_hover(th));
            }
            let fg = if hovered { th.fg } else if on[i] { th.text_subtle } else { th.text_subtle.fade(0.4) };
            let ir = Rect::new((r.x + (r.w - isz) * 0.5).round(), (r.y + (r.h - isz) * 0.5).round(), isz, isz);
            icons::draw(scene, icon, ir, fg);
            self.hits.push(r, hit);
        }
        self.title_paint.nav = Some([(back, on[0]), (fwd, on[1])]);
    }

    /// The activity bar: a column on the frame with rounded buttons.
    fn paint_activity_bar(&mut self, scene: &mut Scene, th: &crate::theme::UiTheme) {
        let m = self.m;
        let icon_s = m.px(icons::side_bar::SIZE);
        let hover_fill = th.list_hover_bg;
        let active_fill = th.get("activityBar.activeBackground", th.surface_active);
        let radius = m.px(10.0);
        let mut buttons: Vec<(Icon, bool, Option<u32>, Option<ferrum_gfx::Color>)> = Vec::new();
        // Agent Customizations (Ferrum's headline feature): the agent accent in every state,
        // and the badge dot while something there needs the user
        let agent_fg = crate::agent::customize::agent_accent(th);
        for i in (0..self.sidebar.views.len()).filter_map(|s| self.activity_slot_view(s).ok()) {
            let v = &self.sidebar.views[i];
            let icon = v.as_ref().map(|v| v.icon()).unwrap_or(Icon::Files);
            let agents = v.as_ref().is_some_and(|v| v.id() == crate::agent::customize::VIEW_ID);
            let badge = v.as_ref().and_then(|v| v.badge()).or_else(|| (agents && crate::agent::customize::needs_attention(self).is_some()).then_some(1));
            buttons.push((icon, self.sidebar.visible && self.sidebar.active == i, badge, agents.then_some(agent_fg)));
        }
        // Placeholders for views that are not registered (Search, Source Control).
        for (icon, id) in [(Icon::Search, "workbench.view.search"), (Icon::SourceControl, "workbench.view.scm")] {
            if self.sidebar.index_of(id).is_none() {
                buttons.push((icon, false, None, None));
            }
        }
        let draw = |scene: &mut Scene, r: Rect, icon: Icon, active: bool, hov: bool, fg: Option<ferrum_gfx::Color>| {
            if active {
                scene.fill_rounded(r, radius, active_fill);
            } else if hov {
                scene.fill_rounded(r, radius, hover_fill);
            }
            let c = fg.unwrap_or(if active || hov { th.activity_fg } else { th.activity_inactive_fg });
            icons::side_bar::draw(scene, icon, Rect::new(r.x + (r.w - icon_s) * 0.5, r.y + (r.h - icon_s) * 0.5, icon_s, icon_s), c);
        };
        for (i, (icon, active, badge, fg)) in buttons.into_iter().enumerate() {
            let r = self.activity_button(i);
            draw(scene, r, icon, active, self.hover == Some(Hit::Activity(i)), fg);
            if badge.is_some() {
                crate::view_kit::paint_activity_badge(scene, th, &m, r);
            }
            self.hits.push(r, Hit::Activity(i));
        }
        let gear = self.activity_manage_button();
        draw(scene, gear, Icon::Gear, false, self.hover == Some(Hit::ActivityManage), None);
        self.hits.push(gear, Hit::ActivityManage);
    }

    fn window_title(&self) -> String {
        let folder = self
            .workspace
            .as_ref()
            .and_then(|w| w.root.file_name())
            // VS Code: `proj [WSL: Ubuntu]`.
            .map(|n| if self.host.is_remote() { format!("{n} [{}]", self.host.label()) } else { n });
        let file = self.active_doc_view().map(|(d, _)| {
            let dirty = if d.shows_dirty() { "● " } else { "" };
            format!("{dirty}{}", d.title())
        });
        match (file, folder) {
            (Some(f), Some(d)) => format!("{f} - {d} - Ferrum"),
            (Some(f), None) => format!("{f} - Ferrum"),
            (None, Some(d)) => format!("{d} - Ferrum"),
            (None, None) if self.host.is_remote() => format!("[{}] - Ferrum", self.host.label()),
            (None, None) => "Ferrum".into(),
        }
    }

    fn paint_panel(&mut self, scene: &mut Scene, cx: &mut Cx, l: &Layout) {
        let th = self.theme.clone();
        let m = self.m;
        let p = l.panel;
        crate::view_kit::panel(scene, p, th.panel_bg);
        let header = Rect::new(p.x, p.y, p.w, m.panel_header_h);
        // Text tabs like the chat header: sentence case, 16 px in
        // and 16 px apart; the active one `ui.strong` ivory with a 2 px
        // `panelTitle.activeBorder` underline on the header's bottom line.
        self.panel_paint = super::PanelPaint::default();
        let mut x = header.x + m.px(16.0);
        for i in 0..self.panel.views.len() {
            let title = self.panel.views[i].as_ref().map(|v| v.title()).unwrap_or_default();
            let active = i == self.panel.active;
            let hovered = self.hover == Some(Hit::PanelTab(i));
            let fg = if active {
                th.panel_title_active_fg
            } else if hovered {
                th.fg
            } else {
                th.panel_title_inactive_fg
            };
            // widths with the semibold face, so a tab does not move when it becomes active
            let w = cx.text().shape(&title, super::UI_SEMIBOLD, m.ui, fg).width().ceil();
            let tl = cx.text().shape(&title, if active { super::UI_SEMIBOLD } else { FontId::UI }, m.ui, fg);
            let r = Rect::new(x, header.y, w, header.h - 1.0);
            scene.draw_text_line(&tl, Point::new(r.x, r.y), r.h);
            if active {
                let u = Rect::new(r.x, header.bottom() - m.px(2.0), r.w, m.px(2.0));
                scene.fill_rounded(u, m.px(1.0), th.panel_title_active_border);
                self.panel_paint.underline = Some(u);
            }
            self.hits.push(Rect::new(r.x - m.px(6.0), r.y, r.w + m.px(12.0), r.h), Hit::PanelTab(i));
            self.panel_paint.tabs.push((r, title, active));
            x = r.right() + m.px(16.0);
        }
        let b = m.px(22.0);
        let close = Rect::new(header.right() - m.px(10.0) - b, header.y + (header.h - b) * 0.5, b, b);
        let maxi = Rect::new(close.x - b - m.px(4.0), close.y, b, b);
        for (r, hit, icon) in [
            (maxi, Hit::PanelMaximize, if self.panel_maximized { Icon::ChevronDown } else { Icon::ChevronUp }),
            (close, Hit::PanelClose, Icon::Close),
        ] {
            let hovered = self.hover == Some(hit);
            if hovered {
                scene.fill_rounded(r, m.px(6.0), toolbar_hover(&th));
            }
            icons::draw(scene, icon, r.inset(m.px(5.0)), if hovered { th.fg } else { th.icon_subtle });
            self.hits.push(r, hit);
        }
        let content = l.panel_content;
        let focused = self.focus == Focus::Panel && self.quick.is_none();
        let ai = self.panel.active;
        scene.push_clip(content);
        super::views::with_panel(self, ai, |v, wb| v.paint(wb, scene, cx, content, focused));
        scene.pop_clip();
        crate::view_kit::panel_finish(scene, p, m.px(PANEL_RADIUS), th.frame_bg, th.panel_outline);
    }

    fn paint_overlays(&mut self, scene: &mut Scene, cx: &mut Cx) {
        self.overlays.retain(|o| !o.is_closed());
        if self.overlays.is_empty() {
            return;
        }
        let th = self.theme.clone();
        let m = self.m;
        let Some(view) = self.active_view() else { return };
        let doc_id = view.doc;
        let Some(doc) = self.docs.get(doc_id) else { return };
        let lh = view.geo.line_h.max(1.0);
        let mut placements = Vec::new();
        for (i, o) in self.overlays.iter().enumerate() {
            if o.doc() != doc_id {
                continue;
            }
            let off = doc.buffer.clip_offset(o.anchor());
            let row = doc.buffer.row_of(off);
            if !view.lines.iter().any(|l| l.row == row) {
                continue;
            }
            let p = view.point_of(doc, off, &m);
            placements.push((i, p.x, p.y));
        }
        let size = self.size;
        for (i, x, y) in placements {
            let o = &mut self.overlays[i];
            let s = o.size(cx, &th, &m);
            let below = y + lh;
            let top = if o.prefer_above() || below + s.h > size.h - m.px(22.0) {
                (y - s.h).max(0.0)
            } else {
                below
            };
            let left = x.min(size.w - s.w).max(0.0);
            let r = Rect::new(left, top, s.w, s.h);
            scene.push_layer();
            o.paint(scene, cx, r, &th, &m);
            scene.pop_layer();
        }
    }
}

/// The width the title bar's Back / Forward buttons take from the command centre's room: two
/// 22 px buttons, 4 px apart, 6 px from the centre (the hide rule of the Agent mode button
/// and the command centre's layout both use it).
fn title_nav_w(m: &super::Metrics) -> f32 {
    m.px(22.0) * 2.0 + m.px(4.0) + m.px(6.0)
}

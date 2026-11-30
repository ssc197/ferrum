//! Layout and painting of the workbench chrome.

use super::{Focus, Hit, WbDrag, Workbench};
use crate::editor::{PaintInput, paint_editor};
use crate::icons::{self, Icon};
use ferrum_gfx::{Color, Cx, FontId, Point, Rect, Scene, TextStyle};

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
    pub groups: Vec<Rect>,
    pub group_sashes: Vec<Rect>,
}

/// The count on the title bar's Chat button (VS Code's action badge: a small pill at the
/// icon's lower right, `activityBarBadge.*` colours).
fn paint_title_badge(scene: &mut Scene, cx: &mut Cx, th: &crate::theme::UiTheme, m: &super::Metrics, button: Rect, n: usize) {
    let s = if n > 9 { "9+".to_string() } else { n.to_string() };
    let l = cx.text().shape(&s, FontId::UI, m.px(9.0), th.badge_fg);
    let h = m.px(13.0);
    let w = (l.width() + m.px(6.0)).max(h);
    let r = Rect::new(button.right() - w + m.px(3.0), button.bottom() - h + m.px(2.0), w, h);
    scene.fill_rounded(r, h * 0.5, th.badge_bg);
    scene.draw_text_line(&l, Point::new(r.x + (w - l.width()) * 0.5, r.y), r.h);
}

/// Welcome page shortcuts: (label, command).
pub const WELCOME: &[(&str, &str)] = &[
    ("Show All Commands", "workbench.action.showCommands"),
    ("Go to File", "workbench.action.quickOpen"),
    ("Open Folder", "workbench.action.files.openFolder"),
    ("New File", "workbench.action.files.newUntitledFile"),
    ("Toggle Terminal", "workbench.action.terminal.toggleTerminal"),
    ("Open Settings", "workbench.action.openSettingsJson"),
];


impl Workbench {
    pub fn compute_layout(&mut self) {
        let m = self.m;
        let full = Rect::new(0.0, 0.0, self.size.w, self.size.h);
        let (title, rest) = full.split_top(m.px(30.0));
        let (main, status) = rest.split_bottom(m.px(22.0));
        let (activity, rest) = main.split_left(m.px(48.0));
        let sash = m.px(4.0);
        let mut l = Layout {
            titlebar: title,
            activity,
            status,
            ..Default::default()
        };
        let rest = if self.sidebar.visible && !self.sidebar.views.is_empty() {
            let w = self.sidebar.size.clamp(120.0, (rest.w - 200.0).max(120.0));
            let (sb, r) = rest.split_left(w);
            l.sidebar = sb;
            l.sidebar_content = Rect::new(sb.x, sb.y + m.px(35.0), sb.w, (sb.h - m.px(35.0)).max(0.0));
            l.sidebar_sash = Rect::new(sb.right() - sash * 0.5, sb.y, sash, sb.h);
            r
        } else {
            rest
        };
        let rest = if self.aux.visible && !self.aux.views.is_empty() {
            let w = self.aux.size.clamp(220.0, (rest.w - 200.0).max(220.0)).min(rest.w * 0.75).round();
            let (r, ab) = rest.split_right(w);
            l.aux = ab;
            l.aux_content = Rect::new(ab.x, ab.y + m.px(35.0), ab.w, (ab.h - m.px(35.0)).max(0.0));
            l.aux_sash = Rect::new(ab.x - sash * 0.5, ab.y, sash, ab.h);
            r
        } else {
            rest
        };
        let editor_area = if self.panel.visible {
            let h = if self.panel_maximized {
                rest.h - m.px(35.0)
            } else {
                self.panel.size.clamp(80.0, (rest.h - 100.0).max(80.0))
            };
            let (ea, p) = rest.split_bottom(h);
            l.panel = p;
            l.panel_content = Rect::new(p.x, p.y + m.px(35.0), p.w, (p.h - m.px(35.0)).max(0.0));
            l.panel_sash = Rect::new(p.x, p.y - sash * 0.5, p.w, sash);
            ea
        } else {
            rest
        };
        l.editor_area = editor_area;
        let total: f32 = self.group_weights.iter().sum::<f32>().max(0.001);
        let mut x = editor_area.x;
        for (i, w) in self.group_weights.iter().enumerate() {
            let gw = if i + 1 == self.group_weights.len() {
                editor_area.right() - x
            } else {
                (editor_area.w * w / total).round()
            };
            l.groups.push(Rect::new(x, editor_area.y, gw, editor_area.h));
            if i > 0 {
                l.group_sashes.push(Rect::new(x - sash * 0.5, editor_area.y, sash, editor_area.h));
            }
            x += gw;
        }
        for (i, g) in self.groups.iter_mut().enumerate() {
            let r = l.groups.get(i).copied().unwrap_or(Rect::ZERO);
            g.rect = r;
            g.strip = Rect::new(r.x, r.y, r.w, m.px(35.0));
            g.body = Rect::new(r.x, r.y + m.px(35.0), r.w, (r.h - m.px(35.0)).max(0.0));
        }
        self.layout = l;
    }

    pub fn paint(&mut self, scene: &mut Scene, cx: &mut Cx) {
        let t0 = std::time::Instant::now();
        // thread CPU of the paint and of its regions (measurements: bench-type-busy)
        let cpu = ferrum_platform::process::thread_cpu_ns;
        let c0 = cpu();
        self.frame_count += 1;
        self.update_builtin_status();
        self.compute_layout();
        self.hits.clear();
        let th = self.theme.clone();
        let m = self.m;
        scene.clear_color = th.editor_bg;
        // The window decoration follows the colour theme (not the desktop's, which may differ).
        if self.window_theme_dark != Some(th.dark) {
            self.window_theme_dark = Some(th.dark);
            cx.set_window_theme(th.dark);
        }
        let l = self.layout.clone();

        // ---- title bar with menus
        scene.fill_rect(l.titlebar, th.title_bg);
        scene.fill_rect(Rect::new(l.titlebar.x, l.titlebar.bottom() - 1.0, l.titlebar.w, 1.0), th.title_border);
        // The mark as an exact-size image: sharp at every zoom and
        // scale, the pixel-grid drawing when it is exactly 16 physical pixels. The 16 px box
        // keeps today's title-bar layout.
        let logo = Rect::new(l.titlebar.x + m.px(14.0), l.titlebar.y + ((l.titlebar.h - m.px(16.0)) * 0.5).round(), m.px(16.0), m.px(16.0));
        let mark_px = (logo.w * cx.scale_factor()).round().max(1.0) as u32;
        scene.image(logo, &crate::brand::image(crate::brand::title_mark(mark_px), mark_px));
        let mut x = logo.right() + m.px(10.0);
        for (i, t) in self.menu_titles.clone().iter().enumerate() {
            let lbl = cx.text().shape(t, FontId::UI, m.ui, th.title_fg);
            let r = Rect::new(x, l.titlebar.y + m.px(4.0), lbl.width() + m.px(16.0), l.titlebar.h - m.px(8.0));
            let open = self.menu_open.as_ref().is_some_and(|(mi, _)| *mi == i);
            if open || self.hover == Some(Hit::MenuTitle(i)) {
                scene.fill_rounded(r, 4.0, th.status_hover_bg);
            }
            scene.draw_text_line(&lbl, Point::new(r.x + m.px(8.0), r.y), r.h);
            self.hits.push(r, Hit::MenuTitle(i));
            x = r.right() + m.px(2.0);
        }
        // ---- title bar controls (right): Chat, then the layout controls
        let controls = self.title_controls();
        let controls_x = controls.first().map_or(l.titlebar.right(), |(r, _)| r.x - m.px(8.0));
        // VS Code's `toolbar.hoverBackground` defaults (dark #5a5d5e50, light #b8b8b850)
        let hover_bg = th.get("toolbar.hoverBackground", Color::rgba(if th.dark { 0x5a5d5e50 } else { 0xb8b8b850 }));
        for (r, hit) in &controls {
            if self.hover == Some(*hit) {
                scene.fill_rounded(*r, m.px(5.0), hover_bg);
            }
            let icon = match hit {
                Hit::TitleChat => Icon::Chat,
                Hit::TitleLayout(0) => Icon::LayoutSidebarLeft(self.sidebar.visible),
                Hit::TitleLayout(1) => Icon::LayoutPanel(self.panel.visible),
                _ => Icon::LayoutSidebarRight(self.aux.visible),
            };
            let isz = m.px(16.0);
            let ir = Rect::new(r.x + (r.w - isz) * 0.5, r.y + (r.h - isz) * 0.5, isz, isz);
            icons::draw(scene, icon, ir, th.title_fg);
            if *hit == Hit::TitleChat {
                let n = crate::agent::attention_count(self);
                if n > 0 {
                    paint_title_badge(scene, cx, &th, &m, *r, n);
                }
            }
            self.hits.push(*r, *hit);
        }
        let title = self.window_title();
        let tl = cx.text().shape(&title, FontId::UI, m.ui, th.title_fg.fade(0.85));
        let tx = (l.titlebar.x + (l.titlebar.w - tl.width()) * 0.5).max(x + m.px(20.0));
        scene.push_clip(Rect::new(l.titlebar.x, l.titlebar.y, (controls_x - l.titlebar.x).max(0.0), l.titlebar.h));
        scene.draw_text_line(&tl, Point::new(tx, l.titlebar.y), l.titlebar.h);
        scene.pop_clip();

        // ---- activity bar
        scene.fill_rect(l.activity, th.activity_bg);
        if th.activity_border.a > 0.0 {
            scene.fill_rect(Rect::new(l.activity.right() - 1.0, l.activity.y, 1.0, l.activity.h), th.activity_border);
        }
        let cell = m.px(48.0);
        let icon_s = m.px(24.0);
        let mut icon_list: Vec<(Icon, bool)> = Vec::new();
        for (i, v) in self.sidebar.views.iter().enumerate() {
            let icon = v.as_ref().map(|v| v.icon()).unwrap_or(Icon::Files);
            icon_list.push((icon, self.sidebar.visible && self.sidebar.active == i));
        }
        let placeholders = [
            (Icon::Search, "workbench.view.search"),
            (Icon::SourceControl, "workbench.view.scm"),
        ];
        let n_real = icon_list.len();
        for (i, (icon, active)) in icon_list.iter().enumerate() {
            let r = Rect::new(l.activity.x, l.activity.y + i as f32 * cell, cell, cell);
            let hov = self.hover == Some(Hit::Activity(i));
            let c = if *active || hov { th.activity_fg } else { th.activity_inactive_fg };
            if *active {
                scene.fill_rect(Rect::new(r.x, r.y, 2.0, r.h), th.activity_active_border);
            }
            icons::draw(scene, *icon, Rect::new(r.x + (cell - icon_s) * 0.5, r.y + (cell - icon_s) * 0.5, icon_s, icon_s), c);
            self.hits.push(r, Hit::Activity(i));
            if let Some(Some(v)) = self.sidebar.views.get(i)
                && let Some(n) = v.badge()
            {
                crate::view_kit::paint_activity_badge(scene, cx, &th, &m, r, n);
            }
        }
        for (k, (icon, id)) in placeholders.iter().enumerate() {
            if self.sidebar.index_of(id).is_some() {
                continue;
            }
            let i = n_real + k;
            let r = Rect::new(l.activity.x, l.activity.y + i as f32 * cell, cell, cell);
            let hov = self.hover == Some(Hit::Activity(i));
            let c = if hov { th.activity_fg } else { th.activity_inactive_fg };
            icons::draw(scene, *icon, Rect::new(r.x + (cell - icon_s) * 0.5, r.y + (cell - icon_s) * 0.5, icon_s, icon_s), c);
            self.hits.push(r, Hit::Activity(i));
        }
        let gear = Rect::new(l.activity.x, l.activity.bottom() - cell, cell, cell);
        let gc = if self.hover == Some(Hit::ActivityManage) { th.activity_fg } else { th.activity_inactive_fg };
        icons::draw(scene, Icon::Gear, Rect::new(gear.x + (cell - icon_s) * 0.5, gear.y + (cell - icon_s) * 0.5, icon_s, icon_s), gc);
        self.hits.push(gear, Hit::ActivityManage);

        // ---- side bar
        if l.sidebar.w > 0.0 {
            scene.fill_rect(l.sidebar, th.sidebar_bg);
            let title_r = Rect::new(l.sidebar.x, l.sidebar.y, l.sidebar.w, m.px(35.0));
            let title = self
                .sidebar
                .views
                .get(self.sidebar.active)
                .and_then(|v| v.as_ref())
                .map(|v| v.title().to_uppercase())
                .unwrap_or_default();
            let tl = cx.text().shape(&title, FontId::UI, m.ui_small, th.sidebar_title_fg);
            scene.draw_text_line(&tl, Point::new(title_r.x + m.px(20.0), title_r.y), title_r.h);
            icons::draw(
                scene,
                Icon::Ellipsis,
                Rect::new(title_r.right() - m.px(30.0), title_r.y + (title_r.h - m.px(20.0)) * 0.5, m.px(20.0), m.px(20.0)),
                th.icon_fg,
            );
            let focused = self.focus == Focus::Sidebar && self.quick.is_none();
            let content = l.sidebar_content;
            let ai = self.sidebar.active;
            scene.push_clip(l.sidebar);
            super::views::with_sidebar(self, ai, |v, wb| v.paint(wb, scene, cx, content, focused));
            scene.pop_clip();
            scene.fill_rect(Rect::new(l.sidebar.right() - 1.0, l.sidebar.y, 1.0, l.sidebar.h), th.sidebar_border);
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
        for gi in 0..self.groups.len() {
            let focused_group = gi == self.active_group;
            let g_rect = self.groups[gi].rect;
            if self.groups[gi].tabs.is_empty() {
                self.paint_welcome(scene, cx, g_rect);
                continue;
            }
            {
                let g = &mut self.groups[gi];
                g.paint_strip(scene, cx, &self.docs, &th, &m, focused_group && self.focus == Focus::Editor);
            }
            crate::agent::follow::paint_group_chrome(self, gi, scene, cx);
            let body = self.groups[gi].body;
            let editor_focused = focused_group
                && self.focus == Focus::Editor
                && self.window_focused
                && self.quick.is_none()
                && self.modal.is_none();
            let g = &mut self.groups[gi];
            let Some(tab) = g.active_tab_mut() else { continue };
            let view = &mut tab.view;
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
            if gi > 0 {
                scene.fill_rect(Rect::new(g_rect.x, g_rect.y, 1.0, g_rect.h), th.group_border);
            }
        }
        self.extensions = exts;
        let ce1 = cpu();
        self.paint_overlays(scene, cx);

        // ---- panel
        if l.panel.h > 0.0 {
            self.paint_panel(scene, cx, &l);
        }

        // ---- secondary side bar (Chat)
        let ca0 = cpu();
        if l.aux.w > 0.0 {
            scene.fill_rect(l.aux, th.sidebar_bg);
            scene.fill_rect(Rect::new(l.aux.x, l.aux.y, 1.0, l.aux.h), th.sidebar_border);
            let focused = self.focus == Focus::Aux && self.quick.is_none();
            let ai = self.aux.active;
            let (outer, content) = (l.aux, l.aux_content);
            scene.push_clip(outer);
            super::views::with_aux(self, ai, |v, wb| {
                // The view paints its own title row (title + actions) above `content`.
                v.paint(wb, scene, cx, content, focused)
            });
            scene.pop_clip();
        }
        let ca1 = cpu();

        // ---- status bar
        let bg = if self.workspace.is_some() { th.status_bg } else { th.status_nofolder_bg };
        self.status.paint(scene, cx, l.status, &th, &m, bg);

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
            scene.push_layer();
            scene.fill_rect(r, th.sash_hover);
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
        let toast_area = Rect::new(0.0, 0.0, self.size.w, l.status.y);
        self.toasts.paint(scene, cx, toast_area, &th, &m);
        if let Some((_, menu)) = self.menu_open.as_mut() {
            menu.paint(scene, cx, full, &th, &m);
        }
        if let Some(menu) = self.context_menu.as_mut() {
            menu.paint(scene, cx, full, &th, &m);
        }
        if let Some(q) = self.quick.as_mut() {
            q.paint(scene, cx, full, l.titlebar.bottom() + m.px(6.0), &th, &m);
        }
        if let Some(md) = self.modal.as_mut() {
            md.paint(scene, cx, full, &th, &m);
        }
        self.paint_tooltip(scene, cx);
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

    /// The title bar's controls at its right end, left to right: the Chat button, a gap,
    /// then (`workbench.layoutControl.enabled`, default true) Toggle Primary Side Bar,
    /// Toggle Panel, Toggle Secondary Side Bar — VS Code's layout controls of type "icons":
    /// 22 px buttons (16 px codicons, 3 px padding), 4 px apart, 8 px from the edge.
    pub fn title_controls(&self) -> Vec<(Rect, Hit)> {
        let m = self.m;
        let t = self.layout.titlebar;
        if t.w <= 0.0 {
            return Vec::new();
        }
        let b = m.px(22.0);
        let gap = m.px(4.0);
        let y = (t.y + (t.h - b) * 0.5).round();
        let mut right = t.right() - m.px(8.0);
        let mut out = Vec::new();
        let layout = self.settings.value("workbench.layoutControl.enabled").as_bool().unwrap_or(true);
        if layout {
            for i in (0..3u8).rev() {
                out.push((Rect::new((right - b).round(), y, b, b), Hit::TitleLayout(i)));
                right -= b + gap;
            }
            right -= m.px(6.0);
        }
        out.push((Rect::new((right - b).round(), y, b, b), Hit::TitleChat));
        out.reverse();
        out
    }

    fn window_title(&self) -> String {
        let folder = self
            .workspace
            .as_ref()
            .and_then(|w| w.root.file_name())
            // VS Code: `proj [WSL: Ubuntu]`.
            .map(|n| if self.host.is_remote() { format!("{n} [{}]", self.host.label()) } else { n });
        let file = self.active_doc_view().map(|(d, _)| {
            let dirty = if d.is_dirty() { "● " } else { "" };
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

    fn paint_welcome(&mut self, scene: &mut Scene, cx: &mut Cx, r: Rect) {
        let th = &self.theme;
        let m = self.m;
        scene.fill_rect(r, th.editor_bg);
        let big = cx.text().shape_line(
            "Ferrum",
            FontId::UI,
            m.px(44.0),
            &[(0..6, TextStyle::color(th.fg.fade(0.22)).bold())],
        );
        let row_h = m.px(30.0);
        let block_h = big.height() + m.px(30.0) + WELCOME.len() as f32 * row_h;
        let mut y = r.y + ((r.h - block_h) * 0.45).max(m.px(20.0));
        scene.push_clip(r);
        scene.draw_text_line(&big, Point::new(r.x + (r.w - big.width()) * 0.5, y), big.height());
        y += big.height() + m.px(30.0);
        let cx_mid = r.x + r.w * 0.5;
        for (i, (label, cmd)) in WELCOME.iter().enumerate() {
            let lab = cx.text().shape(label, FontId::UI, m.ui, th.desc_fg);
            let rr = Rect::new(cx_mid - m.px(170.0), y, m.px(340.0), row_h);
            scene.draw_text_line(&lab, Point::new(cx_mid - m.px(10.0) - lab.width(), y), row_h);
            if let Some(kb) = self.keymap.label_for(cmd) {
                let mut x = cx_mid + m.px(10.0);
                for (pi, part) in kb.split(' ').enumerate() {
                    if pi > 0 {
                        x += m.px(6.0);
                    }
                    for key in part.split('+') {
                        let kl = cx.text().shape(key, FontId::UI, m.ui_small, th.keybinding_fg);
                        let cw = kl.width() + m.px(10.0);
                        let cap = Rect::new(x, y + m.px(5.0), cw, row_h - m.px(10.0));
                        scene.rect(
                            cap,
                            ferrum_gfx::RectStyle {
                                fill: th.keybinding_bg,
                                border_color: th.keybinding_border,
                                border_width: 1.0,
                                radius: 3.0,
                            },
                        );
                        scene.draw_text_line(&kl, Point::new(cap.x + m.px(5.0), cap.y), cap.h);
                        x = cap.right() + m.px(3.0);
                    }
                }
            }
            self.hits.push(rr, Hit::WelcomeAction(i));
            y += row_h;
        }
        scene.pop_clip();
    }

    fn paint_panel(&mut self, scene: &mut Scene, cx: &mut Cx, l: &Layout) {
        let th = self.theme.clone();
        let m = self.m;
        let p = l.panel;
        scene.fill_rect(p, th.panel_bg);
        scene.fill_rect(Rect::new(p.x, p.y, p.w, 1.0), th.panel_border);
        let header = Rect::new(p.x, p.y, p.w, m.px(35.0));
        let mut x = header.x + m.px(12.0);
        for i in 0..self.panel.views.len() {
            let title = self.panel.views[i].as_ref().map(|v| v.title().to_uppercase()).unwrap_or_default();
            let active = i == self.panel.active;
            let fg = if active || self.hover == Some(Hit::PanelTab(i)) {
                th.panel_title_active_fg
            } else {
                th.panel_title_inactive_fg
            };
            let tl = cx.text().shape(&title, FontId::UI, m.ui_small, fg);
            let r = Rect::new(x, header.y, tl.width() + m.px(16.0), header.h);
            scene.draw_text_line(&tl, Point::new(r.x + m.px(8.0), r.y), r.h);
            if active {
                scene.fill_rect(Rect::new(r.x + m.px(8.0), r.bottom() - m.px(6.0), tl.width(), 1.0), th.panel_title_active_border);
            }
            self.hits.push(r, Hit::PanelTab(i));
            x = r.right() + m.px(4.0);
        }
        let b = m.px(22.0);
        let close = Rect::new(header.right() - m.px(10.0) - b, header.y + (header.h - b) * 0.5, b, b);
        let maxi = Rect::new(close.x - b - m.px(4.0), close.y, b, b);
        for (r, hit, icon) in [
            (maxi, Hit::PanelMaximize, if self.panel_maximized { Icon::ChevronDown } else { Icon::ChevronUp }),
            (close, Hit::PanelClose, Icon::Close),
        ] {
            if self.hover == Some(hit) {
                scene.fill_rounded(r, 3.0, th.status_hover_bg);
            }
            icons::draw(scene, icon, r.inset(m.px(5.0)), th.icon_fg);
            self.hits.push(r, hit);
        }
        let content = l.panel_content;
        let focused = self.focus == Focus::Panel && self.quick.is_none();
        let ai = self.panel.active;
        scene.push_clip(content);
        super::views::with_panel(self, ai, |v, wb| v.paint(wb, scene, cx, content, focused));
        scene.pop_clip();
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

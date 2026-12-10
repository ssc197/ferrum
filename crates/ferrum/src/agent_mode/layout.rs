//! The Agent Mode branch of `compute_layout` and its title bar,
//! the chat is the centre panel (no navigation yet); the activity bar, editor
//! area, editor groups, bottom panel and status bar get empty rects.

use crate::icons::{self, Icon};
use crate::workbench::paint::{Layout, toolbar_hover};
use crate::workbench::{Hit, Workbench};
use ferrum_gfx::{Cx, FontId, Point, Rect, Scene};

/// The chat column's maximum width.
pub const COLUMN_MAX: f32 = 760.0;
/// The column keeps 24 px on each side of the panel.
pub const COLUMN_MARGIN: f32 = 48.0;

/// The Agent Mode layout: the title bar as in the IDE, the centre panel from `EDGE` to
/// `W − EDGE` and from the title bar to `H − EDGE`.
pub fn compute(wb: &Workbench) -> Layout {
    let m = wb.m;
    let gap = wb.gap();
    let full = Rect::new(0.0, 0.0, wb.size.w, wb.size.h);
    let (title, rest) = full.split_top(m.title_h.min(full.h));
    let h = (rest.h - gap).max(0.0);
    // the nav: stored width, hidden by ctrl+b and in a window narrower than 600
    let nav_w = if wb.am.nav.visible && wb.size.w >= 600.0 { m.px(wb.am.nav.width).min((rest.w - 3.0 * gap - m.px(320.0)).max(0.0)).round() } else { 0.0 };
    let nav = if nav_w > 0.0 { Rect::new(rest.x + gap, rest.y, nav_w, h) } else { Rect::ZERO };
    let left = if nav_w > 0.0 { nav.right() + gap } else { rest.x + gap };
    let centre = Rect::new(left, rest.y, (rest.right() - gap - left).max(0.0), h);
    // the side pane at the right; a window too narrow for both: it replaces the centre
    let (centre, pane) = super::pane::split(wb, centre, gap);
    let head = m.panel_header_h;
    // the sign-in task sheet at the bottom of the centre: the transcript shrinks
    let sheet = super::pane::sheet_rect(wb, centre);
    let content_h = (centre.h - head - sheet.h).max(0.0);
    Layout {
        titlebar: title,
        sidebar: nav,
        sidebar_content: nav,
        sidebar_sash: if nav_w > 0.0 { Rect::new(nav.right(), nav.y, gap, nav.h) } else { Rect::ZERO },
        aux: centre,
        aux_content: if centre.w > 0.0 { Rect::new(centre.x, centre.y + head, centre.w, content_h) } else { Rect::ZERO },
        panel: sheet,
        panel_content: super::pane::sheet_content(wb, sheet),
        pane,
        ..Default::default()
    }
}

/// The chat's column inside the centre panel's content `rect`: `min(760, w − 48)` wide,
/// centred. In the IDE the chat uses its whole rect.
pub fn column(wb: &Workbench, rect: Rect) -> Rect {
    if wb.mode != super::WindowMode::Agent {
        return rect;
    }
    let w = wb.m.px(COLUMN_MAX).min(rect.w - wb.m.px(COLUMN_MARGIN)).max(0.0).round();
    Rect::new((rect.x + (rect.w - w) * 0.5).round(), rect.y, w, rect.h)
}

/// dump-state `/chat/placement`: the column width in Agent Mode
/// (`null` in the IDE: the whole rect) and the header kind (the IDE chat panel's tabs in the IDE, the Agent
/// header in Agent Mode).
pub fn placement(wb: &Workbench) -> serde_json::Value {
    let agent = wb.mode == super::WindowMode::Agent;
    let col = agent.then(|| column(wb, wb.layout.aux_content));
    serde_json::json!({
        "columnW": col.map(|r| r.w),
        "column": col.map(|r| [r.x, r.y, r.w, r.h]),
        "header": if agent { "agent" } else { "tabs" },
    })
}

/// The title text: the chat's title, or "New chat".
pub fn title_text(wb: &mut Workbench) -> String {
    super::nav::current_title(wb).unwrap_or_else(|| "New chat".into())
}

/// The project's name for messages: the folder (with its host), or "No project".
pub fn project_name(wb: &Workbench) -> String {
    let folder = wb.workspace.as_ref().and_then(|w| w.root.file_name());
    match folder {
        Some(_) if wb.trust.scratch => "No project".into(),
        Some(f) if wb.host.is_remote() => format!("{f} [{}]", wb.host.label()),
        Some(f) => f,
        None => "No project".into(),
    }
}

/// The OS window title in Agent Mode: `<chat title> — <project> — Ferrum`.
pub fn os_title(wb: &mut Workbench) -> String {
    let t = title_text(wb);
    format!("{t} \u{2014} {} \u{2014} Ferrum", project_name(wb))
}

/// The title bar's left buttons: the nav toggle (26 × 26 at x 44) and, while the nav
/// is hidden, New chat 8 px after it.
pub fn left_buttons(wb: &Workbench) -> (Rect, Option<Rect>) {
    let m = wb.m;
    let t = wb.layout.titlebar;
    let b = m.px(26.0);
    let y = (t.y + (t.h - b) * 0.5).round();
    let toggle = Rect::new(t.x + m.px(44.0), y, b, b);
    let new_chat = (!wb.am.nav.visible || wb.layout.sidebar.w <= 0.0).then(|| Rect::new(toggle.right() + m.px(8.0), y, b, b));
    (toggle, new_chat)
}

/// Agent Mode's title-bar controls in keyboard order (F6).
pub fn title_controls(wb: &Workbench) -> Vec<(Rect, Hit)> {
    let (toggle, new_chat) = left_buttons(wb);
    let mut v = vec![(toggle, Hit::TitleNavToggle)];
    if let Some(n) = new_chat {
        v.push((n, Hit::TitleNewChat));
    }
    if let Some(o) = wb.layout_open_in_editor() {
        v.push((o, Hit::TitleOpenInEditor));
    }
    v
}

impl Workbench {
    /// The title bar's "Open in editor" button: from the right edge, 12 px margin,
    /// 26 high; icon only below 900 px.
    pub fn layout_open_in_editor(&self) -> Option<Rect> {
        if self.mode != super::WindowMode::Agent {
            return None;
        }
        let m = self.m;
        let t = self.layout.titlebar;
        if t.w <= 0.0 {
            return None;
        }
        let h = m.px(26.0);
        let w = if self.size.w < 900.0 { h } else { self.title_paint.chat_label_w.map_or(m.px(120.0), |lw| m.px(10.0) + m.px(14.0) + m.px(6.0) + lw + m.px(10.0)) };
        Some(Rect::new((t.right() - m.px(12.0) - w).round(), (t.y + (t.h - h) * 0.5).round(), w.round(), h))
    }

    /// The Agent Mode title bar: the mark, the title centred, "Open in editor" at the
    /// right (with a warning dot while the hidden editor holds unsaved files). No menu bar
    /// and no command centre.
    pub(crate) fn paint_agent_title_bar(&mut self, scene: &mut Scene, cx: &mut Cx, th: &crate::theme::UiTheme) {
        let m = self.m;
        let t = self.layout.titlebar;
        if t.h <= 0.0 {
            return;
        }
        let ms = m.px(18.0);
        let logo = Rect::new(t.x + m.px(14.0), t.y + ((t.h - ms) * 0.5).round(), ms, ms);
        let mark_px = (logo.w * cx.scale_factor()).round().max(1.0) as u32;
        scene.image(logo, &crate::brand::image(crate::brand::title_mark(mark_px), mark_px));
        const LABEL: &str = "Open in editor";
        let label = cx.text().shape(LABEL, FontId::UI, m.px(12.0), th.desc_fg);
        // (the button's width follows the label; `chat_label_w` is the IDE's Chat label and
        // is not shown in Agent Mode, so it is reused for this label)
        self.title_paint.chat_label_w = Some(label.width().ceil());
        let button = self.layout_open_in_editor();
        if let Some(r) = button {
            let hovered = self.hover == Some(Hit::TitleOpenInEditor);
            if hovered {
                scene.fill_rounded(r, m.px(8.0), toolbar_hover(th));
            }
            let fg = if hovered { th.fg } else { th.desc_fg };
            let isz = m.px(14.0);
            let with_label = r.w > m.px(26.0);
            let ix = if with_label { r.x + m.px(10.0) } else { r.x + (r.w - isz) * 0.5 };
            icons::draw(scene, Icon::File, Rect::new(ix, r.y + ((r.h - isz) * 0.5).round(), isz, isz), fg);
            if with_label {
                let l = cx.text().shape(LABEL, FontId::UI, m.px(12.0), fg);
                scene.draw_text_line(&l, Point::new(ix + isz + m.px(6.0), r.y), r.h);
            }
            if super::unsaved_count(self) > 0 {
                let d = m.px(7.0);
                scene.fill_rounded(Rect::new(r.right() - d - m.px(2.0), r.y + m.px(2.0), d, d), d * 0.5, th.state_warning);
            }
            self.hits.push(r, Hit::TitleOpenInEditor);
        }
        // the nav toggle and (nav hidden) New chat
        let (toggle, new_chat) = left_buttons(self);
        let nav_shown = self.am.nav.visible && self.layout.sidebar.w > 0.0;
        for (r, hit, icon) in [(Some(toggle), Hit::TitleNavToggle, Icon::LayoutSidebarLeft(nav_shown)), (new_chat, Hit::TitleNewChat, Icon::Add)] {
            let Some(r) = r else { continue };
            let hovered = self.hover == Some(hit);
            if hovered {
                scene.fill_rounded(r, m.px(6.0), toolbar_hover(th));
            }
            let isz = m.px(15.0);
            icons::draw(scene, icon, Rect::new(r.x + ((r.w - isz) * 0.5).round(), r.y + ((r.h - isz) * 0.5).round(), isz, isz), if hovered { th.fg } else { th.icon_subtle });
            self.hits.push(r, hit);
        }
        let title = title_text(self);
        let os = os_title(self);
        if os != self.window_title {
            self.window_title = os.clone();
            cx.set_title(&os);
        }
        let free_l = new_chat.unwrap_or(toggle).right() + m.px(12.0);
        let free_r = button.map_or(t.right(), |r| r.x) - m.px(12.0);
        if free_r > free_l {
            let tl = crate::view_kit::ellipsize(cx, &title, FontId::UI, m.ui, free_r - free_l, th.title_fg);
            let tx = (t.x + (t.w - tl.width()) * 0.5).max(free_l).min(free_r - tl.width());
            scene.draw_text_line(&tl, Point::new(tx.round(), t.y), t.h);
        }
        self.title_paint.command_center = None;
        self.title_paint.title_text = true;
    }
}

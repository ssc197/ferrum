//! The collaboration UI: the Share button in
//! the title bar, the session popover, the join request card (a notification with the
//! card's layout, never focused) and the participants panel (`workbench.view.collab`).
//! Every state change repaints once; nothing animates.

use super::guest::Phase as GuestPhase;
use super::session::{Pending, code_text};
use crate::icons::{self, Icon};
use crate::menu::MenuEntry;
use crate::notify::JoinCard;
use crate::theme::UiTheme;
use crate::workbench::{Metrics, UI_MEDIUM, UI_SEMIBOLD, Workbench};
use ferrum_gfx::{Color, Cx, Event, FontId, Key, MouseButton, Point, Rect, RectStyle, Scene};
use serde_json::Value;
use std::any::Any;

pub const VIEW_ID: &str = "workbench.view.collab";

#[derive(Default)]
pub struct CollabUi {
    /// The session popover is open.

    pub popover: bool,
    /// "Copy link" was pressed since the popover opened (its label reads "Copied").
    pub copied: bool,
    /// The popover's rect and its controls (command, rect), from the last paint.
    pub popover_rect: Option<Rect>,
    pub popover_hits: Vec<(&'static str, Rect)>,
    /// Keyboard focus inside the popover (an index into `popover_hits`).
    pub popover_focus: usize,
    /// The measured width of the Share button's label.
    pub share_label_w: Option<f32>,
}

/// The participant colour `i`.

pub fn color(th: &UiTheme, i: u8) -> Color {
    th.participants[(i as usize) % 8]
}

/// Initials: the first letters of the first two words, upper case; one word:

/// its first two letters.
pub fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().collect();
    let s: String = match words.as_slice() {
        [] => "?".into(),
        [w] => w.chars().take(2).collect(),
        [a, b, ..] => a.chars().take(1).chain(b.chars().take(1)).collect(),
    };
    s.to_uppercase()
}

/// The text colour on a participant colour: the colour's own dark tint (≥ 6.3:1 for the
/// Forge colours), or white, whichever contrasts more ("black or


/// white by contrast"; the mid-tone colours of Ferrum Light need the tint).
pub fn on_color(c: Color) -> Color {
    let tint = Color { r: c.r * 0.11, g: c.g * 0.11, b: c.b * 0.11, a: 1.0 };
    let white = Color::rgb(0xffffff);
    if crate::theme::contrast(tint, c) >= crate::theme::contrast(white, c) { tint } else { white }
}

/// A circle with initials.

pub fn avatar(scene: &mut Scene, cx: &mut Cx, r: Rect, c: Color, text: &str, fs: f32) {
    scene.fill_rounded(r, r.w * 0.5, c);
    let l = cx.text().shape(text, UI_SEMIBOLD, fs, on_color(c));
    scene.draw_text_line(&l, Point::new((r.x + (r.w - l.width()) * 0.5).round(), r.y), r.h);
}

/// The local caret of a guest: not the accent caret, so it never looks like

/// another person's (`None`: the theme's caret).
pub fn local_caret(wb: &Workbench) -> Option<Color> {
    wb.collab.guest.as_ref().filter(|g| g.phase == GuestPhase::Connected).map(|_| wb.theme.fg)
}

// ---- avatar stack --------------------------------------------------------


/// The participants the title bar stacks: a guest always, the host while others are present
/// (host first, at most 5, then "+n").
fn stacked(wb: &Workbench) -> Vec<super::presence::Part> {
    let parts = super::presence::participants(wb);
    if !super::presence::in_session(wb) || parts.len() < 2 {
        return Vec::new();
    }
    parts
}

/// The stack's width (`None`: not shown): 24 px avatars overlapping by 6 px, "+n" after.
pub fn avatars_width(wb: &Workbench) -> Option<f32> {
    let parts = stacked(wb);
    if parts.is_empty() {
        return None;
    }
    let m = &wb.m;
    let n = parts.len().min(5) as f32;
    let more = if parts.len() > 5 { m.px(26.0) } else { 0.0 };
    Some(m.px(24.0) + (n - 1.0) * m.px(18.0) + more)
}

pub fn paint_avatars(wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, r: Rect) {
    let parts = stacked(wb);
    let m = wb.m;
    let th = &wb.theme;
    let s = m.px(24.0);
    let ring = m.px(2.0);
    for (i, p) in parts.iter().take(5).enumerate() {
        let a = Rect::new(r.x + i as f32 * m.px(18.0), r.y, s, s);
        // A 2 px ring in the frame colour separates the overlapping avatars.
        scene.fill_rounded(Rect::new(a.x - ring, a.y - ring, s + ring * 2.0, s + ring * 2.0), s * 0.5 + ring, th.frame_bg);
        let text = if p.agent { "\u{2726}".to_string() } else { initials(&p.name) };
        avatar(scene, cx, a, color(th, p.color), &text, m.px(10.0));
    }
    if parts.len() > 5 {
        let l = cx.text().shape(&format!("+{}", parts.len() - 5), FontId::UI, m.px(11.0), th.text_subtle);
        scene.draw_text_line(&l, Point::new(r.x + 4.0 * m.px(18.0) + s + m.px(4.0), r.y), s);
    }
}

/// The stack's tooltip: every participant's name.
pub fn avatars_tooltip(wb: &Workbench) -> String {
    stacked(wb).iter().map(|p| if p.you { format!("{} (you)", p.name) } else { p.name.clone() }).collect::<Vec<_>>().join("\n")
}

// ---- Share button ------------------------------------------------------------


/// The button is shown in a window that can host or is hosting; hidden in a guest window
/// (the avatar stack replaces it) and in a window that cannot host (no local folder).
pub fn share_visible(wb: &Workbench) -> bool {
    if wb.host.is_collab() || wb.collab.guest.is_some() {
        return false;
    }
    if !super::setting(wb, "ferrum.collab.showTitleButton").as_bool().unwrap_or(true) {
        return false;
    }
    // A remote window's folder can be shared too.
    wb.collab.host.is_some() || wb.workspace.is_some()
}

/// Height 26, padding 0 12, a 14 px icon, 6 px, the label.
pub fn share_width(wb: &Workbench) -> f32 {
    let m = &wb.m;
    m.px(12.0) + m.px(14.0) + m.px(6.0) + wb.collab.ui.share_label_w.unwrap_or(m.px(32.0)) + m.px(12.0)
}

pub fn paint_share(wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, r: Rect, hovered: bool) {
    let m = wb.m;
    let th = &wb.theme;
    let hosting = wb.collab.host.is_some();
    // Hosting: the title bar's one accent element; otherwise quiet.
    let fg = if hosting {
        scene.fill_rounded(r, m.px(8.0), th.button_bg);
        th.button_fg
    } else {
        if hovered || wb.collab.ui.popover {
            scene.fill_rounded(r, m.px(8.0), th.surface_active);
        }
        if hovered { th.fg } else { th.desc_fg }
    };
    let isz = m.px(14.0);
    let ix = r.x + m.px(12.0);
    icons::draw(scene, Icon::LiveShare, Rect::new(ix, r.y + ((r.h - isz) * 0.5).round(), isz, isz), fg);
    let l = cx.text().shape("Share", UI_MEDIUM, m.px(12.0), fg);
    wb.collab.ui.share_label_w = Some(l.width().ceil());
    scene.draw_text_line(&l, Point::new(ix + isz + m.px(6.0), r.y), r.h);
}

/// The Share button was clicked.
pub fn share_clicked(wb: &mut Workbench, cx: &mut Cx) {
    let open = !wb.collab.ui.popover;
    toggle_popover(wb, cx, open);
}

// ---- session popover ---------------------------------------------------------


/// `ferrum.collab.showPopover` / the Share button.
pub fn toggle_popover(wb: &mut Workbench, cx: &mut Cx, open: bool) {
    wb.collab.ui.popover = open;
    wb.collab.ui.copied = false;
    wb.collab.ui.popover_focus = 0;
    if !open {
        wb.collab.ui.popover_rect = None;
        wb.collab.ui.popover_hits.clear();
    }
    cx.request_redraw();
}

fn wrap(cx: &mut Cx, text: &str, font: FontId, fs: f32, w: f32) -> Vec<String> {
    crate::modal::wrap_detail(text, w, |s| cx.text().shape(s, font, fs, Color::rgb(0)).width())
}

#[allow(clippy::too_many_arguments)]
fn button(scene: &mut Scene, cx: &mut Cx, m: &Metrics, r: Rect, label: &str, fill: Color, fg: Color, font: FontId) {
    if fill.a > 0.0 {
        scene.fill_rounded(r, m.px(8.0), fill);
    }
    let l = cx.text().shape(label, font, m.ui, fg);
    scene.draw_text_line(&l, Point::new((r.x + (r.w - l.width()) * 0.5).round(), r.y), r.h);
}

/// One deferred drawing step of the popover (its height is known only after the layout).
type PaintOp = Box<dyn FnOnce(&mut Scene, &mut Cx)>;

/// Paint the popover (on a top layer) and record its controls.
pub fn paint_popover(wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx) {
    if !wb.collab.ui.popover {
        return;
    }
    let m = wb.m;
    let th = wb.theme.clone();
    let w = m.px(420.0).min(wb.size.w - m.px(28.0));
    let x = wb.size.w - m.px(14.0) - w;
    let y = m.px(46.0);
    let pad = m.px(20.0);
    let inner = w - pad * 2.0;
    let mut hits: Vec<(&'static str, Rect)> = Vec::new();
    // Lay out first (the height depends on the content), then paint.
    let mut ops: Vec<PaintOp> = Vec::new();
    let mut cy = y + pad;
    let title_h = m.px(22.0);
    {
        let t = cx.text().shape("Collaboration session", UI_SEMIBOLD, m.px(16.0), th.text_strong);
        let (tx, ty) = (x + pad, cy);
        ops.push(Box::new(move |s, _| s.draw_text_line(&t, Point::new(tx, ty), title_h)));
        cy += title_h + m.px(4.0);
    }
    let hosting = wb.collab.host.as_ref();
    let line = if hosting.is_some() {
        "Anyone with this link can ask to join. You approve each person."
    } else {
        "Share this folder with people you trust. You approve each person who asks to join."
    };
    for l in wrap(cx, line, FontId::UI, m.ui, inner) {
        let sh = cx.text().shape(&l, FontId::UI, m.ui, th.desc_fg);
        let (tx, ty, lh) = (x + pad, cy, m.px(20.0));
        ops.push(Box::new(move |s, _| s.draw_text_line(&sh, Point::new(tx, ty), lh)));
        cy += m.px(20.0);
    }
    cy += m.px(16.0);
    match hosting {
        None => {
            let bh = m.px(34.0);
            let bw = (inner - m.px(8.0)) * 0.5;
            let a = Rect::new(x + pad, cy, bw, bh);
            let b = Rect::new(a.right() + m.px(8.0), cy, bw, bh);
            hits.push(("ferrum.collab.start", a));
            hits.push(("ferrum.collab.startReadOnly", b));
            let thc = th.clone();
            ops.push(Box::new(move |s, c| {
                button(s, c, &m, a, "Start session", thc.button_bg, thc.button_fg, UI_MEDIUM);
                button(s, c, &m, b, "Start read-only", thc.button_secondary_bg, thc.button_secondary_fg, FontId::UI);
            }));
            cy += bh + m.px(16.0);
            let l = cx.text().shape("Join a session…", FontId::UI, m.ui, th.link_fg);
            let r = Rect::new(x + pad, cy, l.width(), m.px(20.0));
            hits.push(("ferrum.collab.join", r));
            ops.push(Box::new(move |s, _| s.draw_text_line(&l, Point::new(r.x, r.y), r.h)));
            cy += m.px(20.0);
        }
        Some(h) => {
            // Invite row: the masked link, Copy link.
            let bh = m.px(36.0);
            let label = if wb.collab.ui.copied { "Copied" } else { "Copy link" };
            let bl = cx.text().shape(label, UI_MEDIUM, m.ui, th.button_fg);
            let bw = bl.width() + m.px(28.0);
            let field = Rect::new(x + pad, cy, inner - bw - m.px(8.0), bh);
            let copy = Rect::new(field.right() + m.px(8.0), cy, bw, bh);
            hits.push(("ferrum.collab.copyLink", copy));
            let masked = crate::view_kit::ellipsize(cx, &h.masked, FontId::MONO, m.px(12.0), field.w - m.px(20.0), th.editor_fg);
            let thc = th.clone();
            ops.push(Box::new(move |s, _| {
                s.rect(field, RectStyle { fill: thc.editor_bg, border_color: thc.popup_border, border_width: 1.0, radius: m.px(8.0) });
                s.draw_text_line(&masked, Point::new(field.x + m.px(10.0), field.y), field.h);
                s.fill_rounded(copy, m.px(8.0), thc.button_bg);
                s.draw_text_line(&bl, Point::new((copy.x + (copy.w - bl.width()) * 0.5).round(), copy.y), copy.h);
            }));
            cy += bh + m.px(16.0);
            // Reachable at.
            let small = m.px(12.0);
            let rh = m.px(18.0);
            if h.only_loopback {
                for l in wrap(cx, "No network address was found. Guests can only join through SSH.", FontId::UI, small, inner) {
                    let sh = cx.text().shape(&l, FontId::UI, small, th.state_warning);
                    let ty = cy;
                    ops.push(Box::new(move |s, _| s.draw_text_line(&sh, Point::new(x + pad, ty), rh)));
                    cy += rh;
                }
                let l = cx.text().shape("Invite through SSH", FontId::UI, small, th.link_fg);
                let r = Rect::new(x + pad, cy, l.width(), rh);
                hits.push(("ferrum.collab.copyLinkSsh", r));
                ops.push(Box::new(move |s, _| s.draw_text_line(&l, Point::new(r.x, r.y), r.h)));
                cy += rh;
            } else {
                let l = cx.text().shape("Reachable at", FontId::UI, small, th.desc_fg);
                let ty = cy;
                ops.push(Box::new(move |s, _| s.draw_text_line(&l, Point::new(x + pad, ty), rh)));
                cy += rh + m.px(6.0);
                for (class, addr) in h.addresses.iter().take(4) {
                    let a = cx.text().shape(class, FontId::UI, small, th.fg);
                    let b = cx.text().shape(addr, FontId::MONO, small, th.sidebar_fg);
                    let ty = cy;
                    ops.push(Box::new(move |s, _| {
                        s.draw_text_line(&a, Point::new(x + pad, ty), rh);
                        s.draw_text_line(&b, Point::new(x + pad + inner - b.width(), ty), rh);
                    }));
                    cy += rh + m.px(6.0);
                }
                cy -= m.px(6.0);
            }
            cy += m.px(16.0);
            // Divider, then "Guests can edit": on = a read-write session.
            let can_edit = !h.read_only;
            let div = Rect::new(x + pad, cy, inner, 1.0);
            let t1 = cx.text().shape("Guests can edit", FontId::UI, m.ui, th.text_strong);
            let t2 = cx.text().shape(".git, .env and keys stay hidden", FontId::UI, small, th.desc_fg);
            let sw = Rect::new(x + pad + inner - m.px(40.0), cy + m.px(12.0) + m.px(8.0), m.px(40.0), m.px(22.0));
            hits.push(("ferrum.collab.toggleGuestsCanEdit", sw));
            let thc = th.clone();
            let ty = cy + m.px(12.0);
            ops.push(Box::new(move |s, _| {
                s.fill_rect(div, thc.panel_divider);
                s.draw_text_line(&t1, Point::new(x + pad, ty), m.px(20.0));
                s.draw_text_line(&t2, Point::new(x + pad, ty + m.px(20.0)), m.px(18.0));
                // The switch.


                let k = m.px(16.0);
                if can_edit {
                    s.fill_rounded(sw, sw.h * 0.5, thc.switch_on_bg);
                    s.fill_rounded(Rect::new(sw.right() - m.px(3.0) - k, sw.y + (sw.h - k) * 0.5, k, k), k * 0.5, thc.switch_on_knob);
                } else {
                    s.rect(sw, RectStyle { fill: thc.switch_off_bg, border_color: thc.switch_off_border, border_width: 1.0, radius: sw.h * 0.5 });
                    s.fill_rounded(Rect::new(sw.x + m.px(3.0), sw.y + (sw.h - k) * 0.5, k, k), k * 0.5, thc.switch_off_knob);
                }
            }));
            cy += m.px(12.0) + m.px(38.0) + m.px(16.0);
            // End session.
            let end = Rect::new(x + pad, cy, inner, m.px(34.0));
            hits.push(("ferrum.collab.end", end));
            let thc = th.clone();
            ops.push(Box::new(move |s, c| button(s, c, &m, end, "End session", thc.surface_chip, thc.state_danger, FontId::UI)));
            cy += m.px(34.0);
        }
    }
    let rect = Rect::new(x, y, w, cy + pad - y);
    scene.push_layer();
    // Elevation 2: the ring-clipped square shadow.


    crate::view_kit::popup_box(scene, &th, &m, rect, m.px(14.0), th.surface_raised, th.popup_border, 2);
    for op in ops {
        op(scene, cx);
    }
    let focus = wb.collab.ui.popover_focus.min(hits.len().saturating_sub(1));
    if let Some((_, r)) = hits.get(focus) {
        crate::view_kit::focus_ring(scene, &th, &m, *r, m.px(8.0));
    }
    scene.pop_layer();
    wb.collab.ui.popover_rect = Some(rect);
    wb.collab.ui.popover_hits = hits;
}

/// Input while the popover is open: it holds keyboard focus (Tab, Enter, Escape) and
/// closes on a click outside (the click then goes where it was aimed). True: consumed.
pub fn popover_event(wb: &mut Workbench, ev: &Event, cx: &mut Cx) -> bool {
    if !wb.collab.ui.popover {
        return false;
    }
    match ev {
        Event::KeyDown { key, mods, .. } => {
            let n = wb.collab.ui.popover_hits.len().max(1);
            match key {
                Key::Escape => toggle_popover(wb, cx, false),
                Key::Tab => {
                    let f = wb.collab.ui.popover_focus;
                    wb.collab.ui.popover_focus = if mods.shift { (f + n - 1) % n } else { (f + 1) % n };
                    cx.request_redraw();
                }
                Key::Enter | Key::Space => {
                    let cmd = wb.collab.ui.popover_hits.get(wb.collab.ui.popover_focus).map(|h| h.0);
                    if let Some(c) = cmd {
                        activate(wb, cx, c);
                    }
                }
                _ => {}
            }
            true
        }
        Event::TextInput(_) => true,
        Event::MouseDown { pos, button: MouseButton::Left, .. } => {
            let Some(r) = wb.collab.ui.popover_rect else { return false };
            if !r.contains(*pos) {
                // The Share button toggles the popover itself.
                let on_share = wb.title_controls().iter().any(|(b, h)| *h == crate::workbench::Hit::TitleShare && b.contains(*pos));
                if !on_share {
                    toggle_popover(wb, cx, false);
                }
                return on_share;
            }
            let hit = wb.collab.ui.popover_hits.iter().find(|(_, b)| b.contains(*pos)).map(|h| h.0);
            if let Some(c) = hit {
                activate(wb, cx, c);
            }
            true
        }
        Event::MouseDown { pos, .. } | Event::MouseUp { pos, .. } => wb.collab.ui.popover_rect.is_some_and(|r| r.contains(*pos)),
        _ => false,
    }
}

fn activate(wb: &mut Workbench, cx: &mut Cx, cmd: &str) {
    let keep = matches!(cmd, "ferrum.collab.copyLink" | "ferrum.collab.toggleGuestsCanEdit" | "ferrum.collab.start" | "ferrum.collab.startReadOnly");
    if !keep {
        toggle_popover(wb, cx, false);
    }
    wb.run_command(cx, cmd, &Value::Null);
    cx.request_redraw();
}

// ---- join card ---------------------------------------------------------------


/// The join notification `key` is drawn as the join card


pub fn attach_join_card(wb: &mut Workbench, key: &str, p: &Pending) {
    let th = &wb.theme;
    let card = JoinCard {
        title: format!("{} wants to join", p.name),
        initials: initials(&p.name),
        color: color(th, p.color),
        from: format!("from {} · {}", p.peer.ip(), class_of(p.peer.ip())),
        code: code_text(p.code),
        code_label: format!("Security code — check it matches {}'s", p.name),
    };
    if let Some(t) = wb.toasts.list.iter_mut().chain(wb.toasts.hidden.iter_mut()).find(|t| t.key.as_deref() == Some(key)) {
        t.card = Some(Box::new(card));
    }
}

fn class_of(ip: std::net::IpAddr) -> &'static str {
    use ferrum_platform::net::AddrClass::*;
    match ferrum_platform::net::classify(ip) {
        Tailscale => "Tailscale",
        PrivateV4 => "Local network",
        Loopback => "This computer",
        GlobalV4 | GlobalV6 => "Internet",
        _ => "Network",
    }
}

// ---- participants panel ------------------------------------------------------


/// `ferrum.collab.showParticipants`: reveal and focus the Session view (host: the primary
/// side bar; guest: the secondary side bar, 260 wide).
pub fn show_participants(wb: &mut Workbench, cx: &mut Cx) {
    if wb.collab.host.is_none() && wb.collab.guest.is_none() {
        wb.notify(crate::notify::Level::Info, "Not in a collaboration session.");
        return;
    }
    sync_view(wb);
    if wb.collab.guest.is_some() {
        if let Some(i) = wb.aux.index_of(VIEW_ID) {
            wb.aux.active = i;
            wb.aux.visible = true;
            if wb.aux.size > 300.0 {
                wb.aux.size = 260.0;
            }
        }
    } else if let Some(i) = wb.sidebar.index_of(VIEW_ID) {
        wb.sidebar.active = i;
        wb.sidebar.visible = true;
    }
    cx.request_redraw();
}

/// The Session view exists exactly while the window is in a session.
pub fn sync_view(wb: &mut Workbench) {
    let in_session = wb.collab.host.is_some() || wb.collab.guest.as_ref().is_some_and(|g| matches!(g.phase, GuestPhase::Connected | GuestPhase::Disconnected));
    let guest = wb.collab.guest.is_some();
    let (has_side, has_aux) = (wb.sidebar.index_of(VIEW_ID).is_some(), wb.aux.index_of(VIEW_ID).is_some());
    if in_session && !guest && !has_side {
        wb.register_sidebar_view(Box::new(SessionView::default()));
    }
    if in_session && guest && !has_aux {
        wb.register_aux_view(Box::new(SessionView::default()));
    }
    if (!in_session || guest) && has_side {
        unregister(&mut wb.sidebar);
    }
    if (!in_session || !guest) && has_aux {
        unregister(&mut wb.aux);
    }
}

fn unregister(h: &mut crate::workbench::views::ViewHost<dyn crate::workbench::views::SidebarView>) {
    if let Some(i) = h.index_of(VIEW_ID) {
        h.ids.remove(i);
        h.views.remove(i);
        if h.active >= i && h.active > 0 {
            h.active -= 1;
        }
        if h.views.is_empty() {
            h.visible = false;
        }
    }
}

/// One row of the panel.
struct Row {
    id: u8,
    name: String,
    you: bool,
    agent: bool,
    color: u8,
    detail: String,
    following: bool,
    read_only: bool,
}

/// The rows: `host · chars.rs:31`, `can edit`, `read-only`, `agent · editing


/// buffer.rs`, "not in a shared file"; "· following" on the followed row.
fn rows(wb: &Workbench) -> Vec<Row> {
    let following = wb.collab.presence.follow.as_ref().map(|f| f.id);
    super::presence::participants(wb)
        .into_iter()
        .map(|p| {
            let role = match p.role {
                _ if p.agent => "agent",
                ferrum_remote::msg_types::RoleW::Host => "host",
                ferrum_remote::msg_types::RoleW::ReadOnly => "read-only",
                ferrum_remote::msg_types::RoleW::ReadWrite => "can edit",
            };
            let mut detail = if p.you {
                role.to_string()
            } else {
                let at = super::presence::location(wb, p.id);
                if p.agent && at != "not in a shared file" { format!("{role} · editing {}", at.split(':').next().unwrap_or(&at)) } else { format!("{role} · {at}") }
            };
            if following == Some(p.id) {
                detail.push_str(" · following");
            }
            Row { id: p.id, name: p.name, you: p.you, agent: p.agent, color: p.color, detail, following: following == Some(p.id), read_only: p.role == ferrum_remote::msg_types::RoleW::ReadOnly }
        })
        .collect()
}

#[derive(Default)]
pub struct SessionView {
    button: Rect,
    row_rects: Vec<Rect>,
    /// The rows' Follow / Stop buttons: (participant, rect).
    follow_rects: Vec<(u8, Rect)>,
    /// Per row: (participant, you, agent, read-only).
    row_ids: Vec<(u8, bool, bool, bool)>,
}

impl crate::workbench::views::SidebarView for SessionView {
    fn id(&self) -> &'static str {
        VIEW_ID
    }

    fn title(&self) -> String {
        "Session".into()
    }

    fn icon(&self) -> Icon {
        Icon::LiveShare
    }

    fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, _focused: bool) {
        let m = wb.m;
        let th = wb.theme.clone();
        let pad = m.px(14.0);
        let mut y = rect.y + m.px(6.0);
        // Guests (the secondary side bar has no title row): "Session" and, at the right,
        // the connection pill ("Connected", "Disconnected").
        if let Some(g) = &wb.collab.guest {
            let (text, bg, fg) = match g.phase {
                GuestPhase::Connected => ("Connected", th.tag_success_bg, th.state_success),
                GuestPhase::Disconnected => ("Disconnected", th.tag_warning_bg, th.state_warning),
                _ => ("Reconnecting…", th.tag_warning_bg, th.state_warning),
            };
            let row = m.px(24.0);
            let t = cx.text().shape("Session", UI_SEMIBOLD, m.ui, th.text_strong);
            scene.draw_text_line(&t, Point::new(rect.x + pad, y), row);
            let l = cx.text().shape(text, UI_MEDIUM, m.px(11.0), fg);
            let pw = l.width() + m.px(16.0);
            let pr = Rect::new(rect.right() - pad - pw, y + (row - m.px(20.0)) * 0.5, pw, m.px(20.0));
            scene.fill_rounded(pr, m.px(10.0), bg);
            scene.draw_text_line(&l, Point::new(pr.x + m.px(8.0), pr.y), pr.h);
            y += row + m.px(12.0);
        }
        self.row_rects.clear();
        self.follow_rects.clear();
        self.row_ids.clear();
        for r in rows(wb) {
            let rr = Rect::new(rect.x + pad, y, rect.w - pad * 2.0, m.px(34.0));
            let pc = color(&th, r.color);
            if r.following {
                // The followed row: its colour at 12 % over the panel.

                scene.fill_rounded(Rect::new(rr.x - m.px(6.0), rr.y - m.px(6.0), rr.w + m.px(12.0), rr.h + m.px(12.0)), m.px(8.0), pc.with_alpha(0.12).over(th.sidebar_bg));
            }
            let a = Rect::new(rr.x, rr.y + (rr.h - m.px(26.0)) * 0.5, m.px(26.0), m.px(26.0));
            let text = if r.agent { "\u{2726}".to_string() } else { initials(&r.name) };
            avatar(scene, cx, a, pc, &text, m.px(11.0));
            let tx = a.right() + m.px(10.0);
            // Follow / Stop at the right (not on the local user's row).
            let mut right = rr.right();
            if !r.you {
                let label = if r.following { "Stop" } else { "Follow" };
                let l = cx.text().shape(label, FontId::UI, m.px(12.0), th.desc_fg);
                let b = Rect::new(rr.right() - l.width() - m.px(8.0), rr.y + (rr.h - m.px(22.0)) * 0.5, l.width() + m.px(8.0), m.px(22.0));
                scene.draw_text_line(&l, Point::new(b.x + m.px(4.0), b.y), b.h);
                self.follow_rects.push((r.id, b));
                right = b.x - m.px(6.0);
            }
            let name = if r.you { format!("{} (you)", r.name) } else { r.name.clone() };
            let n = crate::view_kit::ellipsize(cx, &name, FontId::UI, m.ui, (right - tx).max(0.0), th.fg);
            scene.draw_text_line(&n, Point::new(tx, rr.y), m.px(18.0));
            let d = crate::view_kit::ellipsize(cx, &r.detail, FontId::UI, m.px(11.0), (right - tx).max(0.0), th.text_subtle);
            scene.draw_text_line(&d, Point::new(tx, rr.y + m.px(18.0)), m.px(14.0));
            self.row_rects.push(rr);
            self.row_ids.push((r.id, r.you, r.agent, r.read_only));
            y += rr.h + m.px(12.0);
        }
        // Leave (guest) / End (host) at the bottom.
        let label = if wb.collab.host.is_some() { "End session" } else { "Leave session" };
        let b = Rect::new(rect.x + pad, (rect.bottom() - pad - m.px(32.0)).max(y), rect.w - pad * 2.0, m.px(32.0));
        scene.fill_rounded(b, m.px(8.0), th.surface_chip);
        let l = cx.text().shape(label, FontId::UI, m.ui, th.state_danger);
        scene.draw_text_line(&l, Point::new((b.x + (b.w - l.width()) * 0.5).round(), b.y), b.h);
        self.button = b;
    }

    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, _rect: Rect) -> bool {
        if let Event::MouseDown { pos, button: MouseButton::Left, .. } = ev
            && let Some((id, _)) = self.follow_rects.iter().find(|(_, r)| r.contains(*pos)).copied()
        {
            if wb.collab.presence.follow.as_ref().is_some_and(|f| f.id == id) {
                super::follow::stop(wb);
                cx.request_redraw();
            } else {
                super::follow::start(wb, cx, id, false);
            }
            return true;
        }
        // The Session Details view: a click on another participant's row follows

        // them (Live Share's view); the host's right click offers the role and Remove
        // (the row menu).


        if let Event::MouseDown { pos, button, .. } = ev
            && let Some(i) = self.row_rects.iter().position(|r| r.contains(*pos))
            && let Some(&(id, you, agent, read_only)) = self.row_ids.get(i)
            && !you
        {
            match button {
                MouseButton::Left => {
                    if wb.collab.presence.follow.as_ref().is_none_or(|f| f.id != id) {
                        super::follow::start(wb, cx, id, false);
                    }
                    cx.request_redraw();
                    return true;
                }
                MouseButton::Right if wb.collab.host.is_some() && !agent => {
                    let a = serde_json::json!({ "participant": id });
                    let role = if read_only { MenuEntry::with_args("Make Read-Write", "ferrum.collab.makeReadWrite", a.clone()) } else { MenuEntry::with_args("Make Read-Only", "ferrum.collab.makeReadOnly", a.clone()) };
                    let entries = vec![MenuEntry::with_args("Follow", "ferrum.collab.follow", a.clone()), MenuEntry::Separator, role, MenuEntry::with_args("Remove", "ferrum.collab.remove", a)];
                    wb.open_context_menu(*pos, entries);
                    cx.request_redraw();
                    return true;
                }
                _ => {}
            }
        }
        if let Event::MouseDown { pos, button: MouseButton::Left, .. } = ev
            && self.button.contains(*pos)
        {
            let cmd = if wb.collab.host.is_some() { "ferrum.collab.end" } else { "ferrum.collab.leave" };
            wb.run_command(cx, cmd, &Value::Null);
            return true;
        }
        false
    }

    fn dump_state(&self) -> Value {
        serde_json::json!({ "rows": self.row_rects.len(), "rowRects": self.row_rects.iter().zip(&self.row_ids).map(|(r, (id, ..))| serde_json::json!({"id": id, "rect": crate::script::rect_json(*r)})).collect::<Vec<_>>(), "button": crate::script::rect_json(self.button), "follow": self.follow_rects.iter().map(|(id, r)| serde_json::json!({"id": id, "rect": crate::script::rect_json(*r)})).collect::<Vec<_>>() })
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

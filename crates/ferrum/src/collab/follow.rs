//! Following a participant.
//!
//! The follower's group (the active group when following started, or, for **Follow to
//! the Side**, a group opened at the right) shows the followed participant's file as a
//! preview tab, scrolled so that the participant's top line is the top line. Like the
//! agent's side follow (`agent/follow.rs`) it touches only that group: never
//! `wb.active_group`, `wb.focus`, or another group's views. Following stops on a key that
//! edits or moves the caret in that group, a click or a scroll in it, `stopFollowing`, or
//! the participant leaving; switching to another group does not stop a side follow. While
//! following, the group shows the follow bar and an outline in the participant's colour,
//! and the status bar `Following <name>`. Following is local state: nothing is sent,
//! except by Focus Participants.

use super::presence::{self, in_session, participants};
use crate::docs::DocId;
use crate::editor::{EditorView, ViewId};
use crate::notify::{Level, ToastAction};
use crate::tabs::{EditorGroup, Tab};
use crate::workbench::Workbench;
use ferrum_gfx::{Color, Cx, Event, FontId, Point, Rect, Scene};
use ferrum_collab::gateway::CollabChannel;
use ferrum_remote::{Msg, RemotePath, msg_types as msg};
use serde_json::{Value, json};

pub const TOAST_FOLLOWING: &str = "collab.following";
pub const TOAST_FOCUS: &str = "collab.focus";

pub struct Following {
    pub id: u8,
    pub side: bool,
    /// The group that follows.
    pub group: usize,
    /// Views this follow created (they identify the side group).
    pub views: Vec<ViewId>,
    /// The participant is in a file this window may not open (or in none).
    pub not_shared: bool,
    /// The file and top line last shown.
    applied: Option<(RemotePath, u32)>,
    /// The bar's "Stop following" button as last painted.
    pub stop_rect: Option<Rect>,
}

/// Start following `id` (`side`: in a group beside). Replaces another follow.
pub fn start(wb: &mut Workbench, cx: &mut Cx, id: u8, side: bool) {
    if !in_session(wb) || presence::you(wb) == Some(id) || presence::part(wb, id).is_none() {
        return;
    }
    let old_views = wb.collab.presence.follow.take().map(|f| f.views).unwrap_or_default();
    let group = if side {
        match side_group(wb, &old_views) {
            Some(g) => g,
            None => {
                wb.notify(Level::Info, "There is no room for another editor group to follow in.");
                return;
            }
        }
    } else {
        wb.active_group
    };
    wb.collab.presence.follow = Some(Following { id, side, group, views: if side { old_views } else { Vec::new() }, not_shared: false, applied: None, stop_rect: None });
    apply(wb, cx);
    update_status(wb);
    cx.request_redraw();
}

/// Stop following (nothing to say: the bar and the status item go).
pub fn stop(wb: &mut Workbench) {
    if wb.collab.presence.follow.take().is_some() {
        wb.status.remove("status.collab.follow");
        wb.toasts.dismiss_key(TOAST_FOLLOWING);
    }
}

/// A side group: the one showing views of a previous side follow, else a new group at the
/// right (at most three groups).
fn side_group(wb: &mut Workbench, views: &[ViewId]) -> Option<usize> {
    if let Some(g) = (0..wb.groups.len()).find(|&g| !views.is_empty() && wb.groups[g].tabs.iter().any(|t| views.contains(&t.id()))) {
        return Some(g);
    }
    if wb.groups.len() >= 3 {
        return None;
    }
    wb.groups.push(EditorGroup::new());
    wb.group_weights.push(1.0);
    Some(wb.groups.len() - 1)
}

/// The followed participant's presence changed.
pub fn presence_changed(wb: &mut Workbench, cx: &mut Cx, from: u8) {
    if wb.collab.presence.follow.as_ref().is_some_and(|f| f.id == from) {
        apply(wb, cx);
        update_status(wb);
    }
}

/// Show the followed participant's file and top line in the following group.
fn apply(wb: &mut Workbench, _cx: &mut Cx) {
    let Some(f) = wb.collab.presence.follow.as_ref() else { return };
    let id = f.id;
    let Some(r) = wb.collab.presence.remote.get(&id) else { return };
    let top = r.wire.top_line;
    let Some(path) = r.wire.path.clone() else {
        if let Some(f) = wb.collab.presence.follow.as_mut() {
            f.not_shared = true;
        }
        return;
    };
    // Re-scroll only when the participant's file or top line changed (its caret moving
    // alone does not move the follower's view).
    let group_ok = |wb: &Workbench, f: &Following| f.group < wb.groups.len() && (!f.side || wb.groups[f.group].tabs.iter().any(|t| f.views.contains(&t.id())));
    if f.applied.as_ref() == Some(&(path.clone(), top)) && group_ok(wb, f) {
        return;
    }
    let doc = match wb.collab.host.as_ref() {
        Some(h) => match h.host_path(&path) {
            Some(crate::host::HostPath::Local(real)) => Some(wb.docs.by_path(&real).unwrap_or_else(|| wb.docs.open(&real))),
            Some(crate::host::HostPath::Remote(r)) => Some(wb.docs.open_remote(&r)),
            None => None,
        },
        None => Some(wb.docs.open_remote(&path)),
    };
    let Some(doc) = doc else {
        if let Some(f) = wb.collab.presence.follow.as_mut() {
            f.not_shared = true;
        }
        return;
    };
    let side = f.side;
    let gi = if side {
        // The side group: the one showing this follow's views, else the one opened for it
        // (still empty), else a new one.
        let views = f.views.clone();
        let opened = (views.is_empty() && f.group < wb.groups.len() && wb.groups[f.group].tabs.is_empty()).then_some(f.group);
        match opened.or_else(|| side_group(wb, &views)) {
            Some(g) => g,
            None => return stop(wb),
        }
    } else if f.group < wb.groups.len() {
        f.group
    } else {
        return stop(wb);
    };
    let idx = show(wb, gi, doc);
    scroll_to(wb, gi, idx, doc, top);
    if let Some(f) = wb.collab.presence.follow.as_mut() {
        f.group = gi;
        f.not_shared = false;
        f.applied = Some((path, top));
    }
}

/// Show `doc` in group `gi` as a preview tab (activating it when the group has it).
fn show(wb: &mut Workbench, gi: usize, doc: DocId) -> usize {
    if let Some(i) = wb.groups[gi].index_of_doc(doc) {
        wb.groups[gi].activate(i);
        return i;
    }
    let vid = wb.alloc_view_id();
    let view = EditorView::new(vid, doc);
    if let Some(d) = wb.docs.get_mut(doc) {
        d.views += 1;
    }
    if let Some(f) = wb.collab.presence.follow.as_mut() {
        f.views.push(vid);
        if f.views.len() > 64 {
            f.views.drain(..32);
        }
    }
    let docs = &wb.docs;
    let replaceable = |tb: &Tab| tb.preview && !tb.doc().and_then(|d| docs.get(d)).is_some_and(|d| d.is_dirty() && d.views <= 1);
    let (i, replaced) = wb.groups[gi].add(Tab::new(view, true), replaceable);
    if let Some(old) = replaced.and_then(Tab::into_view) {
        wb.release_view(old);
    }
    i
}

fn scroll_to(wb: &mut Workbench, gi: usize, idx: usize, doc: DocId, top: u32) {
    let m = wb.m;
    let Some(tab) = wb.groups[gi].tabs.get_mut(idx) else { return };
    let Some(v) = tab.view_mut() else { return };
    match wb.docs.get(doc).filter(|d| d.is_ready()) {
        Some(d) => {
            let lh = v.line_h(&m);
            let line = top.min(d.buffer.max_row());
            let row = if v.dm.is_identity() { line as u64 } else { v.dm.row_of_line(line) };
            let mut px = (row as f64 * lh as f64) as f32;
            if v.geo.text.h > 0.0 {
                px = px.min(v.max_scroll_y(d, &m));
            }
            v.scroll.jump(px.max(0.0));
            v.scroll_on_load = None;
        }
        None => v.scroll_on_load = Some(top as f32 * m.editor_line_h),
    }
}

/// The group that follows, while following.
pub fn group(wb: &Workbench) -> Option<usize> {
    wb.collab.presence.follow.as_ref().map(|f| f.group).filter(|g| *g < wb.groups.len())
}

/// What a key may change in the following group, taken before the key is handled.
pub type Snapshot = Option<(usize, ViewId, Vec<(usize, usize)>, u64)>;

pub fn input_snapshot(wb: &Workbench, ev: &Event) -> Snapshot {
    if !matches!(ev, Event::KeyDown { .. } | Event::TextInput(_)) {
        return None;
    }
    let gi = group(wb)?;
    let v = wb.groups[gi].active_view()?;
    let ver = wb.docs.get(v.doc).map_or(0, |d| d.buffer.version());
    Some((gi, v.id, v.sels.iter().map(|s| (s.anchor, s.head)).collect(), ver))
}

/// After a key: it edited or moved the caret in the following group, so following stops.
pub fn after_input(wb: &mut Workbench, snap: Snapshot, cx: &mut Cx) {
    let Some((gi, vid, sels, ver)) = snap else { return };
    let now = wb.groups.get(gi).and_then(|g| g.active_view()).map(|v| (v.id, v.sels.iter().map(|s| (s.anchor, s.head)).collect::<Vec<_>>(), wb.docs.get(v.doc).map_or(0, |d| d.buffer.version())));
    if now != Some((vid, sels, ver)) && wb.collab.presence.follow.is_some() {
        stop(wb);
        cx.request_redraw();
    }
}

/// A press in group `gi`: the follow bar's "Stop following" (consumed), the rest of the
/// bar (consumed), or a click in the followed group (following stops; the click goes on).
pub fn group_press(wb: &mut Workbench, gi: usize, pos: Point, cx: &mut Cx) -> bool {
    if group(wb) != Some(gi) {
        return false;
    }
    let bar = bar_rect(wb, gi);
    stop(wb);
    cx.request_redraw();
    bar.is_some_and(|b| b.contains(pos))
}

/// A scroll in group `gi` stops following there.
pub fn user_scrolled(wb: &mut Workbench, gi: usize, cx: &mut Cx) {
    if group(wb) == Some(gi) {
        stop(wb);
        cx.request_redraw();
    }
}

/// The follow bar's height in group `gi` (34; the tab strip and the body move


/// down by it).
pub fn bar_height(wb: &Workbench, gi: usize) -> f32 {
    if group(wb) == Some(gi) { wb.m.px(34.0) } else { 0.0 }
}

fn bar_rect(wb: &Workbench, gi: usize) -> Option<Rect> {
    let h = bar_height(wb, gi);
    (h > 0.0).then(|| {
        let r = wb.groups[gi].rect;
        Rect::new(r.x, r.y, r.w, h)
    })
}

/// The followed participant's name and colour.
fn followed(wb: &Workbench) -> Option<(String, Color, bool)> {
    let f = wb.collab.presence.follow.as_ref()?;
    let p = presence::part(wb, f.id)?;
    Some((p.name, super::ui::color(&wb.theme, p.color), f.not_shared))
}

/// The follow bar above the tab strip: P's colour at 14 % over the editor, an

/// 8 px dot, "Following <P> — your view moves with theirs", and "Stop following".
pub fn paint_bar(wb: &mut Workbench, gi: usize, scene: &mut Scene, cx: &mut Cx) {
    let Some(bar) = bar_rect(wb, gi) else { return };
    let Some((name, c, not_shared)) = followed(wb) else { return };
    let m = wb.m;
    let th = &wb.theme;
    scene.push_clip(bar);
    scene.fill_rect(bar, c.with_alpha(0.14).over(th.editor_bg));
    let text_c = c.lerp(Color::rgb(0xffffff), 0.45);
    let d = m.px(8.0);
    let dx = bar.x + m.px(14.0);
    scene.fill_rounded(Rect::new(dx, bar.y + ((bar.h - d) * 0.5).round(), d, d), d * 0.5, c);
    let stop_l = cx.text().shape("Stop following", FontId::UI, m.px(12.0), text_c);
    let stop = Rect::new(bar.right() - m.px(14.0) - stop_l.width() - m.px(12.0), bar.y + m.px(5.0), stop_l.width() + m.px(12.0), bar.h - m.px(10.0));
    let text = if not_shared { format!("Following {name} — in a file that is not shared") } else { format!("Following {name} — your view moves with theirs") };
    let tx = dx + d + m.px(10.0);
    let l = crate::view_kit::ellipsize(cx, &text, FontId::UI, m.px(12.0), (stop.x - tx - m.px(8.0)).max(0.0), text_c);
    scene.draw_text_line(&l, Point::new(tx, bar.y), bar.h);
    scene.draw_text_line(&stop_l, Point::new(stop.x + m.px(6.0), stop.y), stop.h);
    scene.pop_clip();
    if let Some(f) = wb.collab.presence.follow.as_mut() {
        f.stop_rect = Some(stop);
    }
}

/// The 2 px outline in P's colour inside the following group's panel.
pub fn paint_outline(wb: &Workbench, scene: &mut Scene) {
    let Some(gi) = group(wb) else { return };
    let Some((_, c, _)) = followed(wb) else { return };
    let r = wb.groups[gi].rect;
    let t = wb.m.px(2.0);
    let rad = wb.m.px(crate::workbench::paint::PANEL_RADIUS);
    scene.fill_rect(Rect::new(r.x + rad, r.y, r.w - rad * 2.0, t), c);
    scene.fill_rect(Rect::new(r.x + rad, r.bottom() - t, r.w - rad * 2.0, t), c);
    scene.fill_rect(Rect::new(r.x, r.y + rad, t, r.h - rad * 2.0), c);
    scene.fill_rect(Rect::new(r.right() - t, r.y + rad, t, r.h - rad * 2.0), c);
    for (cx0, cy0) in [(r.x, r.y), (r.right() - rad * 2.0, r.y), (r.x, r.bottom() - rad * 2.0), (r.right() - rad * 2.0, r.bottom() - rad * 2.0)] {
        let corner = Rect::new(cx0, cy0, rad * 2.0, rad * 2.0);
        let quarter = Rect::new(if cx0 == r.x { r.x } else { r.right() - rad }, if cy0 == r.y { r.y } else { r.bottom() - rad }, rad, rad);
        scene.push_clip(quarter);
        scene.border(corner, t, rad, c);
        scene.pop_clip();
    }
}

/// `status.collab.follow`: `Following <name>` while following; a click stops.
pub fn update_status(wb: &mut Workbench) {
    use crate::statusbar::StatusItem;
    match followed(wb) {
        Some((name, _, not_shared)) => {
            let text = if not_shared { format!("Following {name} (in a file that is not shared)") } else { format!("Following {name}") };
            if wb.status.items().iter().any(|i| i.id == "status.collab.follow" && i.text == text) {
                return;
            }
            wb.status.set(StatusItem::new("status.collab.follow", text).left(i32::MAX - 3).command("ferrum.collab.stopFollowing").tooltip("Stop following"));
        }
        None => wb.status.remove("status.collab.follow"),
    }
}

/// A guest joined: it follows the host (Live Share's default).
pub fn follow_host_on_join(wb: &mut Workbench, cx: &mut Cx) {
    let Some(host) = participants(wb).into_iter().find(|p| p.id == 0) else { return };
    start(wb, cx, 0, false);
    let text = format!("You are following {}. Type or click to stop.", host.name);
    wb.toasts.push_keyed(TOAST_FOLLOWING, Level::Info, &text, Vec::new(), false);
}

/// `ferrum.collab.focus`: every other participant is asked to follow this one.
pub fn request_focus(wb: &mut Workbench) {
    if let Some(h) = wb.collab.host.as_ref() {
        for g in h.guests.values() {
            g.send(CollabChannel::Session, Msg::FocusRequested(msg::FocusRequested { from: 0 }));
        }
        wb.notify(Level::Info, "The participants were asked to follow you.");
    } else if let Some(s) = wb.collab.guest.as_ref().and_then(|g| g.session_channel()) {
        s.send(Msg::FocusRequest(msg::FocusRequest {}));
        wb.notify(Level::Info, "The participants were asked to follow you.");
    }
}

/// Host: guest `from` asked everyone to follow it: the other guests are told, the host
/// follows.
pub fn focus_requested_by_guest(wb: &mut Workbench, cx: &mut Cx, from: u8) {
    if let Some(h) = wb.collab.host.as_ref() {
        for g in h.guests.values().filter(|g| g.id != from) {
            g.send(CollabChannel::Session, Msg::FocusRequested(msg::FocusRequested { from }));
        }
    }
    focus_requested(wb, cx, from);
}

/// "<name> requested you to follow them.": following starts; the one button stops it.
pub fn focus_requested(wb: &mut Workbench, cx: &mut Cx, from: u8) {
    let Some(p) = presence::part(wb, from) else { return };
    if p.you {
        return;
    }
    start(wb, cx, from, false);
    let text = format!("{} requested you to follow them.", p.name);
    wb.toasts.push_keyed(TOAST_FOCUS, Level::Info, &text, vec![ToastAction::new("Stop Following", "ferrum.collab.stopFollowing", Value::Null)], false);
}

/// `/collab/presence/follow`.
pub fn dump(wb: &Workbench) -> Value {
    let Some(f) = wb.collab.presence.follow.as_ref() else { return Value::Null };
    let name = presence::part(wb, f.id).map(|p| p.name);
    // In sync: the group shows the participant's file at its top line (or as far as the
    // follower's viewport can scroll).
    let in_sync = (|| {
        let r = wb.collab.presence.remote.get(&f.id)?;
        let path = r.wire.path.as_ref()?;
        let v = wb.groups.get(f.group)?.active_view()?;
        let d = wb.docs.get(v.doc).filter(|d| d.is_ready())?;
        if presence::virtual_path(wb, v.doc).as_ref() != Some(path) {
            return Some(false);
        }
        let (top, _) = presence::view_top(v, d, &wb.m);
        let at_max = v.geo.text.h > 0.0 && (v.scroll.target() - v.max_scroll_y(d, &wb.m)).abs() < 1.0 && top < r.wire.top_line;
        Some(top == r.wire.top_line.min(d.buffer.max_row()) || at_max)
    })()
    .unwrap_or(false);
    json!({ "id": f.id, "name": name, "side": f.side, "group": f.group, "notShared": f.not_shared, "inSync": in_sync })
}

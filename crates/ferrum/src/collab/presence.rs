//! Presence.
//!
//! * **Publishing.** At the end of every UI turn the participant's own presence (the
//!   active editor's file, up to 64 selections in chars, the viewport) is computed and
//!   handed to `ferrum_collab::presence::Publisher`, which sends it only when it changed
//!   (at most once per turn; never while nothing changes). A blurred window publishes no
//!   selections. A guest sends `PresenceMine` on the documents channel after the turn's
//!   ops; the host publishes its own presence (and the running agent's, participant
//!   [`AGENT_ID`]) through `ferrum_collab::presence::Relay`, which also relays guests'
//!   presence, after the turn's document relays.
//! * **Receiving.** A presence is turned into byte positions of the local document once
//!   (the guest receives it after the edits that preceded it: `StoreEvent::CollabPresence`
//!   is queued after them), then moved by every edit of that document ([`edited`]); a
//!   resynchronised document drops them until the host sends them again. The re-publish
//!   rule of 8.1 (after integrating a remote batch that changed a document in which it has
//!   a selection, a participant publishes again) makes the carets exact at quiescence.
//! * **Rendering** ([`carets`], [`refresh_tab_dots`]): carets, selections, name flags and
//!   overview marks in the editor (`editor::paint`), dots on tabs (`tabs.rs`). The name flag
//!   shows for 2 s after its caret moved: one one-shot timer per window ([`TIMER_FLAG`]),
//!   armed only when a received presence moved a caret, never while idle.
//!
//! Following is [`super::follow`].

use super::follow;
use crate::docs::DocId;
use crate::workbench::Workbench;
use ferrum_collab::presence::{CharEdit, FLAG_NAME_CHARS, MAX_SELECTIONS, NAME_CHARS, Publisher, Relay, map_pos, nowhere, sanitize_name};
use ferrum_gfx::{Color, Cx, Point};
use ferrum_collab::gateway::CollabChannel;
use ferrum_remote::{RemotePath, msg_types as msg};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// The name-flag one-shot timer (the one timer of the feature).


pub const TIMER_FLAG: u64 = crate::workbench::TIMER_USER_BASE + 0xC0F1;
/// How long a name flag shows after its caret moved.
pub const FLAG_FOR: Duration = Duration::from_secs(2);
/// The participant id of the host's running agent (never a guest's: the listener assigns
/// guests ids from 1 up to the participant limit).
pub const AGENT_ID: u8 = 0xF0;
/// Agents take participant colour 4 (Brass) when it is free.

pub const AGENT_COLOR: u8 = 3;

#[derive(Default)]
pub struct State {
    pub publisher: Publisher,
    /// Host only: what goes to which guest.
    pub relay: Relay,
    /// The other participants' presence as this window holds it.
    pub remote: BTreeMap<u8, Remote>,
    /// Name flags shown until then (a caret moved).
    pub flags: BTreeMap<u8, Instant>,
    /// When [`TIMER_FLAG`] fires (`None`: not armed).
    flag_deadline: Option<Instant>,
    /// The pointer is on this participant's caret (its flag shows).
    pub hover: Option<u8>,
    pub follow: Option<follow::Following>,
    /// This participant's presence as last computed.
    pub mine: Option<msg::PresenceW>,
    pub sent: u64,
    pub received: u64,
    /// Host: the agent's presence last published.
    agent_sent: Option<msg::PresenceW>,
}

/// Another participant's presence.
pub struct Remote {
    /// As received (chars in the sender's text).
    pub wire: msg::PresenceW,
    /// The local document it is about (when this window has it).
    pub doc: Option<DocId>,
    /// `(anchor, head)` in bytes of `doc`, moved by its edits.
    pub sels: Vec<(usize, usize)>,
}

/// One participant as the UI shows it.
#[derive(Clone, Debug)]
pub struct Part {
    pub id: u8,
    pub name: String,
    pub color: u8,
    pub agent: bool,
    pub you: bool,
    pub owner: Option<u8>,
    pub role: msg::RoleW,
}

/// The host's running agent as a participant.

#[derive(Clone, Debug)]
pub struct AgentPart {
    pub name: String,
    pub color: u8,
}

/// The window is in a live session (hosting, or a connected guest).
pub fn in_session(wb: &Workbench) -> bool {
    wb.collab.host.is_some() || wb.collab.guest.as_ref().is_some_and(|g| g.phase == super::guest::Phase::Connected)
}

/// This window's participant id.
pub fn you(wb: &Workbench) -> Option<u8> {
    if wb.collab.host.is_some() {
        return Some(0);
    }
    wb.collab.guest.as_ref().map(|g| g.you)
}

/// Every participant, the local one included (the host first).
pub fn participants(wb: &Workbench) -> Vec<Part> {
    if let Some(h) = &wb.collab.host {
        let mut v = vec![Part { id: 0, name: h.host_name.clone(), color: 0, agent: false, you: true, owner: None, role: msg::RoleW::Host }];
        for g in h.guests.values() {
            v.push(Part { id: g.id, name: g.name.clone(), color: g.color, agent: false, you: false, owner: None, role: if g.read_only { msg::RoleW::ReadOnly } else { msg::RoleW::ReadWrite } });
        }
        if let Some(a) = &h.agent {
            v.push(Part { id: AGENT_ID, name: a.name.clone(), color: a.color, agent: true, you: false, owner: Some(0), role: msg::RoleW::ReadWrite });
        }
        return v;
    }
    if let Some(g) = &wb.collab.guest {
        return g
            .participants
            .iter()
            .map(|p| Part { id: p.id, name: sanitize_name(&p.name, NAME_CHARS), color: p.color, agent: p.agent, you: p.id == g.you, owner: p.owner, role: p.role })
            .collect();
    }
    Vec::new()
}

pub fn part(wb: &Workbench, id: u8) -> Option<Part> {
    participants(wb).into_iter().find(|p| p.id == id)
}

/// The top line (0-based) of view `v` and how many lines it shows.
pub fn view_top(v: &crate::editor::EditorView, d: &crate::docs::Document, m: &crate::workbench::Metrics) -> (u32, u32) {
    let lh = v.line_h(m).max(1.0);
    let row = (v.scroll.target().max(0.0) / lh).floor() as u64;
    let n = d.buffer.len_lines().max(1) as u32;
    let line = if v.dm.is_identity() { (row.min(n as u64 - 1)) as u32 } else { v.dm.line_at_row(row, n).0 };
    (line, v.page_rows(m))
}

/// The virtual path of a document of this window, when the other participants may open
/// it (host: inside the shared folder and not excluded; guest: a session document).
pub fn virtual_path(wb: &Workbench, doc: DocId) -> Option<RemotePath> {
    if let Some(h) = &wb.collab.host {
        return h.virtual_of(&wb.docs.get(doc)?.host_path()?);
    }
    wb.docs.collab.as_ref()?.path_of(doc)
}

/// The host's id of a document of this window (once shared).
pub fn wire_of(wb: &Workbench, doc: DocId) -> Option<u32> {
    if let Some(h) = &wb.collab.host {
        return h.docs.iter().find(|s| s.doc == doc).map(|s| s.wire);
    }
    wb.docs.collab.as_ref()?.wire_of(doc)
}

fn doc_of_wire(wb: &Workbench, wire: u32) -> Option<DocId> {
    if let Some(h) = &wb.collab.host {
        return h.docs.iter().find(|s| s.wire == wire).map(|s| s.doc);
    }
    wb.docs.collab.as_ref()?.doc_of_wire(wire)
}

/// This participant's presence now.
fn own(wb: &Workbench) -> msg::PresenceW {
    let Some(v) = wb.groups.get(wb.active_group).and_then(|g| g.active_view()) else { return nowhere() };
    let Some(d) = wb.docs.get(v.doc).filter(|d| d.is_ready()) else { return nowhere() };
    let Some(path) = virtual_path(wb, v.doc) else { return nowhere() };
    let r = d.buffer.rope();
    let len = r.len_bytes();
    let sels = if wb.window_focused {
        v.sels.iter().take(MAX_SELECTIONS).map(|s| (r.byte_to_char(s.anchor.min(len)) as u64, r.byte_to_char(s.head.min(len)) as u64)).collect()
    } else {
        Vec::new()
    };
    let (top_line, lines) = view_top(v, d, &wb.m);
    msg::PresenceW { doc: wire_of(wb, v.doc), path: Some(path), sels, top_line, lines }
}

/// Where the host's agent is (its smoothed follow target), as a presence.
fn agent_presence(wb: &Workbench) -> msg::PresenceW {
    let Some(h) = &wb.collab.host else { return nowhere() };
    let Some(t) = wb.agent.follow.shown.as_ref() else { return nowhere() };
    let Some(path) = h.virtual_path(&t.path) else { return nowhere() };
    let line = t.lines.as_ref().map_or(0, |l| l.start);
    let doc = wb.docs.by_path(&t.path);
    let mut p = msg::PresenceW { doc: doc.and_then(|d| wire_of(wb, d)), path: Some(path), sels: Vec::new(), top_line: line.saturating_sub(3), lines: 0 };
    if let Some(d) = doc.and_then(|d| wb.docs.get(d)).filter(|d| d.is_ready()) {
        let b = &d.buffer;
        let off = b.line_start(line.min(b.max_row()));
        let c = b.rope().byte_to_char(off) as u64;
        p.sels.push((c, c));
    }
    p
}

/// Host: the running agent joins the roster while an agent session exists (from its first
/// running turn until the session ends).
fn update_agent(wb: &mut Workbench) {
    let running = wb.agent.any_running();
    let alive = wb.agent.current().is_some();
    let name = wb.agent.display_name(&wb.agent.selected);
    let Some(h) = wb.collab.host.as_mut() else { return };
    match &h.agent {
        None if running => {
            let color = if h.color_free(AGENT_COLOR) { AGENT_COLOR } else { h.free_color() };
            log::info!("collab: the agent {name} joins the roster");
            h.agent = Some(AgentPart { name: sanitize_name(&name, NAME_CHARS), color });
            h.broadcast_roster();
            super::update_status(wb);
        }
        Some(_) if !alive => {
            h.agent = None;
            h.broadcast_roster();
            wb.collab.presence.agent_sent = None;
            forget(wb, AGENT_ID);
            super::update_status(wb);
        }
        _ => {}
    }
}

/// The end of a UI turn (after the documents sent this turn's ops): publish what changed,
/// relay, then the local presence UI (tab dots, the flag timer, following).
pub fn end_of_turn(wb: &mut Workbench, cx: &mut Cx) {
    if !in_session(wb) {
        return;
    }
    if wb.collab.host.is_some() {
        update_agent(wb);
    }
    let mine = own(wb);
    let st = &mut wb.collab.presence;
    st.mine = Some(mine.clone());
    st.publisher.set(mine);
    let out = st.publisher.take();
    if let Some(p) = out {
        wb.collab.presence.sent += 1;
        if let Some(h) = wb.collab.host.as_ref() {
            let ids: Vec<u8> = h.guests.keys().copied().collect();
            wb.collab.presence.relay.publish(0, p, &ids, &|_, _| true);
        } else if let Some(c) = wb.docs.collab.as_mut() {
            c.send_presence(p);
        }
    }
    if let Some(h) = wb.collab.host.as_ref() {
        if h.agent.is_some() {
            let p = agent_presence(wb);
            if wb.collab.presence.agent_sent.as_ref() != Some(&p) {
                let ids: Vec<u8> = wb.collab.host.as_ref().map(|h| h.guests.keys().copied().collect()).unwrap_or_default();
                wb.collab.presence.agent_sent = Some(p.clone());
                wb.collab.presence.relay.publish(AGENT_ID, p, &ids, &|_, _| true);
            }
        }
        let msgs = wb.collab.presence.relay.take();
        if let Some(h) = wb.collab.host.as_ref() {
            for (g, m) in msgs {
                if let Some(gu) = h.guests.get(&g) {
                    gu.send(CollabChannel::Docs, m);
                }
            }
        }
    }
    refresh_tab_dots(wb);
    arm_flag_timer(wb, cx);
    follow::update_status(wb);
}

/// Another participant's presence arrived (host: from a guest; guest: relayed by the host).
pub fn received(wb: &mut Workbench, cx: &mut Cx, from: u8, mut p: msg::PresenceW) {
    if you(wb) == Some(from) {
        return;
    }
    ferrum_collab::presence::clamp(&mut p);
    wb.collab.presence.received += 1;
    let doc = p.doc.and_then(|w| doc_of_wire(wb, w));
    let sels: Vec<(usize, usize)> = match doc.and_then(|d| wb.docs.get(d)).filter(|d| d.is_ready()) {
        Some(d) => {
            let r = d.buffer.rope();
            let n = r.len_chars();
            let b = |c: u64| r.char_to_byte((c as usize).min(n));
            p.sels.iter().map(|s| (b(s.0), b(s.1))).collect()
        }
        None => Vec::new(),
    };
    let st = &mut wb.collab.presence;
    let moved = !sels.is_empty() && st.remote.get(&from).is_none_or(|r| r.sels != sels || r.doc != doc);
    if moved {
        st.flags.insert(from, Instant::now() + FLAG_FOR);
    }
    if let Some(h) = wb.collab.host.as_ref() {
        let ids: Vec<u8> = h.guests.keys().copied().collect();
        st.relay.publish(from, p.clone(), &ids, &|_, _| true);
    }
    st.remote.insert(from, Remote { wire: p, doc, sels });
    follow::presence_changed(wb, cx, from);
    cx.request_redraw();
}

/// Host: `guest` loaded a snapshot of a document (open, resync): every other participant's
/// last presence goes to it again (the positions it held refer to its old text).
pub fn snapshot_sent(wb: &mut Workbench, guest: u8) {
    wb.collab.presence.relay.resend_to(guest, &|_, _| true);
}

/// Edits of `doc` (local or another participant's): the carets there move like any
/// decoration (an insert exactly at a caret leaves it before the text). A resync drops
/// them. Another participant's batch makes this participant publish again.
pub fn edited(wb: &mut Workbench, doc: DocId, edits: &[ferrum_text::TextEdit], origin: crate::docs::bus::EditOrigin) {
    use crate::docs::bus::EditOrigin;
    if !in_session(wb) {
        return;
    }
    let reload = origin == EditOrigin::Reload;
    for r in wb.collab.presence.remote.values_mut().filter(|r| r.doc == Some(doc)) {
        if reload {
            r.sels.clear();
            continue;
        }
        for e in edits {
            let ce = CharEdit { at: e.start_byte as u64, removed: e.old_end_byte.saturating_sub(e.start_byte) as u64, inserted: e.new_end_byte.saturating_sub(e.start_byte) as u64 };
            for s in &mut r.sels {
                *s = (map_pos(s.0 as u64, &ce) as usize, map_pos(s.1 as u64, &ce) as usize);
            }
        }
    }
    match origin {
        EditOrigin::Remote => {
            if let Some(w) = wire_of(wb, doc) {
                wb.collab.presence.publisher.remote_batch(w, true);
            }
        }
        EditOrigin::Reload => wb.collab.presence.publisher.resend(),
        _ => {}
    }
}

/// Participant `id` left (or the agent's session ended): nothing of it stays.
pub fn forget(wb: &mut Workbench, id: u8) {
    let st = &mut wb.collab.presence;
    st.remote.remove(&id);
    st.flags.remove(&id);
    st.relay.forget(id);
    if st.hover == Some(id) {
        st.hover = None;
    }
    if st.follow.as_ref().is_some_and(|f| f.id == id) {
        follow::stop(wb);
    }
}

/// The session ended (or this guest left): every caret, flag and follow goes.
pub fn reset(wb: &mut Workbench, cx: Option<&mut Cx>) {
    if let Some(cx) = cx
        && wb.collab.presence.flag_deadline.is_some()
    {
        wb.timers.cancel(cx, TIMER_FLAG);
    }
    follow::stop(wb);
    wb.collab.presence = State::default();
    for g in &mut wb.groups {
        g.presence.clear();
    }
}

/// The flag timer: arm it for the earliest flag to hide, or cancel it.
fn arm_flag_timer(wb: &mut Workbench, cx: &mut Cx) {
    let now = Instant::now();
    let st = &mut wb.collab.presence;
    st.flags.retain(|_, t| *t > now);
    let next = st.flags.values().min().copied();
    if next == st.flag_deadline {
        return;
    }
    match next {
        Some(t) => wb.timers.request(cx, t.saturating_duration_since(now) + Duration::from_millis(15), TIMER_FLAG),
        None => wb.timers.cancel(cx, TIMER_FLAG),
    }
    wb.collab.presence.flag_deadline = next;
}

/// [`TIMER_FLAG`] fired: flags whose 2 s passed hide (one repaint).
pub fn flag_timer(wb: &mut Workbench, cx: &mut Cx) {
    wb.collab.presence.flag_deadline = None;
    arm_flag_timer(wb, cx);
    cx.request_redraw();
}

/// A caret of another participant as the editor paints it.
#[derive(Clone, Debug)]
pub struct RemoteCaret {
    pub id: u8,
    pub color: Color,
    /// `(anchor, head)` in bytes.
    pub sels: Vec<(usize, usize)>,
    /// The name flag, while shown (sanitised, at most 32 chars).
    pub flag: Option<String>,
}

/// The other participants' carets in `doc`.
pub fn carets(wb: &Workbench, doc: DocId) -> Vec<RemoteCaret> {
    let st = &wb.collab.presence;
    if st.remote.is_empty() {
        return Vec::new();
    }
    let parts = participants(wb);
    let now = Instant::now();
    st.remote
        .iter()
        .filter(|(_, r)| r.doc == Some(doc) && !r.sels.is_empty())
        .filter_map(|(id, r)| {
            let p = parts.iter().find(|p| p.id == *id)?;
            let shown = st.flags.get(id).is_some_and(|t| *t > now) || st.hover == Some(*id);
            Some(RemoteCaret { id: *id, color: super::ui::color(&wb.theme, p.color), sels: r.sels.clone(), flag: shown.then(|| sanitize_name(&p.name, FLAG_NAME_CHARS)) })
        })
        .collect()
}

/// The ids and colours of the participants whose active file is each tab's,

/// in participant order.
pub fn refresh_tab_dots(wb: &mut Workbench) {
    let parts = participants(wb);
    let mut per_doc: Vec<(DocId, Vec<(u8, Color)>)> = Vec::new();
    for (id, r) in &wb.collab.presence.remote {
        let (Some(doc), Some(_)) = (r.doc, r.wire.path.as_ref()) else { continue };
        let Some(p) = parts.iter().find(|p| p.id == *id) else { continue };
        let c = super::ui::color(&wb.theme, p.color);
        match per_doc.iter_mut().find(|x| x.0 == doc) {
            Some(x) => x.1.push((*id, c)),
            None => per_doc.push((doc, vec![(*id, c)])),
        }
    }
    for g in &mut wb.groups {
        g.presence = per_doc.iter().filter(|(d, _)| g.tabs.iter().any(|t| t.doc() == Some(*d))).cloned().collect();
    }
}

/// The names of the participants on a tab (its tooltip).
pub fn tab_names(wb: &Workbench, doc: DocId) -> Vec<String> {
    let parts = participants(wb);
    wb.collab.presence.remote.iter().filter(|(_, r)| r.doc == Some(doc) && r.wire.path.is_some()).filter_map(|(id, _)| parts.iter().find(|p| p.id == *id).map(|p| p.name.clone())).collect()
}

/// The pointer moved: the flag of the caret under it shows while it stays there.
pub fn pointer_moved(wb: &mut Workbench, pos: Point, cx: &mut Cx) {
    if wb.collab.presence.remote.is_empty() {
        return;
    }
    let m = wb.m;
    let mut hit = None;
    for g in &wb.groups {
        if !g.body.contains(pos) {
            continue;
        }
        let Some(v) = g.active_view() else { continue };
        let Some(d) = wb.docs.get(v.doc) else { continue };
        if !v.geo.text.contains(pos) {
            continue;
        }
        let lh = v.line_h(&m);
        for (id, r) in &wb.collab.presence.remote {
            if r.doc != Some(v.doc) {
                continue;
            }
            for s in &r.sels {
                let p = v.point_of(d, s.1.min(d.buffer.len_bytes()), &m);
                if pos.x >= p.x - m.px(3.0) && pos.x <= p.x + m.px(5.0) && pos.y >= p.y && pos.y <= p.y + lh {
                    hit = Some(*id);
                }
            }
        }
    }
    if hit != wb.collab.presence.hover {
        wb.collab.presence.hover = hit;
        cx.request_redraw();
    }
}

/// "<file> : line <n>" of a participant, or "not in a shared file".
pub fn location(wb: &Workbench, id: u8) -> String {
    let Some(r) = wb.collab.presence.remote.get(&id) else { return "not in a shared file".into() };
    let Some(path) = &r.wire.path else { return "not in a shared file".into() };
    let name = path.display();
    let name = name.rsplit('/').next().unwrap_or(&name).to_string();
    let line = match (r.doc.and_then(|d| wb.docs.get(d)), r.sels.first()) {
        (Some(d), Some(s)) => d.buffer.row_of(s.1.min(d.buffer.len_bytes())) + 1,
        _ => r.wire.top_line + 1,
    };
    format!("{name}:{line}")
}

/// `/collab/presence` of dump-state (documented in `crates/ferrum/tests/collab.rs`).
pub fn dump(wb: &Workbench) -> Value {
    let st = &wb.collab.presence;
    let parts = participants(wb);
    let chars = |doc: Option<DocId>, sels: &[(usize, usize)]| -> Vec<[u64; 2]> {
        match doc.and_then(|d| wb.docs.get(d)) {
            Some(d) => {
                let r = d.buffer.rope();
                let n = r.len_bytes();
                sels.iter().map(|s| [r.byte_to_char(s.0.min(n)) as u64, r.byte_to_char(s.1.min(n)) as u64]).collect()
            }
            None => Vec::new(),
        }
    };
    let now = Instant::now();
    let remote: Vec<Value> = st
        .remote
        .iter()
        .map(|(id, r)| {
            let p = parts.iter().find(|p| p.id == *id);
            json!({
                "id": id,
                "name": p.map(|p| p.name.clone()),
                "color": p.map(|p| p.color),
                "agent": p.is_some_and(|p| p.agent),
                "path": r.wire.path.as_ref().map(|p| p.display()),
                "doc": r.wire.doc,
                "sels": chars(r.doc, &r.sels),
                "topLine": r.wire.top_line,
                "flag": st.flags.get(id).is_some_and(|t| *t > now) || st.hover == Some(*id),
            })
        })
        .collect();
    json!({
        "mine": st.mine.as_ref().map(|m| json!({
            "path": m.path.as_ref().map(|p| p.display()),
            "doc": m.doc,
            "sels": m.sels.iter().map(|s| [s.0, s.1]).collect::<Vec<_>>(),
            "topLine": m.top_line,
            "lines": m.lines,
        })),
        "remote": remote,
        "flagTimer": wb.timers.list.iter().any(|t| t.1 == TIMER_FLAG),
        "sent": st.sent,
        "received": st.received,
        "follow": follow::dump(wb),
    })
}

#[cfg(test)]
mod tests {
    use super::super::ui::on_color;
    use crate::theme::{UiTheme, contrast};
    use ferrum_syntax::Theme;
    use ferrum_collab::presence::{FLAG_NAME_CHARS, sanitize_name};

    /// The flag text (and avatar initials) on every participant colour of every

    /// bundled theme is readable (≥ 4.5:1), and each colour shows on the editor (≥ 3:1).
    #[test]
    fn flag_text_contrast_in_every_bundled_theme() {
        let mut bad = Vec::new();
        for name in Theme::BUILTIN_NAMES {
            let th = UiTheme::new(Theme::builtin(name).expect("built in"));
            for (i, c) in th.participants.iter().enumerate() {
                let r = contrast(on_color(*c), *c);
                if r < 4.5 {
                    bad.push(format!("{name}: participant {} flag text {r:.2}", i + 1));
                }
                let e = contrast(*c, th.editor_bg);
                if e < 3.0 {
                    bad.push(format!("{name}: participant {} on the editor {e:.2}", i + 1));
                }
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// Names are claims typed by guests: no control or bidirectional-control characters,
    /// 32 chars on a flag.
    #[test]
    fn flag_names_are_sanitised() {
        let n = sanitize_name("Ali\u{202E}ce\u{0007}\nAnd A Very Long Name That Goes On And On", FLAG_NAME_CHARS);
        assert_eq!(n.chars().count(), 32);
        assert!(n.starts_with("AliceAnd A Very"), "{n}");
        assert!(!n.chars().any(|c| c.is_control() || c == '\u{202E}'));
    }
}

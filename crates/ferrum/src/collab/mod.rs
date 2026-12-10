//! Real-time collaboration, the app side (sessions, the guest


//! window, live read-only documents).
//!
//! * [`session`]: the host. A session shares the window's local folder: the listener
//!   (`ferrum_collab::net`), the approvals (join cards), one `ferrum_collab::gateway` per
//!   admitted guest (explorer, Ctrl+P, search through the jail), the shared documents
//!   (`ferrum_collab::sync::HostDoc` over the host's own `Document`s, flushed at the end of
//!   every UI turn) and the roster.
//! * [`guest`]: a guest window is `Host::Remote` with authority `collab+<session>`: the
//!   join (dial, handshake, the host's decision), then `Connection::over_stream` on the
//!   secure stream, so the explorer, Ctrl+P and search are the existing remote proxies;
//!   documents come through [`docs`] (`CollabBackend`).
//! * [`ui`]: the Share button, the session popover, the join card and the participants
//!   panel; [`commands`]: the `ferrum.collab.*` commands.
//!
//! The hard rules hold: no async runtime, nothing blocks the UI thread (the listener, the
//! dialer, the gateway and the per-guest sender are threads that block until there is
//! work), no timer, nothing runs while nobody types.

pub mod commands;
pub mod docs;
pub mod follow;
pub mod guest;
pub mod presence;
pub mod session;
pub mod ui;
pub mod url;

use crate::workbench::Workbench;
use ferrum_gfx::Cx;
use serde_json::{Value, json};

/// State of the window's collaboration (at most one of the two).
#[derive(Default)]
pub struct Collab {
    pub host: Option<Box<session::HostSession>>,
    pub guest: Option<Box<guest::GuestSession>>,
    /// UI state (popover, the participants view).
    pub ui: ui::CollabUi,
    /// Carets, flags and following.
    pub presence: presence::State,
    /// Counters for dump-state and tests (host: joined, left, rejected, refusedPaths).
    pub events: Counters,
    /// How the last guest session of this window ended (dump-state `/collab/phase` once
    /// the window is a local one again).
    pub last_phase: Option<&'static str>,
}

#[derive(Clone, Debug, Default)]
pub struct Counters {
    pub joined: u64,
    pub left: u64,
    pub disconnected: u64,
    /// Guests back with their resume token, without a new approval.
    pub rejoined: u64,
    pub rejected: u64,
    pub refused_paths: u64,
    pub ended: u64,
}

/// Scripted collaboration tests (`FERRUM_TEST_COLLAB=1`): the link file of


/// `ferrum.collab.start`, the marks side channel, the participant limit.
pub fn test_mode() -> bool {
    std::env::var("FERRUM_TEST_COLLAB").is_ok_and(|v| v == "1")
}

/// A `ferrum.collab.*` setting: user layer only, in every folder (a workspace


/// must not change who can reach the host or what is excluded).
pub fn setting(wb: &Workbench, key: &str) -> Value {
    debug_assert!(crate::trust::USER_ONLY_KEYS.iter().any(|p| key.starts_with(p)));
    ferrum_workspace::settings::lookup(wb.settings.user_layer(), key).unwrap_or(Value::Null)
}

/// The refusals a guest window gives for commands that act on the host's side


/// (Save As, Revert and the explorer's file operations refuse where they run).


pub fn guest_refusal(id: &str) -> Option<&'static str> {
    Some(match id {
        "workbench.action.editor.changeEOL" | "workbench.action.editor.changeEncoding" | "workbench.action.editor.reopenWithEncoding" => "Only the host can change this.",
        "workbench.action.replaceInFiles" => "Replace in files is only available to the host.",
        _ if id.starts_with("workbench.action.chat.") || id.starts_with("ferrum.agent.") => "Agents run on the host. You can watch what they do.",
        // A guest window has no Vault actions
        _ if id.starts_with("vault.") || id == crate::vault::sidebar::VIEW_ID => crate::vault::unlock::GUEST,
        _ => return None,
    })
}

/// The name the other participants see: `ferrum.collab.userName`, else git's `user.name`
/// (from `~/.gitconfig`), else the OS user name.
pub fn user_name(wb: &Workbench) -> String {
    let set = setting(wb, "ferrum.collab.userName").as_str().map(str::trim).unwrap_or("").to_string();
    if !set.is_empty() {
        return ferrum_collab::presence::sanitize_name(&set, 64);
    }
    if let Some(n) = git_user_name() {
        return ferrum_collab::presence::sanitize_name(&n, 64);
    }
    let os = std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_default();
    if os.is_empty() { "Guest".into() } else { ferrum_collab::presence::sanitize_name(&os, 64) }
}

/// `[user] name = ...` of `~/.gitconfig` (a small file; no `git` process on the UI thread).
fn git_user_name() -> Option<String> {
    let home = dirs::home_dir()?;
    let text = std::fs::read_to_string(home.join(".gitconfig")).ok()?;
    let mut in_user = false;
    for l in text.lines() {
        let l = l.trim();
        if l.starts_with('[') {
            in_user = l.eq_ignore_ascii_case("[user]");
            continue;
        }
        if in_user
            && let Some((k, v)) = l.split_once('=')
            && k.trim() == "name"
        {
            let v = v.trim().trim_matches('"').to_string();
            if !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
}

/// Background answers (join requests, admitted guests, guests' messages, the guest's own
/// session channel). Returns true when something visible changed.
pub fn on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let mut changed = session::on_wake(wb, cx);
    changed |= guest::on_wake(wb, cx);
    if changed {
        update_status(wb);
    }
    changed
}

/// The window closes, quits, opens another folder or switches host: a session it hosts
/// ends (guests are told `SessionEnded { 3 }`: "the host closed its window"). A guest
/// window's own session ends by `guest::leave` before it switches.
pub fn window_closing(wb: &mut Workbench) {
    if wb.collab.host.is_some() {
        session::end(wb, 3);
    }
}

/// The end of a UI turn: shared documents send what this turn changed, then
/// presence (after the turn's ops, on the same channel).
pub fn end_of_turn(wb: &mut Workbench, cx: &mut Cx) {
    if wb.collab.host.is_some() {
        // A document that finished loading this turn serves the guests that wait for it.
        session::serve_waiting(wb);
        session::flush(wb);
    }
    if wb.docs.collab.is_some() {
        wb.docs.collab_end_of_turn();
    }
    presence::end_of_turn(wb, cx);
}

/// The status bar items (`status.collab`, `status.collab.participants`) and


/// The `status.collab.save` for guests.


pub fn update_status(wb: &mut Workbench) {
    use crate::statusbar::StatusItem;
    ui::sync_view(wb);
    let th = &wb.theme;
    let (text, tip, bg, fg, dot) = if let Some(h) = &wb.collab.host {
        let t = if h.read_only { "Sharing (Read-Only)" } else { "Sharing" };
        (t.to_string(), "Collaboration session: click for options".to_string(), Some(th.tag_accent_bg), Some(th.link_fg), Some(th.participants[0]))
    } else if let Some(g) = &wb.collab.guest {
        match g.phase {
            guest::Phase::Connected => {
                // "Joined Alex's session", "(Read-Only)" appended for a read-only guest.

                let t = format!("Joined {}'s session{}", g.host_name, if g.read_only { " (Read-Only)" } else { "" });
                (t.to_string(), format!("Joined {}'s collaboration session", g.host_name), Some(th.tag_info_bg), Some(th.status_remote_fg), Some(th.state_info))
            }
            guest::Phase::Disconnected => ("Disconnected".into(), "Disconnected from the collaboration session".into(), Some(th.status_warning_bg), Some(th.status_warning_fg), Some(th.state_warning)),
            _ => ("Joining…".into(), "Joining the collaboration session".into(), None, None, None),
        }
    } else {
        (String::new(), "Start Collaboration Session".to_string(), None, None, None)
    };
    let mut it = StatusItem::new("status.collab", text).left(i32::MAX - 1).icon(crate::icons::Icon::LiveShare).command("ferrum.collab.showMenu").tooltip(&tip);
    it.background = bg;
    it.color = fg;
    it.dot = dot;
    if it.dot.is_some() {
        it.icon = None;
    }
    wb.status.set(it);
    let others = match (&wb.collab.host, &wb.collab.guest) {
        (Some(h), _) => Some(h.guests.len()),
        (_, Some(g)) if g.phase == guest::Phase::Connected => Some(g.participants.len().saturating_sub(1)),
        _ => None,
    };
    match others {
        Some(n) => wb.status.set(
            StatusItem::new("status.collab.participants", n.to_string())
                .left(i32::MAX - 2)
                .icon(crate::icons::Icon::Person)
                .command("ferrum.collab.showParticipants")
                .tooltip(&format!("{n} other participant(s)")),
        ),
        None => wb.status.remove("status.collab.participants"),
    }
    if wb.collab.guest.as_ref().is_some_and(|g| g.phase == guest::Phase::Connected) {
        wb.status.set(StatusItem::new("status.collab.save", "Saved by host").right(95).tooltip("The host saves the session's files"));
    } else {
        wb.status.remove("status.collab.save");
    }
}

/// Collaboration is switched off: say so and tell the caller to stop. Every entry point that
/// would open a listener, dial, resolve an address or start a child asks this first.
pub(crate) fn refused_off(wb: &mut Workbench, site: &'static str) -> bool {
    if !crate::features::refused(wb, crate::features::Feature::Collaboration, site) {
        return false;
    }
    log::info!("Collaboration is turned off: nothing was started");
    wb.notify(crate::notify::Level::Info, crate::features::Feature::Collaboration.off_text());
    true
}

/// `/collab` of dump-state (fields documented in `crates/ferrum/tests/collab.rs`).
pub fn dump(wb: &Workbench) -> Value {
    let c = &wb.collab;
    let mut v = if let Some(h) = &c.host {
        session::dump(wb, h)
    } else if let Some(g) = &c.guest {
        guest::dump(wb, g)
    } else {
        json!({ "role": "none", "phase": c.last_phase, "convergenceFailures": 0 })
    };
    let e = &c.events;
    v["events"] = json!({
        "joined": e.joined, "left": e.left, "disconnected": e.disconnected, "rejoined": e.rejoined, "rejected": e.rejected,
        "refusedPaths": e.refused_paths, "ended": e.ended,
    });
    v["popover"] = json!(c.ui.popover);
    v["presence"] = presence::dump(wb);
    if test_mode() {
        v["marks"] = commands::read_marks();
    }
    v
}

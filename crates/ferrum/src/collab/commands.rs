//! The `ferrum.collab.*` commands, category "Collaboration".

use super::{guest, session};
use crate::commands::{Command, CommandRegistry};
use crate::notify::Level;
use crate::quick_input::{self, QuickItem};
use crate::workbench::Workbench;
use serde_json::Value;

const CAT: &str = "Collaboration";

pub fn register(r: &mut CommandRegistry) {
    r.register(
        Command::new("ferrum.collab.start", "Start Collaboration Session", |wb, cx, a| {
            let file = a.get("linkFile").and_then(Value::as_str).map(std::path::PathBuf::from);
            session::start(wb, cx, false, file);
        })
        .category(CAT),
    );
    r.register(
        Command::new("ferrum.collab.startReadOnly", "Start Read-Only Collaboration Session", |wb, cx, a| {
            let file = a.get("linkFile").and_then(Value::as_str).map(std::path::PathBuf::from);
            session::start(wb, cx, true, file);
        })
        .category(CAT),
    );
    r.register(
        Command::new("ferrum.collab.join", "Join Collaboration Session...", |wb, cx, a| {
            if let Some(l) = a.get("link").and_then(Value::as_str) {
                return guest::start_join(wb, cx, l);
            }
            prompt_join(wb, cx);
        })
        .category(CAT),
    );
    r.register(
        Command::new("ferrum.collab.joinSsh", "Join Collaboration Session through SSH...", |wb, cx, a| {
            if let (Some(l), Some(d)) = (a.get("link").and_then(Value::as_str), a.get("destination").and_then(Value::as_str)) {
                return guest::start_join_via(wb, cx, l, Some(d));
            }
            prompt_join_ssh(wb, cx);
        })
        .category(CAT),
    );
    // The button of "ssh needs you to sign in" for a destination a link named.
    r.register(Command::new("ferrum.collab.sshSignIn", "Sign In through SSH", |wb, cx, _| guest::confirm_sign_in(wb, cx)).category(CAT).hidden());
    r.register(
        Command::new("ferrum.collab.copyLink","Invite Others (Copy Link)", |wb, cx, _| {
            let Some(h) = wb.collab.host.as_ref() else {
                return wb.notify(Level::Info, "Start a collaboration session first.");
            };
            cx.clipboard_set(h.link());
            wb.collab.ui.copied = true;
            wb.notify(Level::Info, "Invitation link copied to clipboard!");
        })
        .category(CAT),
    );
    r.register(
        Command::new("ferrum.collab.copyLinkSsh", "Invite Others through SSH (Copy Link)", session::copy_link_ssh)
        .category(CAT),
    );
    r.register(Command::new("ferrum.collab.end", "Stop Collaboration Session", |wb, _cx, _| session::request_end(wb)).category(CAT));
    r.register(Command::new("ferrum.collab.leave", "Leave Collaboration Session", |wb, cx, _| guest::leave(wb, cx)).category(CAT));
    r.register(Command::new("ferrum.collab.rejoin", "Rejoin Collaboration Session", |wb, cx, _| guest::retry(wb, cx)).category(CAT));
    r.register(Command::new("ferrum.collab.retryJoin", "Retry Joining", |wb, cx, _| guest::retry(wb, cx)).category(CAT).hidden());
    r.register(Command::new("ferrum.collab.showMenu", "Show Session Menu", |wb, _cx, _| show_menu(wb)).category(CAT));
    r.register(Command::new("ferrum.collab.showParticipants", "Show Participants", |wb, cx, _| super::ui::show_participants(wb, cx)).category(CAT));
    r.register(
        Command::new("ferrum.collab.focus", "Focus Participants", |wb, _cx, _| {
            if !super::presence::in_session(wb) {
                return wb.notify(Level::Info, "Not in a collaboration session.");
            }
            super::follow::request_focus(wb);
        })
        .category(CAT),
    );
    // Scripts pass `{"participant": n}` or `{"name": s}`; otherwise the

    // Quick Pick of the other participants (with where each one is).
    for (id, title, side) in [("ferrum.collab.follow", "Follow Participant...", false), ("ferrum.collab.followToSide", "Follow Participant to the Side...", true)] {
        r.register(
            Command::new(id, title, move |wb, cx, a| {
                let parts = super::presence::participants(wb);
                let by_arg = a.get("participant").and_then(Value::as_u64).map(|n| n as u8).or_else(|| a.get("name").and_then(Value::as_str).and_then(|n| parts.iter().find(|p| p.name == n).map(|p| p.id)));
                if let Some(id) = by_arg {
                    return super::follow::start(wb, cx, id, side);
                }
                pick_follow(wb, side);
            })
            .category(CAT),
        );
    }
    r.register(
        Command::new("ferrum.collab.stopFollowing", "Stop Following", |wb, cx, _| {
            super::follow::stop(wb);
            wb.toasts.dismiss_key(super::follow::TOAST_FOCUS);
            cx.request_redraw();
        })
        .category(CAT),
    );
    // Scripts pass `{"participant": n}`; otherwise a pick of the guests

    // whose role would change.
    r.register(
        Command::new("ferrum.collab.makeReadOnly", "Make Participant Read-Only...", |wb, _cx, a| {
            if let Some(id) = a.get("participant").and_then(Value::as_u64) {
                return session::set_role(wb, id as u8, true);
            }
            pick_role(wb, true);
        })
        .category(CAT),
    );
    r.register(
        Command::new("ferrum.collab.makeReadWrite", "Make Participant Read-Write...", |wb, _cx, a| {
            if let Some(id) = a.get("participant").and_then(Value::as_u64) {
                return session::set_role(wb, id as u8, false);
            }
            pick_role(wb, false);
        })
        .category(CAT),
    );
    r.register(Command::new("ferrum.collab.makeSessionReadOnly", "Make Session Read-Only", |wb, _cx, _| session::set_session_read_only(wb, true)).category(CAT).hidden());
    // The popover's "Guests can edit" switch.

    r.register(
        Command::new("ferrum.collab.toggleGuestsCanEdit", "Toggle Guests Can Edit", |wb, _cx, _| {
            if let Some(ro) = wb.collab.host.as_ref().map(|h| h.read_only) {
                session::set_session_read_only(wb, !ro);
            }
        })
        .category(CAT)
        .hidden(),
    );
    r.register(
        Command::new("ferrum.collab.remove", "Remove Participant...", |wb, _cx, a| {
            if let Some(id) = a.get("participant").and_then(Value::as_u64) {
                return session::remove(wb, id as u8);
            }
            pick_participant(wb, "Select a participant to remove", session::remove);
        })
        .category(CAT),
    );
    // The join card's buttons (not in the palette); scripts pass `{"ticket": n}` (none: the
    // first request on screen).
    r.register(
        Command::new("ferrum.collab.accept", "Accept Join Request", |wb, _cx, a| {
            let ticket = a.get("ticket").or_else(|| a.get("participant")).and_then(Value::as_u64);
            // Accept: read-write, unless the session is read-only.

            let session_ro = wb.collab.host.as_ref().is_some_and(|h| h.read_only);
            let ro = a.get("readOnly").and_then(Value::as_bool).unwrap_or(session_ro);
            session::decide(wb, ticket, true, ro);
        })
        .category(CAT)
        .hidden(),
    );
    r.register(
        Command::new("ferrum.collab.reject", "Reject Join Request", |wb, _cx, a| {
            let ticket = a.get("ticket").or_else(|| a.get("participant")).and_then(Value::as_u64);
            session::decide(wb, ticket, false, true);
        })
        .category(CAT)
        .hidden(),
    );
    r.register(
        Command::new("ferrum.collab.moreInfo", "Using Collaboration", |wb, _cx, _| {
            wb.notify(
                Level::Info,
                "Anyone with the link can ask to join; you approve each person. Compare the security code with the person asking. Guests see the folder except .git, .env and keys, and cannot run anything.",
            );
        })
        .category(CAT)
        .hidden(),
    );
    r.register(Command::new("ferrum.collab.showPopover", "Show Session Popover", |wb, cx, _| super::ui::toggle_popover(wb, cx, true)).category(CAT).hidden());
    // Scripted tests (`FERRUM_TEST_COLLAB=1` only): the cross-process marks, and a signal to


    // a process (a host killed from the guest's script).
    r.register(
        Command::new("ferrum.collab.test.mark", "Collaboration Test Mark", |wb, _cx, a| {
            if super::test_mode() && wb.start.test_mode {
                write_marks(a);
            }
        })
        .hidden(),
    );
    r.register(
        Command::new("ferrum.collab.test.resync", "Collaboration Test Resync", |wb, _cx, _| {
            if super::test_mode()
                && wb.start.test_mode
                && let Some(id) = wb.active_doc_id()
            {
                wb.docs.collab_resync(id);
            }
        })
        .hidden(),
    );
    r.register(
        Command::new("ferrum.collab.test.dropGuest", "Collaboration Test Drop Guest", |wb, _cx, a| {
            if super::test_mode()
                && wb.start.test_mode
                && let Some(id) = a.get("participant").and_then(Value::as_u64)
            {
                session::test_drop(wb, id as u8);
            }
        })
        .hidden(),
    );
    r.register(
        Command::new("ferrum.collab.test.signal", "Collaboration Test Signal", |wb, _cx, a| {
            if !(super::test_mode() && wb.start.test_mode) {
                return;
            }
            let (Some(pid), Some(sig)) = (a.get("pid").and_then(Value::as_u64), a.get("signal").and_then(Value::as_str)) else { return };
            if sig.chars().all(|c| c.is_ascii_uppercase()) {
                let _ = std::process::Command::new("kill").arg(format!("-{sig}")).arg(pid.to_string()).status();
            }
        })
        .hidden(),
    );
}

fn marks_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("FERRUM_TEST_COLLAB_MARKS").map(std::path::PathBuf::from)
}

fn write_marks(a: &Value) {
    let Some(dir) = marks_dir() else { return };
    let _ = std::fs::create_dir_all(&dir);
    if let Some(m) = a.as_object() {
        for (k, v) in m {
            if k.chars().all(|c| c.is_ascii_alphanumeric()) {
                let _ = std::fs::write(dir.join(k), v.to_string());
            }
        }
    }
}

/// The marks every scripted process of a test wrote (dump-state `/collab/marks`).
pub fn read_marks() -> Value {
    let mut out = serde_json::Map::new();
    if let Some(rd) = marks_dir().and_then(|d| std::fs::read_dir(d).ok()) {
        for e in rd.flatten() {
            let k = e.file_name().to_string_lossy().into_owned();
            if let Ok(t) = std::fs::read_to_string(e.path()) {
                out.insert(k, serde_json::from_str(&t).unwrap_or(Value::String(t)));
            }
        }
    }
    Value::Object(out)
}

/// The link (prefilled from the clipboard when it holds one),

/// then, the first time, the name.
fn prompt_join(wb: &mut Workbench, cx: &mut ferrum_gfx::Cx) {
    prompt_join_with(wb, cx, None)
}

/// The join prompt prefilled with `link` (the `ferrum://` URL handler), else


/// with the clipboard's link. Nothing connects before the user presses Enter.
pub fn prompt_join_with(wb: &mut Workbench, cx: &mut ferrum_gfx::Cx, link: Option<String>) {
    let clip = link.or_else(|| cx.clipboard_get()).filter(|c| ferrum_collab::invite::Invite::parse(c).is_ok()).unwrap_or_default();
    quick_input::open_prompt(wb, "Enter the collaboration session link", &clip, None, |wb, cx, link| {
        if ferrum_collab::invite::Invite::parse(&link).is_err() {
            wb.notify(Level::Error, "This is not a collaboration session link.");
            return;
        }
        let named = super::setting(wb, "ferrum.collab.userName").as_str().is_some_and(|s| !s.trim().is_empty());
        if named {
            return guest::start_join(wb, cx, &link);
        }
        let suggested = super::user_name(wb);
        quick_input::open_prompt(wb, "Enter the name the other participants will see", &suggested, None, move |wb, cx, name| {
            let name = name.trim().to_string();
            if !name.is_empty() && wb.settings.set_user("ferrum.collab.userName", Value::String(name)).is_err() {
                log::warn!("collab: cannot store ferrum.collab.userName");
            }
            guest::start_join(wb, cx, &link);
        });
    });
}

/// `ferrum.collab.joinSsh` without arguments: the link, then the ssh

/// destination of the host (prefilled from the link's `ssh` field).
fn prompt_join_ssh(wb: &mut Workbench, cx: &mut ferrum_gfx::Cx) {
    let clip = cx.clipboard_get().filter(|c| ferrum_collab::invite::Invite::parse(c).is_ok()).unwrap_or_default();
    quick_input::open_prompt(wb, "Enter the collaboration session link", &clip, None, |wb, _cx, link| {
        let Ok(inv) = ferrum_collab::invite::Invite::parse(&link) else {
            wb.notify(Level::Error, "This is not a collaboration session link.");
            return;
        };
        let dest = inv.ssh.clone().unwrap_or_default();
        quick_input::open_prompt(wb, "Enter the SSH destination of the host (user@host)", &dest, None, move |wb, cx, dest| {
            guest::start_join_via(wb, cx, &link, Some(dest.trim()));
        });
    });
}

/// `ferrum.collab.showMenu`: the Quick Pick


pub fn show_menu(wb: &mut Workbench) {
    let mut items = Vec::new();
    let mut add = |label: &str, id: &str| items.push(QuickItem { label: label.into(), id: id.into(), description: String::new(), ..Default::default() });
    if wb.collab.host.is_some() {
        add("Invite Others (Copy Link)", "ferrum.collab.copyLink");
        add("Invite Others through SSH (Copy Link)", "ferrum.collab.copyLinkSsh");
        add("Show Participants", "ferrum.collab.showParticipants");
        add("Follow Participant...", "ferrum.collab.follow");
        add("Focus Participants", "ferrum.collab.focus");
        add("Make Participant Read-Only...", "ferrum.collab.makeReadOnly");
        add("Make Participant Read-Write...", "ferrum.collab.makeReadWrite");
        add("Remove Participant...", "ferrum.collab.remove");
        add("Stop Collaboration Session", "ferrum.collab.end");
    } else if let Some(g) = wb.collab.guest.as_ref() {
        let lost = matches!(g.phase, guest::Phase::Disconnected | guest::Phase::Failed);
        add("Show Participants", "ferrum.collab.showParticipants");
        add("Follow Participant...", "ferrum.collab.follow");
        add("Follow Participant to the Side...", "ferrum.collab.followToSide");
        add("Focus Participants", "ferrum.collab.focus");
        if lost {
            add("Rejoin Collaboration Session", "ferrum.collab.rejoin");
        } else {
            add("Leave Collaboration Session", "ferrum.collab.leave");
        }
    } else {
        add("Start Collaboration Session", "ferrum.collab.start");
        add("Start Read-Only Collaboration Session", "ferrum.collab.startReadOnly");
        add("Join Collaboration Session...", "ferrum.collab.join");
        add("Join Collaboration Session through SSH...", "ferrum.collab.joinSsh");
    }
    quick_input::open_pick(wb, "Collaboration", items, |wb, cx, it| {
        let id = it.id.clone();
        wb.run_command(cx, &id, &Value::Null);
    });
}

/// `ferrum.collab.follow` / `followToSide` without a participant: the Quick Pick


/// 3.6 (the name, its role, where it is).
fn pick_follow(wb: &mut Workbench, side: bool) {
    if !super::presence::in_session(wb) {
        return wb.notify(Level::Info, "Not in a collaboration session.");
    }
    let items: Vec<QuickItem> = super::presence::participants(wb)
        .into_iter()
        .filter(|p| !p.you)
        .map(|p| {
            let description = if p.agent {
                format!("Agent of {}", super::presence::part(wb, p.owner.unwrap_or(0)).map(|o| o.name).unwrap_or_default())
            } else if p.id == 0 {
                "Host".into()
            } else if p.role == ferrum_remote::msg_types::RoleW::ReadOnly {
                "Read-Only".into()
            } else {
                String::new()
            };
            QuickItem { label: p.name.clone(), id: p.id.to_string(), description, detail: super::presence::location(wb, p.id).replace(':', " : line "), ..Default::default() }
        })
        .collect();
    if items.is_empty() {
        return wb.notify(Level::Info, "Nobody else is in the session.");
    }
    quick_input::open_pick(wb, "Select a participant to follow", items, move |wb, cx, it| {
        if let Ok(id) = it.id.parse::<u8>() {
            super::follow::start(wb, cx, id, side);
        }
    });
}

/// Pick a guest whose role becomes `read_only`.
fn pick_role(wb: &mut Workbench, read_only: bool) {
    let Some(h) = wb.collab.host.as_ref() else { return };
    let items: Vec<QuickItem> = h.guests.values().filter(|g| g.read_only != read_only).map(|g| QuickItem { label: g.name.clone(), id: g.id.to_string(), description: role_text(g.read_only).into(), ..Default::default() }).collect();
    if items.is_empty() {
        let text = if read_only { "Every guest is read-only." } else { "Every guest can edit." };
        return wb.notify(Level::Info, text);
    }
    let placeholder = if read_only { "Select a participant to make read-only" } else { "Select a participant to make read-write" };
    quick_input::open_pick(wb, placeholder, items, move |wb, _cx, it| {
        if let Ok(id) = it.id.parse::<u8>() {
            session::set_role(wb, id, read_only);
        }
    });
}

fn role_text(read_only: bool) -> &'static str {
    if read_only { "Read-Only" } else { "Can edit" }
}

fn pick_participant(wb: &mut Workbench, placeholder: &str, then: impl FnOnce(&mut Workbench, u8) + 'static) {
    let Some(h) = wb.collab.host.as_ref() else { return };
    let items: Vec<QuickItem> = h.guests.values().map(|g| QuickItem { label: g.name.clone(), id: g.id.to_string(), description: role_text(g.read_only).into(), ..Default::default() }).collect();
    if items.is_empty() {
        return wb.notify(Level::Info, "Nobody else is in the session.");
    }
    quick_input::open_pick(wb, placeholder, items, move |wb, _cx, it| {
        if let Ok(id) = it.id.parse::<u8>() {
            then(wb, id);
        }
    });
}

//! Immediate feedback for every action of the Agent Customizations view (VS Code's
//! Extensions view idiom):
//!
//! * a switch flips at once (optimistic) and the row shows a spinner and a dimmed state until
//!   the change is applied; on failure it flips back, the row shows the error (and the toast
//!   with Show Output says why); a change that applies from the next start says so in the row;
//! * a running command (Update, Install, Uninstall, Update All, Check for Updates, Test,
//!   Save, Remove, Restart, Enable / Disable through the CLI) replaces the row's buttons with
//!   "Updating…" and a spinner, disables the row's other actions, and shows the thin progress
//!   bar under the view's title; after 2 s a progress notification names it (no Cancel: the
//!   view's CLI commands run through `customize::ops::serve`, which has no cancel handle);
//! * done: the row updates (rescan) and a short note ("Updated to 1.1") shows under it for a
//!   few seconds, no toast; failed: the error stays under the row until the next action.
//!
//! One timer, [`TIMER_SPIN`]: every 125 ms while something is in progress, once at the end
//! of a note's few seconds, never otherwise.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use ferrum_gfx::Cx;

use crate::notify::Level;
use crate::workbench::{TIMER_USER_BASE, Workbench};

pub const TIMER_SPIN: u64 = TIMER_USER_BASE + 0x5C20;
const SPIN_EVERY: Duration = Duration::from_millis(125);
pub const TOAST_AFTER: Duration = Duration::from_secs(2);
pub const NOTE_FOR: Duration = Duration::from_secs(4);
const TOAST_KEY: &str = "customize.progress";

#[derive(Default)]
pub struct Progress {
    /// When each running command of a row started.
    pub since: BTreeMap<String, Instant>,
    /// What a row's command says when it is done ("Updated to 1.1").
    pub done_text: BTreeMap<String, String>,
    /// The state a switch shows until its change is applied.
    pub optimistic: BTreeMap<String, bool>,
    /// A row's note: (text, is an error, shown until; `None`: until the next action).
    pub notes: BTreeMap<String, (String, bool, Option<Instant>)>,
    /// The row a switch / command is for while it runs (`next_start_note` writes to it).
    pub note_for: Option<String>,
    pub spin: u8,
    spin_armed: bool,
    /// Spinner steps and arms (tests, diagnostics).
    pub steps: u64,
    pub arms: u64,
    toasted: BTreeSet<String>,
}

/// "Update caveman" -> "Updating…".
pub fn progressive(what: &str) -> String {
    let verb = what.split_whitespace().next().unwrap_or("");
    let ing = match verb {
        "Update" => "Updating",
        "Install" => "Installing",
        "Uninstall" => "Uninstalling",
        "Remove" => "Removing",
        "Enable" => "Enabling",
        "Disable" => "Disabling",
        "Test" | "Testing" => "Testing",
        "Save" | "Saving" => "Saving",
        "Restart" => "Restarting",
        "Check" => "Checking",
        "Add" => "Adding",
        _ => "Working",
    };
    format!("{ing}\u{2026}")
}

/// "Update caveman" -> "Updated" (the caller may name the version).
pub fn done_word(what: &str) -> String {
    match what.split_whitespace().next().unwrap_or("") {
        "Update" => "Updated",
        "Install" => "Installed",
        "Uninstall" => "Uninstalled",
        "Remove" => "Removed",
        "Enable" => "Enabled",
        "Disable" => "Disabled",
        "Save" => "Saved",
        "Restart" => "Restarted",
        "Add" => "Added",
        _ => "Done",
    }
    .to_string()
}

fn p(wb: &mut Workbench) -> &mut Progress {
    &mut wb.agent.custom.progress
}

/// A command of row `key` starts.
pub fn begin(wb: &mut Workbench, key: &str, what: &str) {
    // "Updated to 1.1" when the marketplace copy names the version this update brings
    let latest = wb.agent.custom.inv.as_ref().and_then(|inv| inv.items.iter().find(|i| i.key() == key)).and_then(ferrum_agent::customize::control::plugin_update);
    let done = match latest {
        Some(v) if what.starts_with("Update ") => format!("Updated to {v}"),
        _ => done_word(what),
    };
    let pr = p(wb);
    pr.since.insert(key.to_string(), Instant::now());
    pr.done_text.insert(key.to_string(), done);
    pr.notes.remove(key);
}

/// A command of row `key` ended.
pub fn end(wb: &mut Workbench, key: &str, ok: bool, err: &str, what: &str) {
    let pr = p(wb);
    pr.since.remove(key);
    pr.optimistic.remove(key);
    let done = pr.done_text.remove(key).unwrap_or_else(|| done_word(what));
    if ok {
        pr.notes.insert(key.to_string(), (done, false, Some(Instant::now() + NOTE_FOR)));
    } else {
        pr.notes.insert(key.to_string(), (err.to_string(), true, None));
    }
}

/// The row's note for a change that applies from the next start.
pub fn note(wb: &mut Workbench, key: &str, text: &str) {
    p(wb).notes.insert(key.to_string(), (text.to_string(), false, Some(Instant::now() + Duration::from_secs(6))));
}

/// What row `key` is doing ("Updating…"), if anything.
pub fn busy_label(wb: &Workbench, key: &str) -> Option<String> {
    let c = &wb.agent.custom;
    if let Some(what) = c.busy.get(key) {
        return Some(progressive(what));
    }
    if matches!(c.tests.get(key), Some(super::TestState::Running)) {
        return Some(progressive("Test"));
    }
    None
}

/// Is anything of the view in progress?
pub fn any(wb: &Workbench) -> bool {
    let c = &wb.agent.custom;
    !c.busy.is_empty() || crate::connections::testing::running(wb) || c.tests.values().any(|t| matches!(t, super::TestState::Running)) || c.form.as_ref().is_some_and(|f| f.saving || matches!(f.test, Some(super::TestState::Running)))
}

fn armed(wb: &Workbench) -> bool {
    wb.timers.list.iter().any(|t| t.1 == TIMER_SPIN)
}

/// Arm the one timer for what is shown now (idempotent; nothing when idle).
pub fn kick(wb: &mut Workbench, cx: &mut Cx) {
    if armed(wb) {
        return;
    }
    let busy = any(wb);
    let now = Instant::now();
    let next_note = p(wb).notes.values().filter_map(|n| n.2).min();
    let after = if busy { Some(SPIN_EVERY) } else { next_note.map(|t| t.saturating_duration_since(now) + Duration::from_millis(20)) };
    if let Some(d) = after {
        wb.timers.request(cx, d, TIMER_SPIN);
        let pr = p(wb);
        pr.spin_armed = true;
        pr.arms += 1;
    }
}

/// On every wake: the timer fired (a spinner step, a progress notification, notes that
/// expired), and the progress notification goes when nothing runs. Returns whether the
/// view must repaint.
pub fn tick(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let fired = p(wb).spin_armed && !armed(wb);
    let mut redraw = false;
    if fired {
        let pr = p(wb);
        pr.spin_armed = false;
        pr.spin = (pr.spin + 1) % 12;
        pr.steps += 1;
        let now = Instant::now();
        pr.notes.retain(|_, n| n.2.is_none_or(|t| t > now));
        redraw = true;
        // long operations: a progress notification (once per operation)
        let long: Vec<(String, String)> = {
            let c = &wb.agent.custom;
            c.progress.since.iter().filter(|(k, t)| t.elapsed() >= TOAST_AFTER && !c.progress.toasted.contains(*k)).filter_map(|(k, _)| c.busy.get(k).map(|w| (k.clone(), w.clone()))).collect()
        };
        for (k, what) in long {
            p(wb).toasted.insert(k);
            // "Updating caveman@caveman…" (no Cancel: `ops::serve` cannot stop a CLI command)
            let rest = what.split_once(' ').map_or("", |x| x.1);
            wb.toasts.push_keyed(TOAST_KEY, Level::Info, &format!("{} {rest}\u{2026}", progressive(&what).trim_end_matches('\u{2026}')), vec![], true);
        }
    }
    if !any(wb) && !p(wb).toasted.is_empty() {
        p(wb).toasted.clear();
        wb.toasts.dismiss_key(TOAST_KEY);
        redraw = true;
    }
    if redraw || any(wb) {
        kick(wb, cx);
    }
    redraw
}

pub fn dump(wb: &Workbench) -> serde_json::Value {
    let pr = &wb.agent.custom.progress;
    serde_json::json!({
        "busy": any(wb),
        "armed": armed(wb),
        "steps": pr.steps, "arms": pr.arms,
        "optimistic": pr.optimistic,
        "notes": pr.notes.iter().map(|(k, n)| (k.clone(), serde_json::json!({"text": n.0, "error": n.1}))).collect::<serde_json::Map<_, _>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        assert_eq!(progressive("Update caveman@caveman"), "Updating\u{2026}");
        assert_eq!(progressive("Install plugin x"), "Installing\u{2026}");
        assert_eq!(done_word("Uninstall x"), "Uninstalled");
    }
}

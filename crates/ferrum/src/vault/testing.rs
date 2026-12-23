//! Test runs: one connection, a project, a template or all of them, its progress and Cancel;
//! dumped as `/vault/tests`.
//!
//! One run at a time. While it runs the view's thin progress bar shows (through
//! [`progress::any`], which asks [`running`]; the only timer is the view's `TIMER_SPIN`) and
//! the first row of the section says "Testing 37 of 156" with Cancel. Rows change as the
//! service's snapshots arrive. At the end the progress row goes and a note stays under the
//! header for [`progress::NOTE_FOR`]. [`start_run`] is the entry every bulk test goes through
//! (`vault.test`, and the import's "Test new keys first").

use super::tree::{CKind, CRow, CState};
use super::{Pending, fail, send, st};
use crate::agent::customize::progress;
use crate::notify::Level;
use crate::workbench::Workbench;
use ferrum_vault::model::Reference;
use ferrum_vault::service::{Command, Failure, FailureCode, Outcome, Snapshot};
use std::cell::RefCell;
use std::rc::Rc;
use ferrum_gfx::Cx;
use serde_json::{Value, json};
use std::time::Instant;

/// A second run asked for while one runs.
pub const IN_PROGRESS: &str = "A test run is in progress.";
/// Nothing to test in what was asked for.
const NOTHING: &str = "There are no connections to test.";
/// What a test run's note adds while settings are changed outside Ferrum.
pub const CONFIRMED_ONLY: &str = "tested with the confirmed settings";

/// The key of the note under the header in the view's notes.
const NOTE_KEY: &str = "vault.tests";

/// A run: its command's id and where it is.
#[derive(Clone, Debug, PartialEq)]
pub struct TestRun {
    pub run: u64,
    pub done: usize,
    pub total: usize,
    pub failed: usize,
    pub cancelled: bool,
    /// What it tests (a row's name, or "all connections").
    pub what: String,
}

/// The test runs' state.
#[derive(Default)]
pub struct Tests {
    /// The run in progress.
    pub current: Option<TestRun>,
    /// The last run that ended.
    pub last: Option<TestRun>,
}

/// What a run tests.
#[derive(Clone)]
pub struct Scope {
    pub refs: Vec<Reference>,
    /// A row's name, or "all connections".
    pub what: String,
}

/// What starts a run, and the command it sends.
pub enum Origin {
    /// `vault.test`: `Command::Test` of the scope.
    View,
    /// The import's "Test new keys first": `Command::ImportApply { import, test_first: true }`
    /// (the scope's references are the rows it tests); `then` gets the command's result after
    /// the run ended.
    /// `seen`: the digest of the review shown for it, if one was.
    Import { import: u64, seen: Option<String>, then: Pending },
}

/// Is a run in progress?
pub fn running(wb: &Workbench) -> bool {
    wb.agent.custom.vault.tests.current.is_some()
}

/// Start a bulk test (the vault must be usable: call it from `with_vault`). One run at a
/// time: while one runs this starts nothing (false) and says so; an import's `then` gets
/// that as `Invalid` [`IN_PROGRESS`] instead (as it gets a send that failed).
pub fn start_run(wb: &mut Workbench, cx: &mut Cx, scope: Scope, origin: Origin) -> bool {
    if running(wb) {
        match origin {
            Origin::View => wb.notify(Level::Info, IN_PROGRESS),
            // the import says it itself
            Origin::Import { then, .. } => then(wb, cx, Err(Failure { code: FailureCode::Invalid, message: IN_PROGRESS.into() })),
        }
        return false;
    }
    let total = scope.refs.len();
    let (command, then) = match origin {
        Origin::View => (Command::Test { refs: scope.refs }, None),
        Origin::Import { import, seen, then } => (Command::ImportApply { import, seen, test_first: true }, Some(then)),
    };
    // shared with the callback: when the command could not be sent, `then` still gets its
    // answer (the service stopped) instead of being dropped
    let then = Rc::new(RefCell::new(then));
    let mine = then.clone();
    let run = send(wb, command, move |wb, cx, r| {
        ended(wb, cx, &r);
        let then = mine.borrow_mut().take();
        match then {
            Some(then) => then(wb, cx, r),
            None => {
                if let Err(f) = r {
                    fail(wb, &f);
                }
            }
        }
    });
    if run == 0 {
        let then = then.borrow_mut().take();
        if let Some(then) = then {
            then(wb, cx, Err(Failure { code: FailureCode::Io, message: super::STOPPED.into() }));
        }
        return false;
    }
    st(wb).tests.current = Some(TestRun { run, done: 0, total, failed: 0, cancelled: false, what: scope.what });
    wb.agent.custom.progress.notes.remove(NOTE_KEY);
    progress::kick(wb, cx);
    true
}

/// The run ended (its result, or a failure such as the service stopping): the progress row
/// goes, the note says how it went, and the selected environment's log tail is read again.
fn ended(wb: &mut Workbench, cx: &mut Cx, r: &Result<Outcome, Failure>) {
    let Some(mut run) = st(wb).tests.current.take() else { return };
    // a test of a template changed outside Ferrum used the confirmed settings, not the files'
    let changed = st(wb).snap.as_deref().is_some_and(|s| s.drift.iter().any(|d| d.changed));
    let note = finish(&mut run, r).map(|t| if changed { format!("{t} ({CONFIRMED_ONLY})") } else { t });
    st(wb).tests.last = Some(run);
    if let Some(text) = note {
        wb.agent.custom.progress.notes.insert(NOTE_KEY.into(), (text, false, Some(Instant::now() + progress::NOTE_FOR)));
    }
    let selected = st(wb).tree.selected.clone();
    if selected.is_some() {
        super::log::selection_changed(wb, selected.as_deref());
    }
    // the spinner stops at its next step; the note's end is the one wake left
    progress::kick(wb, cx);
}

/// The run's last numbers from its result, and the note under the header: none for a
/// failure (shown by its toast) or an import that wrote (its own result says how it went).
fn finish(run: &mut TestRun, r: &Result<Outcome, Failure>) -> Option<String> {
    let Ok(Outcome::Tests { done, failed, cancelled }) = r else { return None };
    run.done = *done;
    run.failed = *failed;
    run.cancelled = *cancelled;
    Some(if *cancelled {
        format!("Cancelled after {done} of {}.", run.total)
    } else {
        format!("Tested {done}: {} passed, {failed} failed", done.saturating_sub(*failed))
    })
}

/// A run's progress (`Event::TestProgress`); `run` is the id of the command that started it.
pub fn on_progress(wb: &mut Workbench, run: u64, done: usize, total: usize, failed: usize) {
    if let Some(r) = st(wb).tests.current.as_mut().filter(|r| r.run == run) {
        r.done = done;
        r.total = total;
        r.failed = failed;
    }
}

/// The references a row key (`t:`, `p:`, `i:`; none: every instance) tests, or the
/// notification that says why there is nothing to test.
fn scope_of(snap: &Snapshot, key: Option<&str>) -> Result<Scope, String> {
    let c = &snap.connections;
    let (refs, what) = match key {
        Some(k) => (super::actions::refs_of(snap, k), k.get(2..).unwrap_or(k).to_string()),
        None => (c.instances.iter().map(|i| i.reference()).collect(), "all connections".to_string()),
    };
    // a template without a test request: its instances are left out (one key: said so)
    let untestable = |r: &Reference| c.template(&r.template).is_none_or(|t| t.test.is_none());
    let first_without = refs.iter().find(|r| untestable(r)).map(|r| r.template.clone());
    let refs: Vec<Reference> = refs.into_iter().filter(|r| !untestable(r)).collect();
    if refs.is_empty() {
        let name = first_without.or_else(|| key.and_then(|k| k.strip_prefix("t:")).filter(|t| c.template(t).is_some_and(|t| t.test.is_none())).map(str::to_string));
        return Err(match name {
            Some(t) => format!("{t} has no test request. Add one in Edit..."),
            None => NOTHING.into(),
        });
    }
    Ok(Scope { refs, what })
}

/// `vault.test {"key"?}`: through the vault, then a run of what the key names (no
/// key: every instance).
fn test(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    if running(wb) {
        wb.notify(Level::Info, IN_PROGRESS);
        return;
    }
    let key = a.get("key").and_then(Value::as_str).map(str::to_string);
    super::unlock::with_vault(wb, cx, move |wb, cx| {
        let Some(snap) = st(wb).snap.clone() else { return };
        match scope_of(&snap, key.as_deref()) {
            Ok(scope) => {
                start_run(wb, cx, scope, Origin::View);
            }
            Err(why) => wb.notify(Level::Info, &why),
        }
    });
}

/// `vault.cancelTests`: stop the run in progress (its queued tests change nothing).
fn cancel(wb: &mut Workbench) {
    let Some(run) = st(wb).tests.current.as_ref().map(|r| r.run) else { return };
    send(wb, Command::CancelTests { run }, |wb, _cx, r| {
        if let Err(f) = r {
            fail(wb, &f);
        }
    });
}

/// Register this part's commands: Test (palette: every instance) and Cancel.
pub fn register(wb: &mut Workbench) {
    use crate::commands::Command as Cmd;
    wb.commands.register(Cmd::new("vault.test", "Test Connections", test).category("Vault"));
    wb.commands.register(Cmd::new("vault.cancelTests", "Cancel Connection Tests", |wb, _cx, _| cancel(wb)).category("Vault"));
}

/// `/vault/tests`: the run in progress, else the last one's numbers (`running: false`).
pub fn dump(wb: &Workbench) -> Value {
    let t = &wb.agent.custom.vault.tests;
    let running = t.current.is_some();
    match t.current.as_ref().or(t.last.as_ref()) {
        Some(r) => json!({"running": running, "done": r.done, "total": r.total, "failed": r.failed, "cancelled": r.cancelled}),
        None => json!({"running": false, "done": 0, "total": 0, "failed": 0, "cancelled": false}),
    }
}

fn row(label: String, text: &str, command: Option<(&'static str, Value)>) -> CRow {
    CRow { kind: CKind::Progress, key: "progress".into(), indent: 0, label, text: text.into(), state: CState::None, count: None, expanded: None, on: None, command, part: None }
}

/// The first row of the section: the run in progress ("Testing 37 of 156", Cancel), else
/// the last run's note while it lasts.
pub fn progress_row(wb: &Workbench) -> Option<CRow> {
    if let Some(r) = &wb.agent.custom.vault.tests.current {
        return Some(row(format!("Testing {} of {}", r.done, r.total), "Cancel", Some(("vault.cancelTests", json!({})))));
    }
    let (text, _, until) = wb.agent.custom.progress.notes.get(NOTE_KEY)?;
    until.is_none_or(|u| u > Instant::now()).then(|| row(text.clone(), "", None))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run() -> TestRun {
        TestRun { run: 7, done: 37, total: 156, failed: 1, cancelled: false, what: "all connections".into() }
    }

    #[test]
    fn the_note_says_how_the_run_went() {
        let mut r = run();
        assert_eq!(finish(&mut r, &Ok(Outcome::Tests { done: 156, failed: 3, cancelled: false })).as_deref(), Some("Tested 156: 153 passed, 3 failed"));
        assert_eq!((r.done, r.failed, r.cancelled), (156, 3, false));
        let mut r = run();
        assert_eq!(finish(&mut r, &Ok(Outcome::Tests { done: 37, failed: 0, cancelled: true })).as_deref(), Some("Cancelled after 37 of 156."));
        assert!(r.cancelled);
    }

    #[test]
    fn a_failed_run_ends_without_a_note() {
        // the service stopping fails every callback once: the run ends, keeps its numbers
        let mut r = run();
        let stopped = Failure { code: FailureCode::Io, message: super::super::STOPPED.into() };
        assert_eq!(finish(&mut r, &Err(stopped)), None);
        assert_eq!(r, run());
    }
}

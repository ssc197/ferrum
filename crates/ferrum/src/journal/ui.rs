//! What the user sees of crash recovery: restore notifications (VS Code "hot exit" style,
//! non-modal), their buttons, the commands. Recovery restores TEXT only: it never runs a
//! command, opens a folder, changes trust or applies settings from a journal.

use super::restore::Restored;
use super::{Action, ScanEvent};
use crate::commands::{Command, CommandRegistry};
use crate::docs::bus::EditOrigin;
use crate::docs::{DocId, LoadState};
use crate::notify::{Level, ToastAction};
use crate::workbench::{OpenOptions, Workbench};
use ferrum_gfx::Cx;
use ferrum_text::oplog::{LossKind, RecoveryStatus};
use serde_json::{Value, json};
use std::path::PathBuf;

/// The notification texts (exact; tests and docs quote them).
pub fn restored_message(title: &str, lost: u64, partial: bool) -> String {
    if partial {
        format!(
            "Restored unsaved changes to '{title}' from a previous session. The recovery data was damaged: the last {lost} change record{} could not be restored.",
            if lost == 1 { "" } else { "s" }
        )
    } else {
        format!("Restored unsaved changes to '{title}' from a previous session.")
    }
}

pub fn stale_message(title: &str, copy: bool) -> String {
    if copy {
        format!("Unsaved changes to '{title}' from a previous session were not restored because the file changed on disk since.")
    } else {
        format!("Unsaved changes to '{title}' from a previous session could not be restored: the file changed on disk since and the recovery data holds no copy of the text.")
    }
}

pub fn untitled_message(title: &str) -> String {
    format!("Restored unsaved '{title}' from a previous session.")
}

pub fn newer_message(title: &str) -> String {
    format!("Recovery data for '{title}' was written by a newer version of Ferrum and was left untouched.")
}

fn token_arg(args: &Value) -> Option<u64> {
    args.get("token").and_then(Value::as_u64)
}

pub fn register(c: &mut CommandRegistry) {
    c.register(Command::new("ferrum.journal.keep", "Keep Restored Changes", |wb, _cx, args| {
        if let Some(t) = token_arg(args) {
            let _ = wb.journal.take_action(t);
        }
    }).hidden());
    c.register(Command::new("ferrum.journal.discard", "Discard Restored Changes", |wb, cx, args| {
        let Some(a) = token_arg(args).and_then(|t| wb.journal.take_action(t)) else { return };
        match a {
            Action::Restored { doc, disk } => discard_restored(wb, cx, doc, disk),
            Action::Copy { files, .. } => wb.journal.delete_files(files),
        }
    }).hidden());
    c.register(Command::new("ferrum.journal.compare", "Compare Restored Changes with Saved", |wb, cx, args| {
        if let Some(doc) = token_arg(args).and_then(|t| wb.journal.doc_of(t)) {
            wb.compare_with_disk(cx, doc);
        }
    }).hidden());
    c.register(Command::new("ferrum.journal.openCopy", "Open Recovered Copy", |wb, cx, args| {
        let Some(Action::Copy { text, files, title }) = token_arg(args).and_then(|t| wb.journal.take_action(t)) else { return };
        open_copy(wb, cx, text, files, &title);
    }).hidden());
    c.register(
        Command::new("ferrum.journal.deleteRecoveryData", "Delete Recovery Data", |wb, _cx, _args| {
            let n = wb.journal.delete_all(&wb.docs);
            wb.notify(Level::Info, &format!("Deleted {n} recovery data file{}.", if n == 1 { "" } else { "s" }));
        })
        .category("Developer"),
    );
}

/// Test-only commands (scripted mode).
pub fn register_test(c: &mut CommandRegistry) {
    c.register(Command::new("workbench.test.journalFlush", "Journal: Flush Now", |wb, _cx, _args| {
        wb.journal.flush(&mut wb.docs, true);
    }).test_only());
    c.register(Command::new("workbench.test.crashAt", "Journal: Crash At", |_wb, _cx, args| {
        super::faults::arm(args.get("point").and_then(Value::as_str));
    }).test_only());
}

fn discard_restored(wb: &mut Workbench, _cx: &mut Cx, doc: DocId, disk: Option<ferrum_text::Rope>) {
    let Some(d) = wb.docs.get(doc) else { return };
    if d.path().is_none() {
        // A restored untitled document: discarding it closes it (and deletes its journal).
        wb.close_doc_views(doc);
        return;
    }
    let Some(disk) = disk else { return };
    if let Err(e) = wb.replace_text(doc, &disk, EditOrigin::Reload) {
        log::warn!("discard restored changes: {e}");
        return;
    }
    wb.docs.mark_clean(doc);
    wb.journal.disk_synced(&mut wb.docs, doc);
}

fn open_copy(wb: &mut Workbench, cx: &mut Cx, text: String, files: Vec<PathBuf>, title: &str) {
    let id = wb.docs.new_untitled();
    wb.journal.loaded(&mut wb.docs, id);
    if let Err(e) = wb.apply_edits(id, &[(0..0, text)], EditOrigin::Command, None, crate::workbench::UndoGroup::Separate) {
        log::warn!("recovered copy of {title}: {e}");
    }
    wb.journal.adopt(&mut wb.docs, id, files, Some(ferrum_text::Rope::new()));
    wb.open_doc(cx, id, OpenOptions { preview: false, ..Default::default() });
}

/// Scan results (on wake). Returns whether something visible changed.
pub fn on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let evs = wb.journal.take_scan_events();
    let any = !evs.is_empty();
    for ev in evs {
        match ev {
            ScanEvent::OpenFile(p) => {
                if wb.docs.by_path(&p).is_none() {
                    // The loader recovers it (and the notification follows its load).
                    wb.open_file(cx, &p, OpenOptions { preview: false, ..Default::default() });
                }
            }
            ScanEvent::Untitled(r) => restore_untitled(wb, cx, *r),
            // Kept untouched until that host is connected (`remote_recoveries`).
            ScanEvent::OpenRemote(key) => {
                if !wb.pending_remote_recovery.contains(&key) {
                    wb.pending_remote_recovery.push(key);
                }
                open_remote_recoveries(wb, cx);
            }
        }
    }
    any
}

/// Leftover journals of remote documents (found by the startup scan) whose host is the
/// window's CONNECTED host: open those documents — the loader recovers them against the
/// bytes the server sends, and the usual notification follows. Journals of other hosts
/// (or while disconnected) are never touched: the deletion invariant holds (only the
/// user's choice, a durable save or a verified covering journal delete one).
pub fn open_remote_recoveries(wb: &mut Workbench, cx: &mut Cx) {
    if wb.pending_remote_recovery.is_empty() || wb.docs.remote_generation().is_none() {
        return;
    }
    let Some(r) = wb.host.remote() else { return };
    let prefix = format!("{}:", r.key_prefix());
    let (mine, rest): (Vec<String>, Vec<String>) = std::mem::take(&mut wb.pending_remote_recovery).into_iter().partition(|k| k.starts_with(&prefix));
    wb.pending_remote_recovery = rest;
    for key in mine {
        let Some(p) = crate::host::launch::percent_decoded_path(&key[prefix.len()..]) else { continue };
        if wb.docs.by_remote(&p).is_none() {
            log::info!("journal: reopening {key} to recover it");
            wb.open_host_file(cx, &crate::host::HostPath::Remote(p), OpenOptions { preview: false, ..Default::default() });
        }
    }
}

fn restore_untitled(wb: &mut Workbench, cx: &mut Cx, mut r: Restored) {
    let Some(mut buffer) = r.buffer.take() else {
        if !r.kept.is_empty() {
            wb.notify(Level::Info, &newer_message("Untitled"));
        }
        wb.journal.delete_files(r.old_files);
        return;
    };
    let id = wb.docs.new_untitled();
    buffer.tab_width = wb.docs.tab_width;
    let Some(d) = wb.docs.get_mut(id) else { return };
    d.buffer = buffer;
    d.load = LoadState::Ready;
    let title = d.title();
    let token = wb.journal.adopt(&mut wb.docs, id, std::mem::take(&mut r.old_files), r.start_rope.take());
    wb.open_doc(cx, id, OpenOptions { preview: false, ..Default::default() });
    let lost = r.lost_records;
    let msg = if r.status == RecoveryStatus::Partial { restored_message(&title, lost, true) } else { untitled_message(&title) };
    record(wb, &title, &r, &msg);
    let key = format!("journal.restore.{id}");
    wb.toasts.push_keyed(
        &key,
        if r.status == RecoveryStatus::Partial { Level::Warning } else { Level::Info },
        &msg,
        vec![ToastAction::new("Keep", "ferrum.journal.keep", json!({"token": token})), ToastAction::new("Discard", "ferrum.journal.discard", json!({"token": token}))],
        true,
    );
    log::info!("{msg}");
}

fn record(wb: &mut Workbench, title: &str, r: &Restored, msg: &str) {
    let lost = r.recovery.as_ref().and_then(|x| x.lost.as_ref()).map(|l| format!("{:?}", l.kind));
    let ops = r.recovery.as_ref().map_or(0, |x| x.ops.len());
    wb.journal.restored.push(json!({
        "title": title,
        "status": format!("{:?}", r.status),
        "lost": lost,
        "lostRecords": r.lost_records,
        "ops": ops,
        "message": msg,
    }));
}

/// A file whose leftover journals were recovered by the loader (`StoreEvent::Recovered`).
pub fn recovered(wb: &mut Workbench, _cx: &mut Cx, doc: DocId, mut r: Restored) {
    let title = wb.docs.get(doc).map(|d| d.title()).unwrap_or_default();
    let key = format!("journal.restore.{doc}");
    if !r.kept.is_empty() {
        wb.notify(Level::Info, &newer_message(&title));
    }
    match r.status {
        RecoveryStatus::Exact | RecoveryStatus::Partial if r.recovery.is_some() => {
            let partial = r.status == RecoveryStatus::Partial;
            let msg = restored_message(&title, r.lost_records, partial);
            record(wb, &title, &r, &msg);
            let token = wb.journal.adopt(&mut wb.docs, doc, std::mem::take(&mut r.old_files), r.start_rope.take());
            wb.toasts.push_keyed(
                &key,
                if partial { Level::Warning } else { Level::Info },
                &msg,
                vec![
                    ToastAction::new("Keep", "ferrum.journal.keep", json!({"token": token})),
                    ToastAction::new("Discard", "ferrum.journal.discard", json!({"token": token})),
                    ToastAction::new("Compare with Saved", "ferrum.journal.compare", json!({"token": token})),
                ],
                true,
            );
            log::info!("{msg}");
        }
        RecoveryStatus::StaleOrForeign => {
            let copy = r.copy.take();
            let msg = stale_message(&title, copy.is_some());
            record(wb, &title, &r, &msg);
            match copy {
                Some(text) => {
                    let token = wb.journal.hold_copy(text, std::mem::take(&mut r.old_files), title.clone());
                    wb.toasts.push_keyed(
                        &key,
                        Level::Warning,
                        &msg,
                        vec![
                            ToastAction::new("Open Recovered Copy", "ferrum.journal.openCopy", json!({"token": token})),
                            ToastAction::new("Discard", "ferrum.journal.discard", json!({"token": token})),
                        ],
                        true,
                    );
                }
                None => {
                    wb.journal.delete_files(std::mem::take(&mut r.old_files));
                    wb.toasts.push_keyed(&key, Level::Warning, &msg, Vec::new(), true);
                }
            }
            log::warn!("{msg}");
        }
        _ => {
            // Nothing to restore (closed cleanly, or the text equals the file).
            if r.recovery.as_ref().and_then(|x| x.lost.as_ref()).is_some_and(|l| !matches!(l.kind, LossKind::TornTail { .. } | LossKind::IncompleteBatch { .. })) {
                log::warn!("journal of '{title}': nothing restorable ({:?})", r.recovery.as_ref().and_then(|x| x.lost.clone()));
            }
            wb.journal.delete_files(std::mem::take(&mut r.old_files));
        }
    }
}

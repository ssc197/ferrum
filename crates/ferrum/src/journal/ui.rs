//! What the user sees of crash recovery: restore notifications (VS Code "hot exit" style,
//! non-modal), their buttons, the leftover list, the commands, the "Recovery off" status
//! item. Recovery restores TEXT only: it never runs a command, opens a folder, changes trust
//! or applies settings from a journal.

use super::restore::{CopyWhy, KeptWhy, Restored};
use super::store::{Choice, Reason, UserProof};
use super::{Action, Leftover, ScanEvent};
use crate::commands::{Command, CommandRegistry};
use crate::docs::bus::EditOrigin;
use crate::docs::{DocId, LoadState};
use crate::modal::Modal;
use crate::notify::{Level, ToastAction};
use crate::quick_input::QuickItem;
use crate::statusbar::StatusItem;
use crate::workbench::{OpenOptions, Workbench};
use ferrum_gfx::Cx;
use ferrum_text::oplog::RecoveryStatus;
use serde_json::{Value, json};

// ---------------------------------------------------------------- texts (exact; tests and docs quote them)

pub fn restored_message(title: &str, lost: u64, partial: bool) -> String {
    if partial && lost == 0 {
        // (How much is missing is not known: e.g. the damaged original was removed since.)
        format!("Restored unsaved changes to '{title}' from a previous session. The recovery data was damaged: some of the last changes may be missing.")
    } else if partial {
        format!(
            "Restored unsaved changes to '{title}' from a previous session. The recovery data was damaged: the last {lost} change record{} could not be restored.",
            if lost == 1 { "" } else { "s" }
        )
    } else {
        format!("Restored unsaved changes to '{title}' from a previous session.")
    }
}

/// A copy is offered (the text may not be applied to the file).
pub fn copy_message(title: &str, why: &CopyWhy, damaged: bool) -> String {
    let base = match why {
        CopyWhy::Changed => format!("Unsaved changes to '{title}' from a previous session were not restored because the file on disk is not the one they were made to (it changed since, or a save of it was interrupted). You can open them as a copy."),
        CopyWhy::Missing => format!("'{title}' no longer exists. Its unsaved changes from a previous session can be opened as a copy."),
        CopyWhy::OtherSession => format!("Another Ferrum session also had unsaved changes to '{title}'. They were not applied to the file; you can open them as a copy."),
        CopyWhy::EditedHere => format!("Unsaved changes from a previous session were found for '{title}' (made to a file with the same contents), but you had already edited it here, so they were not applied. You can open them as a copy."),
        CopyWhy::Moved(p) => format!(
            "Unsaved changes from a previous session belong to '{}' (it was renamed or saved under that name). You can open them as a copy.",
            p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
        ),
        CopyWhy::Salvaged { records, whole: true } => format!(
            "Part of the recovery data of '{title}' is damaged. A later complete version of its text was found after the damage ({records} intact record{}); it can be opened as a copy. Changes made after that version, if any, are offered separately.",
            if *records == 1 { "" } else { "s" }
        ),
        CopyWhy::Salvaged { records, whole: false } => format!(
            "Part of the recovery data of '{title}' is damaged: {records} intact change record{} after the damage could not be applied. The text they insert can be opened as a copy (fragments, not a complete version).",
            if *records == 1 { "" } else { "s" }
        ),
        CopyWhy::Ambiguous => format!("The recovery data of '{title}' has conflicting history links. Nothing was applied or deleted; this version of the unsaved changes can be opened as a copy."),
    };
    if damaged && !matches!(why, CopyWhy::Salvaged { .. }) { format!("{base} The recovery data was damaged: the last changes may be missing.") } else { base }
}

/// Damaged recovery data of which nothing can be read: kept.
pub fn unreadable_message(title: &str) -> String {
    format!("Recovery data for '{title}' is damaged and cannot be read. It was kept untouched; Discard deletes it.")
}

/// Journals kept untouched because their text cannot be rebuilt now.
pub fn kept_message(title: &str, missing: bool) -> String {
    if missing {
        format!("Unsaved changes for '{title}' exist but cannot be applied because the original file is missing; they will be restored if the file reappears.")
    } else {
        format!("Unsaved changes for '{title}' exist but cannot be applied because the file changed on disk since and the recovery data holds no copy of the text; they are kept and will be restored if the file returns to that version.")
    }
}

pub fn unreachable_message(title: &str, why: &str) -> String {
    format!("Unsaved changes for '{title}' from a previous session were kept untouched: the file cannot be reached ({why}). They will be offered when it can be reached again (reopen it, or run 'Check for Recoverable Files').")
}

pub fn untitled_message(title: &str) -> String {
    format!("Restored unsaved '{title}' from a previous session.")
}

pub fn newer_message(title: &str) -> String {
    format!("Recovery data for '{title}' was written by a newer version of Ferrum and was left untouched.")
}

pub fn live_elsewhere_message(title: &str) -> String {
    format!("'{title}': This file has unsaved changes in another Ferrum window. This window shows the version on disk.")
}

pub fn unavailable_message(title: &str, why: &str) -> String {
    format!("Crash recovery is not available for '{title}': {why}.")
}

pub fn deleted_message(removed: usize, in_use: usize) -> String {
    let mut s = format!("Deleted {removed} recovery data file{}.", if removed == 1 { "" } else { "s" });
    if in_use > 0 {
        s.push_str(&format!(" {in_use} file{} in use by another Ferrum window {} kept.", if in_use == 1 { "" } else { "s" }, if in_use == 1 { "was" } else { "were" }));
    }
    s
}

/// The result of "Delete Recovery Data", as it really happened: files removed (this
/// window's dropped histories included), kept because another window uses them, that could
/// not be removed, and documents of this window whose history could not be removed.
pub fn deleted_report(removed: usize, in_use: usize, failed: usize, history: &[(String, String)]) -> String {
    let mut s = deleted_message(removed, in_use);
    if failed > 0 {
        s.push_str(&format!(" {failed} file{} could not be deleted.", if failed == 1 { "" } else { "s" }));
    }
    for (title, why) in history {
        s.push_str(&format!(" The history of '{title}' could not be removed: {why}."));
    }
    s
}

/// The work a file's recovery data holds is already open as a copy (exact text).
pub fn already_open_message(title: &str, copy: &str) -> String {
    format!("Unsaved changes to '{title}' from a previous session are already open as a copy ('{copy}'); they were not restored a second time.")
}

pub fn leftovers_message(n: usize) -> String {
    if n == 1 { "1 file has unsaved changes from a previous session.".into() } else { format!("{n} files have unsaved changes from a previous session.") }
}

fn token_arg(args: &Value) -> Option<u64> {
    args.get("token").and_then(Value::as_u64)
}

pub fn register(c: &mut CommandRegistry) {
    c.register(Command::new("ferrum.journal.keep", "Keep Restored Changes", |wb, _cx, args| {
        if let Some(t) = token_arg(args)
            && let Some(Action::Restored { doc, .. }) = wb.journal.take_action(t)
        {
            wb.journal.decide(doc);
        }
    }).hidden());
    c.register(Command::new("ferrum.journal.discard", "Discard Restored Changes", |wb, cx, args| {
        let Some(a) = token_arg(args).and_then(|t| wb.journal.take_action(t)) else { return };
        match a {
            Action::Restored { doc, disk } => discard_restored(wb, cx, doc, disk),
            // This copy is decided; a shared original goes only when every copy of it is.
            Action::Copy { token, files, origin, key, .. } => wb.journal.copy_discarded(token, origin, files, key),
            Action::Kept { files } => wb.journal.remove_unlocked(files, Reason::User(UserProof::pressed(Choice::Discard))),
            Action::Leftover(_) => {} // (the unreachable notice offers no Discard)
        }
    }).hidden());
    c.register(Command::new("ferrum.journal.learnMore", "Crash Recovery: Learn More", |wb, cx, _| learn_more(wb, cx)).category("File"));
    c.register(Command::new("ferrum.journal.compare", "Compare Restored Changes with Saved", |wb, cx, args| {
        if let Some(doc) = token_arg(args).and_then(|t| wb.journal.doc_of(t)) {
            wb.compare_with_disk(cx, doc);
        }
    }).hidden());
    c.register(Command::new("ferrum.journal.openCopy", "Open Recovered Copy", |wb, cx, args| {
        match token_arg(args).and_then(|t| wb.journal.take_action(t)) {
            Some(Action::Copy { token, text, files, title, untitled, origin, key }) => open_copy(wb, cx, text, files, 0, &title, untitled, (Some(token), origin, key)),
            // An unreachable file's leftover: read from its journal (snapshot) on a worker.
            Some(Action::Leftover(l)) => wb.journal.recover_leftover(&l, true),
            _ => {}
        }
    }).hidden());
    c.register(Command::new("ferrum.journal.review", "Review Recoverable Files", |wb, _cx, _args| review(wb)).category("File"));
    c.register(Command::new("ferrum.journal.checkRecoverable", "Check for Recoverable Files", |wb, _cx, _args| {
        wb.journal.check_now();
        wb.toasts.dismiss_key("journal.leftovers");
    }).category("File"));
    c.register(Command::new("ferrum.journal.retry", "Retry Crash Recovery", |wb, _cx, _args| {
        wb.journal.retry(&wb.docs);
    }).hidden());
    // "Retry" on the result of a Delete Recovery Data that partly failed: the user's press
    // repeats exactly what failed in the deletion they confirmed (the token's scope), once.
    c.register(Command::new("ferrum.journal.deleteRecoveryDataRetry", "Retry Delete Recovery Data", |wb, _cx, args| {
        // (Without a token — the palette / a script — the latest failed result's scope.)
        if let Some(t) = token_arg(args).or_else(|| wb.journal.latest_retry_delete()) {
            wb.journal.retry_delete_recovery_data(&mut wb.docs, t);
        }
    }).hidden());
    c.register(
        Command::new("ferrum.journal.deleteRecoveryData", "Delete Recovery Data", |wb, cx, _args| {
            let live = wb.journal.live_count();
            let detail = if live > 0 {
                format!("Unsaved changes from previous sessions that were not restored will be lost. Other Ferrum windows keep theirs. The {live} document{} with unsaved changes in this window stay{} protected: {} recovery data is rewritten from {} current text.", if live == 1 { "" } else { "s" }, if live == 1 { "s" } else { "" }, if live == 1 { "its" } else { "their" }, if live == 1 { "its" } else { "their" })
            } else {
                "Unsaved changes from previous sessions that were not restored will be lost. Other Ferrum windows keep theirs.".to_string()
            };
            // Remote leftovers whose host is not connected are included (and counted in the
            // result): say so.
            let remote = remote_pending_summary(wb);
            let detail = if remote.is_empty() { detail } else { format!("{detail} {}", remote_delete_note(&remote)) };
            wb.show_modal(
                Modal::new("Delete all crash recovery data?", &detail, &["Delete", "Cancel"], 1, |wb, _cx, c| {
                    if c == 0 {
                        wb.journal.delete_recovery_data(&mut wb.docs);
                        wb.pending_remote_recovery.clear(); // (deleted with the rest)
                        wb.toasts.dismiss_key("journal.leftovers");
                    }
                })
                .irreversible(0),
            );
            cx.request_redraw();
        })
        .category("Developer"),
    );
}

/// Test-only commands (scripted mode).
pub fn register_test(c: &mut CommandRegistry) {
    c.register(Command::new("workbench.test.journalFlush", "Journal: Flush Now", |wb, cx, _args| {
        wb.journal.flush(&mut wb.docs, true);
        // What the writer answered is handled as the event loop would (a wake).
        on_wake(wb, cx);
    }).test_only());
    c.register(Command::new("workbench.test.holdSaves", "Hold Saves After Their Hooks", |wb, _cx, _args| {
        wb.test_hold_saves = true;
    }).test_only());
    c.register(Command::new("workbench.test.resumeSaves", "Resume Held Saves", |wb, cx, _args| {
        wb.test_hold_saves = false;
        let ids: Vec<DocId> = wb.save_requests.keys().copied().collect();
        for id in ids {
            wb.resume_save(cx, id);
        }
        wb.pump_lanes(cx);
    }).test_only());
    c.register(Command::new("workbench.test.crashAt", "Journal: Crash At", |_wb, _cx, args| {
        super::faults::arm(args.get("point").and_then(Value::as_str));
    }).test_only());
    // Act on the leftover list without the picker: {"index": i, "action": "restore" | "copy" | "discard" | "discardAll"}.
    c.register(Command::new("workbench.test.leftover", "Journal: Leftover Action", |wb, cx, args| {
        let i = args.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
        match args.get("action").and_then(Value::as_str).unwrap_or("") {
            "discardAll" => discard_all(wb),
            a => leftover_action(wb, cx, i, a),
        }
    }).test_only());
}

fn discard_restored(wb: &mut Workbench, _cx: &mut Cx, doc: DocId, disk: Option<ferrum_text::Rope>) {
    let Some(d) = wb.docs.get(doc) else { return };
    if !d.is_file() {
        // A restored untitled document: discarding it closes it (and deletes its journal:
        // this "Discard" press is the proof).
        wb.journal.discard_pressed(&wb.docs, doc);
        wb.close_doc_views(doc);
        wb.journal.expire_presses(&[doc]);
        return;
    }
    let Some(disk) = disk else { return };
    if let Err(e) = wb.replace_text(doc, &disk, EditOrigin::Reload) {
        log::warn!("discard restored changes: {e}");
        let t = d_title(wb, doc);
        wb.notify(Level::Warning, &format!("The restored changes of '{t}' could not be discarded ({e}); they are kept."));
        return;
    }
    // Clean only when the text now IS the file's as loaded (a fact, never an assertion).
    if !wb.docs.mark_clean(doc) {
        let t = d_title(wb, doc);
        wb.notify(Level::Warning, &format!("'{t}' was put back to the text it was opened with, which is not the file's text on disk any more: it stays unsaved, and its recovery data is kept."));
        return;
    }
    wb.journal.discarded(&mut wb.docs, doc);
}

fn d_title(wb: &Workbench, doc: DocId) -> String {
    wb.docs.get(doc).map(|d| d.title()).unwrap_or_default()
}

/// What a copy being opened is: the notification it came from, the shared original it
/// holds, its identity.
type CopyRef = (Option<u64>, Option<u64>, (u64, u8));

#[allow(clippy::too_many_arguments)]
fn open_copy(wb: &mut Workbench, cx: &mut Cx, text: String, files: Vec<super::store::Target>, tail_salt: u64, title: &str, untitled: u32, copy: CopyRef) {
    let (token, origin, key) = copy;
    // The same work is never opened twice: the copy already open is shown.
    if key.0 != 0
        && let Some(doc) = wb.journal.open_copy_of(key, &wb.docs)
    {
        if let Some(t) = token {
            let _ = wb.journal.copy_superseded_by(t, doc);
        }
        if !files.is_empty() {
            wb.journal.copy_holds(doc, files);
        }
        wb.open_doc(cx, doc, OpenOptions { preview: false, ..Default::default() });
        return;
    }
    let id = if untitled > 0 { wb.docs.new_untitled_numbered(untitled) } else { wb.docs.new_untitled() };
    wb.journal.loaded(&mut wb.docs, id);
    // (Before its journal starts: every segment carries the copy's identity.)
    wb.journal.copy_opened(token, origin, id, key);
    if let Err(e) = wb.apply_edits(id, &[(0..0, text)], EditOrigin::Command, None, crate::workbench::UndoGroup::Separate) {
        log::warn!("recovered copy of {title}: {e}");
    }
    let _ = wb.journal.adopt(&mut wb.docs, id, files, tail_salt, Some(ferrum_text::Rope::new()), false);
    // A copy the user asked for: it is theirs (an untitled buffer is never auto-saved).
    wb.journal.decide(id);
    wb.open_doc(cx, id, OpenOptions { preview: false, ..Default::default() });
}

/// Background results (on wake). Returns whether something visible changed.
pub fn on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let mut any = wb.journal.on_events(&wb.docs);
    for n in wb.journal.take_notices() {
        any = true;
        let mut actions = Vec::new();
        if n.retry {
            actions.push(ToastAction::new("Retry", "ferrum.journal.retry", json!({})));
        }
        if n.check {
            actions.push(ToastAction::new("Check for Recoverable Files", "ferrum.journal.checkRecoverable", json!({})));
        }
        if let Some(t) = n.retry_delete {
            actions.push(ToastAction::new("Retry", "ferrum.journal.deleteRecoveryDataRetry", json!({"token": t})));
        }
        let level = if n.warning { Level::Warning } else { Level::Info };
        if actions.is_empty() {
            wb.notify(level, &n.text);
        } else {
            log::warn!("{}", n.text);
            wb.toasts.push_keyed(&format!("journal.notice.{}", n.text), level, &n.text, actions, true);
        }
    }
    let evs = wb.journal.take_scan_events();
    let t0 = (!evs.is_empty()).then(std::time::Instant::now);
    let mut listed = false;
    for ev in evs {
        any = true;
        match ev {
            ScanEvent::OpenFile(p) => {
                if wb.docs.by_path(&p).is_none() {
                    // The loader recovers it (and the notification follows its load).
                    wb.open_file(cx, &p, OpenOptions { preview: false, ..Default::default() });
                }
            }
            ScanEvent::Untitled(r) => restore_untitled(wb, cx, *r),
            // Kept untouched until that host is connected (`open_remote_recoveries`).
            ScanEvent::OpenRemote(key) => {
                if !wb.pending_remote_recovery.contains(&key) {
                    wb.pending_remote_recovery.push(key);
                }
                open_remote_recoveries(wb, cx);
            }
            ScanEvent::Listed(v) => {
                // Listed whether or not a tab for the old path is open (an open document
                // whose load restores the work holds its journals: they are not listed).
                // Remote leftovers of THIS window's host, connected now, are opened instead
                // (`open_remote_recoveries`; it also drops them from the list when the host
                // connects later). A host that cannot connect: they stay listed.
                let own = wb.host.remote().map(|r| r.key_prefix()).filter(|_| wb.docs.remote_generation().is_some());
                wb.journal.leftovers.extend(v.into_iter().filter(|l| !l.remote.as_deref().zip(own.as_deref()).is_some_and(|(k, p)| super::remote_key_matches(k, p))));
                listed = true;
            }
            ScanEvent::Copy { r, title, keep } => copy_from_list(wb, cx, *r, &title, keep),
            ScanEvent::Moved { doc, r } => moved_restore(wb, cx, doc, *r),
            ScanEvent::Done { more } => {
                wb.journal.scan_done = true;
                // Told once per session (not only logged).
                if more && !wb.journal.scan_limit_told {
                    wb.journal.scan_limit_told = true;
                    let msg = scan_limit_message(super::SCAN_MAX_DIRS);
                    log::warn!("{msg}");
                    wb.toasts.push_keyed("journal.scanLimit", Level::Warning, &msg, vec![ToastAction::new("Check for Recoverable Files", "ferrum.journal.checkRecoverable", json!({}))], true);
                }
                // A file opened before the scan finished may be where a leftover's file
                // moved to.
                wb.journal.check_moved(&wb.docs);
                listed = true;
            }
        }
    }
    if listed {
        leftovers_toast(wb);
    }
    if let Some(t0) = t0 {
        wb.journal.scan_ui_nanos += t0.elapsed().as_nanos() as u64;
    }
    status(wb);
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
    let prefix = r.key_prefix();
    // The distribution name compares case-insensitively (an older key spelt `wsl+ubuntu`
    // is the same distribution): its journals are found by lookup, never renamed.
    let (mine, rest): (Vec<String>, Vec<String>) = std::mem::take(&mut wb.pending_remote_recovery).into_iter().partition(|k| super::remote_key_matches(k, &prefix));
    wb.pending_remote_recovery = rest;
    wb.journal.leftovers.retain(|l| !l.remote.as_ref().is_some_and(|k| mine.contains(k)));
    for key in mine {
        let Some(p) = crate::host::launch::percent_decoded_path(&key[prefix.len() + 1..]) else { continue };
        if let Some(i) = wb.docs.remote_ident.clone() {
            let now = i.key_of(&p);
            if now != key {
                wb.docs.remote_key_alias.insert(now, key.clone());
            }
        }
        if wb.docs.by_remote(&p).is_none() {
            log::info!("journal: reopening {key} to recover it");
            wb.open_host_file(cx, &crate::host::HostPath::Remote(p), OpenOptions { preview: false, ..Default::default() });
        }
    }
}

/// The "Recovery off" status item while some document is not protected.
fn status(wb: &mut Workbench) {
    let off = wb.journal.unprotected(&wb.docs);
    if off.is_empty() {
        if wb.status.get("status.journal").is_some() {
            wb.status.remove("status.journal");
        }
        return;
    }
    let tip = format!("Crash recovery is off for: {}. Click to retry.", crate::pathfmt::path_list(&off, 10));
    wb.status.set(StatusItem::new("status.journal", "Recovery off").left(5).icon(crate::icons::Icon::Warning).command("ferrum.journal.retry").tooltip(&tip));
}

/// Remote leftovers waiting for their host (`wsl+<distro>:<path>` keys): (distro, count).
fn remote_pending_summary(wb: &Workbench) -> Vec<(String, usize)> {
    let mut v: Vec<(String, usize)> = Vec::new();
    for k in &wb.pending_remote_recovery {
        let distro = k.strip_prefix("wsl+").or_else(|| k.strip_prefix("test+")).and_then(|r| r.split(':').next()).unwrap_or(k).to_string();
        match v.iter_mut().find(|(d, _)| *d == distro) {
            Some(e) => e.1 += 1,
            None => v.push((distro, 1)),
        }
    }
    v
}

/// The Review list's line for a host's remote leftovers (exact text).
pub fn remote_pending_line(distro: &str, n: usize) -> String {
    // (they can be opened as a copy without connecting; connecting restores them.)
    format!("{n} file{} in WSL: {distro} (not connected: Review… opens a copy now; connecting restores {})", if n == 1 { "" } else { "s" }, if n == 1 { "it" } else { "them" })
}

/// More leftover folders than one scan looks at (exact text).
pub fn scan_limit_message(max: usize) -> String {
    format!("More recovery data was found than one check looks at ({max} folders). Review these, then run 'Check for Recoverable Files' again for the rest.")
}

/// What Delete Recovery Data's confirmation adds for remote leftovers (exact text).
pub fn remote_delete_note(remote: &[(String, usize)]) -> String {
    let n: usize = remote.iter().map(|r| r.1).sum();
    let hosts: Vec<String> = remote.iter().map(|r| format!("WSL: {}", r.0)).collect();
    format!("This includes the recovery data of {n} file{} in {}, which is not connected now.", if n == 1 { "" } else { "s" }, hosts.join(", "))
}

fn leftovers_toast(wb: &mut Workbench) {
    let n = wb.journal.leftovers.len();
    if n == 0 {
        let remote = remote_pending_summary(wb);
        if remote.is_empty() || wb.docs.remote_generation().is_some() {
            wb.toasts.dismiss_key("journal.leftovers");
        } else {
            let text: Vec<String> = remote.iter().map(|(d, n)| remote_pending_line(d, *n)).collect();
            first_recovery_note(wb);
            wb.toasts.push_summary("journal.leftovers", Level::Info, &format!("Unsaved changes from a previous session: {}.", text.join("; ")), vec![ToastAction::new("Review…", "ferrum.journal.review", json!({}))]);
        }
        return;
    }
    first_recovery_note(wb);
    // the one place that offers Review… for the leftovers: a summary, kept in view while
    // per-file notices (a restored file that cannot be reached, …) come and go
    wb.toasts.push_summary("journal.leftovers", Level::Info, &leftovers_message(n), vec![ToastAction::new("Review…", "ferrum.journal.review", json!({}))]);
}

fn when(ms: u64) -> String {
    let now = super::now_ms();
    let s = now.saturating_sub(ms) / 1000;
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86_400 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86_400),
    }
}

/// "Review…": the leftover list (file, when, status); then the actions of the one picked.
fn review(wb: &mut Workbench) {
    let mut items = Vec::new();
    if !wb.journal.leftovers.is_empty() {
        items.push(QuickItem { label: "Discard All…".into(), detail: format!("Delete the unsaved changes of all {} files", wb.journal.leftovers.len()), id: "all".into(), ..Default::default() });
    }
    for (i, l) in wb.journal.leftovers.iter().enumerate() {
        items.push(QuickItem {
            label: l.title.clone(),
            description: format!("{} · {}", when(l.when_ms), l.status.label()),
            detail: l.path.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
            id: i.to_string(),
            ..Default::default()
        });
    }
    // (Remote leftovers of a host that is not connected are entries of their own: "WSL: X —
    // not connected", Open Recovered Copy / Discard.)
    crate::quick_input::open_pick(wb, "Unsaved changes from a previous session", items, |wb, _cx, item| {
        if item.id == "all" {
            confirm_discard_all(wb);
            return;
        }
        let Ok(i) = item.id.parse::<usize>() else { return };
        let Some(l) = wb.journal.leftovers.get(i) else { return };
        if !l.status.can_restore() && !l.status.can_copy() {
            // Discard is the only action: never one Enter away (Cancel is the default).
            confirm_discard_one(wb, i);
            return;
        }
        let mut acts = Vec::new();
        if l.status.can_restore() {
            acts.push(QuickItem { label: "Restore".into(), id: "restore".into(), ..Default::default() });
        }
        if l.status.can_copy() {
            acts.push(QuickItem { label: "Open Recovered Copy".into(), id: "copy".into(), ..Default::default() });
        }
        acts.push(QuickItem { label: "Discard".into(), detail: "Delete these unsaved changes".into(), id: "discard".into(), ..Default::default() });
        let title = l.title.clone();
        // A remote leftover's Discard is confirmed (its host cannot be asked).
        let confirm = l.remote.is_some();
        crate::quick_input::open_pick(wb, &title, acts, move |wb, cx, a| {
            if confirm && a.id == "discard" {
                confirm_discard_one(wb, i);
            } else {
                leftover_action(wb, cx, i, &a.id)
            }
        });
    });
}

/// The confirmation of a leftover whose only action is Discard (Cancel is the default).
fn confirm_discard_one(wb: &mut Workbench, i: usize) {
    let Some(l) = wb.journal.leftovers.get(i) else { return };
    let dir = l.dir.clone();
    wb.show_modal(
        Modal::new(
            &format!("Discard the unsaved changes of '{}' from a previous session?", l.title),
            &format!("{}. Their recovery data is deleted. This cannot be undone.", capitalize(&l.status.label())),
            &["Discard", "Cancel"],
            1,
            move |wb, cx, c| {
                // The list may have changed meanwhile: act on the same entry.
                if c == 0
                    && let Some(i) = wb.journal.leftovers.iter().position(|l| l.dir == dir)
                {
                    leftover_action(wb, cx, i, "discard");
                }
            },
        )
        .irreversible(0),
    );
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn confirm_discard_all(wb: &mut Workbench) {
    let n = wb.journal.leftovers.len();
    wb.show_modal(
        Modal::new(
            &format!("Discard the unsaved changes of {n} file{} from a previous session?", if n == 1 { "" } else { "s" }),
            "Their recovery data is deleted. This cannot be undone.",
            &["Discard All", "Cancel"],
            1,
            |wb, _cx, c| {
                if c == 0 {
                    discard_all(wb);
                }
            },
        )
        .irreversible(0),
    );
}

fn discard_all(wb: &mut Workbench) {
    let files: Vec<std::path::PathBuf> = wb.journal.leftovers.drain(..).flat_map(|l| l.files).collect();
    wb.journal.remove_unlocked(files, Reason::User(UserProof::pressed(Choice::DiscardAll)));
    leftovers_toast(wb);
}

fn leftover_action(wb: &mut Workbench, cx: &mut Cx, i: usize, action: &str) {
    if i >= wb.journal.leftovers.len() {
        return;
    }
    let l: Leftover = wb.journal.leftovers.remove(i);
    match action {
        "restore" if l.status.can_restore() => match &l.path {
            Some(p) => {
                wb.open_file(cx, p, OpenOptions { preview: false, ..Default::default() });
            }
            None => wb.journal.recover_leftover(&l, false),
        },
        "copy" if l.status.can_copy() => wb.journal.recover_leftover(&l, true),
        "discard" => wb.journal.remove_unlocked(l.files.clone(), Reason::User(UserProof::pressed(Choice::Discard))),
        _ => wb.journal.leftovers.insert(i, l),
    }
    leftovers_toast(wb);
}

/// "Open Recovered Copy" from the list: the recovered text (in place or not) as a copy.
/// `keep`: the journal stays exactly as it is (a remote leftover: nothing adopted or removed;
/// its handles close here).
fn copy_from_list(wb: &mut Workbench, cx: &mut Cx, mut r: Restored, title: &str, keep: bool) {
    let gids = share_originals(wb, &mut r, keep);
    let (text, files, tail, origin, key) = if let Some(b) = r.buffer.take() {
        let key = (if r.tail_salt != 0 { r.tail_salt } else { r.damaged_origin }, super::restore::COPY_TEXT);
        let mut files = std::mem::take(&mut r.old_files);
        files.extend(std::mem::take(&mut r.held_original));
        (b.text(), files, r.tail_salt, None, key)
    } else if !r.copies.is_empty() {
        let c = r.copies.remove(0);
        (c.text, c.files, c.tail_salt, c.origin.and_then(|i| gids.get(i).copied()), c.key)
    } else {
        wb.notify(Level::Warning, &format!("The unsaved changes of '{title}' could not be read any more."));
        return;
    };
    let untitled = r.header.as_ref().map_or(0, |h| h.untitled);
    if keep {
        // A remote leftover read without its host: nothing is adopted or removed; the copy is
        // recognised (its identity) when the host connects.
        drop(files);
        open_copy(wb, cx, text, Vec::new(), 0, title, untitled, (None, None, key));
        return;
    }
    // A shared original: its other copies are offered too (it goes only when all of them
    // are decided); a whole chain's own files are covered by the copy's durable journal.
    let files = if origin.is_some() { Vec::new() } else { files };
    open_copy(wb, cx, text, files, if origin.is_some() { 0 } else { tail }, title, untitled, (None, origin, key));
    drop_empty(wb, &mut r);
    offer_rest_shared(wb, &mut r, title, &gids);
}

/// The originals several copies of `r` share become the journal's shared originals
/// (their ids, by index of `Restored::originals`). `keep`: nothing may be removed (their
/// handles close; the files stay).
fn share_originals(wb: &mut Workbench, r: &mut Restored, keep: bool) -> Vec<u64> {
    std::mem::take(&mut r.originals).into_iter().map(|files| wb.journal.share_original(if keep { Vec::new() } else { files })).collect()
}

fn drop_empty(wb: &mut Workbench, r: &mut Restored) {
    for (t, n) in std::mem::take(&mut r.empty) {
        wb.journal.remove(vec![t], Reason::Nothing(n));
    }
    for (t, by) in std::mem::take(&mut r.covered) {
        wb.journal.remove(vec![t], Reason::Covered(super::store::CoverProof::verified_successor(&by)));
    }
}

fn restore_untitled(wb: &mut Workbench, cx: &mut Cx, mut r: Restored) {
    drop_empty(wb, &mut r);
    offer_rest(wb, &mut r, "Untitled");
    let Some(mut buffer) = r.buffer.take() else { return };
    // An Untitled document that was typed into and emptied again (not "unsaved": no
    // prompt) comes back quietly — empty, with its history: the text is one Undo away, as
    // it was before the crash. Nothing to decide, nothing said.
    let quiet = buffer.is_empty() && r.status != RecoveryStatus::Partial && r.copies.is_empty() && r.kept.is_empty();
    let n = r.header.as_ref().map_or(0, |h| h.untitled);
    // The number it had, when it is free.
    let id = if n > 0 { wb.docs.new_untitled_numbered(n) } else { wb.docs.new_untitled() };
    buffer.tab_width = wb.docs.tab_width;
    let Some(d) = wb.docs.get_mut(id) else { return };
    d.buffer = buffer;
    d.load = LoadState::Ready;
    let title = d.title();
    let partial = r.status == RecoveryStatus::Partial;
    // A recovered copy the user had opened: it is the open copy of that work again (its
    // new journal keeps the identity); a notification offering the same work gives way.
    let copy_key = r.header.as_ref().map(|h| (h.copy_of, h.copy_kind)).filter(|k| k.0 != 0);
    if let Some(key) = copy_key {
        wb.journal.copy_opened(None, None, id, key);
        if let Some(t) = wb.journal.offered_copy(key)
            && wb.journal.copy_superseded_by(t, id)
        {
            wb.toasts.dismiss_key(&format!("journal.copy.{t}"));
        }
    }
    wb.journal.hold_damaged(id, r.damaged_origin, std::mem::take(&mut r.held_original));
    let token = wb.journal.adopt(&mut wb.docs, id, std::mem::take(&mut r.old_files), r.tail_salt, r.start_rope.take(), partial);
    wb.open_doc(cx, id, OpenOptions { preview: false, ..Default::default() });
    let lost = r.lost_records;
    let msg = if partial { restored_message(&title, lost, true) } else { untitled_message(&title) };
    record_silent(wb, &title, &r, &msg);
    if quiet && copy_key.is_none() {
        if let Some(Action::Restored { doc, .. }) = wb.journal.take_action(token) {
            wb.journal.decide(doc);
        }
        log::info!("'{title}' (emptied, with history) was restored quietly");
        return;
    }
    first_recovery_note(wb);
    let key = format!("journal.restore.{id}");
    wb.toasts.push_keyed(
        &key,
        if partial { Level::Warning } else { Level::Info },
        &msg,
        vec![ToastAction::new("Keep", "ferrum.journal.keep", json!({"token": token})), ToastAction::new("Discard", "ferrum.journal.discard", json!({"token": token}))],
        true,
    );
    log::info!("{msg}");
}

/// The "don't show" key of the note shown the first time work is recovered.
pub const FIRST_RECOVERY_NOTE: &str = "recovery.firstNote";

/// The note shown once (per user state folder), the first time work from an earlier
/// session is recovered: what happened and how to turn crash recovery off. Not a dialog:
/// a notification that goes on its own.
pub fn first_recovery_message() -> &'static str {
    "Ferrum keeps a recovery journal of unsaved changes, so they come back after a crash or power loss (on by default; the setting ferrum.journal.enabled turns it off)."
}

fn first_recovery_note(wb: &mut Workbench) {
    if wb.store.state.dont_show.iter().any(|k| k == FIRST_RECOVERY_NOTE) {
        return;
    }
    wb.store.state.dont_show.push(FIRST_RECOVERY_NOTE.into());
    wb.store.save_in_background();
    wb.toasts.push_keyed(FIRST_RECOVERY_NOTE, Level::Info, first_recovery_message(), vec![ToastAction::new("Learn More", "ferrum.journal.learnMore", json!({}))], false);
}

/// "Learn More" of the first-recovery note: a read-only page of what crash recovery does.
fn learn_more(wb: &mut Workbench, cx: &mut Cx) {
    let text = "Crash recovery\n\
\n\
Ferrum keeps a recovery journal of every document with unsaved changes (files, Untitled\n\
documents, and files of a WSL window). If Ferrum crashes, is killed or the machine loses\n\
power, the next start reopens them with their unsaved changes. At most about the last\n\
second of typing can be lost (ferrum.journal.flushIntervalMs, default 1000).\n\
\n\
- Nothing is written to your files until you decide: a restored document stays marked\n\
  restored until you choose Keep, type in it or save it; auto-save skips it.\n\
- Recovery data is removed only when the work is on disk (a completed, durable save), when\n\
  you discard it (Don't Save, Discard, Revert File), or when it provably holds nothing.\n\
- If the file changed on disk since, the changes are not applied to it: they are offered\n\
  as a copy.\n\
- It is stored only in your state folder (never in the project); deleting it does not\n\
  erase the disk blocks it used.\n\
\n\
To turn it off, set \"ferrum.journal.enabled\": false in your user settings (a workspace's\n\
settings can change it only for a trusted folder). Turning it off stops new journals;\n\
existing recovery data is still offered.\n";
    let id = wb.docs.open_virtual("help:crash-recovery", "Crash Recovery", "Help");
    let new = ferrum_text::Rope::from(text);
    if let Err(e) = wb.replace_text(id, &new, EditOrigin::Virtual) {
        log::warn!("crash recovery help: {e}");
    }
    wb.docs.mark_clean(id);
    wb.open_doc(cx, id, OpenOptions { preview: true, ..Default::default() });
}

fn record(wb: &mut Workbench, title: &str, r: &Restored, msg: &str) {
    first_recovery_note(wb);
    record_silent(wb, title, r, msg);
}

/// [`record`] without the first-recovery note (a quiet restore tells nothing).
fn record_silent(wb: &mut Workbench, title: &str, r: &Restored, msg: &str) {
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

/// Copies and kept journals of a recovery: one notification each (copies wait for the
/// user; kept journals stay untouched until Discard).
fn offer_rest(wb: &mut Workbench, r: &mut Restored, title: &str) {
    let gids = share_originals(wb, r, false);
    offer_rest_shared(wb, r, title, &gids);
}

/// [`offer_rest`] with the shared originals already made (`gids`, by index). Every copy
/// of a shared original holds it; a copy whose work is already open as a copy is not offered
/// again — that copy holds what this one would have.
fn offer_rest_shared(wb: &mut Workbench, r: &mut Restored, title: &str, gids: &[u64]) {
    for c in std::mem::take(&mut r.copies) {
        let origin = c.origin.and_then(|i| gids.get(i).copied());
        if c.key.0 != 0
            && let Some(doc) = wb.journal.open_copy_of(c.key, &wb.docs)
        {
            log::info!("journal: a copy of this recovery data is already open; not offered again");
            wb.journal.copy_attach(doc, origin, c.files);
            continue;
        }
        let ctitle = if c.untitled > 0 && title == "Untitled" { format!("Untitled-{}", c.untitled) } else { title.to_string() };
        let msg = copy_message(&ctitle, &c.why, c.damaged);
        record(wb, &ctitle, r, &msg);
        let token = wb.journal.hold_copy(c.text, c.files, ctitle, c.untitled, origin, c.key);
        wb.toasts.push_keyed(
            &format!("journal.copy.{token}"),
            Level::Warning,
            &msg,
            vec![ToastAction::new("Open Recovered Copy", "ferrum.journal.openCopy", json!({"token": token})), ToastAction::new("Discard", "ferrum.journal.discard", json!({"token": token}))],
            true,
        );
        log::warn!("{msg}");
    }
    for k in std::mem::take(&mut r.kept) {
        let msg = match k.why {
            KeptWhy::NewerVersion => newer_message(title),
            KeptWhy::BaseGone { missing } => kept_message(title, missing),
            KeptWhy::Damaged => unreadable_message(title),
        };
        record(wb, title, r, &msg);
        let token = wb.journal.hold_kept(k.files);
        wb.toasts.push_keyed(&format!("journal.kept.{token}"), Level::Warning, &msg, vec![ToastAction::new("Discard", "ferrum.journal.discard", json!({"token": token}))], true);
        log::warn!("{msg}");
    }
}

/// Appended to the restore notification of a file that moved: where the work was made
/// (only what is known: the bytes are the same; Discard puts this file back as it is).
pub fn moved_note(old: &std::path::Path) -> String {
    format!(" This file has the same contents as the one the changes were made to ({}).", old.display())
}

/// A leftover whose file moved to where the open, unedited document `doc` is: its text is
/// put in place (one edit) and the document is then a restored one like any other.
fn moved_restore(wb: &mut Workbench, cx: &mut Cx, doc: DocId, mut r: Restored) {
    let unedited = wb.docs.get(doc).is_some_and(|d| !d.is_dirty()) && !wb.journal.docs.get(&doc).is_some_and(|j| j.seg.is_some() || j.adopted);
    if let Some(b) = r.buffer.take() {
        let text = b.rope().clone();
        if unedited && wb.replace_text(doc, &text, EditOrigin::Command).is_ok() {
            recovered(wb, cx, doc, r);
            return;
        }
        // Edited meanwhile: offered as a copy instead (never mixed into the user's edits).
        let untitled = r.header.as_ref().map_or(0, |h| h.untitled);
        let files: Vec<super::store::Target> = std::mem::take(&mut r.old_files).into_iter().chain(std::mem::take(&mut r.held_original)).collect();
        let key = (if r.tail_salt != 0 { r.tail_salt } else { r.damaged_origin }, super::restore::COPY_TEXT);
        r.copies.insert(0, super::restore::CopyOffer { text: text.to_string(), why: CopyWhy::EditedHere, damaged: r.status == RecoveryStatus::Partial, when_ms: super::now_ms(), files, tail_salt: r.tail_salt, untitled, origin: None, key });
        r.status = RecoveryStatus::StaleOrForeign;
        r.recovery = None;
    }
    recovered(wb, cx, doc, r);
}

/// A file whose leftover journals were recovered by the loader (`StoreEvent::Recovered`).
pub fn recovered(wb: &mut Workbench, _cx: &mut Cx, doc: DocId, mut r: Restored) {
    let title = wb.docs.get(doc).map(|d| d.title()).unwrap_or_else(|| r.path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    let key = format!("journal.restore.{doc}");
    if r.live_elsewhere > 0 && r.buffer.is_none() {
        wb.toasts.push_keyed(&format!("journal.live.{doc}"), Level::Info, &live_elsewhere_message(&title), Vec::new(), false);
    }
    if let Some(why) = r.unreachable.take() {
        let msg = unreachable_message(&title, &why);
        record(wb, &title, &r, &msg);
        let mut actions = vec![ToastAction::new("Check for Recoverable Files", "ferrum.journal.checkRecoverable", json!({}))];
        // The work stays reachable: its journal (snapshot) can be opened as a copy now.
        if let Some(p) = r.path.clone() {
            let dir = wb.journal.root().join(super::dir_key_for_path(&p));
            let l = Leftover { dir, title: title.clone(), path: Some(p), untitled: 0, when_ms: super::now_ms(), status: super::LeftoverStatus::Unreachable(why.clone()), files: Vec::new(), remote: None };
            let token = wb.journal.hold_leftover(l);
            actions.insert(0, ToastAction::new("Open Recovered Copy", "ferrum.journal.openCopy", json!({"token": token})));
        }
        wb.toasts.push_keyed(&key, Level::Warning, &msg, actions, true);
        log::warn!("{msg}");
        return;
    }
    drop_empty(wb, &mut r);
    // Restored from the journals of a file that moved here: they leave the leftover list.
    let dirs: Vec<std::path::PathBuf> = r.old_files.iter().chain(r.held_original.iter()).filter_map(|t| t.path.parent().map(|p| p.to_path_buf())).collect();
    wb.journal.leftovers.retain(|l| !dirs.contains(&l.dir));
    // The work restored here is already open as a copy (opened from the list before
    // this file could be reached — a WSL file while not connected): it is not restored a
    // second time; the open copy holds its recovery data (decided with it).
    let in_place_key = (if r.tail_salt != 0 { r.tail_salt } else { r.damaged_origin }, super::restore::COPY_TEXT);
    if matches!(r.status, RecoveryStatus::Exact | RecoveryStatus::Partial)
        && r.recovery.is_some()
        && in_place_key.0 != 0
        && let Some(copy) = wb.journal.open_copy_of(in_place_key, &wb.docs)
        && let Some(disk) = r.start_rope.clone()
        && wb.replace_text(doc, &disk, EditOrigin::Reload).is_ok()
        && wb.docs.mark_clean(doc)
    {
        let mut files = std::mem::take(&mut r.old_files);
        files.extend(std::mem::take(&mut r.held_original));
        wb.journal.copy_holds(copy, files);
        let ctitle = wb.docs.get(copy).map(|d| d.title()).unwrap_or_default();
        let msg = already_open_message(&title, &ctitle);
        record(wb, &title, &r, &msg);
        wb.toasts.push_keyed(&key, Level::Info, &msg, Vec::new(), false);
        log::info!("{msg}");
        r.recovery = None;
        r.status = RecoveryStatus::StaleOrForeign;
    }
    if matches!(r.status, RecoveryStatus::Exact | RecoveryStatus::Partial) && r.recovery.is_some() {
        let partial = r.status == RecoveryStatus::Partial;
        let mut msg = restored_message(&title, r.lost_records, partial);
        let made_to = r.header.as_ref().filter(|h| h.untitled == 0 && !h.path.is_empty()).map(super::restore::header_path);
        if let (Some(old), Some(now)) = (made_to, wb.docs.get(doc).and_then(|d| d.path().map(|p| p.to_path_buf())))
            && old != now
        {
            msg.push_str(&moved_note(&old));
            // The original journal (of the old path) stays until the user decides about this
            // restore (Keep / an explicit save / Discard / Don't Save): never covered away.
            let orig = std::mem::take(&mut r.old_files);
            r.held_original.extend(orig);
            r.tail_salt = 0;
        }
        record(wb, &title, &r, &msg);
        wb.journal.hold_damaged(doc, r.damaged_origin, std::mem::take(&mut r.held_original));
        let token = wb.journal.adopt(&mut wb.docs, doc, std::mem::take(&mut r.old_files), r.tail_salt, r.start_rope.take(), partial);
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
    offer_rest(wb, &mut r, &title);
}

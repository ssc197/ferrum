//! The first-run dialog of a terminal agent and the approval store
//!
//! * **The dialog shows what starts, whole.** Where it runs, the folder, every environment
//!   variable with its value (revealed, whole: the one place a value is shown, by design) and the
//!   words Ferrum has for its name, the real program and every argument, and the Continue
//!   arguments when the definition has them. The rows are the modal's scrollable `Summary`, and
//!   the dialog is `Modal::after_reading`: Start stays disabled until every row was painted in
//!   view, then waits its own input guard. Cancel is the default.
//! * **No command answers it.** The only answer is the dialog's own button; it is tagged
//!   ([`CONFIRM_DIALOG`]) so a folder switch, `agent::stop_all`, the feature going off and the
//!   chat's end withdraw it without a decision.
//! * **The approval store** (`<state dir>/terminal-agents.json`, owner-only, written through a
//!   new file and a rename on the history writer thread): `{"confirmed": {"<host key>":
//!   {"<agent id>": "<hex fingerprint>"}}}`. It holds no secret. **What it does not protect
//!   against:** anything that can write Ferrum's state folder can write a record for its own
//!   definition (a forged record is accepted: the test `a_forged_approval_record_is_accepted_and_the_doc_says_so`
//!   pins this stated limit). It is read once, on the UI thread, the first time a
//!   start asks (like the chat index).

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::{Value, json};

use super::{Approved, State};
use crate::modal::{DetailRow, Modal, Summary, Tone};
use crate::workbench::Workbench;

/// The tag of the first-run dialog.
pub const CONFIRM_DIALOG: &str = "agent-terminal-confirm";

/// What a terminal agent is, in the dialog. changed: the form's
/// statement, the one text of it.
pub const STATEMENT: &str = super::form::STATEMENT;

/// The "On" row of a start on this machine.
pub const THIS_COMPUTER: &str = "This computer";

/// The store's file name in Ferrum's state folder.
pub const STORE_FILE: &str = "terminal-agents.json";

/// The approvals in memory (`TermChats::confirm`).
#[derive(Default)]
pub struct Store {
    /// host key -> agent id -> hex fingerprint.
    confirmed: BTreeMap<String, BTreeMap<String, String>>,
    loaded: bool,
    /// First-run dialogs shown (tests, diagnostics).
    pub shown: u64,
    /// Approvals written (tests, diagnostics).
    pub written: u64,
}

fn store_path() -> PathBuf {
    crate::journal::state_dir().join(STORE_FILE)
}

/// Read the store once (a missing, unreadable or malformed file is an empty store: every
/// definition is asked about).
pub(crate) fn ensure_loaded(wb: &mut Workbench) {
    if wb.agent.term.confirm.loaded {
        return;
    }
    let policy = ferrum_workspace::safe_read::ReadPolicy { max_bytes: 1 << 20, symlinks: ferrum_workspace::safe_read::Symlinks::Refuse };
    let v: Value = ferrum_workspace::safe_read::read_to_string(&store_path(), &policy).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let mut confirmed: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    if let Some(hosts) = v.get("confirmed").and_then(Value::as_object) {
        for (host, agents) in hosts {
            let Some(agents) = agents.as_object() else { continue };
            for (id, fp) in agents {
                // only a well-formed record counts
                if let Some(fp) = fp.as_str().filter(|f| ferrum_agent::project_config::unhex32(f).is_some()) {
                    confirmed.entry(host.clone()).or_default().insert(id.clone(), fp.to_ascii_lowercase());
                }
            }
        }
    }
    let s = &mut wb.agent.term.confirm;
    s.confirmed = confirmed;
    s.loaded = true;
}

/// Tests only (a debug build's scripted run): the store read from its file
/// again, so a test can take a record away between the dialog and the spawn.
#[cfg(debug_assertions)]
pub(crate) fn reload_for_tests(wb: &mut Workbench) {
    wb.agent.term.confirm.loaded = false;
    ensure_loaded(wb);
}

/// The user approved exactly this definition (`fp`) of `agent_id` on `host`.
pub fn approved(wb: &Workbench, host: &str, agent_id: &str, fp: &[u8; 32]) -> bool {
    wb.agent.term.confirm.confirmed.get(host).and_then(|m| m.get(agent_id)).is_some_and(|h| *h == ferrum_agent::sha256::hex(fp))
}

/// Remember the approval of `fp` for `agent_id` on `host` (it replaces an older one of the same
/// agent and host). Written on the history writer thread.
pub fn remember(wb: &mut Workbench, host: &str, agent_id: &str, fp: [u8; 32]) {
    ensure_loaded(wb);
    let s = &mut wb.agent.term.confirm;
    s.confirmed.entry(host.to_string()).or_default().insert(agent_id.to_string(), ferrum_agent::sha256::hex(&fp));
    s.written += 1;
    let text = serde_json::to_string_pretty(&json!({ "confirmed": s.confirmed })).unwrap_or_default();
    crate::agent::history::write_on_writer(wb, store_path(), text);
}

/// The "On" row: this computer, or the window's host.
fn host_text(wb: &Workbench, host: &str) -> String {
    if host == "local" { THIS_COMPUTER.to_string() } else { wb.host.label() }
}

/// The dialog's rows, in this order: On, In, the environment (each value whole, the
/// words Ferrum has for its name on their own line under it), what Ferrum starts, and what
/// Continue runs when the definition has resume arguments.
pub fn rows(wb: &Workbench, a: &Approved) -> Vec<DetailRow> {
    let mut out = vec![DetailRow::head("On", None), DetailRow::line(host_text(wb, &a.host), Tone::Normal)];
    out.push(DetailRow::head("In", None));
    let folder = super::super::hostfs::root_display(wb).map(|p| ferrum_agent::policy::reveal(&p.to_string_lossy())).unwrap_or_default();
    out.push(DetailRow::line(folder, Tone::Normal));
    let env = a.agent.env_rows();
    if !env.is_empty() {
        out.push(DetailRow::head("Environment", None));
        for (name, value, words) in env {
            out.push(DetailRow::line(format!("{name} = {value}"), Tone::Normal));
            if let Some(w) = words {
                // the dialog's own words, on their own line: a long value never pushes them out of view
                out.push(DetailRow::answer(w, Tone::Warning));
            }
        }
    }
    out.push(DetailRow::head("Ferrum starts:", None));
    out.extend(a.agent.rows(&a.program, false).into_iter().map(|r| DetailRow::line(r, Tone::Normal)));
    if a.agent.resume_args.is_some() {
        out.push(DetailRow::head("Continue runs:", None));
        out.extend(a.agent.rows(&a.program, true).into_iter().map(|r| DetailRow::line(r, Tone::Normal)));
    }
    out
}

/// The first-run dialog for chat `chat`'s start of `a` (step 3). Start is the
/// dialog's own button only: it remembers `a.fingerprint` for its host and agent and goes on
/// with the start, which checks the definition and the program again before anything runs.
pub fn show(wb: &mut Workbench, chat: &str, a: &Approved) {
    let title = format!("Start {} in this folder?", a.agent.printed());
    let mut s = Summary::new(Vec::new(), STATEMENT, rows(wb, a));
    s.expanded = true;
    s.answer_verb = "start";
    let (chat_id, agent_id, host, fp) = (chat.to_string(), a.agent.agent_id(), a.host.clone(), a.fingerprint);
    let detail = format!("{STATEMENT}\n\n{}", a.agent.rows(&a.program, false).join("\n"));
    let mut m = Modal::new(&title, &detail, &["Start", "Cancel"], 1, move |wb, cx, choice| {
        if wb.agent.term.dialog.as_deref() == Some(chat_id.as_str()) {
            wb.agent.term.dialog = None;
        }
        // the answer is for this chat's start of exactly what was shown, nothing else
        // what this dialog asks about (`asking`), never an approval
        let current = wb.agent.term.chats.iter().find(|c| c.id == chat_id).is_some_and(|c| c.state == State::Confirming && c.asking.as_ref().is_some_and(|x| x.fingerprint == fp && x.host == host && x.agent.agent_id() == agent_id));
        if !current {
            return;
        }
        if choice == 0 {
            // recorded before the start goes on: the spawn asks the store again
            remember(wb, &host, &agent_id, fp);
            if let Some(c) = wb.agent.term.chats.iter_mut().find(|c| c.id == chat_id) {
                // the user's Start, for exactly what was shown, approves it
                c.approved = c.asking.take();
                c.state = State::Gating;
            }
            let resume = wb.agent.term.chats.iter().find(|c| c.id == chat_id).is_some_and(|c| c.resumed);
            super::start(wb, cx, &chat_id, resume);
        } else {
            super::fail(wb, &chat_id, super::CANCELLED_TEXT);
        }
    })
    .with_summary(s)
    .after_reading()
    .with_tag(CONFIRM_DIALOG);
    // dropped (without a decision) when another folder is opened
    if let Some(root) = super::super::root(wb) {
        m = m.for_folder(root);
    }
    let t = &mut wb.agent.term;
    t.dialog = Some(chat.to_string());
    t.confirm.shown += 1;
    wb.show_modal(m);
    wb.agent.chat_dirty = true;
}

/// Withdraw the first-run dialog (shown or queued) without a decision. Returns whether one was.
pub fn withdraw(wb: &mut Workbench) -> bool {
    let tagged = |m: &Modal| m.tag == Some(CONFIRM_DIALOG);
    let before = wb.modal_queue.len();
    wb.modal_queue.retain(|m| !tagged(m));
    let mut gone = before != wb.modal_queue.len();
    if wb.modal.as_ref().is_some_and(tagged) {
        wb.modal = None;
        gone = true;
        if let Some(next) = wb.modal_queue.pop_front() {
            wb.set_front_modal(next);
        }
    }
    wb.agent.term.dialog = None;
    gone
}

/// `/agent/terminal/confirm`: what is approved (hosts, agent ids, fingerprints: no value of a
/// definition), the chat whose dialog is up, counts.
pub fn dump(wb: &Workbench) -> Value {
    let s = &wb.agent.term.confirm;
    json!({
        "loaded": s.loaded,
        "confirmed": s.confirmed,
        "dialog": wb.agent.term.dialog,
        "shown": s.shown,
        "written": s.written,
    })
}

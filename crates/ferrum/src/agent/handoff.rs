//! Context handoff instead of compaction.
//!
//! Flow: "Start Fresh with Handoff" (chat title action, `workbench.action.chat.handoff`) or
//! the threshold notice (`ferrum.agent.handoff.auto`) -> at a turn boundary (never mid-turn)
//! the chat is switched to the agent's most restrictive mode (Claude Code: Plan, Codex:
//! Read-only) and ONE notes request is sent -> when that turn ends, Ferrum writes the
//! document (Facts from its own records + the capped Notes, secrets masked) into its state
//! folder (0600) and opens it in an editor tab -> "Continue in New Session"
//! (`workbench.action.chat.continueHandoff`, notification button) sends the document (as
//! an embedded resource) + "Continue from this handoff." as the first message of a new
//! chat through the normal path (gate, start, session) -> the old chat stays in the chat
//! history, read-only ("Handed off at 14:32 — open").
//!
//! Idle: nothing here arms a timer; [`on_wake`] runs on agent wakes only and is a no-op
//! without a job or a threshold to look at.

use super::{Extra, extras_key, push_extra};
use crate::notify::{Level, ToastAction};
use crate::workbench::{OpenOptions, Workbench};
use ferrum_agent::handoff as hf;
use ferrum_agent::activity::TurnId;
use ferrum_gfx::Cx;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub const TOAST_OFFER: &str = "agent.handoff.offer";
pub const TOAST_REVIEW: &str = "agent.handoff.review";

#[derive(Clone, Debug, PartialEq)]
pub enum Stage {
    /// A turn runs: start at its end.
    WaitTurn,
    /// The switch to the restrictive mode was asked for.
    Mode { target: String },
    /// The notes request runs.
    Notes { turn: TurnId },
    /// The document is open for review.
    Review { path: PathBuf },
}

#[derive(Clone, Debug)]
pub struct Job {
    pub conn: String,
    pub session: String,
    pub stage: Stage,
    pub auto: bool,
    /// Why there are no notes (a mode the agent did not switch to, ...).
    pub no_notes: Option<String>,
}

/// An old chat that was handed off (read-only).
#[derive(Clone, Debug)]
pub struct Handed {
    pub at: String,
    pub doc: PathBuf,
}

#[derive(Default)]
pub struct Handoff {
    pub job: Option<Job>,
    /// Sessions the threshold notice was shown for (or that were handed off): never twice.
    pub offered: BTreeSet<String>,
    pub handed: BTreeMap<String, Handed>,
    /// Documents written (tests).
    pub written: u64,
    pub last_doc: Option<PathBuf>,
    /// "Save to Project...": the new document to show and save.
    pub save_pending: Option<(crate::docs::DocId, String, String)>,
    /// "Save to Project..." waiting for the remote host to say whether the path exists.
    pub save_retry: Option<(PathBuf, PathBuf, String)>,
    pub save_tries: u32,
}

/// The folder of handoff documents in Ferrum's state folder, per open folder (0700).
fn dir(wb: &Workbench) -> PathBuf {
    let key = super::customize::root_key(wb).unwrap_or_else(|| "no-folder".into());
    let h = ferrum_agent::sha256::hex(&ferrum_agent::sha256::sha256(key.as_bytes()));
    crate::journal::state_dir().join("handoff").join(&h[..16])
}

/// Write a file only this user can read (folder 0700, file 0600).
fn write_private(p: &Path, text: &str) -> std::io::Result<()> {
    if let Some(d) = p.parent() {
        // every folder created on the way is the user's only (the state folder too)
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(std::fs::DirBuilder::new().recursive(true), 0o700).create(d)?;
        #[cfg(not(unix))]
        std::fs::create_dir_all(d)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700));
        }
    }
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(p)?;
    std::io::Write::write_all(&mut f, text.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// The read-only mode of this chat's agent for the notes request.
fn notes_mode(wb: &Workbench, conn: &str, session: &str) -> Option<String> {
    let s = wb.agent.rt(conn)?.session(session)?;
    ["plan", "read-only"].iter().find(|m| s.modes.iter().any(|x| x == *m) || s.mode_names.iter().any(|(id, _)| id == *m)).map(|m| m.to_string())
}

fn running(wb: &Workbench, conn: &str, session: &str) -> bool {
    wb.agent.rt(conn).is_some_and(|rt| rt.running_turn().is_some_and(|t| t.session == session))
}

/// Is this chat handed off (read-only)? `Some(text)` for the banner.
pub fn handed_off(wb: &Workbench, conn: &str, session: &str) -> Option<Handed> {
    wb.agent.handoff.handed.get(&extras_key(conn, session)).cloned()
}

/// "Start Fresh with Handoff" on the shown chat.
pub fn start(wb: &mut Workbench, cx: &mut Cx, auto: bool) {
    wb.toasts.dismiss_key(TOAST_OFFER);
    if wb.agent.handoff.job.is_some() {
        wb.notify(Level::Info, "A handoff is already in progress: review the document, then Continue in New Session.");
        return;
    }
    let Some((c, _, s)) = wb.agent.current() else {
        wb.notify(Level::Info, "There is no chat to hand off yet.");
        return;
    };
    let (conn, session) = (c.id.clone(), s.to_string());
    if handed_off(wb, &conn, &session).is_some() {
        wb.notify(Level::Info, "This chat was already handed off.");
        return;
    }
    wb.agent.handoff.offered.insert(extras_key(&conn, &session));
    if running(wb, &conn, &session) {
        push_extra(wb, &conn, Extra::Notice("Handoff: Ferrum asks for the agent's notes when the current turn ends (never during a turn).".into()));
    }
    wb.agent.handoff.job = Some(Job { conn, session, stage: Stage::WaitTurn, auto, no_notes: None });
    advance(wb, cx);
}

/// The threshold notice's "Not Now".
pub fn not_now(wb: &mut Workbench) {
    wb.toasts.dismiss_key(TOAST_OFFER);
}

/// Move the job on (turn boundary, mode confirmed, notes done).
fn advance(wb: &mut Workbench, cx: &mut Cx) {
    let Some(job) = wb.agent.handoff.job.clone() else { return };
    let (conn, session) = (job.conn.clone(), job.session.clone());
    if wb.agent.rt(&conn).and_then(|rt| rt.session(&session)).is_none() {
        // the agent stopped: nothing to hand off any more
        wb.agent.handoff.job = None;
        return;
    }
    match job.stage {
        Stage::WaitTurn => {
            if running(wb, &conn, &session) {
                return;
            }
            match notes_mode(wb, &conn, &session) {
                Some(target) => {
                    let current = wb.agent.rt(&conn).and_then(|rt| rt.session(&session)).and_then(|s| s.mode.clone());
                    if current.as_deref() != Some(target.as_str()) {
                        super::with_rt(wb, &conn, |rt, _| rt.set_mode(&session, &target));
                    }
                    set_stage(wb, Stage::Mode { target });
                    advance(wb, cx);
                }
                None => {
                    if let Some(j) = wb.agent.handoff.job.as_mut() {
                        j.no_notes = Some("the agent offers no read-only mode, so Ferrum did not ask it for notes".into());
                    }
                    finish(wb, cx);
                }
            }
        }
        Stage::Mode { target } => {
            let current = wb.agent.rt(&conn).and_then(|rt| rt.session(&session)).and_then(|s| s.mode.clone());
            if current.as_deref() != Some(target.as_str()) {
                return;
            }
            match super::with_rt(wb, &conn, |rt, _| rt.prompt(&session, hf::NOTES_PROMPT)) {
                Some(Ok(turn)) => set_stage(wb, Stage::Notes { turn }),
                other => {
                    let why = match other {
                        Some(Err(e)) => e,
                        _ => "the agent is gone".into(),
                    };
                    if let Some(j) = wb.agent.handoff.job.as_mut() {
                        j.no_notes = Some(format!("the notes request was not sent ({why})"));
                    }
                    finish(wb, cx);
                }
            }
        }
        Stage::Notes { turn } => {
            let ended = wb.agent.rt(&conn).is_some_and(|rt| rt.turns().iter().any(|t| t.id == turn && !t.is_running()));
            if ended {
                finish(wb, cx);
            }
        }
        Stage::Review { .. } => {}
    }
}

fn set_stage(wb: &mut Workbench, st: Stage) {
    if let Some(j) = wb.agent.handoff.job.as_mut() {
        j.stage = st;
    }
}

/// The agent refused the restrictive mode: hand off without notes.
pub fn mode_failed(wb: &mut Workbench, cx: &mut Cx, conn: &str, session: &str) {
    let hit = wb.agent.handoff.job.as_ref().is_some_and(|j| j.conn == conn && j.session == session && matches!(j.stage, Stage::Mode { .. }));
    if hit {
        if let Some(j) = wb.agent.handoff.job.as_mut() {
            j.no_notes = Some("the agent did not switch to its read-only mode, so Ferrum did not ask it for notes".into());
        }
        finish(wb, cx);
    }
}

/// Where the diff's path goes in the rendered document. Printable: the renderer escapes
/// control characters (a NUL-delimited marker came out as `\u{0000}DIFF\u{0000}` and was
/// never replaced).
const DIFF_PLACEHOLDER: &str = "FERRUM-HANDOFF-DIFF-PATH";

/// Facts + Notes -> the document in the state folder, opened in a tab.
fn finish(wb: &mut Workbench, cx: &mut Cx) {
    let Some(job) = wb.agent.handoff.job.clone() else { return };
    let (doc, diff) = build(wb, &job);
    let ms = ferrum_agent::util::now_ms();
    let name = format!("handoff-{ms}");
    let d = dir(wb);
    let path = d.join(format!("{name}.md"));
    let diff_path = d.join(format!("{name}.diff"));
    // the link `[name](<path>)` the document was rendered with (`DIFF_PLACEHOLDER` as both)
    let file = diff_path.file_name().map(|n| n.to_string_lossy().replace(['[', ']'], "_")).unwrap_or_default();
    let full = diff_path.to_string_lossy().replace(['<', '>'], "_");
    let text = doc.replace(&format!("[{DIFF_PLACEHOLDER}](<{DIFF_PLACEHOLDER}>)"), &format!("[{file}](<{full}>)")).replace(DIFF_PLACEHOLDER, &full);
    let wrote = write_private(&path, &text).and_then(|_| if diff.is_empty() { Ok(()) } else { write_private(&diff_path, &diff) });
    if let Err(e) = wrote {
        wb.agent.handoff.job = None;
        wb.notify(Level::Error, &format!("The handoff document could not be written ({e})."));
        return;
    }
    wb.agent.handoff.written += 1;
    wb.agent.handoff.last_doc = Some(path.clone());
    set_stage(wb, Stage::Review { path: path.clone() });
    if crate::agent_mode::is_agent(wb) {
        // Agent Mode: the document in the side pane with its actions; the pane is the
        // prompt, so no sticky notification
        crate::agent_mode::pane::open_doc(wb, cx, crate::agent_mode::pane::Doc { title: "Handoff".into(), text, handoff: Some(path) });
        wb.agent.chat_dirty = true;
        return;
    }
    wb.open_file(cx, &path, OpenOptions::default());
    wb.toasts.push_keyed(
        TOAST_REVIEW,
        Level::Info,
        "Review and edit the handoff, then continue. This chat stays in the history.",
        vec![ToastAction::new("Continue in New Session", "workbench.action.chat.continueHandoff", json!({})), ToastAction::new("Discard", "workbench.action.chat.discardHandoff", json!({}))],
        true,
    );
    wb.agent.chat_dirty = true;
}

/// The document text and the full diff, from Ferrum's records.
fn build(wb: &Workbench, job: &Job) -> (String, String) {
    let root = super::hostfs::root(wb).unwrap_or_default();
    let Some(s) = wb.agent.rt(&job.conn).and_then(|rt| rt.session(&job.session)) else { return (String::new(), String::new()) };
    let mut f = hf::facts_from_session(s, &root);
    f.agent = wb.agent.display_name(&job.conn);
    f.folder = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    f.branch = wb.workspace.as_ref().and_then(|w| w.branch.clone());
    // the git service is dormant in Agent Mode: the branch from `.git/HEAD` (no `git`
    // process)
    if f.branch.is_none() && !super::hostfs::folder_is_remote(wb) {
        f.branch = head_branch(&root);
    }
    // the mode the USER had (the notes request switched the chat to the read-only one)
    if matches!(job.stage, Stage::Notes { .. } | Stage::Mode { .. }) {
        f.mode = wb.agent.handoff_prev_mode.clone().or(f.mode);
    }
    // the mode as the picker names it ("Manual (default)")
    if let Some(m) = f.mode.clone()
        && let Some((_, name)) = s.mode_names.iter().find(|(id, _)| *id == m)
        && *name != m
    {
        f.mode = Some(format!("{name} ({m})"));
    }
    f.reviews = wb.agent.review.decisions.iter().map(|(p, w)| (Path::new(p).strip_prefix(&root).map(|x| x.to_string_lossy().into_owned()).unwrap_or_else(|_| p.clone()), w.clone())).collect();
    f.denials = wb
        .agent
        .cards
        .values()
        .filter(|c| c.conn == job.conn && c.session == job.session && c.answer.as_deref().is_some_and(|a| a.starts_with("Den")))
        .map(|c| c.prompt.title.clone())
        .collect();
    let notes = match (&job.no_notes, hf::notes_from_session(s)) {
        (None, Some(n)) => Some(hf::cap_words(&n, hf::NOTES_WORD_CAP).0),
        (Some(why), _) => Some(format!("(No notes: {why}.)")),
        _ => None,
    };
    let (date, time) = hf::local_time(ferrum_agent::util::now_ms());
    let (doc, _) = hf::render(&f, notes.as_deref(), &format!("{date} {time}"), Some(DIFF_PLACEHOLDER));
    let (diff, _) = hf::mask_secrets(&f.diff);
    (doc, diff)
}

/// The branch named by `<root>/.git/HEAD` (at most 256 bytes read): `ref: refs/heads/<name>`
/// gives the name; a `.git` file with `gitdir:` is followed once; anything else: none.
pub fn head_branch(root: &Path) -> Option<String> {
    fn read_small(p: &Path) -> Option<String> {
        use std::io::Read;
        let mut buf = [0u8; 256];
        let n = std::fs::File::open(p).ok()?.read(&mut buf).ok()?;
        Some(String::from_utf8_lossy(&buf[..n]).into_owned())
    }
    let dot = root.join(".git");
    let git_dir = if dot.is_dir() {
        dot
    } else {
        let t = read_small(&dot)?;
        let d = PathBuf::from(t.trim().strip_prefix("gitdir:")?.trim());
        if d.is_absolute() { d } else { root.join(d) }
    };
    let head = read_small(&git_dir.join("HEAD"))?;
    let name = head.trim().strip_prefix("ref: refs/heads/")?.trim();
    (!name.is_empty() && !name.contains(['\n', '\0'])).then(|| name.to_string())
}

/// The document as it is now: the open buffer (edited or not), else the file.
fn current_text(wb: &Workbench, path: &Path) -> Option<String> {
    let norm = crate::docs::normalize_path(path);
    match wb.docs.iter().find(|d| d.buffer.path().map(crate::docs::normalize_path).as_deref() == Some(norm.as_path())) {
        Some(d) => Some(d.buffer.text()),
        None => std::fs::read_to_string(path).ok(),
    }
}

/// "Continue in New Session": the new chat's agent follows the new-chat rule (one agent
/// available: that one; two or more: the inline choice, the last one chosen preselected;
/// none: the chat's own agent, whose setup then shows). `{"agent": id}` names it directly.
/// The document is plain Markdown with its Facts and Notes fenced, so any agent can take
/// it (Claude Code to Codex and back).
pub fn continue_new(wb: &mut Workbench, cx: &mut Cx, args: &Value) {
    let Some(Job { conn, stage: Stage::Review { .. }, .. }) = wb.agent.handoff.job.clone() else {
        wb.notify(Level::Info, "There is no handoff document to continue from.");
        return;
    };
    if let Some(a) = args.get("agent").and_then(Value::as_str).filter(|a| wb.agent.entry(a).is_some()) {
        return continue_with(wb, cx, a);
    }
    let avail = super::available_agents(wb);
    match avail.len() {
        0 => continue_with(wb, cx, &conn),
        1 => continue_with(wb, cx, &avail[0]),
        _ => {
            let pre = wb.agent.last_choice.clone().filter(|c| avail.contains(c)).or_else(|| Some(conn.clone()).filter(|c| avail.contains(c))).unwrap_or_else(|| avail[0].clone());
            wb.agent.last_choice = Some(pre);
            wb.agent.choice = Some(super::ChoicePurpose::Handoff);
            wb.aux.visible = true;
            if let Some(i) = wb.aux.index_of(super::VIEW_ID) {
                wb.aux.active = i;
            }
            wb.agent.chat_dirty = true;
            cx.request_redraw();
        }
    }
}

/// Continue the reviewed handoff in a new chat with `agent`.
pub fn continue_with(wb: &mut Workbench, cx: &mut Cx, agent: &str) {
    let Some(Job { conn, session, stage: Stage::Review { path }, .. }) = wb.agent.handoff.job.clone() else {
        wb.notify(Level::Info, "There is no handoff document to continue from.");
        return;
    };
    let Some(text) = current_text(wb, &path) else {
        wb.notify(Level::Error, "The handoff document could not be read.");
        return;
    };
    // the user's edits are kept in the state folder too (the save keeps the file's 0600)
    let dirty = wb.docs.iter().find(|d| d.is_dirty() && d.buffer.path().map(crate::docs::normalize_path) == Some(crate::docs::normalize_path(&path))).map(|d| d.id);
    if let Some(id) = dirty {
        wb.save_doc(cx, id, crate::docs::lane::SaveKind::Manual);
    }
    wb.toasts.dismiss_key(TOAST_REVIEW);
    crate::agent_mode::pane::close_doc_of(wb, cx, &path);
    let (_, at) = hf::local_time(ferrum_agent::util::now_ms());
    wb.agent.handoff.handed.insert(extras_key(&conn, &session), Handed { at: at.clone(), doc: path.clone() });
    wb.agent.handoff.job = None;
    push_extra(wb, &conn, Extra::Notice(format!("Handed off at {at}: this chat is read-only now; the new chat continues from the document.")));
    wb.agent.choice = None;
    wb.agent.selected = agent.to_string();
    super::new_chat_for_selected(wb, cx);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "handoff.md".into());
    let block = json!({"type": "resource", "resource": {"uri": format!("ferrum-handoff:{name}"), "mimeType": "text/markdown", "text": text}});
    if let Err(e) = super::submit(wb, hf::CONTINUE_TEXT, vec![block]) {
        wb.notify(Level::Error, &format!("The new session was not started: {e}"));
    }
    wb.agent.chat_dirty = true;
}

/// "Discard": the document goes, the chat carries on.
pub fn discard(wb: &mut Workbench) {
    if let Some(Job { stage: Stage::Review { path }, .. }) = wb.agent.handoff.job.take() {
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("diff"));
    }
    wb.agent.handoff.job = None;
    wb.toasts.dismiss_key(TOAST_REVIEW);
}

/// "Save to Project...": a path in the folder the user names (the only way the document
/// gets into the workspace).
pub fn save_to_project(wb: &mut Workbench, args: &Value) {
    let src = match &wb.agent.handoff.job {
        Some(Job { stage: Stage::Review { path }, .. }) => Some(path.clone()),
        _ => wb.agent.handoff.last_doc.clone(),
    };
    let Some(src) = src else {
        wb.notify(Level::Info, "There is no handoff document to save.");
        return;
    };
    let Some(root) = super::hostfs::root(wb) else { return };
    if let Some(rel) = args.get("path").and_then(Value::as_str) {
        return save_to(wb, &src, &root, rel);
    }
    let initial = format!("docs/{}", src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "handoff.md".into()));
    let len = initial.len();
    crate::quick_input::open_prompt(wb, "Save the handoff document to (a path in this folder; it may contain what the session showed)", &initial, Some(0..len), move |wb, cx, t| {
        save_to(wb, &src, &root, t.trim());
        finish_save(wb, cx);
    });
}

fn save_to(wb: &mut Workbench, src: &Path, root: &Path, rel: &str) {
    let p = Path::new(rel);
    if rel.is_empty() || p.is_absolute() || p.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        wb.notify(Level::Warning, "Name a path inside this folder (no .. and not absolute).");
        return;
    }
    let Some(text) = current_text(wb, src) else { return };
    let dst = root.join(p);
    // a remote host answers asynchronously: asked now, tried again on the wake it causes
    if super::hostfs::info(wb, &dst).is_none() && super::hostfs::folder_is_remote(wb) && wb.agent.handoff.save_tries < 50 {
        wb.agent.handoff.save_tries += 1;
        wb.agent.handoff.save_retry = Some((src.to_path_buf(), root.to_path_buf(), rel.to_string()));
        return;
    }
    wb.agent.handoff.save_tries = 0;
    if super::hostfs::exists_or(wb, &dst, true) {
        wb.notify(Level::Warning, &format!("{} already exists (or could not be checked yet); choose another name.", dst.display()));
        return;
    }
    // through the editor, on the folder's host (a WSL window: the distribution): a new
    // document with the text, opened in a tab and saved by the normal save pipeline
    let Some(id) = super::hostfs::open_background(wb, &dst) else { return };
    wb.agent.handoff.save_pending = Some((id, rel.to_string(), text));
}

/// The document "Save to Project..." created: filled, shown and saved once it is ready (a
/// remote one loads first; tried again on the next wake).
fn finish_save(wb: &mut Workbench, cx: &mut Cx) {
    let Some((id, rel, text)) = wb.agent.handoff.save_pending.take() else { return };
    let Some(d) = wb.docs.get(id) else { return };
    if !d.is_ready() {
        wb.agent.handoff.save_pending = Some((id, rel, text));
        return;
    }
    let version = Some(d.buffer.version());
    if wb.apply_edits(id, &[(0..0, text)], crate::docs::bus::EditOrigin::Command, version, crate::workbench::UndoGroup::Separate).is_err() {
        wb.notify(Level::Error, &format!("Could not create {rel}."));
        return;
    }
    wb.open_doc(cx, id, OpenOptions::default());
    if wb.save_doc(cx, id, crate::docs::lane::SaveKind::Manual) {
        wb.notify(Level::Info, &format!("Saving the handoff document to {rel} (it is now in the folder: Source Control sees it)."));
    }
}

/// On agent wakes: move a job on; the threshold notice at a turn boundary.
pub fn on_wake(wb: &mut Workbench, cx: &mut Cx) {
    if let Some((c, s)) = wb.agent.handoff_failed_mode.take() {
        mode_failed(wb, cx, &c, &s);
    }
    if let Some((src, root, rel)) = wb.agent.handoff.save_retry.take() {
        save_to(wb, &src, &root, &rel);
    }
    if wb.agent.handoff.save_pending.is_some() {
        finish_save(wb, cx);
    }
    if wb.agent.handoff.job.is_some() {
        advance(wb, cx);
        return;
    }
    let Some(t) = wb.agent.settings.handoff_auto else { return };
    let Some((c, rt, s)) = wb.agent.current() else { return };
    let (conn, session) = (c.id.clone(), s.to_string());
    let key = extras_key(&conn, &session);
    if wb.agent.handoff.offered.contains(&key) || rt.running_turn().is_some() || wb.agent.send.phase().holds_message() {
        return;
    }
    let Some((used, size)) = rt.session(&session).and_then(|s| s.usage).filter(|u| u.1 > 0) else { return };
    let pct = used * 100 / size;
    if pct < t {
        return;
    }
    wb.agent.handoff.offered.insert(key);
    if wb.agent.settings.handoff_confirm {
        wb.toasts.push_keyed(
            TOAST_OFFER,
            Level::Info,
            &format!("Context is {pct}% full \u{2014} start a fresh session with a handoff?"),
            vec![ToastAction::new("Hand Off", "workbench.action.chat.handoff", json!({"auto": true})), ToastAction::new("Not Now", "workbench.action.chat.handoffNotNow", json!({}))],
            true,
        );
    } else {
        start(wb, cx, true);
    }
}

/// Remember the chat's mode before the notes request switched it (the Facts state it).
pub fn remember_mode(wb: &mut Workbench) {
    let m = wb.agent.current().and_then(|(_, rt, s)| rt.session(s).and_then(|x| x.mode.clone()));
    wb.agent.handoff_prev_mode = m;
}

/// Agent stop / folder switch: the job goes (documents already written stay).
pub fn reset(wb: &mut Workbench) {
    if !matches!(wb.agent.handoff.job.as_ref().map(|j| &j.stage), Some(Stage::Review { .. })) {
        wb.agent.handoff.job = None;
    }
}

pub fn register(wb: &mut Workbench) {
    use crate::commands::Command;
    let c = &mut wb.commands;
    c.register(
        Command::new("workbench.action.chat.handoff", "Start Fresh with Handoff", |wb, cx, a| {
            remember_mode(wb);
            start(wb, cx, a.get("auto").and_then(Value::as_bool).unwrap_or(false))
        })
        .category("Chat"),
    );
    c.register(Command::new("workbench.action.chat.continueHandoff", "Continue in New Session", continue_new).category("Chat"));
    c.register(Command::new("workbench.action.chat.saveHandoff", "Save Handoff to Project...", |wb, cx, a| {
        save_to_project(wb, a);
        finish_save(wb, cx);
    }).category("Chat"));
    c.register(Command::new("workbench.action.chat.discardHandoff", "Discard Handoff", |wb, _cx, _| discard(wb)).category("Chat"));
    c.register(Command::new("workbench.action.chat.handoffNotNow", "Not Now", |wb, _cx, _| not_now(wb)).category("Chat").test_only());
}

/// The state for dump-state / tests.
pub fn state(wb: &Workbench) -> Value {
    let h = &wb.agent.handoff;
    json!({
        "stage": h.job.as_ref().map(|j| match &j.stage {
            Stage::WaitTurn => "waitTurn".to_string(),
            Stage::Mode { target } => format!("mode:{target}"),
            Stage::Notes { .. } => "notes".to_string(),
            Stage::Review { .. } => "review".to_string(),
        }),
        "written": h.written,
        "doc": h.last_doc.as_ref().map(|p| p.to_string_lossy().into_owned()),
        "handed": h.handed.iter().map(|(k, v)| json!({"key": k, "at": v.at, "doc": v.doc.to_string_lossy()})).collect::<Vec<_>>(),
        "offered": h.offered.iter().cloned().collect::<Vec<_>>(),
    })
}

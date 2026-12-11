//! The agents' `open_file` tool (`ferrum_agent::editor_tools`): Claude Code reaches it through
//! the `ferrum_editor` SDK server the bridge hosts beside the Vault's `ferrum` server.
//!
//! * **Attached on its own condition.** [`server_for`]: the user's `ferrum.agent.openFileTool`
//!   (user layer only), Agents on, not a collaboration window. The Vault's server is decided by
//!   `vault::hub` exactly as before; this module only appends its own server to what a Claude
//!   Code process is told ([`with_editor`], [`names_with_editor`]).
//! * **View only.** A call never writes, creates or deletes: it opens a tab (editor mode) or puts
//!   the file's text in Agent Mode's side pane. Everything from the agent is hostile: the path is
//!   resolved against the chat's folder, checked with the agent policy's own resolution
//!   (`Policy::view_check`: no `..`, links followed, never the editor's own data folders, where
//!   the vault lives, nor a credential store), and must name an existing regular file of at most
//!   [`crate::docs::LARGE_FILE_BYTES`]. A file outside the folder opens read-only.
//! * **At most five a turn.** The sixth call of a prompt turn is refused.
//! * **Never blocks.** A call is queued by [`on_request`] and done in [`on_wake`] (which has the
//!   frame context). A remote window's facts come from the server's cache; an unknown path is
//!   asked for and the call waits for the wake its answer brings. Agent Mode's pane waits for the
//!   document store's background load. No timer: a call that waits ends with its turn
//!   ([`cancelled`]).
//! * **A click in the chat** ([`open_clicked`]) goes through the same queue and the same checks
//!   ([`check`]); it differs only in who it is for: no per-turn limit, the opened tab takes the
//!   focus, and a refusal is a short toast instead of an answer to an agent.
//! * Nothing of a call (no path, no text) is logged.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use ferrum_agent::activity::TurnId;
use ferrum_agent::bridge::claude::hub::HubServer;
use ferrum_agent::editor_tools::{self as et, OpenArgs};
use ferrum_agent::policy::{FsProbe, PathRules, Policy, StdFs, ViewRefusal};
use ferrum_agent::runtime::McpReqId;
use ferrum_gfx::Cx;
use serde_json::{Value, json};

use super::hostfs;
use crate::docs::DocId;
use crate::workbench::Workbench;

/// The most text of a file Agent Mode's side pane shows (the rest is named, not shown).
pub const PANE_MAX_BYTES: usize = 256 * 1024;
/// Why a document this tool opened from outside the project folder is read-only.
pub const OUTSIDE_READ_ONLY: &str = "Outside the project folder: opened read-only";

/// A call waiting to be done.
struct Pending {
    conn: String,
    /// The agent's call (`None`: a click of the user's).
    req: Option<McpReqId>,
    id: Value,
    args: OpenArgs,
    /// The column of a click's target.
    col: Option<u32>,
    /// Agent Mode: the document loading for the pane, and whether this call opened it.
    doc: Option<(DocId, bool)>,
    /// The checked facts once known: (the real path, read-only).
    checked: Option<(PathBuf, bool)>,
}

impl Pending {
    fn user(&self) -> bool {
        self.req.is_none()
    }
}

#[derive(Default)]
pub struct OpenFiles {
    queue: Vec<Pending>,
    /// Calls per (connection, prompt turn).
    turns: HashMap<(String, u64), u32>,
    /// The Claude Code connections whose processes may be told the server.
    conns: HashSet<String>,
    /// Counts for dump-state.
    opened: u64,
    refused: u64,
    /// The addresses clicked in the chat (the last 16; scripted runs start no browser).
    pub clicked_urls: Vec<String>,
    /// The pointer is over a clickable target of the chat: the window shows the pointing hand.
    pub link_hover: bool,
    /// [`link_hover`](Self::link_hover) as it was before the window's latest pointer move.
    pub link_was: bool,
}

/// The tool may be given to Claude Code in this window now.
pub fn enabled(wb: &Workbench) -> bool {
    wb.agent.settings.open_file_tool && wb.features.on(crate::features::Feature::Agents) && wb.collab.host.is_none() && wb.collab.guest.is_none() && !wb.host.is_collab()
}

/// The editor tools' server for a new Claude Code process, when [`enabled`].
pub fn server_for(wb: &Workbench) -> Option<HubServer> {
    enabled(wb).then(et::server)
}

/// The Vault's servers `servers` (as `vault::hub` decided them) and, after them, the editor
/// tools' server when connection `conn` is one of Claude Code's and the tool is [`enabled`].
pub fn with_editor(wb: &Workbench, conn: &str, mut servers: Vec<HubServer>) -> Vec<HubServer> {
    if wb.agent.open_file.conns.contains(conn)
        && let Some(s) = server_for(wb)
    {
        servers.push(s);
    }
    servers
}

/// The server names the runtime carries `_ferrum/mcp` for: `names` and the editor tools' server
/// as [`with_editor`] gives it.
pub fn names_with_editor(wb: &Workbench, conn: &str, mut names: Vec<String>) -> Vec<String> {
    if wb.agent.open_file.conns.contains(conn) && enabled(wb) {
        names.push(et::SERVER_NAME.to_string());
    }
    names
}

/// Claude Code connection `conn` started (its bridge has a hub cell).
pub fn started(wb: &mut Workbench, conn: &str) {
    wb.agent.open_file.conns.insert(conn.to_string());
}

/// Connection `conn` ended: its waiting calls go (the runtime answered them).
pub fn conn_ended(wb: &mut Workbench, conn: &str) {
    let s = &mut wb.agent.open_file;
    s.conns.remove(conn);
    s.turns.retain(|(c, _), _| c != conn);
    let (gone, kept): (Vec<Pending>, Vec<Pending>) = std::mem::take(&mut s.queue).into_iter().partition(|p| p.conn == conn);
    s.queue = kept;
    release(wb, &gone);
}

/// Every agent stopped: the waiting calls go (their connections with them).
pub fn all_ended(wb: &mut Workbench) {
    let gone = std::mem::take(&mut wb.agent.open_file.queue);
    wb.agent.open_file = Default::default();
    release(wb, &gone);
}

/// The documents calls that went loaded for the pane (and nothing else shows) are closed.
fn release(wb: &mut Workbench, gone: &[Pending]) {
    for p in gone {
        if let Some((doc, true)) = p.doc
            && wb.docs.get(doc).is_some_and(|d| d.views == 0 && !d.is_dirty())
        {
            wb.drop_doc(doc);
        }
    }
}

/// The setting or the window changed: every Claude Code connection gets what holds now (the
/// Vault's part as `vault::hub` decides it).
pub fn refresh(wb: &mut Workbench) {
    crate::vault::hub::refresh_attachments(wb);
}

fn answer(wb: &mut Workbench, conn: &str, req: McpReqId, message: Value) {
    super::with_rt(wb, conn, |rt, _| rt.answer_mcp(req, message));
}

fn refuse(wb: &mut Workbench, conn: &str, req: McpReqId, id: &Value, code: &str, why: &str) {
    wb.agent.open_file.refused += 1;
    answer(wb, conn, req, et::tool_error(id, code, why));
}

/// A `tools/call` for the editor tools' server passed the runtime's run control: checked now,
/// queued for [`on_wake`].
pub fn on_request(wb: &mut Workbench, conn: &str, req: McpReqId, turn: TurnId, message: Value) {
    let id = et::call_id(&message);
    if !wb.agent.open_file.conns.contains(conn) {
        return refuse(wb, conn, req, &id, "not_available", et::NOT_AVAILABLE);
    }
    if !wb.agent.settings.open_file_tool {
        return refuse(wb, conn, req, &id, "turned_off", et::TURNED_OFF);
    }
    if !enabled(wb) {
        return refuse(wb, conn, req, &id, "not_available", et::NOT_AVAILABLE);
    }
    let args = match et::parse_call(&message) {
        Ok(a) => a,
        Err(why) => return refuse(wb, conn, req, &id, "bad_request", &why),
    };
    // the connection's turns still running (one per chat): the others' counts go
    let running: HashSet<u64> = wb.agent.rt(conn).map(|rt| rt.turns().iter().filter(|t| t.is_running()).map(|t| t.id.0).collect()).unwrap_or_default();
    let s = &mut wb.agent.open_file;
    if count_call(&mut s.turns, conn, turn.0, |t| running.contains(&t)) > et::MAX_OPENS_PER_TURN {
        return refuse(wb, conn, req, &id, "rate_limited", et::TOO_MANY);
    }
    s.queue.push(Pending { conn: conn.to_string(), req: Some(req), id, args, col: None, doc: None, checked: None });
    (wb.waker)();
}

/// One more call of prompt turn `turn` of `conn`: its count with this call. The counts of the
/// connection's turns `running` says ended go; a turn still running (another chat's) keeps its
/// count.
fn count_call(turns: &mut HashMap<(String, u64), u32>, conn: &str, turn: u64, running: impl Fn(u64) -> bool) -> u32 {
    turns.retain(|(c, t), _| c != conn || *t == turn || running(*t));
    let n = turns.entry((conn.to_string(), turn)).or_insert(0);
    *n += 1;
    *n
}

/// The runtime ended call `req` of `conn` (Stop, the turn's end, the agent gone). True: it was
/// one of this tool's.
pub fn cancelled(wb: &mut Workbench, conn: &str, req: McpReqId) -> bool {
    let (gone, kept): (Vec<Pending>, Vec<Pending>) = std::mem::take(&mut wb.agent.open_file.queue).into_iter().partition(|p| p.conn == conn && p.req == Some(req));
    wb.agent.open_file.queue = kept;
    release(wb, &gone);
    !gone.is_empty()
}

enum Step {
    Done(Value),
    /// Refused, with the code of the refusal.
    Refused(String, Value),
    Wait,
}

/// The waiting calls are done, or wait on. True when something on screen changed.
pub fn on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    if wb.agent.open_file.queue.is_empty() {
        return false;
    }
    let queue = std::mem::take(&mut wb.agent.open_file.queue);
    let mut changed = false;
    for mut p in queue {
        match step(wb, cx, &mut p) {
            Step::Wait => wb.agent.open_file.queue.push(p),
            // the connection is gone: nobody to answer
            Step::Done(Value::Null) => {}
            Step::Refused(code, message) => {
                changed = true;
                wb.agent.open_file.refused += 1;
                match p.req {
                    Some(req) => answer(wb, &p.conn, req, message),
                    None => refused_toast(wb, &p.args.path, &code),
                }
            }
            Step::Done(message) => {
                changed = true;
                wb.agent.open_file.opened += 1;
                if let Some(req) = p.req {
                    answer(wb, &p.conn, req, message);
                }
            }
        }
    }
    changed
}

/// The user clicked a path in the chat (`line`, `col`: 1-based, when the text had them): the
/// file opens like an agent's `open_file` call would (the editor, or Agent Mode's pane), after
/// the same refusals. No limit per turn, and the tab takes the focus. The answer comes with the
/// frame that has the file's facts: a toast when it is refused.
pub fn open_clicked(wb: &mut Workbench, cx: &mut Cx, path: &str, line: Option<u32>, col: Option<u32>) {
    let mut path = path.to_string();
    if path.starts_with("~/") || path.starts_with("~\\") {
        match (hostfs::folder_is_remote(wb), dirs::home_dir()) {
            (false, Some(h)) => path = hostfs::rules(wb).join(&h, &path[2..]).to_string_lossy().into_owned(),
            // the remote host's home is not known here
            _ => return refused_toast(wb, &path, "not_found"),
        }
    }
    wb.agent.open_file.queue.push(Pending { conn: String::new(), req: None, id: Value::Null, args: OpenArgs { path, line }, col, doc: None, checked: None });
    on_wake(wb, cx);
}

/// The toast for a click that was refused: only the file's name, never the path.
fn refused_toast(wb: &mut Workbench, path: &str, code: &str) {
    let name = et::file_name(path);
    let text = match code {
        "not_found" => format!("File not found: {name}"),
        "too_large" => format!("This file is too large to open: {name}"),
        _ => "Ferrum does not open this file".to_string(),
    };
    wb.notify(crate::notify::Level::Warning, &text);
}

/// `path` as the agent wrote it, made absolute against the chat's folder by the host's rules:
/// leading `./` parts dropped. `None`: nothing to resolve against.
fn absolute(wb: &Workbench, path: &str) -> Option<PathBuf> {
    let rules = hostfs::rules(wb);
    let p = Path::new(path);
    if rules.is_absolute(p) {
        return Some(p.to_path_buf());
    }
    let mut rel = path;
    while let Some(r) = rel.strip_prefix("./").or_else(|| rel.strip_prefix(".\\").filter(|_| !matches!(rules, PathRules::Posix))) {
        rel = r;
    }
    let root = hostfs::root(wb)?;
    Some(rules.join(&root, rel))
}

fn step(wb: &mut Workbench, cx: &mut Cx, p: &mut Pending) -> Step {
    let err = |code: &str, why: &str| Step::Refused(code.to_string(), et::tool_error(&p.id, code, why));
    if !p.user() && wb.agent.rt(&p.conn).is_none() {
        // the connection is gone: nobody to answer (dropped)
        return Step::Done(Value::Null);
    }
    if p.checked.is_none() {
        match check(wb, &p.args) {
            Ok(Some(c)) => p.checked = Some(c),
            Ok(None) => return Step::Wait,
            Err((code, why)) => return err(code, why),
        }
    }
    let Some((real, read_only)) = p.checked.clone() else { return Step::Wait };
    let line = p.args.line;
    if !crate::agent_mode::is_agent(wb) {
        let was_open = hostfs::doc_of(wb, &real).is_some();
        // the agent's call leaves the keyboard where it is; a click is the user's own action
        let opts = crate::workbench::OpenOptions { preview: false, focus: p.user(), goto: line.map(|l| (l, p.col.unwrap_or(1))), ..Default::default() };
        hostfs::open_in_editor(wb, cx, &real, opts);
        let Some(d) = hostfs::doc_of(wb, &real) else { return err("not_opened", et::NOT_OPENED) };
        if read_only
            && !was_open
            && let Some(doc) = wb.docs.get_mut(d)
        {
            doc.read_only = Some(OUTSIDE_READ_ONLY.into());
        }
        return Step::Done(et::tool_result(&p.id, &opened(&real, read_only, "editor", line)));
    }
    // Agent Mode: the text in the side pane, once the document store loaded it
    // a document closed meanwhile (another call that loaded it is done, or its tab closed) is
    // opened again
    let (doc, ours) = match p.doc.filter(|(d, _)| wb.docs.get(*d).is_some()) {
        Some(d) => d,
        None => {
            let d = match hostfs::doc_of(wb, &real) {
                Some(d) => (d, false),
                None => match hostfs::open_background(wb, &real) {
                    Some(d) => (d, true),
                    None => return err("not_opened", et::NOT_OPENED),
                },
            };
            p.doc = Some(d);
            d
        }
    };
    let Some(d) = wb.docs.get(doc) else { return err("not_opened", et::NOT_OPENED) };
    let text = match &d.load {
        crate::docs::LoadState::Loading => return Step::Wait,
        crate::docs::LoadState::Failed(_) => None,
        crate::docs::LoadState::Ready => Some(pane_text(&d.buffer.text())),
    };
    if ours && d.views == 0 && !d.is_dirty() {
        wb.drop_doc(doc);
    }
    let Some(text) = text else { return err("not_opened", et::NOT_OPENED) };
    let lang = real.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let title = et::file_name(&real.to_string_lossy());
    crate::agent_mode::pane::open_doc(wb, cx, crate::agent_mode::pane::Doc { title, text, file: Some(real.clone()), code: Some(lang), line, handoff: None });
    Step::Done(et::tool_result(&p.id, &opened(&real, true, "pane", line)))
}

/// The answer's body: the path opened, whether it is read-only, where, the line.
fn opened(real: &Path, read_only: bool, at: &str, line: Option<u32>) -> Value {
    let mut b = json!({"opened": real.to_string_lossy(), "readOnly": read_only, "in": at});
    if let Some(l) = line {
        b["line"] = json!(l);
    }
    b
}

/// At most [`PANE_MAX_BYTES`] of `text` (cut at a character), with a line saying so when cut.
fn pane_text(text: &str) -> String {
    if text.len() <= PANE_MAX_BYTES {
        return text.to_string();
    }
    let mut end = PANE_MAX_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n\n(Only the first 256 KB of this file are shown here.)", &text[..end])
}

type Refusal = (&'static str, &'static str);

/// A path that never names a file to show, refused before anything is asked of it. Windows:
/// device names, the device namespaces, pipes and alternate data streams
/// (`winpath::io_refusal`), a part ending in a dot or a space. Elsewhere: anything under
/// `/proc`, `/sys` or `/dev` (a process's environment, memory or open files; devices).
fn special_path(rules: PathRules, p: &Path) -> bool {
    let s = p.to_string_lossy();
    let windows = match rules {
        PathRules::Host => cfg!(windows),
        PathRules::Windows => true,
        PathRules::Posix => false,
    };
    if windows {
        return ferrum_platform::winpath::io_refusal(&s).is_some() || s.split(['\\', '/']).any(|c| c.ends_with('.') || c.ends_with(' '));
    }
    ["/proc", "/sys", "/dev"].iter().any(|d| s.strip_prefix(d).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')))
}

/// The path's facts: `Ok(Some((real path, read-only)))`, `Ok(None)` while a remote host has not
/// reported them (asked for now), or a refusal.
fn check(wb: &Workbench, args: &OpenArgs) -> Result<Option<(PathBuf, bool)>, Refusal> {
    let Some(root) = hostfs::root(wb) else { return Err(("not_available", et::NOT_AVAILABLE)) };
    let Some(abs) = absolute(wb, &args.path) else { return Err(("not_available", et::NOT_AVAILABLE)) };
    let rules = hostfs::rules(wb);
    if rules.has_dot_components(&abs) {
        return Err(("bad_path", et::BAD_PATH));
    }
    if special_path(rules, &abs) {
        return Err(("not_a_file", et::NOT_A_FILE));
    }
    let remote = if hostfs::folder_is_remote(wb) {
        let Some(r) = hostfs::remote(wb) else { return Err(("not_available", et::NOT_AVAILABLE)) };
        if r.facts.get(&abs).is_none() {
            r.want(std::slice::from_ref(&abs));
            return Ok(None);
        }
        Some(r.clone())
    } else {
        None
    };
    let fs: Box<dyn FsProbe> = match &remote {
        Some(r) => Box::new(super::remote::RemoteFs { agents: r.clone(), blocking: false }),
        None => Box::new(StdFs),
    };
    let policy = Policy::new(super::policy_config_for(wb, &root));
    let facts = match policy.view_check(fs.as_ref(), &abs) {
        Ok(f) => f,
        Err(ViewRefusal::Private(_)) => return Err(("not_allowed", et::PRIVATE)),
        Err(ViewRefusal::Path(_)) => return Err(("bad_path", et::BAD_PATH)),
    };
    if !facts.exists {
        return Err(("not_found", et::NOT_FOUND));
    }
    // a link's target is held to the same rule
    if special_path(rules, &facts.real) {
        return Err(("not_a_file", et::NOT_A_FILE));
    }
    // what the real path is (a link's target)
    let Some(info) = hostfs::info(wb, &facts.real) else { return Ok(None) };
    if !info.exists {
        return Err(("not_found", et::NOT_FOUND));
    }
    if info.is_dir {
        return Err(("is_directory", et::IS_DIRECTORY));
    }
    if !info.is_file {
        return Err(("not_a_file", et::NOT_A_FILE));
    }
    if info.len > crate::docs::LARGE_FILE_BYTES as u64 {
        return Err(("too_large", et::TOO_LARGE));
    }
    if remote.is_none() && hostfs::is_vault_file(&facts.real) {
        return Err(("not_allowed", et::PRIVATE));
    }
    Ok(Some((facts.real.clone(), facts.root.is_none())))
}


/// dump-state `/agent/openFile`: switches and counts, never a path.
pub fn dump(wb: &Workbench) -> Value {
    let s = &wb.agent.open_file;
    let mut conns: Vec<&String> = s.conns.iter().collect();
    conns.sort();
    json!({
        "enabled": enabled(wb),
        "conns": conns,
        "waiting": s.queue.len(),
        "opened": s.opened,
        "refused": s.refused,
        "clickedUrls": s.clicked_urls,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_still_running_keeps_its_count_when_another_chat_calls() {
        let mut turns = HashMap::new();
        let running = |t: u64| t == 5 || t == 6;
        for _ in 0..et::MAX_OPENS_PER_TURN {
            count_call(&mut turns, "c", 5, running);
        }
        // another chat of the connection, in its own turn
        assert_eq!(count_call(&mut turns, "c", 6, running), 1);
        assert_eq!(count_call(&mut turns, "c", 5, running), et::MAX_OPENS_PER_TURN + 1, "the first chat's turn is still counted");
        // an ended turn's count goes; another connection's stays
        count_call(&mut turns, "d", 2, |_| false);
        assert_eq!(count_call(&mut turns, "c", 7, |t| t == 7), 1);
        assert!(!turns.contains_key(&("c".to_string(), 5)) && !turns.contains_key(&("c".to_string(), 6)));
        assert!(turns.contains_key(&("d".to_string(), 2)));
    }

    #[test]
    fn device_and_process_paths_are_special() {
        for p in ["/proc/self/environ", "/proc/1234/fd/3", "/proc", "/sys/kernel/x", "/dev/null", "/dev/fd/0"] {
            assert!(special_path(PathRules::Posix, Path::new(p)), "{p}");
        }
        for p in ["/home/u/proc/x", "/devices/a.txt", "/w/data/out.json", "/procfs"] {
            assert!(!special_path(PathRules::Posix, Path::new(p)), "{p}");
        }
        for p in [r"\\.\pipe\x", r"\\?\GLOBALROOT\Device\x", r"C:\w\CON", r"C:\w\nul.txt", r"C:\w\a.txt:secret", r"C:\w\a.txt::$DATA", r"C:\w\vault.bin.", r"C:\w\vault.bin ", r"\\.\C:\w\a.txt"] {
            assert!(special_path(PathRules::Windows, Path::new(p)), "{p}");
        }
        for p in [r"C:\w\out.json", r"\\?\C:\w\out.json", r"\\server\share\out.json"] {
            assert!(!special_path(PathRules::Windows, Path::new(p)), "{p}");
        }
    }
}

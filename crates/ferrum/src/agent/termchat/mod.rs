//! Terminal agents in the app: the command-line agents the user names in the USER settings
//! (`ferrum.agent.terminalAgents`), whether each can start here, and their rows in the lists.
//!
//! * **User settings only.** [`reload`] reads the key from `Settings::user_layer()` and
//!   nothing else: a folder's `.vscode/settings.json`, trusted or not, can neither add nor
//!   change a terminal agent.
//! * **The feature switch first.** While `features::terminal_agents_on` is false (Terminal
//!   agents or Agents off) the key is not read or parsed, every list here is empty, no
//!   resolution runs and no notice is raised.
//! * **The real program.** Whether an agent can start is decided by
//!   `registry::launch_terminal` (the program policy: never inside the folder, never through a
//!   relative `PATH` entry; interpreters and npm shims resolved by the same policy; no batch
//!   file) on a short-lived thread, never on the UI thread. Nothing is run.
//! * **No secret in a dump.** An agent's environment is dumped by name only.
//! * **The start**: [`new_chat`] and [`start`]: Agents and the
//!   feature, the folder, Restricted Mode, the limit of [`MAX_RUNNING`]; the program resolved
//!   AGAIN on a short-lived thread (never the cached `Ready` program of the lists); the first-run
//!   dialog (`confirm`) unless this definition is approved for this host; the folder's gate
//!   (`guard::project_gate`, which for a terminal agent asks on the first start in a folder);
//!   and before the spawn the program resolved again and compared with what the dialog showed
//!   ([`still_what_was_shown`]): a difference starts nothing and asks again. The spawn uses the
//!   [`Approved`] copy only.
//! * **One process per chat**: [`spawn`] starts the approved program itself (never a
//!   shell) in the window's folder with the entry's environment, Ferrum's `PATH` without empty
//!   or relative entries, and no inherited `FERRUM_` name ([`child_config`]); the child and its
//!   process group die with Ferrum (`die_with_parent`). [`stop`], [`stop_all`] (a folder switch,
//!   trust, Agents off, the feature off) and the quit ([`take_terminals`]) end it: hangup, then
//!   kill after 500 ms. Its exit is noticed on the wake its own pty thread sends (no timer).
//! * **History**: a chat that started has an entry in Ferrum's
//!   index ([`index_touch`]: the agent's id and name, the default title "<name> · <date and
//!   time>"). The only thing of the program's that is stored is its title, through
//!   `terminal_agent::title_text` (at most 120 characters), written when it exits, when the user
//!   leaves the chat and on quit ([`persist_title`]); never its screen or a notification. A
//!   past chat (after a restart, or one this window no longer has) opens as its page
//!   ([`open_past`], [`reopen`]): an `Ended` chat that starts nothing until Start Again or
//!   Continue, which go through the dialog and the gate. With the feature off (Agents on) the
//!   page stays, without its buttons.
//! * Terminal agents are not `AgentEntry`s: no ACP connection, probe or runtime exists for
//!   them, and they are not offered where a chat is handed off, for inline chat or for
//!   routines.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

pub mod confirm;
pub mod form;
pub mod review;
pub mod signals;
pub mod view;

use crossbeam_channel::{Receiver, TryRecvError, unbounded};
use ferrum_agent::registry;
use ferrum_agent::terminal_agent::{self, KEY, Rejected, SHELL_ID, SHELL_NAME, TerminalAgent};
use ferrum_platform::cli::Program;
use ferrum_platform::program::ResolveError;
use serde_json::{Value, json};

use super::welcome::{self, RowState};
use crate::host::term::{HostTermEvent, HostTerminal};
use crate::notify::{Level, ToastAction};
use crate::terminal::shell;
use crate::workbench::Workbench;
use ferrum_gfx::Cx;

/// The key of the notice that the setting changed outside Ferrum.
pub const CHANGED_OUTSIDE: &str = "agent.terminal.changedOutside";
/// Its text.
pub const CHANGED_OUTSIDE_TEXT: &str = "Terminal agents in your settings changed outside Ferrum.";
/// What a remote window whose server lacks the capability `terminal-agents` says (the sentence of `ferrum_remote::term`, which refuses to send such a start).
pub const TOO_OLD_TEXT: &str = ferrum_remote::term::NO_CAPABILITY;
/// (Terminal in chat) The Terminal entry in a remote window whose server lacks the
/// capability `terminal-chat` (the sentence of `ferrum_remote::term`, which refuses to send it).
pub const REMOTE_SHELL_TEXT: &str = ferrum_remote::term::NO_CHAT_CAPABILITY;
/// The Terminal entry in a remote window that is not connected.
pub const REMOTE_SHELL_OFFLINE_TEXT: &str = "Terminal needs the connection to the remote host.";
/// The shell could not be started (the error's own text is not shown: it could name a path).
pub const SHELL_START_FAILED_TEXT: &str = "Ferrum could not start the shell.";
/// The thread that looks for the shell could not run or gave no answer.
const SHELL_LOOKUP_TEXT: &str = "Ferrum could not look for the shell.";
/// A remote window that is not connected.
const REMOTE_OFFLINE_TEXT: &str = "Terminal agents need the connection to the remote host.";
/// Restricted Mode: nothing of a terminal agent is looked for (Restricted Mode
/// refuses terminal agents like all agents).
pub const RESTRICTED_TEXT: &str = "Terminal agents need a trusted folder. Ferrum does not look for them in Restricted Mode.";
/// At most this many terminal chats run in one window (step 2).
pub const MAX_RUNNING: usize = 8;
/// The ninth start.
pub const LIMIT_TEXT: &str = "Stop one of the running terminal chats first.";
/// The first-run dialog or the folder's gate was cancelled.
pub const CANCELLED_TEXT: &str = "Not started: you chose Cancel.";
/// The definition the chat was for is not in the settings any more.
pub const GONE_TEXT: &str = "This terminal agent is no longer in your settings.";
/// A start needs the window's folder.
pub const NO_FOLDER_TEXT: &str = "Open a folder to start a terminal agent.";
/// The Terminal entry's sentence for the same refusal.
pub const NO_FOLDER_SHELL_TEXT: &str = "Open a folder to start a terminal.";
/// Another chat's first-run dialog is up (one at a time).
pub const BUSY_TEXT: &str = "Another terminal agent is waiting for your answer. Answer it first, then start this one again.";
/// The folder's gate waits for another agent's scan or question (one at a time).
pub const GATE_BUSY_TEXT: &str = "Another agent is waiting for your answer about this folder. Answer it first, then start this one again.";
/// A start dropped by a folder switch, `agent::stop_all` or the feature going off.
pub const WITHDRAWN_TEXT: &str = "Not started: the folder or the agents of this window changed.";
/// Why a chat ended when the user stopped it (`workbench.action.chat.terminal.stop`).
pub const STOPPED_TEXT: &str = "Stopped.";
/// The chat's state line while its start resolves the program on the resolution thread with no
/// dialog of it up (before or after the folder's gate): Stop ends the start.
pub const RESOLVING_TEXT: &str = "Checking the program before the start\u{2026}";
/// (Terminal in chat) The same line for the Terminal entry: its shell is being looked for.
pub const SHELL_RESOLVING_TEXT: &str = "Starting the shell\u{2026}";
/// Why every chat ended when the feature was turned off.
pub const TURNED_OFF_TEXT: &str = "Terminal in chat was turned off.";
/// This system cannot make sure the program stops when Ferrum stops (`die_with_parent`: Linux
/// before 5.3, no `/proc`, a sandbox that refuses `pidfd_open`): the same sentence as the
/// server's `CHAT_NO_WATCHER`, never the raw error.
pub const NO_WATCHER_TEXT: &str = "This system cannot make sure the shell stops when Ferrum stops (Linux 5.3 or later is needed), so it was not started. Use the terminal panel.";
/// Windows: Ferrum's own environment holds a `FERRUM_` name, which a terminal agent must not
/// get, and the Windows start cannot leave an inherited name out yet: nothing starts (fail
/// closed).
pub const WINDOWS_ENV_TEXT: &str = "Ferrum was started with settings in its environment whose names start with FERRUM_. A terminal in a chat must not get them, and on Windows Ferrum cannot leave them out yet, so it was not started. Start Ferrum without them, or use the terminal panel.";
/// Nothing of Ferrum's `PATH` can be given to the child: the ACP
/// agents' sentence.
pub const NO_PATH_TEXT: &str = ferrum_agent::transport::NO_PATH_TEXT;
/// The program's path or an argument is not valid Unicode (a terminal starts with text only).
pub const NOT_UNICODE_TEXT: &str = "The program's path or one of its arguments is not valid Unicode, so Ferrum cannot start it.";
/// The folder's check did not finish within its cap (`guard::TIMED_OUT_ERROR`, in a terminal
/// agent's words).
pub const GATE_TIMED_OUT_TEXT: &str = "Ferrum could not check this folder's agent configuration in time; nothing was started. Start it again to retry.";
/// A past chat's page, under its first line.
pub const PAST_TEXT: &str = "This terminal chat ended when Ferrum closed. Its screen was not kept.";
/// The prefix of every toast key of the terminal chats (`agent::stop_all` dismisses them); a
/// chat's own toasts are keyed [`toast_prefix`].
pub const TOAST_PREFIX: &str = "agent.terminal.";

/// Where a terminal chat is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Waiting for the program's resolution or the first-run dialog.
    Confirming,
    /// Approved; waiting for the folder's gate (and the check right before the spawn).
    Gating,
    Starting,
    Running,
    Exited(Option<i32>),
    Lost(String),
    /// Not started, or ended: `TermChat::error` says why.
    Ended,
}

impl State {
    pub fn name(&self) -> &'static str {
        match self {
            State::Confirming => "confirming",
            State::Gating => "gating",
            State::Starting => "starting",
            State::Running => "running",
            State::Exited(_) => "exited",
            State::Lost(_) => "lost",
            State::Ended => "ended",
        }
    }
}

/// What the user was shown and approved for this start: the spawn uses this copy and nothing else.
#[derive(Clone, PartialEq, Eq)]
pub struct Approved {
    pub agent: TerminalAgent,
    pub program: Program,
    pub host: String,
    pub fingerprint: [u8; 32],
    pub resume: bool,
}

/// One terminal chat.
pub struct TermChat {
    pub id: String,
    /// `term:<id>`.
    pub agent: String,
    /// The printed name ("<name> (terminal agent)").
    pub name: String,
    pub state: State,
    pub resumed: bool,
    /// What the user answered Start to in the first-run dialog of this start, or what the approval
    /// store held when this start resolved the program: never set by a dialog
    /// that is only shown, cancelled or withdrawn. Cleared by [`fail`] and when a start ends.
    pub approved: Option<Approved>,
    /// (Terminal in chat) The shell the Terminal entry's chat started last (its `<where>`).
    pub shell: Option<shell::Spec>,
    /// (Terminal in chat) The Windows shell the user picked for this start ("PowerShell" or
    /// "Command Prompt", asked each time and never remembered); `None` where nothing is asked.
    shell_choice: Option<&'static str>,
    /// What the first-run dialog of this start asks about (`None`: no dialog
    /// asks): it approves nothing; only the dialog's Start moves it to [`Self::approved`].
    pub asking: Option<Approved>,
    pub surface: Option<crate::terminal::surface::Surface>,
    /// The program's title (OSC 0 / 2) through `terminal_agent::title_text` only; `None`: the
    /// default title.
    pub title: Option<String>,
    /// The index key of the folder the chat's entry is in (`None` before the start).
    pub folder_key: Option<String>,
    /// The scratch folder [`new_chat`] made for this chat while no process of
    /// the window has run in it: removed when it is left empty and unused ([`release_scratch`]).
    made_scratch: Option<PathBuf>,
    /// The title last written to the index ([`persist_title`] writes only a change).
    pub persisted_title: Option<String>,
    pub started_ms: i64,
    /// A past chat: the first line of its page ("<name> (terminal agent) · <date and
    /// time> · <folder>"). Cleared when it runs again.
    pub past: Option<String>,
    /// What the program last said about itself (`signals`): the row's state slot.
    pub attention: Option<signals::Attention>,
    /// The newest notification's text, from `terminal_agent::notice_text` (the row's notice).
    pub notice: Option<String>,
    /// A toast of this waiting episode was pushed: later bells and notifications update the
    /// notice and the row only (`signals`).
    pub toasted: bool,
    /// Why a running chat was ended by Ferrum or the user ([`stop`]); `None` after an exit of
    /// the program's own.
    pub stopped: Option<String>,
    /// The program tried to set the clipboard (OSC 52) and the chat said so: once per chat.
    pub osc52_told: bool,
    /// What this program was last told about the keyboard focus (`CSI I` / `CSI O` when it asked
    /// for focus events): in for the shown, focused chat, out for every other; `None` before the first paint of this process.
    pub focus_told: Option<bool>,
    pub error: Option<String>,
    /// The child's `PATH`: Ferrum's own without empty or relative entries, computed with the
    /// start's resolution (on its thread); `None`: Ferrum has no `PATH`.
    child_path: Option<OsString>,
    /// A start in a remote window: the agent host the program was resolved by and its
    /// resolution there (what the server is told was shown); `None` on this machine.
    remote: Option<RemoteStart>,
    /// (Terminal in chat) The Terminal entry's shell, looked for on its thread ([`start_shell`]):
    /// the shell and the path it is executed by ([`ShellFound`]).
    shell_job: Option<Receiver<Result<ShellFound, String>>>,
    /// The start's resolution of the program on its way (one at a time), with [`Self::child_path`].
    job: Option<Receiver<StartResolution>>,
}

/// (Terminal in chat) The shell a start found: what was chosen and the path that was checked
/// (`terminal::shell::exec_path`: links resolved; `None`: the program as it is).
type ShellFound = (shell::Spec, Option<String>);

/// A start's resolution of the program, the child's `PATH` computed on the same thread (this
/// machine), and the host's resolution (a remote window).
type StartResolution = (Result<Program, ResolveError>, Option<OsString>, Option<RemoteStart>);

/// The host's (Posix) bytes of a launch item as the `OsString` a `Program` holds.
fn os_bytes(b: &[u8]) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(b).to_os_string()
    }
    #[cfg(not(unix))]
    {
        OsString::from(String::from_utf8_lossy(b).into_owned())
    }
}

/// What a remote host's server resolved for a start: the program's path and the whole
/// launch prefix (`AgentResolved`), sent back as `OpenTerminal.expect` / `expect_launch` so the
/// server refuses any other resolution; and the agent host channel that resolved it (its folder
/// and trust are the program's).
#[derive(Clone)]
struct RemoteStart {
    agents: std::sync::Arc<super::remote::RemoteAgents>,
    path: ferrum_remote::RemotePath,
    launch: Vec<Vec<u8>>,
}

/// The host's resolution of a terminal agent's `command` (`AgentResolve` of
/// `AgentProgramW { terminal: true }`: the server's own program policy in its login `PATH`,
/// never inside the folder; nothing is run). Blocking: a resolution thread only.
fn resolve_on_host(agents: &std::sync::Arc<super::remote::RemoteAgents>, command: &str) -> (Result<Program, ResolveError>, Option<RemoteStart>) {
    match agents.resolve_terminal(command) {
        Ok(r) => {
            let launch: Vec<OsString> = r.launch.iter().map(|b| os_bytes(b)).collect();
            match Program::from_launch(&launch) {
                Some(p) => (Ok(p), Some(RemoteStart { agents: agents.clone(), path: r.path, launch: r.launch })),
                None => (Err(ResolveError::Refused("The remote host did not say which program it starts.".into())), None),
            }
        }
        Err((true, why)) => (Err(ResolveError::Refused(why)), None),
        Err((false, why)) => (Err(ResolveError::NotFound(why)), None),
    }
}

/// Whether a terminal agent can start here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermAvail {
    Checking,
    /// The program a start runs (what the first-run dialog shows).
    Ready { program: Program },
    NotFound { hint: String },
    /// Found, and refused by the policy (inside the folder, through a relative `PATH` entry,
    /// a batch file that is not an npm shim), or it cannot run in this window.
    Refused { reason: String },
    /// The remote host's server lacks the capability `terminal-agents`.
    TooOld,
}

impl TermAvail {
    fn name(&self) -> &'static str {
        match self {
            TermAvail::Checking => "checking",
            TermAvail::Ready { .. } => "ready",
            TermAvail::NotFound { .. } => "notFound",
            TermAvail::Refused { .. } => "refused",
            TermAvail::TooOld => "tooOld",
        }
    }
}

/// What the terminal agents did (dump-state).
#[derive(Clone, Debug, Default)]
pub struct Counts {
    /// Notices that the setting changed outside Ferrum.
    pub changed_outside: u64,
    /// Processes started ([`spawn`]).
    pub spawns: u64,
    /// Running chats ended by [`stop`] (the user, a folder switch, trust, Agents or the feature off).
    pub stops: u64,
    /// Programs that exited on their own (or whose session was lost).
    pub exits: u64,
    /// Starts that went back to the first-run dialog because the definition or the program
    /// changed since the dialog showed it.
    pub restarts_from_change: u64,
    /// Starts refused by [`MAX_RUNNING`].
    pub refused_limit: u64,
    /// Scratch folders of chats that never ran a process, removed ([`release_scratch`]).
    pub scratch_removed: u64,
    /// The starts' own resolutions of the program.
    pub start_resolves: u64,
    /// Resolution jobs started (the resolver's counter).
    pub resolve_jobs: u64,
}

/// The terminal agents of the window (`AgentService::term`).
#[derive(Default)]
pub struct TermChats {
    pub agents: Vec<TerminalAgent>,
    pub rejected: Vec<Rejected>,
    /// By agent id (`term:<id>`).
    pub avail: BTreeMap<String, TermAvail>,
    /// The terminal chats of the window.
    pub chats: Vec<TermChat>,
    /// The approvals (`confirm.rs`).
    pub confirm: confirm::Store,
    /// The chat whose first-run dialog is up (one at a time).
    pub dialog: Option<String>,
    /// The chat whose start waits for the folder's gate.
    pub gating: Option<String>,
    /// The terminal chat the commands act on when they name none (the newest one).
    pub current: Option<String>,
    /// The terminal chat the chat view shows: its body is the program's terminal. Set
    /// by a new chat, cleared when another chat opens ([`unshow`]).
    pub shown: Option<String>,
    /// The cell size (width, height) of the last painted chat terminal, for a debounced resize.
    pub cell: (f32, f32),
    /// Review by folder snapshot: the snapshots and what changed since each chat started.
    pub review: review::Review,
    /// Scratch folders made for terminal chats that went away without a process
    /// having run in them: removed when the window is no longer on them ([`release_scratch`]).
    left_scratch: Vec<PathBuf>,
    /// A list that shows the terminal chats' rows (the History tab, Agent Mode's nav) is on
    /// screen: every chat's title wakes the window ([`lists_shown`]).
    lists: bool,
    /// Each agent's program as the last start resolved it (the resolution of NOW for
    /// [`still_what_was_shown`]; never what is spawned).
    last_resolved: BTreeMap<String, Program>,
    pub counts: Counts,
    /// Custom ACP agents (`ferrum.agent.customAgents`) that are not added, with the reason
    /// (`registry::with_user_agents_noted`): listed beside the rejected terminal agents.
    pub skipped_custom: Vec<(String, String)>,
    /// This window's own write of the key (the form, the test hook): the reload it
    /// causes raises no notice.
    own_write: bool,
    /// A list was read since the feature came on: only a change after that is a notice.
    loaded: bool,
    /// The host and folders the last resolution was for.
    resolved_for: Option<(String, Vec<PathBuf>)>,
    resolve_rx: Option<Receiver<Vec<(String, TermAvail)>>>,
    /// The resolution thread runs (at most one at a time; it clears this when it ends). Kept
    /// when the feature goes off, so a thread still running is never joined by a second.
    busy: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// A newer list, host or folder came while the thread ran: its answer is not used, and the
    /// resolution starts again when it ends.
    queued: bool,
}

/// Terminal agents are in effect: the feature (with Agents) is on and `ferrum.agent.enabled` is
/// not false. Off means off: nothing is read or resolved.
fn on(wb: &Workbench) -> bool {
    crate::features::terminal_agents_on(wb) && wb.agent.settings.enabled
}

/// `agent_id` is a terminal agent's (`term:<id>`).
pub fn is_terminal(agent_id: &str) -> bool {
    terminal_agent::is_terminal_id(agent_id)
}

/// `agent_id` is the fixed Terminal entry's ([`SHELL_ID`]): the user's shell, no definition.
pub fn is_shell(agent_id: &str) -> bool {
    agent_id == SHELL_ID
}

/// The Terminal entry can be offered: the feature (with Agents) is in effect.
pub fn shell_on(wb: &Workbench) -> bool {
    on(wb)
}

/// Chat `chat` is the Terminal entry's.
pub(crate) fn chat_is_shell(wb: &Workbench, chat: &str) -> bool {
    wb.agent.term.chats.iter().any(|c| c.id == chat && is_shell(&c.agent))
}

/// The user-defined terminal agents of `ferrum.agent.terminalAgents` exist only in a
/// debug build's scripted test run, where the old suites still run them. Everywhere else
/// (always in a release build) none is read, listed or offered: no rows, no cards, no form, no
/// "Add a terminal agent...", no "changed outside" notice, no resolution; a settings file that
/// still has the key is left as it is, silently. The Terminal entry does not depend on this.
pub fn old_definitions_on(wb: &Workbench) -> bool {
    cfg!(debug_assertions) && wb.start.test_mode && !release_like()
}

/// Tests (a debug build's scripted run only; a release binary holds no such name): this run
/// behaves as a release build does ([`old_definitions_on`] false).
#[cfg(debug_assertions)]
fn release_like() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("FERRUM_TEST_TERMINAL_NO_OLD_DEFINITIONS").is_some())
}

#[cfg(not(debug_assertions))]
fn release_like() -> bool {
    true
}

/// The configured terminal agent `agent_id` (`term:<id>`); none while the feature is off.
pub fn agent<'a>(wb: &'a Workbench, agent_id: &str) -> Option<&'a TerminalAgent> {
    let id = agent_id.strip_prefix(terminal_agent::ID_PREFIX)?;
    wb.agent.term.agents.iter().find(|a| a.id == id)
}

/// The host a terminal agent runs on: `"local"`, or the key trust uses for the window's host.
pub fn host_key(wb: &Workbench) -> String {
    match super::hostfs::folder_is_remote(wb) {
        true => wb.host.key_prefix().unwrap_or_else(|| "local".into()),
        false => "local".into(),
    }
}

/// Read the list again: from the USER layer only, and only while the feature is on.
/// `from_file_event`: the settings were reloaded (the file's change event, or a write of this
/// window): a list that differs from the one in memory, not written by this window, raises the
/// notice that it changed outside Ferrum.
pub fn reload(wb: &mut Workbench, from_file_event: bool) {
    if !on(wb) {
        // a start waiting for an answer is dropped without one; a chat message that waited behind
        // it goes on to its own gate (Agents may still be on). (A running chat was
        // stopped by `stop_all` / `stop_all_resuming` before; one left would be ended by the drop
        // below: hangup, then kill.)
        withdraw_all(wb, true);
        // the chats' snapshots are dropped off the UI thread; the count stays
        review::forget_all(wb);
        let review = std::mem::take(&mut wb.agent.term.review);
        // nothing of the setting is read while the feature is not in effect
        let counts = std::mem::take(&mut wb.agent.term.counts);
        let skipped = std::mem::take(&mut wb.agent.term.skipped_custom);
        let busy = wb.agent.term.busy.clone();
        // a past chat's page stays (listed, not startable): no program belongs to it
        let past: Vec<TermChat> = std::mem::take(&mut wb.agent.term.chats).into_iter().filter(|c| c.past.is_some() && c.surface.is_none()).collect();
        let shown = wb.agent.term.shown.clone().filter(|s| past.iter().any(|c| c.id == *s));
        wb.agent.term = TermChats { counts, review, skipped_custom: skipped, busy, chats: past, current: shown.clone(), shown, ..Default::default() };
        wb.toasts.dismiss_key(CHANGED_OUTSIDE);
        return;
    }
    // outside a debug build's test run no definition is read: the key is ignored
    // silently (no notice, no rewrite of the file)
    if !old_definitions_on(wb) {
        let t = &mut wb.agent.term;
        let had = !t.agents.is_empty() || !t.rejected.is_empty();
        t.agents.clear();
        t.rejected.clear();
        t.avail.clear();
        t.own_write = false;
        t.loaded = true;
        t.resolved_for = None;
        t.resolve_rx = None;
        wb.toasts.dismiss_key(CHANGED_OUTSIDE);
        if had {
            wb.agent.chat_dirty = true;
        }
        return;
    }
    let value = ferrum_workspace::settings::lookup(wb.settings.user_layer(), KEY);
    let other_names: Vec<String> = wb.agent.entries.iter().map(|e| e.display_name.clone()).collect();
    let (agents, rejected) = terminal_agent::parse(value.as_ref(), &other_names);
    let t = &mut wb.agent.term;
    let changed = t.agents != agents || t.rejected != rejected;
    let outside = changed && from_file_event && t.loaded && !t.own_write;
    t.own_write = false;
    t.loaded = true;
    if changed {
        t.agents = agents;
        t.rejected = rejected;
        t.avail.retain(|id, _| t.agents.iter().any(|a| a.agent_id() == *id));
        t.resolved_for = None;
    }
    if outside {
        t.counts.changed_outside += 1;
        // "Show": the settings file at the list
        let show = ToastAction::new("Show", "workbench.action.chat.manageTerminalAgents", Value::Null);
        wb.toasts.push_keyed(CHANGED_OUTSIDE, Level::Warning, CHANGED_OUTSIDE_TEXT, vec![show], true);
    }
    ensure_resolved(wb);
    if changed {
        wb.agent.chat_dirty = true;
    }
}

/// This window writes the list (the form; the test hook): no notice for it.
pub fn set_user(wb: &mut Workbench, value: Value) -> anyhow::Result<()> {
    // no definition is written where none is read
    if !old_definitions_on(wb) {
        return Ok(());
    }
    wb.agent.term.own_write = true;
    let r = wb.settings.set_user(KEY, value);
    super::reload_settings(wb);
    // a write that changed nothing leaves no flag behind for an outside change
    wb.agent.term.own_write = false;
    r
}

/// Resolve every agent's program for the window's host and folders, unless that was done:
/// once per change of the list, the host, the folders or the trust, on a short-lived thread, at
/// most one at a time (a change while it runs waits for it and starts again). Nothing is looked
/// for in Restricted Mode.
pub fn ensure_resolved(wb: &mut Workbench) {
    // no definition, no resolution thread
    if !on(wb) || !old_definitions_on(wb) {
        return;
    }
    let roots: Vec<PathBuf> = super::hostfs::root_display(wb).into_iter().collect();
    let remote = super::hostfs::folder_is_remote(wb);
    let trusted = wb.agents_trusted();
    // a remote window resolves again when the connection or its server changes
    let host = match (remote, wb.host.conn()) {
        (false, _) => host_key(wb),
        (true, None) => format!("{} offline", host_key(wb)),
        (true, Some(c)) => format!("{} {} {}", host_key(wb), c.server_has(ferrum_remote::version::CAP_TERMINAL_AGENTS), wb.host.generation()),
    };
    let key = (format!("{host} trusted={trusted}"), roots.clone());
    if wb.agent.term.resolved_for.as_ref() == Some(&key) {
        return;
    }
    let ids: Vec<String> = wb.agent.term.agents.iter().map(TerminalAgent::agent_id).collect();
    let t = &mut wb.agent.term;
    t.resolve_rx = None;
    t.avail.clear();
    if t.busy.load(std::sync::atomic::Ordering::SeqCst) {
        // the running thread's answer is for an older list: wait for it, then start again
        t.queued = true;
        t.resolved_for = None;
        t.avail = ids.into_iter().map(|id| (id, TermAvail::Checking)).collect();
        return;
    }
    t.resolved_for = Some(key);
    // (found by the Agent Mode test) a resolution queued while the last thread
    // ran is this one: its answer must not be dropped as one for an older list (`apply_results`)
    t.queued = false;
    if ids.is_empty() {
        return;
    }
    let fixed = if !trusted {
        Some(TermAvail::Refused { reason: RESTRICTED_TEXT.into() })
    } else if remote {
        // a server without the capability is asked nothing; one with it resolves the
        // programs itself (below)
        match wb.host.conn() {
            None => Some(TermAvail::Refused { reason: REMOTE_OFFLINE_TEXT.into() }),
            Some(c) if !c.server_has(ferrum_remote::version::CAP_TERMINAL_AGENTS) => Some(TermAvail::TooOld),
            Some(_) => None,
        }
    } else {
        None
    };
    if let Some(a) = fixed {
        wb.agent.term.avail = ids.into_iter().map(|id| (id, a.clone())).collect();
        return;
    }
    // a remote window's programs are the host's: its agent host channel (opened here,
    // the first request on it is the first resolution) resolves them by the server's own policy
    let host_agents = match remote {
        true => match super::ensure_remote(wb) {
            Some(a) => Some(a),
            None => {
                let reason = super::unavailable_reason(wb).unwrap_or_else(|| REMOTE_OFFLINE_TEXT.into());
                wb.agent.term.avail = ids.into_iter().map(|id| (id, TermAvail::Refused { reason: reason.clone() })).collect();
                return;
            }
        },
        false => None,
    };
    let commands: Vec<(String, String)> = wb.agent.term.agents.iter().map(|a| (a.agent_id(), a.command.clone())).collect();
    let t = &mut wb.agent.term;
    for id in &ids {
        t.avail.insert(id.clone(), TermAvail::Checking);
    }
    let (tx, rx) = unbounded();
    let waker = wb.waker.clone();
    let busy = t.busy.clone();
    busy.store(true, std::sync::atomic::Ordering::SeqCst);
    t.counts.resolve_jobs += 1;
    let spawned = std::thread::Builder::new().name("ferrum-agent-term-detect".into()).spawn({
        let busy = busy.clone();
        move || {
            let out: Vec<(String, TermAvail)> = commands
                .into_iter()
                .map(|(id, command)| match &host_agents {
                    Some(a) => (id, avail_of(resolve_on_host(a, &command).0)),
                    None => (id, avail_of(registry::launch_terminal(&command, &roots, &registry::resolve_terminal))),
                })
                .collect();
            busy.store(false, std::sync::atomic::Ordering::SeqCst);
            let _ = tx.send(out);
            // also when nobody waits for the answer: a queued resolution starts on this wake
            waker();
        }
    });
    match spawned {
        Ok(_) => wb.agent.term.resolve_rx = Some(rx),
        Err(e) => {
            busy.store(false, std::sync::atomic::Ordering::SeqCst);
            let reason = format!("Ferrum could not look for the program ({e}).");
            for a in wb.agent.term.avail.values_mut() {
                *a = TermAvail::Refused { reason: reason.clone() };
            }
        }
    }
}

/// Look again ("Check Again", Chat: Check Installed Agents): the next [`ensure_resolved`]
/// resolves every program anew.
pub fn forget_resolution(wb: &mut Workbench) {
    wb.agent.term.resolved_for = None;
}

/// What the resolver's verdict means for the lists.
fn avail_of(r: Result<Program, ResolveError>) -> TermAvail {
    match r {
        Ok(program) => TermAvail::Ready { program },
        Err(ResolveError::NotFound(hint)) => TermAvail::NotFound { hint },
        Err(ResolveError::Refused(reason)) => TermAvail::Refused { reason },
    }
}

/// The resolution thread ended (on the wake it sent): the lists' and the starts'. True when
/// something shown changed.
pub fn on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    // who is looked at now (a hidden chat's output wakes nothing; its exit still does)
    sync_visibility(wb, super::chat_visible(wb) && !cx.is_occluded());
    // whether a list showing the chats' rows is on screen (their titles wake the window then)
    sync_lists(wb, !cx.is_occluded());
    let mut changed = surfaces_on_wake(wb, cx);
    // a folder snapshot finished: the spawn it waited for goes on, or a comparison is shown
    changed |= review::on_wake(wb, cx);
    changed |= view::apply_pending_resize(wb);
    changed |= starts_on_wake(wb, cx);
    if let Some(rx) = &wb.agent.term.resolve_rx
        && let Ok(results) = rx.try_recv()
    {
        wb.agent.term.resolve_rx = None;
        changed |= apply_results(&mut wb.agent.term, results);
    }
    let t = &wb.agent.term;
    if t.queued && !t.busy.load(std::sync::atomic::Ordering::SeqCst) {
        wb.agent.term.queued = false;
        ensure_resolved(wb);
        changed = true;
    }
    if changed {
        wb.agent.chat_dirty = true;
    }
    changed
}

/// A thread's answer: used unless a newer list is waiting for its own (then it is for an older
/// one).
fn apply_results(t: &mut TermChats, results: Vec<(String, TermAvail)>) -> bool {
    if t.queued {
        return false;
    }
    for (id, a) in results {
        if let Some(slot) = t.avail.get_mut(&id) {
            *slot = a;
        }
    }
    true
}

/// The state of a terminal agent's row in the lists of agents (not `row_state`,
/// which is a chat row's state slot).
pub fn agent_row_state(wb: &Workbench, agent_id: &str) -> RowState {
    match wb.agent.term.avail.get(agent_id) {
        None | Some(TermAvail::Checking) => RowState::Checking,
        Some(TermAvail::Ready { .. }) => RowState::Ready,
        Some(TermAvail::NotFound { .. }) => RowState::NotInstalled,
        Some(TermAvail::Refused { reason }) => RowState::NotUsable(reason.clone()),
        Some(TermAvail::TooOld) => RowState::NotUsable(TOO_OLD_TEXT.into()),
    }
}

/// The rows of the terminal agents, after the other agents' (none while the feature is off).
/// The name always says "(terminal agent)".
pub fn rows(wb: &Workbench) -> Vec<welcome::Row> {
    if !on(wb) {
        return Vec::new();
    }
    wb.agent
        .term
        .agents
        .iter()
        .map(|a| {
            let id = a.agent_id();
            let state = agent_row_state(wb, &id);
            let shown = state.label().to_string();
            welcome::Row { id, name: a.printed(), state, shown }
        })
        .collect()
}

/// `/agent/terminal`: the feature, the agents (environment names only, never a value), the
/// rejected entries, the counts.
pub fn dump(wb: &Workbench) -> Value {
    let t = &wb.agent.term;
    let feature = match (on(wb), wb.features.on(crate::features::Feature::Agents) && wb.agent.settings.enabled) {
        (true, _) => "on",
        (false, false) => "needsAgents",
        (false, true) => "off",
    };
    let agents: Vec<Value> = t
        .agents
        .iter()
        .map(|a| {
            let avail = t.avail.get(&a.agent_id());
            let program = match avail {
                Some(TermAvail::Ready { program }) => Some(program),
                _ => None,
            };
            json!({
                "id": a.id,
                "agent": a.agent_id(),
                "name": a.name,
                "printed": a.printed(),
                "command": a.command,
                "args": a.args,
                "resumeArgs": a.resume_args,
                "envNames": a.env_names(),
                "icon": a.icon.map(String::from),
                "bell": format!("{:?}", a.bell).to_ascii_lowercase(),
                "state": avail.map_or("checking", TermAvail::name),
                "added": super::added::is_added(wb, &a.agent_id()),
                "why": match avail {
                    Some(TermAvail::NotFound { hint }) => Some(hint.clone()),
                    Some(TermAvail::Refused { reason }) => Some(reason.clone()),
                    Some(TermAvail::TooOld) => Some(TOO_OLD_TEXT.to_string()),
                    _ => None,
                },
                "program": program.map(|p| p.exec.to_string_lossy().into_owned()),
                "pre": program.map(|p| p.pre.iter().map(|x| x.to_string_lossy().into_owned()).collect::<Vec<_>>()),
            })
        })
        .collect();
    json!({
        "feature": feature,
        "agents": agents,
        // the summary entry (no id, "N more entries are not read") is marked as one
        "rejected": t.rejected.iter().map(|r| json!({"index": r.index, "id": r.id, "reason": r.reason, "summary": r.id.is_none() && r.index >= terminal_agent::MAX_AGENTS,
            // a rejected definition is no agent the user added
            "added": r.id.as_ref().is_some_and(|id| super::added::is_added(wb, &format!("{}{id}", terminal_agent::ID_PREFIX)))})).collect::<Vec<_>>(),
        "skippedCustom": t.skipped_custom.iter().map(|(id, why)| json!({"id": id, "reason": why})).collect::<Vec<_>>(),
        "rows": rows(wb).iter().map(|r| json!({"id": r.id, "name": r.name, "state": r.state.label()})).collect::<Vec<_>>(),
        "chats": t.chats.iter().map(|c| json!({
            "id": c.id,
            "agent": c.agent,
            "name": c.name,
            "state": c.state.name(),
            "code": match &c.state { State::Exited(code) => json!(code), _ => Value::Null },
            // (a stopped chat keeps its screen, not its process: no pid)
            "pid": c.surface.as_ref().filter(|s| !s.term.is_ended()).map(|s| s.term.pid()),
            "remote": c.surface.as_ref().is_some_and(|s| s.term.is_remote()),
            "host": c.approved.as_ref().or(c.asking.as_ref()).map(|a| a.host.clone()), // also while the dialog asks
            "resumed": c.resumed,
            "stopped": c.stopped,
            "error": c.error,
            "shown": t.shown.as_deref() == Some(c.id.as_str()),
            "visibility": c.surface.as_ref().map(|s| format!("{:?}", s.term.visibility())),
            "wakes": c.surface.as_ref().map(|s| s.term.wake_count()),
            "cols": c.surface.as_ref().map(|s| s.dims.0),
            "rows": c.surface.as_ref().map(|s| s.dims.1),
            "resolving": c.job.is_some() || c.shell_job.is_some(),
            "shellChoice": c.shell_choice,
            // A past chat's page (nothing runs)
            "past": c.past.is_some(),
            // The program's signals, every text through `title_text` / `notice_text`
            "title": c.title,
            "attention": c.attention.map(signals::Attention::name),
            "notice": c.notice,
            "toasted": c.toasted,
            // What changed in the folder since the chat started (`null` before a comparison)
            "review": review::dump(wb, &c.id),
            "rowState": row_state(wb, &c.agent, &c.id),
            "stateText": state_text(wb, &c.id),
            // the chat has a "before" snapshot to compare with
            "reviewSnapshot": review::has_snapshot(wb, &c.id),
            // its snapshot is another agent host's: the last list stays, no Refresh
            "reviewStale": review::stale(wb, &c.id),
            // the shell started before its snapshot was complete: Review says so
            "reviewAhead": review::ahead(wb, &c.id),
            "reviewEndedFirst": review::ended_first(wb, &c.id),
            // what was approved: never a value of the definition
            "approved": c.approved.as_ref().map(|a| json!({"fingerprint": ferrum_agent::sha256::hex(&a.fingerprint), "host": a.host, "resume": a.resume, "program": a.program.exec.to_string_lossy()})),
            // what the first-run dialog asks about: approves nothing
            "asking": c.asking.as_ref().map(|a| json!({"fingerprint": ferrum_agent::sha256::hex(&a.fingerprint), "host": a.host, "resume": a.resume, "program": a.program.exec.to_string_lossy()})),
        })).collect::<Vec<_>>(),
        "dialog": t.dialog,
        "gating": t.gating,
        "listsShown": t.lists,
        "current": t.current,
        "confirm": confirm::dump(wb),
        "resolving": t.resolve_rx.is_some(),
        // (test mode only) remote agent hosts alive in this process
        "liveAgentHosts": wb.start.test_mode.then(|| super::remote::LIVE.load(std::sync::atomic::Ordering::Relaxed)),
        // the chat whose folder snapshot is being taken
        "snapshotFor": review::job_chat(wb),
        "queued": t.queued,
        "counts": {"changedOutside": t.counts.changed_outside, "resolveJobs": t.counts.resolve_jobs, "spawns": t.counts.spawns, "stops": t.counts.stops, "exits": t.counts.exits, "restartsFromChange": t.counts.restarts_from_change, "refusedLimit": t.counts.refused_limit, "scratchRemoved": t.counts.scratch_removed, "startResolves": t.counts.start_resolves, "snapshots": t.review.snapshots},
    })
}

// ---------------------------------------------------------------- the start

/// A new chat id: `t-` and 16 hex digits (the hasher's keys come from the OS).
fn new_chat_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    h.write_u64(N.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    format!("t-{:016x}", h.finish())
}

fn chat_mut<'a>(wb: &'a mut Workbench, chat: &str) -> Option<&'a mut TermChat> {
    wb.agent.term.chats.iter_mut().find(|c| c.id == chat)
}

/// Terminal chats that run (or are being started).
pub fn running(wb: &Workbench) -> usize {
    wb.agent.term.chats.iter().filter(|c| matches!(c.state, State::Starting | State::Running)).count()
}

/// A new terminal chat with `agent_id` (`term:<id>`), started at once (the dialog, the gate).
/// The Terminal entry in a Windows local folder asks first, PowerShell or Command Prompt
/// ([`ask_shell`]): at the Quick Pick here, as no control is known; [`new_chat_at`] knows one.
/// No control known: the question opens at the Quick Pick; callers that have a control use
/// new_chat_at.
pub fn new_chat(wb: &mut Workbench, cx: &mut Cx, agent_id: &str) {
    new_chat_at(wb, cx, agent_id, None, false);
}

/// [`new_chat`] from the control that was clicked (`at`: the control and where it is) or the keyboard
/// (`keyboard`): where the Windows question opens, belonging to that control. No chat is made until
/// it is answered; a start that would be refused anyway asks nothing (the chat is made and says why).
pub fn new_chat_at(wb: &mut Workbench, cx: &mut Cx, agent_id: &str, at: Option<(super::menu::Control, ferrum_gfx::Rect)>, keyboard: bool) {
    if is_shell(agent_id) && asks_here(wb) && question_refusal(wb).is_none() {
        let then: ShellThen = Box::new(|wb, cx, name| make_chat(wb, cx, SHELL_ID, Some(name)));
        let (control, anchor) = at.map_or((None, None), |(c, r)| (Some(c), Some(r)));
        return ask_shell(wb, anchor, control, keyboard, then);
    }
    make_chat(wb, cx, agent_id, None);
}

/// [`new_chat`] after the question: the chat is made with the answer (`choice`) and started.
fn make_chat(wb: &mut Workbench, cx: &mut Cx, agent_id: &str, choice: Option<&'static str>) {
    // a chat without a project: its scratch folder first, once, before the chat exists
    // (opening it as the window's folder ends every chat of the old one); never for a start that
    // is refused anyway
    let scratch = scratch_first(wb, cx, agent_id);
    let made_scratch = scratch.as_ref().ok().cloned().flatten();
    let name = match is_shell(agent_id) {
        true => Some(SHELL_NAME.to_string()),
        false => agent(wb, agent_id).map(TerminalAgent::printed),
    };
    let id = new_chat_id();
    wb.agent.term.chats.push(TermChat {
        id: id.clone(),
        agent: agent_id.to_string(),
        name: name.unwrap_or_else(|| format!("{} (terminal agent)", ferrum_agent::policy::reveal(agent_id.strip_prefix(terminal_agent::ID_PREFIX).unwrap_or(agent_id)))),
        state: State::Confirming,
        resumed: false,
        approved: None,
        shell: None,
        shell_choice: choice,
        asking: None,
        surface: None,
        title: None,
        folder_key: None,
        made_scratch,
        persisted_title: None,
        started_ms: 0,
        past: None,
        attention: None,
        notice: None,
        toasted: false,
        stopped: None,
        osc52_told: false,
        focus_told: None,
        error: None,
        child_path: None,
        remote: None,
        shell_job: None,
        job: None,
    });
    wb.agent.term.current = Some(id.clone());
    // the new chat is the one on screen: its body is the terminal
    set_shown(wb, &id);
    super::history_tab::close(wb);
    wb.agent.chat_dirty = true;
    match scratch {
        Ok(_) => start(wb, cx, &id, false),
        Err(why) => fail(wb, &id, &why),
    }
}

/// Agent Mode's chat without a project gets its scratch folder when a
/// terminal chat starts (`scratch::before_terminal_start`: made on this machine, the window's
/// folder from then on; untrusted with agents allowed, so the first-run dialog and the folder's
/// question run there unchanged). `Ok(Some(folder))`: made for this chat; `Ok(None)`: none was
/// needed (a folder is open, or the chat has a project). Nothing is made when the start would be
/// refused anyway (`Err` with the refusal's own sentence, as `start` says it):
/// the feature (or Agents) off, Restricted Mode, no scratch root, an agent that is not configured,
/// the limit, the Windows environment, a program the last resolution did not find or refused; a remote scratch host or a remote window (no folder can be made here).
fn scratch_first(wb: &mut Workbench, cx: &mut Cx, agent_id: &str) -> Result<Option<PathBuf>, String> {
    if wb.workspace.is_some() || !wb.agent.scratch.pending {
        return Ok(None);
    }
    if !on(wb) {
        return Err(crate::features::terminal_agents_off_text(wb).to_string());
    }
    if let Some(why) = super::unavailable_reason(wb) {
        return Err(why);
    }
    // (Terminal in chat) the fixed entry is never "gone" and has no lists' resolution
    let entry = is_shell(agent_id);
    if !entry && agent(wb, agent_id).is_none() {
        return Err(GONE_TEXT.into());
    }
    if running(wb) >= MAX_RUNNING {
        wb.agent.term.counts.refused_limit += 1;
        return Err(LIMIT_TEXT.into());
    }
    if let Some(why) = local_or_remote_refusal(None, || windows_env_refusal(cfg!(windows), std::env::vars_os().map(|(k, _)| k))) {
        return Err(why);
    }
    if entry {
        return crate::agent_mode::scratch::before_terminal_start(wb, cx, NO_FOLDER_SHELL_TEXT);
    }
    match wb.agent.term.avail.get(agent_id) {
        Some(TermAvail::NotFound { hint }) => return Err(hint.clone()),
        Some(TermAvail::Refused { reason }) => return Err(reason.clone()),
        Some(TermAvail::TooOld) => return Err(TOO_OLD_TEXT.into()),
        None | Some(TermAvail::Checking) | Some(TermAvail::Ready { .. }) => {}
    }
    crate::agent_mode::scratch::before_terminal_start(wb, cx, NO_FOLDER_TEXT)
}

/// The scratch folders made for terminal chats that never ran a process
/// and are gone (`chats`: their ids, taken out of the window now) wait in `left_scratch`; every
/// one of them the window is no longer on is removed if it is still empty and holds no chat of
/// the index (`ferrum_agent::scratch::remove_if_empty`: only a private, real (not linked) folder
/// directly under the scratch root with a scratch folder's name, never recursively). Called when
/// the window leaves its folder (`open_folder_now`, `light::close_project`) and on quit
/// (`quit`: every one).
pub fn release_scratch(wb: &mut Workbench, quit: bool) {
    let t = &mut wb.agent.term;
    for c in t.chats.iter_mut() {
        if quit && let Some(f) = c.made_scratch.take() {
            t.left_scratch.push(f);
        }
    }
    if t.left_scratch.is_empty() {
        return;
    }
    let open = super::root(wb);
    let Ok(root) = crate::agent_mode::scratch::root() else { return };
    let left = std::mem::take(&mut wb.agent.term.left_scratch);
    for f in left {
        if !quit && open.as_ref().is_some_and(|o| ferrum_platform::paths::eq(o, &f)) {
            wb.agent.term.left_scratch.push(f);
            continue;
        }
        // a chat of the index in it (an ACP chat, a terminal chat that ran): kept
        let key = f.to_string_lossy().into_owned();
        if !super::history::index(wb).agents_in(Some(&key)).is_empty() {
            continue;
        }
        match ferrum_agent::scratch::remove_if_empty(&root, &f) {
            Ok(true) => wb.agent.term.counts.scratch_removed += 1,
            Ok(false) => {}
            Err(_) => log::debug!("terminal agents: a scratch folder was not removed"),
        }
    }
}

/// The scratch folder of chat `chat`, made for it and never run in, waits for [`release_scratch`]
/// (the chat goes away).
fn leave_scratch(wb: &mut Workbench, chat: &str) {
    if let Some(f) = chat_mut(wb, chat).and_then(|c| c.made_scratch.take()) {
        wb.agent.term.left_scratch.push(f);
    }
}

/// Why a terminal agent cannot start in this window now (step 1), if it cannot.
fn refusal(wb: &Workbench) -> Option<String> {
    if !on(wb) {
        return Some(crate::features::terminal_agents_off_text(wb).to_string());
    }
    if let Some(why) = super::unavailable_reason(wb) {
        return Some(why);
    }
    if super::hostfs::root_display(wb).is_none() {
        return Some(NO_FOLDER_TEXT.into());
    }
    // a remote folder: the connection and a server with the capability, or nothing is
    // sent to it (the start runs on the host, with the server's environment)
    let remote = super::hostfs::folder_is_remote(wb).then(|| match wb.host.conn() {
        None => Some(REMOTE_OFFLINE_TEXT.into()),
        Some(c) if !c.server_has(ferrum_remote::version::CAP_TERMINAL_AGENTS) => Some(TOO_OLD_TEXT.into()),
        Some(_) => None,
    });
    // Windows: known before the first question, so the user is not asked twice and then
    // refused; `spawn` asks again right before the start
    local_or_remote_refusal(remote, || windows_env_refusal(cfg!(windows), std::env::vars_os().map(|(k, _)| k)))
}

/// The last checks of [`refusal`] in their order (m2): a folder on a remote
/// host (`remote`: `Some`) is refused only for the host's reason, if it has one; only a local
/// start, whose child inherits Ferrum's own environment, is refused for a `FERRUM_` name
/// (`windows_env`, asked only then). A remote start runs with the server's environment, never
/// the client's.
fn local_or_remote_refusal(remote: Option<Option<String>>, windows_env: impl FnOnce() -> Option<&'static str>) -> Option<String> {
    match remote {
        Some(why) => why,
        None => windows_env().map(str::to_string),
    }
}

/// The start of `chat` ends here and says why (it can be started again).
pub(crate) fn fail(wb: &mut Workbench, chat: &str, why: &str) {
    let t = &mut wb.agent.term;
    let gating = t.gating.as_deref() == Some(chat);
    if gating {
        t.gating = None;
    }
    let dialog = t.dialog.as_deref() == Some(chat);
    let mut agent_id = None;
    if let Some(c) = t.chats.iter_mut().find(|c| c.id == chat) {
        c.state = State::Ended;
        c.error = Some(why.to_string());
        c.job = None;
        c.shell_job = None;
        c.remote = None;
        // an ended start leaves no approval and no question on the chat
        c.approved = None;
        c.asking = None;
        agent_id = Some(c.agent.clone());
    }
    if dialog {
        confirm::withdraw(wb);
    }
    if gating && let Some(a) = agent_id {
        // the gate's leftovers of this start are not used by a later one
        super::guard::terminal_attempt_over(wb, &a, true);
    }
    // the start's "before" snapshot, or the one on its way, is not used later
    review::start_over(wb, chat);
    wb.agent.chat_dirty = true;
}

/// The start of `chat` (`resume`: Continue's arguments): the ONE start path,
/// re-entered from the folder snapshot's wake, the first-run dialog, the gate (its scan and its
/// dialog) and the resolution's wake. The folder's "before" snapshot for Review comes FIRST: every check (the feature, the limit, the resolution, the first-run
/// dialog's rules, the `PATH`, the folder, the gate) runs after it. After the gate's scan or its
/// dialog the program is resolved once more on a thread (no time bound of its own: it reads the
/// `PATH` folders; Stop ends it, see [`resolving`]) and the spawn follows its answer in the same
/// UI turn. Every entry resolves the program again; nothing runs before
/// [`spawn`], and `spawn` is reached only right after a fresh resolution matched what the dialog
/// showed.
pub fn start(wb: &mut Workbench, cx: &mut Cx, chat: &str, resume: bool) {
    let _ = cx;
    let Some(c) = wb.agent.term.chats.iter().find(|c| c.id == chat) else { return };
    // (Terminal in chat) the fixed entry starts the user's shell: no definition, no dialog, no gate
    if is_shell(&c.agent) {
        return start_shell(wb, chat);
    }
    if c.job.is_some() || review::waiting_for_before(wb, chat) {
        // a resolution (or the folder's snapshot before the spawn) is on its way: its wake goes on
        return;
    }
    let agent_id = c.agent.clone();
    let active = matches!(c.state, State::Starting | State::Running);
    if active {
        return;
    }
    if let Some(why) = refusal(wb) {
        return fail(wb, chat, &why);
    }
    if running(wb) >= MAX_RUNNING {
        wb.agent.term.counts.refused_limit += 1;
        return fail(wb, chat, LIMIT_TEXT);
    }
    let Some(def) = agent(wb, &agent_id).cloned() else { return fail(wb, chat, GONE_TEXT) };
    // a remote folder: its agent host channel, before anything else (the folder's
    // snapshot, the resolution and the start all go to that host); none: nothing starts
    let host_agents = match super::hostfs::folder_is_remote(wb) {
        true => match super::ensure_remote(wb) {
            Some(a) => Some(a),
            None => return fail(wb, chat, &super::unavailable_reason(wb).unwrap_or_else(|| REMOTE_OFFLINE_TEXT.into())),
        },
        false => None,
    };
    // the folder's "before" snapshot first; its wake enters here again
    match review::before_for_start(wb, chat) {
        review::Before::Ready => {}
        review::Before::Wait => {
            if wb.agent.term.gating.as_deref() == Some(chat) {
                // nothing of a gate pass from before the wait is used after it
                wb.agent.term.gating = None;
                super::guard::terminal_attempt_over(wb, &agent_id, false);
            }
            if let Some(c) = chat_mut(wb, chat) {
                c.resumed = resume;
                c.error = None;
                c.state = State::Confirming;
            }
            wb.agent.chat_dirty = true;
            return;
        }
        review::Before::Failed(why) => return fail(wb, chat, why),
    }
    let roots: Vec<PathBuf> = super::hostfs::root_display(wb).into_iter().collect();
    let (tx, rx) = unbounded();
    let waker = wb.waker.clone();
    let command = def.command.clone();
    // tests (a debug build's scripted run only; a release binary holds no such name): the
    // resolution takes this long (a slow `PATH` folder), so Stop can be tried while it runs; on a
    // host, the wait is after the host's answer (a reconnect while the
    // answer is on its way)
    #[cfg(debug_assertions)]
    let slow = wb.start.test_mode.then(|| std::env::var("FERRUM_TEST_TERMINAL_RESOLVE_MS").ok().and_then(|v| v.parse::<u64>().ok())).flatten();
    #[cfg(not(debug_assertions))]
    let slow: Option<u64> = None;
    let spawned = std::thread::Builder::new().name("ferrum-agent-term-start".into()).spawn(move || {
        let wait = || {
            if let Some(ms) = slow {
                std::thread::sleep(std::time::Duration::from_millis(ms));
            }
        };
        let sent = match &host_agents {
            // the host's server resolves it (its own policy and login PATH; the child's
            // PATH is the server's to give)
            Some(a) => {
                let (program, remote) = resolve_on_host(a, &command);
                wait();
                (program, None, remote)
            }
            None => {
                wait();
                let program = registry::launch_terminal(&command, &roots, &registry::resolve_terminal);
                // the child's PATH (here: `sanitize_path` looks at the file system): an ACP agent's rule,
                // without relative, empty or in-folder entries; `None` (nothing left)
                // refuses the start, never an empty PATH
                let path = roots.first().and_then(|r| ferrum_agent::transport::sanitized_path_in(r));
                (program, path, None)
            }
        };
        let _ = tx.send(sent);
        waker();
    });
    if let Err(e) = spawned {
        return fail(wb, chat, &format!("Ferrum could not look for the program ({e})."));
    }
    wb.agent.term.counts.start_resolves += 1;
    if let Some(c) = chat_mut(wb, chat) {
        c.job = Some(rx);
        c.resumed = resume;
        c.error = None;
        if !matches!(c.state, State::Confirming | State::Gating) {
            c.state = State::Confirming;
        }
    }
    wb.agent.chat_dirty = true;
}

/// The starts' resolutions that came back (on their wake).
fn starts_on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let mut done: Vec<(String, StartResolution)> = Vec::new();
    for c in &wb.agent.term.chats {
        if let Some(rx) = &c.job {
            match rx.try_recv() {
                Ok(r) => done.push((c.id.clone(), r)),
                Err(TryRecvError::Disconnected) => done.push((c.id.clone(), (Err(ResolveError::Refused("Ferrum could not look for the program.".into())), None, None))),
                Err(TryRecvError::Empty) => {}
            }
        }
    }
    // (Terminal in chat) the shells looked for
    let mut shells: Vec<(String, Result<ShellFound, String>)> = Vec::new();
    for c in &wb.agent.term.chats {
        if let Some(rx) = &c.shell_job {
            match rx.try_recv() {
                Ok(r) => shells.push((c.id.clone(), r)),
                Err(TryRecvError::Disconnected) => shells.push((c.id.clone(), Err(SHELL_LOOKUP_TEXT.into()))),
                Err(TryRecvError::Empty) => {}
            }
        }
    }
    let any = !done.is_empty() || !shells.is_empty();
    for (chat, r) in shells {
        if let Some(c) = chat_mut(wb, &chat) {
            c.shell_job = None;
        }
        spawn_shell(wb, &chat, r);
    }
    for (chat, (r, path, remote)) in done {
        if let Some(c) = chat_mut(wb, &chat) {
            c.job = None;
            c.child_path = path;
            c.remote = remote;
        }
        resolved(wb, cx, &chat, r);
    }
    any
}

/// Step 3 to 6 with the program resolved just now.
fn resolved(wb: &mut Workbench, cx: &mut Cx, chat: &str, r: Result<Program, ResolveError>) {
    let Some(c) = wb.agent.term.chats.iter().find(|c| c.id == chat) else { return };
    if !matches!(c.state, State::Confirming | State::Gating) {
        return;
    }
    let (agent_id, resume) = (c.agent.clone(), c.resumed);
    if let Some(why) = refusal(wb) {
        return fail(wb, chat, &why);
    }
    let program = match r {
        Ok(p) => p,
        Err(ResolveError::NotFound(why)) | Err(ResolveError::Refused(why)) => return fail(wb, chat, &why),
    };
    // the resolution is the host's in a remote window and this machine's otherwise: a
    // folder that changed sides meanwhile starts nothing
    let remote_folder = super::hostfs::folder_is_remote(wb);
    if wb.agent.term.chats.iter().find(|c| c.id == chat).is_some_and(|c| c.remote.is_some() != remote_folder) {
        return fail(wb, chat, WITHDRAWN_TEXT);
    }
    // nothing of Ferrum's PATH can be given to the child: refused before any question; a
    // remote host's child gets the server's own PATH
    if !remote_folder && wb.agent.term.chats.iter().find(|c| c.id == chat).is_some_and(|c| c.child_path.is_none()) {
        return fail(wb, chat, NO_PATH_TEXT);
    }
    let Some(def) = agent(wb, &agent_id).cloned() else { return fail(wb, chat, GONE_TEXT) };
    let host = host_key(wb);
    wb.agent.term.last_resolved.insert(agent_id.clone(), program.clone());
    // step 6: what the dialog showed against the definition and the program of NOW
    let changed = wb.agent.term.chats.iter().find(|c| c.id == chat).and_then(|c| c.approved.as_ref()).is_some_and(|a| a.resume != resume || !still_what_was_shown(wb, a));
    if changed {
        wb.agent.term.counts.restarts_from_change += 1;
        if wb.agent.term.gating.as_deref() == Some(chat) {
            wb.agent.term.gating = None;
        }
        // an answer of the gate given for what changed is not kept for the definition of now:
        // the next pass through the gate scans afresh
        super::guard::terminal_attempt_over(wb, &agent_id, true);
        if let Some(c) = chat_mut(wb, chat) {
            c.approved = None;
            c.state = State::Confirming;
        }
    }
    // an approval kept from an earlier run counts only while the store holds it
    // (one fingerprint per host and agent: another chat's approval may have replaced it)
    confirm::ensure_loaded(wb);
    let kept = wb.agent.term.chats.iter().find(|c| c.id == chat).and_then(|c| c.approved.as_ref()).map(|a| (a.host.clone(), a.fingerprint));
    let approved_now = kept.is_some_and(|(h, fp)| confirm::approved(wb, &h, &agent_id, &fp));
    if !approved_now && let Some(c) = chat_mut(wb, chat) {
        c.approved = None;
    }
    if !approved_now {
        let fingerprint = def.fingerprint(&host, &program);
        let a = Approved { agent: def, program, host, fingerprint, resume };
        confirm::ensure_loaded(wb);
        let known = confirm::approved(wb, &a.host, &agent_id, &fingerprint);
        if let Some(c) = chat_mut(wb, chat) {
            // approved only by the store here; what the dialog asks
            // about approves nothing until its Start ([`confirm::show`])
            if known {
                c.approved = Some(a.clone());
                c.asking = None;
            } else {
                c.asking = Some(a.clone());
            }
            c.state = if known { State::Gating } else { State::Confirming };
        }
        if !known {
            if wb.agent.term.dialog.as_deref().is_some_and(|d| d != chat) {
                return fail(wb, chat, BUSY_TEXT);
            }
            confirm::show(wb, chat, &a);
            return;
        }
    }
    // step 4: the folder's gate (for a terminal agent: asks on the first start in a folder)
    if wb.agent.term.gating.as_deref().is_some_and(|g| g != chat) {
        return fail(wb, chat, BUSY_TEXT);
    }
    if !super::guard::gate_free_for(wb, &agent_id) {
        // another agent's scan or question holds the gate: not waited for
        return fail(wb, chat, GATE_BUSY_TEXT);
    }
    wb.agent.term.gating = Some(chat.to_string());
    if let Some(c) = chat_mut(wb, chat) {
        c.state = State::Gating;
    }
    match super::guard::project_gate(wb, &agent_id) {
        Ok(key) => {
            // what the gate passed, for a remote host's own check of the folder right
            // before its start: the profile of this start (the approved definition's fingerprint
            // is in it, so it is taken while this chat holds the gate) and the accepted key
            let pass = GatePass { tag: super::guard::family_and_profile(wb, &agent_id).1.tag, key };
            wb.agent.term.gating = None;
            super::guard::terminal_attempt_over(wb, &agent_id, true);
            spawn(wb, cx, chat, pass);
        }
        // the scan's wake ([`gate_polled`]) or the gate dialog's answer ([`gate_answered`]) goes on
        Err(e) if e.starts_with(super::guard::GATE_PENDING) => {}
        Err(e) if e == super::guard::TIMED_OUT_ERROR => fail(wb, chat, GATE_TIMED_OUT_TEXT),
        Err(e) => fail(wb, chat, &e),
    }
    wb.agent.chat_dirty = true;
}

/// Step 6's check: the captured `Approved` against the definition and resolution of NOW (the
/// program the last start of that agent resolved). False: back to Confirming.
pub(crate) fn still_what_was_shown(wb: &Workbench, a: &Approved) -> bool {
    let id = a.agent.agent_id();
    let (Some(def), Some(program)) = (agent(wb, &id), wb.agent.term.last_resolved.get(&id)) else { return false };
    let host = host_key(wb);
    *def == a.agent && *program == a.program && host == a.host && def.fingerprint(&host, program) == a.fingerprint
}

/// What the folder's gate passed for a start: a remote host checks the folder again
/// itself right before its start (`OpenTerminal.gate`), with this profile and key.
pub(crate) struct GatePass {
    /// The launch profile's tag ("term:<id> terminal <hex fingerprint>").
    tag: String,
    /// The key the user accepted (`None`: a decision about a scan that could not be remembered,
    /// usable once).
    key: Option<[u8; 32]>,
}

impl GatePass {
    /// The gate as the server takes it: the accepted key, or a once-only decision with an id of
    /// its own (the server uses each id once).
    fn wire(&self) -> ferrum_remote::msg_types::AgentGateW {
        let once = self.key.is_none();
        let decision = if once { nonzero_random() } else { 0 };
        ferrum_remote::msg_types::AgentGateW { tag: self.tag.clone(), accepted: self.key.map(|k| ferrum_remote::wire::Bytes(k.to_vec())), once, decision }
    }
}

/// A random non-zero number (the hasher's keys come from the OS).
fn nonzero_random() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    loop {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        let n = h.finish();
        if n != 0 {
            return n;
        }
    }
}

/// Step 6: the process. Called only by [`resolved`], right after the check of
/// [`still_what_was_shown`] with a fresh resolution and the gate (nothing waits between them: the
/// folder's snapshot was taken before both). Asks the feature again and checks the approved copy
/// once more first; starts the [`Approved`] copy only, through [`child_config`] (never a shell).
/// A refusal or a failed start ends the start with a sentence. In a remote window the
/// host's server starts it ([`remote_terminal`]), under its own checks.
pub(crate) fn spawn(wb: &mut Workbench, cx: &mut Cx, chat: &str, pass: GatePass) {
    let _ = cx;
    // the feature (and everything else of step 1) asked again right before the spawn
    if let Some(why) = refusal(wb) {
        return fail(wb, chat, &why);
    }
    let Some(c) = wb.agent.term.chats.iter().find(|c| c.id == chat) else { return };
    if !matches!(c.state, State::Confirming | State::Gating) {
        return;
    }
    let Some(a) = c.approved.clone() else { return fail(wb, chat, WITHDRAWN_TEXT) };
    // what starts is what was shown (the resolution of the same step; cheap, no file system)
    if a.resume != c.resumed || !still_what_was_shown(wb, &a) {
        wb.agent.term.counts.restarts_from_change += 1;
        return fail(wb, chat, WITHDRAWN_TEXT);
    }
    let (remote, child_path) = (c.remote.clone(), c.child_path.clone());
    // the approval store is asked again right before the process: it holds
    // exactly this host, agent id and fingerprint (the dialog's Start records it in memory before
    // the start goes on), or nothing starts
    #[cfg(debug_assertions)]
    if wb.start.test_mode && std::env::var_os("FERRUM_TEST_TERMINAL_REREAD_APPROVALS").is_some_and(|v| v == "1") {
        confirm::reload_for_tests(wb);
    }
    confirm::ensure_loaded(wb);
    if !confirm::approved(wb, &a.host, &a.agent.agent_id(), &a.fingerprint) {
        return fail(wb, chat, WITHDRAWN_TEXT);
    }
    if running(wb) >= MAX_RUNNING {
        wb.agent.term.counts.refused_limit += 1;
        return fail(wb, chat, LIMIT_TEXT);
    }
    let name = a.agent.printed();
    let scrollback = crate::terminal::read_settings(wb).scrollback;
    let term = match (super::hostfs::folder_is_remote(wb), remote) {
        // the host's server starts it
        (true, Some(r)) => {
            let term = match remote_terminal(wb, &a, &r, &pass, scrollback) {
                Ok(t) => t,
                Err(why) => return fail(wb, chat, &why),
            };
            if !review::holds(wb, chat) {
                return fail(wb, chat, review::NO_SNAPSHOT_TEXT);
            }
            // the start's agent host is let go: the open message carries
            // its channel; nothing later uses it (a Start Again resolves anew, on the host of then)
            if let Some(c) = chat_mut(wb, chat) {
                c.remote = None;
            }
            Ok(term())
        }
        (true, None) | (false, Some(_)) => return fail(wb, chat, WITHDRAWN_TEXT),
        (false, None) => {
            let Some(path) = child_path else { return fail(wb, chat, NO_PATH_TEXT) };
            let Some(cwd) = super::hostfs::root_display(wb) else { return fail(wb, chat, NO_FOLDER_TEXT) };
            // Windows: an inherited FERRUM_ name cannot be left out there yet, so none may exist
            if let Some(why) = windows_env_refusal(cfg!(windows), std::env::vars_os().map(|(k, _)| k)) {
                return fail(wb, chat, why);
            }
            let cfg = match child_config(&a, cwd, Some(path), scrollback) {
                Ok(cfg) => cfg,
                Err(why) => return fail(wb, chat, &why),
            };
            // the folder's "before" snapshot precedes the process: taken at the start's first
            // step; never a process without it
            if !review::holds(wb, chat) {
                return fail(wb, chat, review::NO_SNAPSHOT_TEXT);
            }
            HostTerminal::spawn_local(cfg, wb.waker.clone())
        }
    };
    match term {
        Ok(term) => now_running(wb, chat, term),
        Err(e) => fail(wb, chat, &spawn_error(&name, &e)),
    }
    wb.agent.chat_dirty = true;
}

/// The process of chat `chat` began (`term`): the chat's surface, `Running`, its entry in the
/// index (once per start), Review's start. Shared by [`spawn`] and [`spawn_shell`].
fn now_running(wb: &mut Workbench, chat: &str, term: HostTerminal) {
    let mut surface = crate::terminal::surface::Surface::new(term);
    // a chat's paste is stricter than the panel's: ESC, C1 and invisible characters never reach the program
    surface.strict_paste = true;
    // the first size (the first paint of the shown chat) is applied at once, not debounced
    surface.last_resize = std::time::Instant::now().checked_sub(std::time::Duration::from_millis(500)).unwrap_or_else(std::time::Instant::now);
    // not shown yet: output wakes nothing (the chat view's paint or the next wake shows it); the exit still does
    surface.set_visibility(ferrum_term::Visibility::Hidden);
    // its titles wake the window only while a list showing its row is on screen; the entry's
    // never (the title a shell sets is not used)
    let entry = wb.agent.term.chats.iter().any(|c| c.id == chat && is_shell(&c.agent));
    surface.term.set_title_wakes(wb.agent.term.lists && !entry);
    let now = ferrum_agent::util::now_ms() as i64;
    // a process runs in the window's folder: no chat's scratch folder of it is removed
    let open = super::root(wb);
    for c in wb.agent.term.chats.iter_mut() {
        if c.made_scratch.as_ref().is_some_and(|f| open.as_ref().is_some_and(|o| ferrum_platform::paths::eq(o, f))) {
            c.made_scratch = None;
        }
    }
    if let Some(c) = chat_mut(wb, chat) {
        c.surface = Some(surface);
        c.focus_told = None;
        c.state = State::Running;
        c.started_ms = now;
        c.stopped = None;
        c.error = None;
        c.attention = None;
        c.notice = None;
        c.toasted = false;
        // a past chat runs again: its page goes
        c.past = None;
    }
    wb.agent.term.counts.spawns += 1;
    // the chat's entry in the index (once per start)
    index_touch(wb, chat);
    review::started(wb, chat);
}

/// (Terminal in chat) Why the Terminal entry cannot
/// start here now, if it cannot: [`refusal`] (the feature, Agents, Restricted Mode, the folder,
/// the Windows environment); in a remote window [`remote_shell_refusal`] instead of the terminal
/// agents' host checks.
fn shell_refusal(wb: &Workbench) -> Option<String> {
    if super::hostfs::folder_is_remote(wb) && on(wb) && super::unavailable_reason(wb).is_none() {
        return remote_shell_refusal(wb);
    }
    // the entry's own sentence for a window with no folder
    refusal(wb).map(|why| if why == NO_FOLDER_TEXT { NO_FOLDER_SHELL_TEXT.to_string() } else { why })
}

/// (Terminal in chat, Windows) What is asked when the Terminal entry starts in a local folder:
/// the PowerShell / Command Prompt question. Answers its pick.
type ShellThen = Box<dyn FnOnce(&mut Workbench, &mut Cx, &'static str)>;

/// The start cannot ask: nothing chose between the two shells (a start that reached the shell
/// without the question: never by a button, always refused).
const CHOOSE_SHELL_TEXT: &str = "Choose PowerShell or Command Prompt to start Terminal.";

/// A debug build's scripted run only (`FERRUM_TEST_TERMINAL_ASK_SHELL`): the value that makes a
/// Linux window ask the Windows question (`1`; `missing`: the pick is answered "not found";
/// `env`: the Windows environment refusal applies). A release build has no such name.
#[cfg(debug_assertions)]
fn ask_forced(wb: &Workbench) -> Option<String> {
    wb.start.test_mode.then(|| std::env::var("FERRUM_TEST_TERMINAL_ASK_SHELL").ok().filter(|v| !v.is_empty())).flatten()
}
#[cfg(not(debug_assertions))]
fn ask_forced(_wb: &Workbench) -> Option<String> {
    None
}

/// May a start with no pick go on (the thread's last guard, the opposite of `shell::needs_choice`
/// where the distribution's folder is known)? Never on Windows, local, outside a distribution.
fn may_start_unasked(windows: bool, remote: bool, wsl_folder: bool) -> bool {
    !shell::needs_choice(windows, remote, wsl_folder)
}

/// Does the Terminal entry ask now (`shell::needs_choice`)? On the UI thread, so by the words of
/// the folder's path only: a `\\wsl$\<distro>\...` folder never asks (the distribution's shell
/// starts). A drive letter mapped into a distribution is not known here and asks; the pick then
/// starts that Windows shell in the folder.
fn asks_here(wb: &Workbench) -> bool {
    let windows = cfg!(windows) || ask_forced(wb).is_some();
    let root = wb.workspace.as_ref().and_then(|w| w.root.as_local()).map(|r| r.to_string_lossy().into_owned());
    shell::needs_choice(windows, super::hostfs::folder_is_remote(wb), root.is_some_and(|r| shell::in_distribution_words(&r)))
}

/// Why the question is not asked: the start would be refused ([`shell_refusal`]: the feature,
/// Restricted Mode, the folder, a remote window, the Windows environment), or the limit is
/// reached. A chat without a project has no folder yet (its scratch folder is made after the
/// answer): its folder is not asked about.
fn question_refusal(wb: &Workbench) -> Option<String> {
    let scratch = wb.workspace.is_none() && wb.agent.scratch.pending;
    let why = match scratch {
        false => shell_refusal(wb),
        true => (!on(wb)).then(|| crate::features::terminal_agents_off_text(wb).to_string()).or_else(|| super::unavailable_reason(wb)),
    };
    let forced = ask_forced(wb).is_some_and(|v| v == "env");
    why.or_else(|| windows_env_refusal(cfg!(windows) || forced, std::env::vars_os().map(|(k, _)| k)).map(str::to_string))
        .or_else(|| (running(wb) >= MAX_RUNNING).then(|| LIMIT_TEXT.to_string()))
}

/// The Windows question: PowerShell or Command Prompt, each time, no default, nothing remembered
/// (nothing is written to settings or state). A menu at `anchor` (the control that was clicked);
/// with none, the Quick Pick (no control on screen). With a `control` the menu belongs to it: it
/// follows it on a resize and closes, starting nothing, when it is gone. `keyboard` highlights the
/// first row, a click none. A pick runs `then` with the fixed name; Escape runs nothing.
fn ask_shell(wb: &mut Workbench, anchor: Option<ferrum_gfx::Rect>, control: Option<super::menu::Control>, keyboard: bool, then: ShellThen) {
    let items: Vec<crate::quick_input::QuickItem> = [shell::POWERSHELL, shell::COMMAND_PROMPT]
        .into_iter()
        .map(|n| crate::quick_input::QuickItem { label: n.into(), id: n.into(), ..Default::default() })
        .collect();
    let pick = move |wb: &mut Workbench, cx: &mut Cx, it: &crate::quick_input::QuickItem| {
        // only the two fixed names ever leave here
        let name = match it.id.as_str() {
            shell::POWERSHELL => shell::POWERSHELL,
            shell::COMMAND_PROMPT => shell::COMMAND_PROMPT,
            _ => return,
        };
        then(wb, cx, name);
    };
    match anchor {
        Some(at) => {
            crate::dropdown::open_menu(wb, at, None, items, vec![None, None], vec![crate::dropdown::Break::None, crate::dropdown::Break::None], keyboard.then_some(0), Box::new(pick));
            if let Some(d) = wb.dropdown.as_mut() {
                d.control = control;
            }
        }
        None => crate::quick_input::open_pick(wb, "Start Terminal with", items, pick),
    }
    wb.agent.chat_dirty = true;
}

/// Why a remote window cannot start the host's shell now: no folder, no connection, or
/// a server without `terminal-chat` (and `terminal-agents`, which the chat's `notify` needs):
/// nothing is sent to it. Asked on every start (Start Again, after a reconnect too).
fn remote_shell_refusal(wb: &Workbench) -> Option<String> {
    if super::hostfs::root_display(wb).is_none() {
        return Some(NO_FOLDER_SHELL_TEXT.into());
    }
    match wb.host.conn() {
        Some(c) if !c.is_connected() => Some(REMOTE_SHELL_OFFLINE_TEXT.into()),
        Some(c) if !c.server_has(ferrum_remote::version::CAP_TERMINAL_CHAT) || !c.server_has(ferrum_remote::version::CAP_TERMINAL_AGENTS) => Some(REMOTE_SHELL_TEXT.into()),
        Some(_) => None,
        None => Some(REMOTE_SHELL_OFFLINE_TEXT.into()),
    }
}

/// The start of the Terminal entry's chat `chat`, at once: no definition, no first-run dialog,
/// no approval, no folder question. The checks ([`shell_refusal`], the limit), then the shell
/// is looked for on a thread (`terminal::shell::local`: the USER settings or the environment,
/// an absolute path only, never inside the folder; it may touch the file system); its wake
/// goes on in [`spawn_shell`].
fn start_shell(wb: &mut Workbench, chat: &str) {
    let Some(c) = wb.agent.term.chats.iter().find(|c| c.id == chat) else { return };
    if c.shell_job.is_some() || matches!(c.state, State::Starting | State::Running) {
        return;
    }
    if let Some(why) = shell_refusal(wb) {
        return fail(wb, chat, &why);
    }
    if running(wb) >= MAX_RUNNING {
        wb.agent.term.counts.refused_limit += 1;
        return fail(wb, chat, LIMIT_TEXT);
    }
    // a remote window: the host's shell, at once (nothing to look for on this machine)
    if super::hostfs::folder_is_remote(wb) {
        return start_remote_shell(wb, chat);
    }
    // what the shell is chosen from (no file IO here): the USER layer only; the chat's own
    // folder (a scratch folder, a worktree) is forbidden as the window's is
    let mut facts = shell::Facts::of(wb);
    facts.cwd = super::hostfs::root_display(wb).filter(|_| !super::hostfs::folder_is_remote(wb));
    // tests (a debug build's scripted run only): the shell's answer waits this long after the
    // lookup (a link can be changed meanwhile, the feature turned off)
    #[cfg(debug_assertions)]
    let slow = wb.start.test_mode.then(|| std::env::var("FERRUM_TEST_TERMINAL_RESOLVE_MS").ok().and_then(|v| v.parse::<u64>().ok())).flatten();
    #[cfg(not(debug_assertions))]
    let slow: Option<u64> = None;
    // (Windows local folder) the shell the user picked; asked for before the start, never here
    let choice = chat_mut(wb, chat).and_then(|c| c.shell_choice);
    if choice.is_none() && asks_here(wb) {
        return fail(wb, chat, &question_refusal(wb).unwrap_or_else(|| CHOOSE_SHELL_TEXT.into()));
    }
    let missing = ask_forced(wb).is_some_and(|v| v == "missing");
    let (tx, rx) = unbounded();
    let waker = wb.waker.clone();
    let spawned = std::thread::Builder::new().name("ferrum-agent-term-start".into()).spawn(move || {
        let looked = match (choice, missing) {
            (Some(name), true) => Err(format!("{name} was not found on this computer.")),
            (Some(name), false) => shell::chosen(&facts, name),
            // fail closed: no pick on Windows outside a distribution's folder is never a silent start
            (None, _) if !may_start_unasked(facts.os == shell::Os::Windows, false, shell::wsl_folder_in(&facts).is_some()) => Err(CHOOSE_SHELL_TEXT.to_string()),
            (None, _) => shell::local(&facts),
        };
        let found = looked.and_then(|s| shell::exec_path(&facts, &s).map(|exec| (s, exec)));
        if let Some(ms) = slow {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
        let _ = tx.send(found);
        waker();
    });
    if spawned.is_err() {
        return fail(wb, chat, SHELL_LOOKUP_TEXT);
    }
    wb.agent.term.counts.start_resolves += 1;
    if let Some(c) = chat_mut(wb, chat) {
        c.shell_job = Some(rx);
        c.error = None;
        c.resumed = false;
        c.state = State::Confirming;
    }
    // Review's "before" snapshot, beside the start: the spawn never waits for it
    review::begin_beside(wb, chat);
    wb.agent.chat_dirty = true;
}

/// The shell of the Terminal entry's chat `chat` was looked for (on its wake): the checks again
/// right before the process ([`shell_refusal`], the limit), then the shell through
/// [`shell_config`].
fn spawn_shell(wb: &mut Workbench, chat: &str, r: Result<ShellFound, String>) {
    let Some(c) = wb.agent.term.chats.iter().find(|c| c.id == chat) else { return };
    if c.state != State::Confirming {
        return;
    }
    // the feature (and everything else of the start's checks) asked again right before the spawn
    if let Some(why) = shell_refusal(wb) {
        return fail(wb, chat, &why);
    }
    let (spec, exec) = match r {
        Ok(found) => found,
        Err(why) => return fail(wb, chat, &why),
    };
    if running(wb) >= MAX_RUNNING {
        wb.agent.term.counts.refused_limit += 1;
        return fail(wb, chat, LIMIT_TEXT);
    }
    let Some(cwd) = super::hostfs::root_display(wb) else { return fail(wb, chat, NO_FOLDER_SHELL_TEXT) };
    let scrollback = crate::terminal::read_settings(wb).scrollback;
    let cfg = shell_config(&spec, exec.as_deref(), cwd, scrollback);
    match HostTerminal::spawn_local(cfg, wb.waker.clone()) {
        Ok(term) => {
            if let Some(c) = chat_mut(wb, chat) {
                c.shell = Some(spec);
            }
            now_running(wb, chat, term);
        }
        Err(e) => fail(wb, chat, shell_spawn_error(&e)),
    }
    wb.agent.chat_dirty = true;
}

/// (Terminal in chat) The start of the Terminal entry's chat `chat` in a remote window,
/// after [`start_shell`]'s checks: the host's shell through the server, at once
/// ([`remote_shell_config`]; the user-layer setting, else the host user's login shell, which the
/// server chooses). No file IO: the path is the host's. The capability is asked again by
/// `RemoteTerminal::open` (nothing is sent to a server without `terminal-chat`).
fn start_remote_shell(wb: &mut Workbench, chat: &str) {
    let spec = match shell::chat_remote(wb) {
        Ok(s) => s,
        Err(why) => return fail(wb, chat, &why),
    };
    let args = spec.as_ref().map(|s| s.args.clone()).unwrap_or_else(|| shell::chat_args(wb));
    let Some(cwd) = wb.workspace.as_ref().and_then(|w| w.root.as_remote().cloned()) else { return fail(wb, chat, NO_FOLDER_SHELL_TEXT) };
    let Some(conn) = wb.host.conn().cloned() else { return fail(wb, chat, REMOTE_SHELL_OFFLINE_TEXT) };
    // the start itself needs no agent host channel, but Review's snapshot of a remote folder does
    // (`guard::snapshot_for`): opened before the snapshot of the start begins
    let _ = super::ensure_remote(wb);
    // Review's "before" snapshot, beside the start as for a local folder: taken by the host's
    // server; without its channel it fails closed (the remote folder is never walked here)
    review::begin_beside(wb, chat);
    let scrollback = crate::terminal::read_settings(wb).scrollback;
    let cfg = remote_shell_config(spec.as_ref(), args, cwd, scrollback);
    let term = HostTerminal::spawn_remote(&conn, cfg, wb.waker.clone());
    if let Some(c) = chat_mut(wb, chat) {
        c.shell = spec;
        c.resumed = false;
    }
    now_running(wb, chat, term);
    wb.agent.chat_dirty = true;
}

/// The terminal of the Terminal entry on a host: a terminal in a chat (`chat`), the
/// user's program when set (else none: the server's login shell) with the user's arguments, in
/// the window's folder on the host, no variable of the client (the server refuses one),
/// notifications on, OSC 52 refused, no terminal agent field.
pub(crate) fn remote_shell_config(spec: Option<&shell::Spec>, args: Vec<String>, cwd: ferrum_remote::RemotePath, scrollback: usize) -> ferrum_remote::RemoteTerminalConfig {
    ferrum_remote::RemoteTerminalConfig {
        shell: spec.map(|s| s.program.clone()),
        args,
        cwd: Some(cwd),
        env: Vec::new(),
        notify: true,
        chat: true,
        agent: None,
        scrollback_lines: scrollback,
        osc52: ferrum_term::Osc52Policy::Deny,
        ..Default::default()
    }
}

/// The terminal of the Terminal entry: the shell by the path that was checked (`exec`: links
/// resolved, never looked up through `PATH`) with the path it was chosen by as its `argv[0]`,
/// the user's arguments, in `cwd`, with Ferrum's own environment except every `FERRUM_` name
/// ([`env_remove`]; nothing added: no `PATH` of its own); notifications on; the
/// process group killed when Ferrum dies; OSC 52 refused; `scrollback` lines.
pub(crate) fn shell_config(spec: &shell::Spec, exec: Option<&str>, cwd: PathBuf, scrollback: usize) -> ferrum_term::TerminalConfig {
    let program = exec.unwrap_or(&spec.program).to_string();
    let argv0 = (program != spec.program).then(|| spec.program.clone());
    ferrum_term::TerminalConfig {
        shell: Some(program),
        args: spec.args.clone(),
        cwd: Some(cwd),
        env: Vec::new(),
        env_remove: env_remove(),
        argv0,
        notify: true,
        die_with_parent: true,
        scrollback_lines: scrollback,
        osc52: ferrum_term::Osc52Policy::Deny,
        ..Default::default()
    }
}

/// The variables the child does not inherit from Ferrum: every `FERRUM_` name
/// (`terminal_agent::INHERITED_ENV_REMOVED`). Windows: empty, as the Windows start
/// cannot remove an inherited name; [`spawn`] refuses there when one exists
/// ([`inherits_a_removed_name`]).
fn env_remove() -> Vec<String> {
    match cfg!(windows) {
        true => Vec::new(),
        false => terminal_agent::INHERITED_ENV_REMOVED.iter().map(|n| n.to_string()).collect(),
    }
}

/// The Windows refusal of a start: `names` (Ferrum's own environment) holds a name the child
/// must not inherit, which the Windows start cannot leave out ([`WINDOWS_ENV_TEXT`]); `None`
/// on other systems (`windows` false) and without such a name.
fn windows_env_refusal(windows: bool, names: impl Iterator<Item = OsString>) -> Option<&'static str> {
    (windows && inherits_a_removed_name(names)).then_some(WINDOWS_ENV_TEXT)
}

/// Does any of `names` (Ferrum's own environment) match `terminal_agent::removed_from_inherited`?
pub(crate) fn inherits_a_removed_name(names: impl Iterator<Item = OsString>) -> bool {
    names.into_iter().any(|n| terminal_agent::removed_from_inherited(&n.to_string_lossy()))
}

/// A start on a remote host, checked and built here and opened by the
/// returned call (after the caller's last check): an `OpenTerminal` naming the agent host channel
/// that resolved the program (its folder is the working directory, its trust the start's), the
/// program as the user was shown it (`expect`, `expect_launch`: the server refuses any other
/// resolution of its own), the gate this start passed (the server scans the folder again and
/// compares right before its start), the definition's command, arguments and environment as
/// approved (never a `FERRUM_` name; the server adds nothing of the client's), notifications on,
/// OSC 52 refused. Sent only on the channel of the window's agent host of NOW and only to a server
/// with the capability `terminal-agents`.
fn remote_terminal(wb: &Workbench, a: &Approved, r: &RemoteStart, pass: &GatePass, scrollback: usize) -> Result<Box<dyn FnOnce() -> HostTerminal>, String> {
    // the same agent host channel as the window's now: a reconnect, another folder or a trust
    // change made another one (and closed this one)
    let same = wb.agent.remote.as_ref().is_some_and(|now| std::sync::Arc::ptr_eq(now, &r.agents)) && r.agents.generation == wb.host.generation() && r.agents.host.dead().is_none();
    if !same {
        return Err(WITHDRAWN_TEXT.into());
    }
    let Some(conn) = wb.host.conn().cloned() else { return Err(REMOTE_OFFLINE_TEXT.into()) };
    if !conn.server_has(ferrum_remote::version::CAP_TERMINAL_AGENTS) {
        return Err(TOO_OLD_TEXT.into());
    }
    let mut env = a.agent.env.clone();
    // (the definition refuses every FERRUM_ name; the server removes its own inherited ones)
    env.retain(|(k, _)| !terminal_agent::removed_from_inherited(k));
    #[allow(unused_mut)]
    let mut cfg = ferrum_remote::RemoteTerminalConfig {
        shell: Some(a.agent.command.clone()),
        args: a.agent.argv(a.resume).to_vec(),
        cwd: Some(r.agents.root_remote.clone()),
        env,
        notify: true,
        agent: Some(ferrum_remote::RemoteTermAgent {
            host: r.agents.host.channel(),
            expect: Some(r.path.clone()),
            expect_launch: r.launch.iter().map(|b| ferrum_remote::wire::Bytes(b.clone())).collect(),
            gate: pass.wire(),
        }),
        scrollback_lines: scrollback,
        osc52: ferrum_term::Osc52Policy::Deny,
        ..Default::default()
    };
    let waker = wb.waker.clone();
    // tests (a debug build's scripted run only; a release binary holds no such name): a confused
    // client, to show that the SERVER refuses on its own what the client let through: a name the
    // definition reader refuses added to the environment, another program claimed as the one
    // shown, or the start sent without its gate
    #[cfg(debug_assertions)]
    if wb.start.test_mode {
        if let Some(name) = std::env::var("FERRUM_TEST_TERMINAL_EXTRA_ENV").ok().filter(|n| !n.is_empty()) {
            cfg.env.push((name, "/nonexistent".into()));
        }
        if let Some(claim) = std::env::var("FERRUM_TEST_TERMINAL_CLAIM").ok().and_then(|c| ferrum_remote::RemotePath::parse(&c).ok())
            && let Some(ag) = cfg.agent.as_mut()
        {
            ag.expect_launch = vec![ferrum_remote::wire::Bytes(claim.as_bytes().to_vec())];
            ag.expect = Some(claim);
        }
        if std::env::var_os("FERRUM_TEST_TERMINAL_NO_GATE").is_some()
            && let Some(ag) = cfg.agent.take()
        {
            let open = ferrum_remote::msg_types::OpenTerminal {
                shell: cfg.shell,
                args: cfg.args,
                cwd: cfg.cwd,
                env: cfg.env,
                cols: cfg.cols.max(2),
                rows: cfg.rows.max(1),
                scrollback: cfg.scrollback_lines.min(u32::MAX as usize) as u32,
                osc52: cfg.osc52 as u8,
                visibility: 0,
                agent_host: ag.host,
                expect: ag.expect,
                gate: None,
                notify: cfg.notify,
                expect_launch: ferrum_remote::msg_types::LaunchW(ag.expect_launch),
                chat: false,
                vault: None,
            };
            return Ok(Box::new(move || HostTerminal::Remote { t: ferrum_remote::RemoteTerminal::open(&conn, open, waker), frames: 0, started: false }));
        }
    }
    Ok(Box::new(move || HostTerminal::spawn_remote(&conn, cfg, waker)))
}

/// The terminal of an approved start (step 6): `program.exec` executed
/// directly (never a shell, never `cmd.exe`), with `program.pre` and the definition's arguments
/// (Continue's when `resume`), in `cwd`; the entry's environment, then (Windows)
/// `NoDefaultCurrentDirectoryInExePath=1` and `PATH` = `path` (Ferrum's own without empty or
/// relative entries); every inherited `FERRUM_` name removed ([`env_remove`]); notifications
/// on; the child's process group killed when Ferrum dies; OSC 52 refused; `scrollback` lines.
pub(crate) fn child_config(a: &Approved, cwd: PathBuf, path: Option<OsString>, scrollback: usize) -> Result<ferrum_term::TerminalConfig, String> {
    let text = |s: &std::ffi::OsStr| s.to_str().map(str::to_string).ok_or_else(|| NOT_UNICODE_TEXT.to_string());
    let shell = text(a.program.exec.as_os_str())?;
    let mut args = a.program.pre.iter().map(|p| text(p)).collect::<Result<Vec<String>, String>>()?;
    args.extend(a.agent.argv(a.resume).iter().cloned());
    let mut env = a.agent.env.clone();
    if cfg!(windows) {
        env.push(("NoDefaultCurrentDirectoryInExePath".into(), "1".into()));
    }
    if let Some(p) = path {
        env.push(("PATH".into(), text(&p)?));
    }
    // (the definition refuses every FERRUM_ name; nothing of this function adds one)
    env.retain(|(k, _)| !terminal_agent::removed_from_inherited(k));
    Ok(ferrum_term::TerminalConfig {
        shell: Some(shell),
        args,
        cwd: Some(cwd),
        env,
        env_remove: env_remove(),
        notify: true,
        die_with_parent: true,
        scrollback_lines: scrollback,
        osc52: ferrum_term::Osc52Policy::Deny,
        ..Default::default()
    })
}

/// The sentence of a shell's start that failed: fixed, never the error's text (it could name
/// the program's path).
fn shell_spawn_error(e: &anyhow::Error) -> &'static str {
    let raw = format!("{e:#}");
    if cfg!(windows) && raw.contains("env_remove") {
        WINDOWS_ENV_TEXT
    } else if raw.contains("die_with_parent") {
        NO_WATCHER_TEXT
    } else {
        SHELL_START_FAILED_TEXT
    }
}

/// The sentence of a start that failed: never the raw text of a refused removal or watcher.
fn spawn_error(name: &str, e: &anyhow::Error) -> String {
    let raw = format!("{e:#}");
    if cfg!(windows) && raw.contains("env_remove") {
        WINDOWS_ENV_TEXT.to_string()
    } else if raw.contains("die_with_parent") {
        NO_WATCHER_TEXT.to_string()
    } else {
        format!("Ferrum could not start {name}: {}.", ferrum_agent::policy::reveal(&raw))
    }
}

/// The key prefix of chat `chat`'s own toasts.
pub fn toast_prefix(chat: &str) -> String {
    format!("{TOAST_PREFIX}{chat}.")
}

/// Dismiss every toast whose key starts with `prefix`.
fn dismiss_toasts(wb: &mut Workbench, prefix: &str) {
    // (also the ones out of view)
    let keys: Vec<String> = wb.toasts.list.iter().chain(wb.toasts.hidden.iter()).filter_map(|t| t.key.clone()).filter(|k| k.starts_with(prefix) && k != CHANGED_OUTSIDE).collect();
    for k in keys {
        wb.toasts.dismiss_key(&k);
    }
}

/// End chat `chat` (`why`: what the chat says). A running program gets the hangup now and is
/// killed 500 ms later with its process group (`Terminal::end`: on its reaper thread, never
/// waited for here); the chat is `Exited` and keeps its place and its screen. The chat's toasts go. A start that
/// waits for the first-run dialog or the folder's question is left to that dialog: no command
/// answers or withdraws it (`stop_all` withdraws it without a decision). A start that waits for
/// the folder's snapshot (before any dialog) ends with `why`.
pub fn stop(wb: &mut Workbench, chat: &str, why: &str) {
    let Some(state) = wb.agent.term.chats.iter().find(|c| c.id == chat).map(|c| c.state.clone()) else { return };
    match state {
        State::Confirming | State::Gating => {
            // a start that waits for the folder's snapshot (no dialog is up
            // yet) is ended: nothing starts when the snapshot comes so is one whose program is being resolved with no dialog of it up: `fail` drops
            // the resolution's receiver (its late answer goes nowhere) and releases the gate. A
            // dialog on screen decides its start (no command answers it)
            if review::waiting_for_before(wb, chat) || resolving(wb, chat) {
                fail(wb, chat, why);
            }
            return;
        }
        State::Starting | State::Running => {
            if let Some(c) = chat_mut(wb, chat) {
                c.state = State::Exited(None);
                c.stopped = Some(why.to_string());
                // hangup now, kill after 500 ms (the process group), the pty closed; also for a
                // remote session. (Stop is then as an exit:
                // the screen and the scrollback stay under the banner; nothing reaches the program)
                if let Some(s) = c.surface.as_mut() {
                    s.exited = true;
                    s.term.end();
                }
            }
            wb.agent.term.counts.stops += 1;
            // the program's title reaches the index on its end
            persist_title(wb, chat);
            review::ended(wb, chat);
        }
        State::Exited(_) | State::Lost(_) | State::Ended => {}
    }
    // its toasts (`agent.terminal.<chat id>`) and its count on the Chat button go
    signals::dismiss(wb, chat);
    if let Some(c) = chat_mut(wb, chat) {
        c.attention = None;
    }
    wb.agent.chat_dirty = true;
}

/// Every terminal chat ends (a folder switch, trust, Agents off: `agent::stop_all`): the
/// running ones as with [`stop`], the starts waiting for an answer without one (their dialogs
/// withdrawn); then the chats, their surfaces and the dialogs are dropped, and every toast of
/// the terminal chats goes. Nothing that waited behind a terminal start resumes (everything
/// stops).
pub fn stop_all(wb: &mut Workbench, why: &str) {
    end_all(wb, why, false);
}

/// [`stop_all`] for the feature Terminal agents turned off while Agents stays on: a chat message
/// of another agent that waited behind a terminal start goes on to its own gate.
pub fn stop_all_resuming(wb: &mut Workbench, why: &str) {
    end_all(wb, why, true);
}

fn end_all(wb: &mut Workbench, why: &str, resume: bool) {
    withdraw_all(wb, resume);
    // nothing of these chats is compared afterwards (also not in another folder)
    review::forget_all(wb);
    let ids: Vec<String> = wb.agent.term.chats.iter().map(|c| c.id.clone()).collect();
    for id in &ids {
        stop(wb, id, why);
        leave_scratch(wb, id);
    }
    let t = &mut wb.agent.term;
    t.chats.clear();
    t.dialog = None;
    t.gating = None;
    t.current = None;
    t.shown = None;
    // (the notice that the setting changed outside Ferrum stays: it is about the settings)
    dismiss_toasts(wb, TOAST_PREFIX);
    wb.agent.attention.retain(|k, _| !k.starts_with(TOAST_PREFIX));
    wb.agent.chat_dirty = true;
}

/// Quit: the terminals of the running chats, for the shutdown threads (hangup, kill, joined
/// within the quit's bound). The chats are `Exited`.
pub fn take_terminals(wb: &mut Workbench) -> Vec<HostTerminal> {
    // the programs' titles reach the index on quit (the quit waits for the writer)
    let ids: Vec<String> = wb.agent.term.chats.iter().map(|c| c.id.clone()).collect();
    for id in &ids {
        persist_title(wb, id);
    }
    let mut out = Vec::new();
    for c in wb.agent.term.chats.iter_mut() {
        if let Some(s) = c.surface.take() {
            if matches!(c.state, State::Starting | State::Running) {
                c.state = State::Exited(None);
            }
            out.push(s.term);
        }
    }
    out
}

/// The terminal events of every chat (on any wake; a hidden chat's output wakes nothing, its exit
/// does): an exit is the chat's state with its code; a lost session says why. `OSC 7` folder
/// changes are dropped. The program's signals (its title, bells, notifications, progress and its
/// own exit) go to [`signals::apply`]. True when something changed.
fn surfaces_on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let mut replies: Vec<(String, HostTermEvent)> = Vec::new();
    let mut ended: Vec<String> = Vec::new();
    let mut blocked: Vec<String> = Vec::new();
    let mut signalled: Vec<(String, HostTermEvent)> = Vec::new();
    // the chat whose terminal is on screen: its output asks for a frame (as the panel's active
    // tab does); a chat that is not looked at is `Hidden` and its output wakes nothing
    let looked_at = super::chat_visible(wb).then(|| shown_id(wb).map(str::to_string)).flatten();
    let mut painted = false;
    for c in wb.agent.term.chats.iter_mut() {
        let Some(s) = c.surface.as_mut() else { continue };
        // output arrived (local: pty wakes; remote: frames applied): without this the window is
        // not asked to paint it and it shows only when the next key is pressed
        let wc = s.term.wake_count();
        if wc != s.wakes_seen {
            s.wakes_seen = wc;
            painted |= looked_at.as_deref() == Some(c.id.as_str());
        }
        for ev in s.poll() {
            match ev {
                HostTermEvent::Exit(code) if matches!(c.state, State::Starting | State::Running) && !s.exited => {
                    // the state changes where the exit is applied, after the signals that came
                    // before it in this wake (a program's last message and title before
                    // its exit were dropped as those of an ended chat)
                    // from now on nothing typed, pasted or sent reaches the program (the surface's own check)
                    s.exited = true;
                    ended.push(c.id.clone());
                    // the exit toast, once (an exit after Stop is not the program's own: not here)
                    signalled.push((c.id.clone(), HostTermEvent::Exit(code)));
                }
                ev @ (HostTermEvent::Title(_) | HostTermEvent::Bell | HostTermEvent::Notify { .. } | HostTermEvent::Progress(_)) => signalled.push((c.id.clone(), ev)),
                HostTermEvent::Failed(why) if matches!(c.state, State::Starting | State::Running) && !s.exited => { // not after an exit of this wake
                    // lost where it is applied, after the signals
                    // that came before it in this wake (as an exit)
                    s.exited = true;
                    ended.push(c.id.clone());
                    signalled.push((c.id.clone(), HostTermEvent::Failed(why)));
                }
                // what the user asked a terminal on another host for (the selected text, a link)
                ev @ HostTermEvent::Reply { .. } => replies.push((c.id.clone(), ev)),
                // the program tried to set the clipboard (refused): said once per chat
                HostTermEvent::ClipboardStoreBlocked => blocked.push(c.id.clone()),
                // the program's folder is not the chat's: dropped
                HostTermEvent::CwdChanged(_) => {}
                _ => {}
            }
        }
    }
    for (id, ev) in replies {
        if let HostTermEvent::Reply { id: ask, text, text2, flag, span } = ev {
            view::reply(wb, cx, &id, |wb, cx, s| {
                s.answer(wb, cx, ask, text, text2, flag, span);
            });
        }
    }
    wb.agent.term.counts.exits += ended.len() as u64;
    for (id, ev) in signalled {
        // the lost link: Lost here, in order
        if let HostTermEvent::Failed(why) = &ev {
            if let Some(c) = chat_mut(wb, &id)
                && matches!(c.state, State::Starting | State::Running)
            {
                c.state = State::Lost(lost_text(why));
            }
            continue;
        }
        if let HostTermEvent::Exit(code) = ev
            && let Some(c) = chat_mut(wb, &id)
            && matches!(c.state, State::Starting | State::Running)
        {
            c.state = State::Exited(code);
        }
        signals::apply(wb, &id, ev);
    }
    // after the signals (the chats' states are final here)
    for id in &ended {
        review::ended(wb, id);
    }
    // the program's title reaches the index on its exit (the signals of the same
    // wake, its last title among them, first)
    for id in &ended {
        persist_title(wb, id);
    }
    // the notice of a refused OSC 52 write: once per chat (a window can run several programs, and
    // each one that tries is told on; never what it sent)
    for id in &blocked {
        let mut told = chat_mut(wb, id).is_some_and(|c| c.osc52_told);
        crate::terminal::surface::clipboard_blocked(wb, &mut told);
        if let Some(c) = chat_mut(wb, id) {
            c.osc52_told = told;
        }
    }
    !ended.is_empty() || painted
}

// ---------------------------------------------------------------- the chat's body

/// The id of the terminal chat the chat view shows: the feature is on and neither the History tab
/// nor a handoff's choice replaces the chat. (Whether the view itself is on screen is another
/// question: [`super::chat_visible`].)
fn shown_id(wb: &Workbench) -> Option<&str> {
    if !on(wb) {
        // a past chat's page stays while Agents is on (the
        // feature Terminal agents off): listed, opened, not startable. With Agents off nothing.
        let id = wb.agent.term.shown.as_deref()?;
        let agents = wb.features.on(crate::features::Feature::Agents) && wb.agent.settings.enabled;
        if !agents || !wb.agent.term.chats.iter().any(|c| c.id == id && c.past.is_some()) {
            return None;
        }
    }
    if wb.agent.history.tab.is_some() && !crate::agent_mode::is_agent(wb) {
        return None;
    }
    if wb.agent.choice == Some(super::ChoicePurpose::Handoff) {
        return None;
    }
    wb.agent.term.shown.as_deref()
}

/// The terminal chat whose terminal is the chat's body now, if any. When it is some the chat view
/// paints and handles events through [`view`], and nothing of the composer exists.
pub fn shown(wb: &Workbench) -> Option<&TermChat> {
    let id = shown_id(wb)?;
    wb.agent.term.chats.iter().find(|c| c.id == id)
}

/// Another chat opens (a new ACP chat, a past one): no terminal chat is the body any more. The
/// program keeps running, hidden.
pub fn unshow(wb: &mut Workbench) {
    if let Some(id) = wb.agent.term.shown.take() {
        // the user leaves the chat: its program's title reaches the index
        persist_title(wb, &id);
        wb.agent.chat_dirty = true;
    }
}

/// Chat `chat` is the body now; the one it replaces has its title written.
fn set_shown(wb: &mut Workbench, chat: &str) {
    if let Some(old) = wb.agent.term.shown.replace(chat.to_string())
        && old != chat
    {
        persist_title(wb, &old);
    }
}

/// The one function that sends text to the program of `chat`: through
/// [`Surface::send_text`](crate::terminal::surface::Surface::send_text), the paste path (bracketed
/// when the program asked, ESC, C1 controls and invisible characters removed). Used by a paste
/// and by the debug script step now, by a later "send to terminal" field then. Nothing reaches a
/// program that exited.
pub fn send_text(wb: &mut Workbench, chat: &str, text: &str) {
    if let Some(c) = chat_mut(wb, chat)
        && matches!(c.state, State::Starting | State::Running)
        && let Some(s) = c.surface.as_mut()
    {
        s.send_text(text);
    }
}

/// Tell each program whether its output is looked at: the shown chat is `Visible` while the
/// window has the focus and `Throttled` while it has not; every other chat, and every chat while
/// the chat view is not on screen (`on_screen` false), is `Hidden` (its output wakes nothing).
pub fn sync_visibility(wb: &mut Workbench, on_screen: bool) {
    use ferrum_term::Visibility;
    let shown = shown_id(wb).map(str::to_string);
    let focused = wb.window_focused;
    let mut seen: Option<String> = None;
    for c in wb.agent.term.chats.iter_mut() {
        let Some(s) = c.surface.as_mut() else { continue };
        let looked_at = on_screen && shown.as_deref() == Some(c.id.as_str());
        let v = match (looked_at, focused) {
            (false, _) => Visibility::Hidden,
            (true, true) => Visibility::Visible,
            (true, false) => Visibility::Throttled,
        };
        if s.term.visibility() != v {
            s.set_visibility(v);
            // the user looks at the chat now: its waiting episode's toast is over
            if v == Visibility::Visible && c.toasted {
                seen = Some(c.id.clone());
            }
        }
        // a program that is not shown has not the focus: told so once (the chat
        // view's paint tells the shown one, also when it is shown again); a program that exited
        // or was stopped is told nothing (m-B)
        if !looked_at && c.focus_told == Some(true) && !s.exited {
            s.term.focus(false);
            c.focus_told = Some(false);
        }
    }
    if let Some(id) = seen {
        signals::seen(wb, &id);
    }
}

/// Is a list that shows the terminal chats' rows on screen: the History tab in the chat view, or
/// Agent Mode's nav? `window_shown`: the window is not occluded.
fn lists_on_screen(wb: &Workbench, window_shown: bool) -> bool {
    let agent_mode = crate::agent_mode::is_agent(wb);
    let history = wb.agent.history.tab.is_some() && super::chat_visible(wb) && !agent_mode;
    let nav = agent_mode && wb.layout.sidebar.w > 0.0;
    window_shown && (history || nav)
}

/// Called on every wake and on the paint of the chat view and the nav: [`lists_shown`] when
/// whether a list is on screen changed.
pub fn sync_lists(wb: &mut Workbench, window_shown: bool) {
    let shown = lists_on_screen(wb, window_shown);
    if shown != wb.agent.term.lists {
        lists_shown(wb, shown);
    }
}

/// A list showing the chats' rows came on screen (`shown`) or went: every chat's terminal is
/// told whether its titles wake the window while it is hidden (`HostTerminal::set_title_wakes`;
/// a chat that is not hidden wakes for them anyway). Called only when the value changes.
pub fn lists_shown(wb: &mut Workbench, shown: bool) {
    wb.agent.term.lists = shown;
    for c in wb.agent.term.chats.iter_mut() {
        // (Terminal in chat) the entry never uses a title the shell sets: its
        // titles wake nothing, a list shown or not
        if let Some(s) = c.surface.as_mut() {
            s.term.set_title_wakes(shown && !is_shell(&c.agent));
        }
    }
}

/// The state slot of the row of terminal chat `id` of agent `agent`: "waiting"
/// (the Brass dot), "running" (the grey dot, while the program reports working), "ended" after
/// an exit; `None` otherwise (also for a chat that is not this window's).
pub fn row_state(wb: &Workbench, agent: &str, id: &str) -> Option<&'static str> {
    let c = wb.agent.term.chats.iter().find(|c| c.id == id && c.agent == agent)?;
    match c.state {
        State::Exited(_) | State::Lost(_) | State::Ended => Some("ended"),
        State::Starting | State::Running => match c.attention {
            Some(signals::Attention::Waiting) => Some("waiting"),
            Some(signals::Attention::Working) => Some("running"),
            _ => None,
        },
        State::Confirming | State::Gating => None,
    }
}

/// [`row_state`] of a row of the index's folder `folder` (Agent Mode's nav
/// lists every project's rows): a chat of this window whose entry is in another folder (an index
/// row that names its id elsewhere) gives that row no state.
pub fn row_state_in(wb: &Workbench, folder: &str, agent: &str, id: &str) -> Option<&'static str> {
    wb.agent.term.chats.iter().find(|c| c.id == id && c.agent == agent && c.folder_key.as_deref() == Some(folder))?;
    row_state(wb, agent, id)
}

/// [`is_running`] for a row of the index's folder `folder`.
pub fn is_running_in(wb: &Workbench, folder: &str, agent: &str, id: &str) -> bool {
    wb.agent.term.chats.iter().any(|c| c.id == id && c.agent == agent && c.folder_key.as_deref() == Some(folder)) && is_running(wb, id)
}

/// Does the start of `chat` wait for its program's resolution (the resolution thread) with no
/// dialog of it on screen (its first-run dialog, or the folder's question for it)?
pub fn resolving(wb: &Workbench, chat: &str) -> bool {
    let t = &wb.agent.term;
    let Some(c) = t.chats.iter().find(|c| c.id == chat) else { return false };
    let gate_asks = t.gating.as_deref() == Some(chat) && super::guard::asks_for(wb, &c.agent);
    (c.job.is_some() || c.shell_job.is_some()) && matches!(c.state, State::Confirming | State::Gating) && t.dialog.as_deref() != Some(chat) && !gate_asks
}

/// The line a start that waits shows in the chat (the empty body, a past chat's page, the
/// banner's slot over a kept screen): the folder's snapshot, or the program's resolution.
pub fn start_line(wb: &Workbench, chat: &str) -> Option<&'static str> {
    if review::waiting_for_before(wb, chat) {
        Some(review::WAIT_TEXT)
    } else if resolving(wb, chat) {
        match wb.agent.term.chats.iter().any(|c| c.id == chat && is_shell(&c.agent)) {
            true => Some(SHELL_RESOLVING_TEXT),
            false => Some(RESOLVING_TEXT),
        }
    } else {
        None
    }
}

/// The state line of the tooltip of terminal chat `id`'s row.
pub fn state_text(wb: &Workbench, id: &str) -> Option<&'static str> {
    // the start waits for the folder's snapshot (or its program)
    if let Some(line) = start_line(wb, id) {
        return Some(line);
    }
    wb.agent.term.chats.iter().find(|c| c.id == id).and_then(signals::state_text)
}

/// `workbench.action.chat.terminal.show` (`{"chat": "<id>"}`: a toast's "Show chat"): the chat
/// view shows that chat; its waiting episode's toast is over.
pub(crate) fn show_chat(wb: &mut Workbench, cx: &mut Cx, args: &Value) {
    let Some(chat) = chat_arg(wb, args) else { return };
    set_shown(wb, &chat);
    wb.agent.term.current = Some(chat.clone());
    super::history_tab::close(wb);
    super::open_chat(wb, cx);
    signals::seen(wb, &chat);
    wb.agent.chat_dirty = true;
    cx.request_redraw();
}

/// The section "Terminal in chat" of the About page (`agent/chat.rs`): its title and its text
/// (used exactly).
pub const ABOUT_TITLE: &str = "Terminal in chat";
pub const ABOUT_TEXT: &str = "Terminal runs your own shell inside the chat, like the terminal panel: your rights, your environment (without Ferrum's own settings), no permission cards, modes, attachments, edit attribution or Vault. Ferrum stops it when the chat closes and lists the files that changed in Review.";

/// What the "Learn more" page says about the Terminal entry (Terminal in chat): what it is, which
/// shell it starts, the settings that choose it, Review, what closing the chat does and what the
/// shell is never given. Plain words; no mention of anything that was removed.
pub fn learn_more_shell_text() -> String {
    let mut t = String::new();
    t.push_str("About Terminal in chat\n======================\n\n");
    t.push_str("Terminal is your own shell as the body of a chat. Type in the terminal: your keys go to the shell. It runs with your rights, as the terminal panel does.\n\n");
    t.push_str("Which shell\n-----------\n\n");
    t.push_str("- A WSL window: the default shell of the distribution.\n");
    t.push_str("- Linux: your login shell, bash when there is none.\n");
    t.push_str("- macOS: your login shell, zsh when there is none.\n");
    t.push_str("- A Windows folder: Ferrum asks PowerShell or Command Prompt each time you start Terminal.\n\n");
    t.push_str("Choosing the shell yourself\n---------------------------\n\n");
    t.push_str("Only your user settings count; a folder cannot choose the shell. On Linux, macOS and in a WSL, SSH or container window, terminal.integrated.shell.linux names the shell (an absolute path) and terminal.integrated.shellArgs.linux gives it arguments. On Windows the two choices are fixed.\n\n");
    t.push_str("What Ferrum does\n----------------\n\n");
    t.push_str("- Review lists the files that changed in the folder since the chat started.\n");
    t.push_str("- Closing the chat stops the shell and the background jobs of its session. A program that detaches itself into its own session can outlive it (on macOS only what the shell itself stops).\n");
    t.push_str("- Nothing of Vault, and no setting of Ferrum itself, is given to the shell.\n\n");
    t.push_str("What Ferrum does not do\n-----------------------\n\n");
    t.push_str("Ferrum does not see or control what runs in the shell: there are no permission cards, modes, attachments or edit attribution. What the shell changes in the folder is found by Review from a snapshot of the folder.\n");
    t
}

/// "Learn more" in the strip under a terminal chat: what Ferrum does and does not do for a terminal
/// agent, as a read-only page in the editor.
pub fn learn_more(wb: &mut Workbench, cx: &mut Cx) {
    // an old definition's chat in a build without them (a History row that cannot start) gets the entry's page
    if shown(wb).is_some_and(|c| is_shell(&c.agent)) || !old_definitions_on(wb) {
        let text = learn_more_shell_text();
        let id = wb.docs.open_virtual("agent-about-terminal", "About Terminal in chat", "Read-only");
        let _ = wb.replace_text(id, &ferrum_text::Rope::from(text.as_str()), crate::docs::bus::EditOrigin::Virtual);
        wb.docs.mark_clean(id);
        wb.open_doc(cx, id, crate::workbench::OpenOptions { preview: false, focus: true, ..Default::default() });
        wb.agent.learn_more_opened += 1;
        cx.request_redraw();
        return;
    }
    let name = shown(wb).map_or_else(|| "A terminal agent".to_string(), |c| ferrum_agent::policy::reveal(&c.name));
    let mut text = String::new();
    text.push_str("About terminal agents in Ferrum\n===============================\n\n");
    text.push_str(&format!("{name} runs as a program in a terminal that is the body of this chat. Type in the terminal: your keys go to the program.\n\n"));
    // the plain statement, whole
    text.push_str(&format!("{}\n\n", form::STATEMENT));
    text.push_str("What Ferrum does\n----------------\n\n");
    text.push_str("- It starts the program you named in your user settings (ferrum.agent.terminalAgents), after showing it to you once per computer and asking before the first start in a folder.\n");
    text.push_str("- It ends the program when you stop the chat, switch folders, turn terminal agents off or quit.\n");
    text.push_str("- It does not give the program Ferrum's own environment variables or the Vault.\n\n");
    text.push_str("What Ferrum does not do\n-----------------------\n\n");
    text.push_str("Ferrum does not see or control what the program does: there are no permission cards, modes, attachments or edit attribution for a terminal agent. What it changes in the folder is found by Review from a snapshot of the folder.\n\n");
    let id = wb.docs.open_virtual("agent-about-terminal", "About Terminal Agents in Ferrum", "Read-only");
    let _ = wb.replace_text(id, &ferrum_text::Rope::from(text.as_str()), crate::docs::bus::EditOrigin::Virtual);
    wb.docs.mark_clean(id);
    wb.open_doc(cx, id, crate::workbench::OpenOptions { preview: false, focus: true, ..Default::default() });
    wb.agent.learn_more_opened += 1;
    cx.request_redraw();
}

/// The chat a command acts on: `{"chat": "<id>"}`, else [`TermChats::current`].
fn chat_arg(wb: &Workbench, args: &Value) -> Option<String> {
    let id = args.get("chat").and_then(Value::as_str).map(str::to_string).or_else(|| wb.agent.term.current.clone())?;
    wb.agent.term.chats.iter().any(|c| c.id == id).then_some(id)
}

/// `workbench.action.chat.terminal.startAgain`: the chat starts again from step 1 (`{"continue":
/// true}`: with `resumeArgs`): the program resolved anew, the first-run dialog unless that
/// definition is approved, the folder's gate. Nothing while it runs or waits for an answer.
pub(crate) fn start_again(wb: &mut Workbench, cx: &mut Cx, args: &Value) {
    start_again_at(wb, cx, args, None, false);
}

/// [`start_again`] from the button that was pressed (`anchor`) or the keyboard: the Terminal
/// entry in a Windows local folder asks again, there.
pub(crate) fn start_again_at(wb: &mut Workbench, cx: &mut Cx, args: &Value, anchor: Option<ferrum_gfx::Rect>, keyboard: bool) {
    let Some(chat) = chat_arg(wb, args) else { return };
    let resume = args.get("continue").and_then(Value::as_bool).unwrap_or(false);
    let Some(c) = chat_mut(wb, &chat) else { return };
    if matches!(c.state, State::Confirming | State::Gating | State::Starting | State::Running) {
        return;
    }
    // the dialog showed both argument lists: which one runs is not a change of what was approved
    // (an approval kept from the last start is asked of the store again before the spawn)
    if let Some(a) = c.approved.as_mut() {
        a.resume = resume;
    }
    if is_shell(&c.agent) {
        c.shell_choice = None;
        if asks_here(wb) && question_refusal(wb).is_none() {
            let then: ShellThen = Box::new(move |wb, cx, name| {
                if let Some(c) = chat_mut(wb, &chat) {
                    c.shell_choice = Some(name);
                }
                start(wb, cx, &chat, resume);
            });
            // the banner button has no Control of its own: its menu keeps its anchor
            return ask_shell(wb, anchor, None, keyboard, then);
        }
    }
    start(wb, cx, &chat, resume);
}

/// The commands of the terminal chats (registered by `features::install` inside the feature's
/// scope: tagged `terminalAgents`). No command answers a dialog, and none is externally callable.
pub fn register(wb: &mut Workbench) {
    use crate::commands::Command;
    let c = &mut wb.commands;
    c.register(
        Command::new("workbench.action.chat.terminal.stop", "Stop Terminal", |wb, _cx, a| {
            if let Some(chat) = chat_arg(wb, a) {
                stop(wb, &chat, STOPPED_TEXT);
            }
        })
        .category("Chat"),
    );
    // (Terminal in chat) a new chat with the Terminal entry: the shell at once
    c.register(
        Command::new("workbench.action.chat.newTerminal", "New Terminal", |wb, cx, _| {
            super::open_chat(wb, cx);
            // the control of the menu (the + button of the chat header, Agent Mode's New chat) when on screen
            let at = super::menu_control(wb);
            super::pick_terminal(wb, cx, at, true);
            cx.request_redraw();
        })
        .category("Chat"),
    );
    c.register(Command::new("workbench.action.chat.terminal.startAgain", "Start Terminal Again", start_again).category("Chat"));
    c.register(Command::new(signals::SHOW_COMMAND, "Show Terminal Chat", show_chat).category("Chat"));
}

/// The fingerprint in the gate's launch profile of `agent_id`: the approved definition of the
/// chat whose start waits for the gate.
pub fn gate_fingerprint(wb: &Workbench, agent_id: &str) -> Option<[u8; 32]> {
    let t = &wb.agent.term;
    let g = t.gating.as_deref()?;
    t.chats.iter().find(|c| c.id == g && c.agent == agent_id).and_then(|c| c.approved.as_ref()).map(|a| a.fingerprint)
}

/// After `guard::poll_gate`: the folder's scan for the waiting start came back; the start goes
/// on (and resolves the program again first).
pub fn gate_polled(wb: &mut Workbench, cx: &mut Cx) {
    let Some(chat) = wb.agent.term.gating.clone() else { return };
    let Some(c) = wb.agent.term.chats.iter().find(|c| c.id == chat) else {
        wb.agent.term.gating = None;
        return;
    };
    if c.state != State::Gating || c.job.is_some() || !super::guard::scan_waiting(wb, &c.agent) {
        return;
    }
    let resume = c.resumed;
    start(wb, cx, &chat, resume);
}

/// Does a start of `agent_id` wait for the gate's answer now?
pub fn gate_waits(wb: &Workbench, agent_id: &str) -> bool {
    let t = &wb.agent.term;
    t.gating.as_deref().is_some_and(|g| t.chats.iter().any(|c| c.id == g && c.agent == agent_id && c.state == State::Gating))
}

/// The gate's dialog for `agent_id` was answered (`start`: Start).
pub fn gate_answered(wb: &mut Workbench, cx: &mut Cx, agent_id: &str, go: bool) {
    let Some(chat) = wb.agent.term.gating.clone() else { return };
    let Some(c) = wb.agent.term.chats.iter().find(|c| c.id == chat && c.agent == agent_id) else { return };
    let resume = c.resumed;
    if go {
        start(wb, cx, &chat, resume);
    } else {
        fail(wb, &chat, CANCELLED_TEXT);
    }
}

/// A folder switch, `agent::stop_all`, the feature going off: the first-run dialog and the
/// gate's dialog of a terminal start are withdrawn without a decision (the gate's also while an
/// inline request waits), and no start waiting for an answer goes on. `resume`: a
/// chat message of another agent that waited behind the terminal start goes on to its own gate
/// (not while everything stops). (The running chats: [`stop_all`].)
pub fn withdraw_all(wb: &mut Workbench, resume: bool) {
    confirm::withdraw(wb);
    if let Some(g) = wb.agent.term.gating.take() {
        super::guard::withdraw_terminal_dialog(wb);
        // nothing of that start's gate is kept for a later one
        if let Some(a) = wb.agent.term.chats.iter().find(|c| c.id == g).map(|c| c.agent.clone()) {
            super::guard::terminal_attempt_over(wb, &a, resume);
        }
    }
    let mut any = false;
    let mut over = Vec::new();
    for c in wb.agent.term.chats.iter_mut() {
        if matches!(c.state, State::Confirming | State::Gating) {
            c.state = State::Ended;
            c.error = Some(WITHDRAWN_TEXT.into());
            c.job = None;
            c.shell_job = None;
            c.remote = None;
            // a withdrawn start leaves no approval and no question
            c.approved = None;
            c.asking = None;
            any = true;
            over.push(c.id.clone());
        }
    }
    // their snapshots, and one on its way, are dropped
    for id in &over {
        review::start_over(wb, id);
    }
    if any {
        wb.agent.chat_dirty = true;
    }
}

// ---------------------------------------------------------------- History

/// The printed name of terminal agent `agent_id` for a chat whose index entry stored `stored`
/// (the agent's name when the chat ran): that name, else the configured one, else the id; always
/// "<name> (terminal agent)", revealed (the stored name is untrusted text).
pub fn printed_name(wb: &Workbench, agent_id: &str, stored: Option<&str>) -> String {
    // (Terminal in chat) the fixed entry is always "Terminal"
    if is_shell(agent_id) {
        return SHELL_NAME.to_string();
    }
    let bare = agent_id.strip_prefix(terminal_agent::ID_PREFIX).unwrap_or(agent_id);
    match (stored.map(str::trim).filter(|n| !n.is_empty()), agent(wb, agent_id)) {
        (Some(n), _) => format!("{} (terminal agent)", ferrum_agent::policy::reveal(n)),
        (None, Some(a)) => a.printed(),
        (None, None) => format!("{} (terminal agent)", ferrum_agent::policy::reveal(bare)),
    }
}

/// Is terminal chat `id`'s program running (or starting) in this window?
pub fn is_running(wb: &Workbench, id: &str) -> bool {
    wb.agent.term.chats.iter().any(|c| c.id == id && matches!(c.state, State::Starting | State::Running))
}

/// (agent, id) of the terminal chat whose body is on screen (the History tab's current row).
pub fn shown_ids(wb: &Workbench) -> Option<(String, String)> {
    let id = wb.agent.term.shown.as_deref()?;
    let c = wb.agent.term.chats.iter().find(|c| c.id == id)?;
    (on(wb) || c.past.is_some()).then(|| (c.agent.clone(), c.id.clone()))
}

/// The titles the programs of this window's terminal chats set (through `title_text`): a row of
/// a chat that was not renamed shows its program's title of now, before it is written to the
/// index on exit ("the row follows").
pub fn live_titles(wb: &Workbench) -> Vec<(String, String, String)> {
    wb.agent.term.chats.iter().filter_map(|c| c.title.clone().map(|t| (c.agent.clone(), c.id.clone(), t))).collect()
}

/// At the start of chat `chat` (its process runs): its entry in the index with the agent's id
/// and name; the title is the program's (through `title_text`) or the default "<name> · <date
/// and time>", never anything else; it is the folder's open chat when it is on screen. One write.
pub fn index_touch(wb: &mut Workbench, chat: &str) {
    let Some((key, _)) = super::history::folder(wb) else { return };
    let Some(c) = wb.agent.term.chats.iter().find(|c| c.id == chat) else { return };
    // (Terminal in chat) the fixed entry: "Terminal", titled "<where> — Terminal" (never a title the shell sets)
    let entry = is_shell(&c.agent).then(|| shell_title(wb, c.shell.as_ref()));
    let Some(name) = c.approved.as_ref().map(|a| a.agent.name.clone()).or_else(|| entry.is_some().then(|| SHELL_NAME.to_string())) else { return };
    let (agent_id, started, live) = (c.agent.clone(), c.started_ms, c.title.clone());
    let title = match (&entry, &live) {
        (Some(t), _) => t.clone(),
        (None, Some(t)) => t.clone(),
        (None, None) => format!("{} \u{b7} {}", ferrum_agent::policy::reveal(&name), super::history::local_time_text(wb, started)),
    };
    let now = ferrum_agent::util::now_ms() as i64;
    let ix = super::history::index(wb);
    ix.touch_named(&key, &agent_id, Some(&name), chat, &title, now);
    // a terminal chat has no messages Ferrum counts
    if let Some(e) = ix.entries.iter_mut().find(|e| e.folder == key && e.agent == agent_id && e.id == chat) {
        e.messages = None;
    }
    if wb.agent.term.shown.as_deref() == Some(chat) {
        super::history::note_shown(wb, &key, &agent_id, chat);
    }
    if let Some(c) = chat_mut(wb, chat) {
        c.folder_key = Some(key);
        c.persisted_title = live;
    }
    super::history::save(wb);
}

/// (Terminal in chat) The Terminal entry's default title: "<where> — Terminal" (the
/// distribution, the host, the container, else the shell's name), bare "Terminal" when none is
/// known.
pub fn shell_title(wb: &Workbench, spec: Option<&shell::Spec>) -> String {
    shell_title_at(&shell::where_name(wb, spec))
}

/// The longest `<where>` a title shows, in characters.
const WHERE_MAX: usize = 64;

/// [`shell_title`] for the name `at` (an SSH host, a container, a distribution the host or the
/// server gave, a shell's file name: untrusted text): revealed (control, bidi and zero-width
/// characters shown as escapes), then cut to [`WHERE_MAX`] characters with an ellipsis, never in
/// the middle of a character. The same string goes to the history index.
pub fn shell_title_at(at: &str) -> String {
    let at = ferrum_agent::policy::reveal(at);
    let at = match at.char_indices().nth(WHERE_MAX) {
        Some((i, _)) => {
            // never half of a revealed escape (`\u{20`): cut before the last unfinished one
            let kept = &at[..i];
            let kept = match kept.rfind("\\u{") {
                Some(p) if !kept[p..].contains('}') => &kept[..p],
                _ => kept,
            };
            format!("{kept}\u{2026}")
        }
        None => at,
    };
    match at.trim().is_empty() {
        true => SHELL_NAME.to_string(),
        false => format!("{at} \u{2014} {SHELL_NAME}"),
    }
}

/// The program's title (through `title_text`) reaches chat `chat`'s index entry: when it
/// exits, when the user leaves the chat and on quit; written only when it changed since the
/// last write (`Index::set_title`: the user's rename is not touched).
pub fn persist_title(wb: &mut Workbench, chat: &str) {
    let Some(c) = wb.agent.term.chats.iter().find(|c| c.id == chat) else { return };
    let (Some(key), Some(title)) = (c.folder_key.clone(), c.title.clone()) else { return };
    if c.persisted_title.as_deref() == Some(title.as_str()) {
        return;
    }
    let agent_id = c.agent.clone();
    let now = ferrum_agent::util::now_ms() as i64;
    super::history::index(wb).set_title(&key, &agent_id, chat, &title, now);
    if let Some(c) = chat_mut(wb, chat) {
        c.persisted_title = Some(title);
    }
    super::history::save(wb);
}

/// A past chat of this window's folder (index entry `agent_id` / `id`): an `Ended` chat with its
/// page and no program. Its name is the one stored with the chat.
fn past_chat(wb: &mut Workbench, agent_id: &str, id: &str) -> Option<TermChat> {
    let (key, folder) = super::history::folder(wb)?;
    let entry = super::history::index(wb).entries.iter().find(|e| e.folder == key && e.agent == agent_id && e.id == id).cloned();
    let name = printed_name(wb, agent_id, entry.as_ref().and_then(|e| e.agent_name.as_deref()));
    let when = super::history::local_time_text(wb, entry.as_ref().map_or(0, |e| if e.created_ms > 0 { e.created_ms } else { e.updated_ms }));
    let mut head = vec![name.clone()];
    if !when.is_empty() {
        head.push(when);
    }
    head.push(ferrum_agent::policy::reveal(&folder));
    Some(TermChat {
        id: id.to_string(),
        agent: agent_id.to_string(),
        name,
        state: State::Ended,
        resumed: false,
        approved: None,
        shell: None,
        shell_choice: None,
        asking: None,
        surface: None,
        title: None,
        folder_key: Some(key),
        made_scratch: None,
        persisted_title: None,
        started_ms: 0,
        past: Some(head.join(" \u{b7} ")),
        attention: None,
        notice: None,
        toasted: false,
        stopped: None,
        osc52_told: false,
        focus_told: None,
        error: None,
        child_path: None,
        remote: None,
        shell_job: None,
        job: None,
    })
}

/// History, Show Chats..., Agent Mode's list: open terminal chat `s`. This window's chat is shown
/// again; another one opens as its past page (with the feature off, without
/// Start Again and Continue). It is the folder's open chat. Nothing is resolved or started.
pub fn open_past(wb: &mut Workbench, cx: &mut Cx, s: &ferrum_agent::history::Summary) {
    if !wb.agent.term.chats.iter().any(|c| c.id == s.id && c.agent == s.agent) {
        let Some(c) = past_chat(wb, &s.agent, &s.id) else { return };
        wb.agent.term.chats.push(c);
    }
    set_shown(wb, &s.id);
    wb.agent.term.current = Some(s.id.clone());
    super::history_tab::close(wb);
    super::open_chat(wb, cx);
    signals::seen(wb, &s.id);
    note_open(wb, &s.agent, &s.id);
    wb.agent.chat_dirty = true;
    cx.request_redraw();
}

/// The reopen after a restart (`history::maybe_reopen`): the folder's open chat was terminal chat
/// `id`; it is shown as its past page. Nothing is started, nothing is written, and a chat the user
/// has opened since stays.
pub fn reopen(wb: &mut Workbench, agent_id: &str, id: &str) {
    if wb.agent.term.shown.is_some() || wb.agent.history.restored.is_some() || wb.agent.conns.values().any(|c| c.session.is_some()) {
        return;
    }
    if !wb.agent.term.chats.iter().any(|c| c.id == id) {
        let Some(c) = past_chat(wb, agent_id, id) else { return };
        wb.agent.term.chats.push(c);
    }
    wb.agent.term.shown = Some(id.to_string());
    wb.agent.term.current = Some(id.to_string());
    wb.agent.chat_dirty = true;
}

/// Chat `agent_id` / `id` is the folder's open chat (written only when that changed).
fn note_open(wb: &mut Workbench, agent_id: &str, id: &str) {
    let Some((key, _)) = super::history::folder(wb) else { return };
    let agent_mode = crate::agent_mode::is_agent(wb);
    let ix = super::history::index(wb);
    let same = ix.open.get(&key).is_some_and(|(a, i)| a == agent_id && i == id) && (!agent_mode || ix.last.as_ref().is_some_and(|(f, a, i)| *f == key && a == agent_id && i == id));
    if !same {
        super::history::note_shown(wb, &key, agent_id, id);
        super::history::save(wb);
    }
}

/// Chat `chat` is deleted: a start waiting for an answer is withdrawn, a running program stopped
/// (hangup, then kill), its toasts and its count dismissed, and the chat removed from the window.
pub fn forget(wb: &mut Workbench, chat: &str) {
    let Some(state) = wb.agent.term.chats.iter().find(|c| c.id == chat).map(|c| c.state.clone()) else { return };
    if matches!(state, State::Confirming | State::Gating) {
        fail(wb, chat, WITHDRAWN_TEXT);
    }
    review::forget(wb, chat);
    stop(wb, chat, STOPPED_TEXT);
    signals::dismiss(wb, chat);
    leave_scratch(wb, chat);
    let t = &mut wb.agent.term;
    t.chats.retain(|c| c.id != chat);
    if t.shown.as_deref() == Some(chat) {
        t.shown = None;
    }
    if t.current.as_deref() == Some(chat) {
        t.current = None;
    }
    wb.agent.chat_dirty = true;
}

/// The reason a start failed or a chat was lost, as the banner shows it: revealed, then at most
/// `NOTICE_MAX` characters (a program's notification's cap) and an ellipsis (a remote server's refusal is its own text, of any length).
fn lost_text(why: &str) -> String {
    let max = ferrum_agent::terminal_agent::NOTICE_MAX;
    let r = ferrum_agent::policy::reveal(why);
    match r.char_indices().nth(max) {
        Some((cut, _)) => format!("{}\u{2026}", &r[..cut]),
        None => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fail closed: a start with no pick never reaches a Windows shell unasked.
    #[test]
    fn a_windows_start_without_a_pick_is_not_made_silently() {
        assert!(!may_start_unasked(true, false, false), "Windows, local, no distribution folder: asks");
        assert!(may_start_unasked(true, false, true), "a distribution's folder starts its shell");
        assert!(may_start_unasked(true, true, false), "a remote window never asks");
        assert!(may_start_unasked(false, false, false), "elsewhere there is nothing to ask");
    }

    /// The answer of a thread that ran for an older list is not used while a newer
    /// one waits for its own.
    #[test]
    fn an_older_threads_answer_is_not_used_while_a_newer_list_waits() {
        let mut t = TermChats::default();
        t.avail.insert("term:a".into(), TermAvail::Checking);
        t.queued = true;
        assert!(!apply_results(&mut t, vec![("term:a".into(), TermAvail::NotFound { hint: "old".into() })]));
        assert_eq!(t.avail.get("term:a"), Some(&TermAvail::Checking));
        t.queued = false;
        assert!(apply_results(&mut t, vec![("term:a".into(), TermAvail::NotFound { hint: "new".into() }), ("term:gone".into(), TermAvail::TooOld)]));
        assert_eq!(t.avail.get("term:a"), Some(&TermAvail::NotFound { hint: "new".into() }));
        assert!(!t.avail.contains_key("term:gone"), "an answer for an agent no longer listed is dropped");
    }

    fn approved(resume: bool) -> Approved {
        let def = json!([{"id": "g", "name": "Gem CLI", "command": "gem", "args": ["--yolo", "$(touch x)"], "resumeArgs": ["--resume"], "env": {"NO_COLOR": "1"}}]);
        let agent = terminal_agent::parse(Some(&def), &[]).0.remove(0);
        let program = Program { exec: PathBuf::from("/usr/bin/node"), pre: vec![OsString::from("/opt/gem/index.js")] };
        let fingerprint = agent.fingerprint("local", &program);
        Approved { agent, program, host: "local".into(), fingerprint, resume }
    }

    /// The child is the approved program itself (interpreter, script, the definition's
    /// arguments as they are), never a shell; the entry's environment, then the sanitized `PATH`;
    /// every inherited FERRUM_ name removed (Unix); notifications, the death with Ferrum, OSC 52
    /// refused.
    #[test]
    fn the_child_is_the_approved_program_with_its_arguments_and_no_shell() {
        let c = child_config(&approved(false), PathBuf::from("/w"), Some(OsString::from("/usr/bin:/bin")), 500).unwrap();
        assert_eq!(c.shell.as_deref(), Some("/usr/bin/node"));
        assert_eq!(c.args, ["/opt/gem/index.js", "--yolo", "$(touch x)"]);
        assert_eq!(c.cwd, Some(PathBuf::from("/w")));
        let mut want = vec![("NO_COLOR".to_string(), "1".to_string())];
        if cfg!(windows) {
            want.push(("NoDefaultCurrentDirectoryInExePath".into(), "1".into()));
        }
        want.push(("PATH".into(), "/usr/bin:/bin".into()));
        assert_eq!(c.env, want);
        let removed: Vec<String> = if cfg!(windows) { Vec::new() } else { vec!["FERRUM_*".into()] };
        assert_eq!(c.env_remove, removed);
        assert!(c.notify && c.die_with_parent);
        assert_eq!(c.osc52, ferrum_term::Osc52Policy::Deny);
        assert_eq!(c.scrollback_lines, 500);
        let r = child_config(&approved(true), PathBuf::from("/w"), None, 500).unwrap();
        assert_eq!(r.args, ["/opt/gem/index.js", "--resume"], "Continue runs resumeArgs");
        assert!(!r.env.iter().any(|(k, _)| k == "PATH"), "no PATH of Ferrum's: none set");
    }

    /// On Windows a FERRUM_ name in Ferrum's own environment, in any case,
    /// refuses the start there.
    #[test]
    fn a_ferrum_name_in_any_case_is_one_the_child_must_not_inherit() {
        let names = |v: &[&str]| v.iter().map(OsString::from).collect::<Vec<_>>().into_iter();
        assert!(!inherits_a_removed_name(names(&["PATH", "HOME", "FERRUMX", "XFERRUM_A"])));
        for n in ["FERRUM_VAULT_URL", "ferrum_vault_url", "Ferrum_Log"] {
            assert!(inherits_a_removed_name(names(&["PATH", n])), "{n}");
        }
    }

    /// The Windows refusal, asked by `refusal()` before the first-run
    /// dialog and the folder's question (and again by `spawn`): only on Windows, only for a
    /// FERRUM_ name in any case.
    #[test]
    fn the_windows_refusal_is_only_for_a_ferrum_name_on_windows() {
        let names = |v: &[&str]| v.iter().map(OsString::from).collect::<Vec<_>>().into_iter();
        assert_eq!(windows_env_refusal(true, names(&["PATH", "Ferrum_Log"])), Some(WINDOWS_ENV_TEXT));
        assert_eq!(windows_env_refusal(true, names(&["PATH", "FERRUMX"])), None);
        assert_eq!(windows_env_refusal(false, names(&["FERRUM_LOG"])), None);
    }

    /// The banner's reason (a remote server's refusal text, whatever its
    /// length) is revealed and cut to `NOTICE_MAX` characters with an ellipsis.
    #[test]
    fn a_long_refusal_is_cut_with_an_ellipsis() {
        let max = ferrum_agent::terminal_agent::NOTICE_MAX;
        let hostile = format!("refused: {}\u{202e}{}", "zq7canary ".repeat(500), "\u{e9}".repeat(500));
        let t = lost_text(&hostile);
        assert!(t.chars().count() <= max + 1, "{}", t.chars().count());
        assert!(t.ends_with('\u{2026}'));
        assert!(t.starts_with("refused: zq7canary"));
        assert!(!t.contains('\u{202e}'));
        let short = "refused: nothing was started";
        assert_eq!(lost_text(short), short, "a short reason is unchanged");
    }

    /// A remote folder's start is refused for the remote host, never for
    /// the client's own environment (that check is a local start's only, and is not even asked).
    #[test]
    fn the_windows_environment_refusal_is_for_a_local_start_only() {
        let asked = std::cell::Cell::new(false);
        let windows = || {
            asked.set(true);
            Some(WINDOWS_ENV_TEXT)
        };
        assert_eq!(local_or_remote_refusal(Some(Some(REMOTE_OFFLINE_TEXT.into())), windows).as_deref(), Some(REMOTE_OFFLINE_TEXT)); // the remote reason is an offline host (no "not yet" any more)
        assert!(!asked.get(), "a remote start does not look at the client's environment");
        // a host that can start it: no refusal, and still not the client's environment
        assert_eq!(local_or_remote_refusal(Some(None), || { asked.set(true); Some(WINDOWS_ENV_TEXT) }), None);
        assert!(!asked.get(), "a remote start does not look at the client's environment");
        assert_eq!(local_or_remote_refusal(None, || Some(WINDOWS_ENV_TEXT)).as_deref(), Some(WINDOWS_ENV_TEXT));
        assert_eq!(local_or_remote_refusal(None, || None), None);
    }

    /// The Terminal entry's terminal: the checked path with the chosen one as
    /// `argv[0]`, the user's arguments, no environment of its own, every FERRUM_ name removed,
    /// notifications, the death with Ferrum, OSC 52 refused.
    #[test]
    fn the_shell_starts_by_the_checked_path_without_ferrum_names() {
        let spec = shell::Spec { program: "/bin/sh".into(), args: vec!["-i".into()], name: "sh".into(), wsl_folder: false };
        let c = shell_config(&spec, Some("/usr/bin/dash"), PathBuf::from("/w"), 500);
        assert_eq!((c.shell.as_deref(), c.argv0.as_deref()), (Some("/usr/bin/dash"), Some("/bin/sh")));
        assert_eq!(c.args, ["-i"]);
        assert_eq!(c.cwd, Some(PathBuf::from("/w")));
        assert!(c.env.is_empty(), "no PATH, nothing added: {:?}", c.env);
        let removed: Vec<String> = if cfg!(windows) { Vec::new() } else { vec!["FERRUM_*".into()] };
        assert_eq!(c.env_remove, removed);
        assert!(c.notify && c.die_with_parent);
        assert_eq!(c.osc52, ferrum_term::Osc52Policy::Deny);
        assert_eq!(c.scrollback_lines, 500);
        let same = shell_config(&spec, Some("/bin/sh"), PathBuf::from("/w"), 500);
        assert_eq!((same.shell.as_deref(), same.argv0), (Some("/bin/sh"), None));
        let windows = shell_config(&spec, None, PathBuf::from("/w"), 500);
        assert_eq!((windows.shell.as_deref(), windows.argv0), (Some("/bin/sh"), None));
    }

    /// The Terminal entry's terminal on a host: exactly a terminal in a
    /// chat: the user's program or none, the user's arguments, the folder on the host, no
    /// variable, notifications, OSC 52 refused, no terminal agent field.
    #[test]
    fn the_remote_shell_is_a_chat_terminal_and_nothing_else() {
        let cwd = ferrum_remote::RemotePath::parse("/home/u/p").unwrap();
        let spec = shell::Spec { program: "/bin/zsh".into(), args: vec!["-i".into()], name: "zsh".into(), wsl_folder: false };
        for (s, want) in [(Some(&spec), Some("/bin/zsh")), (None, None)] {
            let c = remote_shell_config(s, vec!["-i".into()], cwd.clone(), 500);
            assert_eq!(c.shell.as_deref(), want);
            assert_eq!(c.args, ["-i"]);
            assert_eq!(c.cwd.as_ref(), Some(&cwd));
            assert!(c.env.is_empty() && c.agent.is_none());
            assert!(c.notify && c.chat);
            assert_eq!(c.osc52, ferrum_term::Osc52Policy::Deny);
            assert_eq!(c.scrollback_lines, 500);
        }
    }

    /// A shell's failed start is a fixed sentence: no path of the error's.
    #[test]
    fn a_failed_shell_start_is_a_fixed_sentence() {
        assert_eq!(shell_spawn_error(&anyhow::anyhow!("No such file or directory (os error 2): /home/zq7canary/sh")), SHELL_START_FAILED_TEXT);
        assert_eq!(shell_spawn_error(&anyhow::anyhow!("die_with_parent: pidfd_open failed")), NO_WATCHER_TEXT);
    }

    /// A start that failed shows a sentence, never the raw text of the watcher's refusal.
    #[test]
    fn a_refused_watcher_is_said_in_a_sentence() {
        let e = anyhow::anyhow!("die_with_parent: pidfd_open failed");
        assert_eq!(spawn_error("Gem CLI (terminal agent)", &e), NO_WATCHER_TEXT);
        let other = spawn_error("Gem CLI (terminal agent)", &anyhow::anyhow!("No such file or directory (os error 2)"));
        assert!(other.starts_with("Ferrum could not start Gem CLI (terminal agent): "), "{other}");
    }
    /// The title names where, as text: a long name is cut at 64 characters with an
    /// ellipsis (never in the middle of a character), control, bidi and zero-width characters
    /// are shown as escapes first. Planted through `where_in` (the host's facts).
    #[test]
    fn the_title_cuts_a_long_name_and_reveals_a_hidden_one() {
        use crate::host::{Authority, RemoteHost};
        let title = |a: Authority| shell_title_at(&shell::where_in(Some(&RemoteHost::new(a, None)), None));
        // 300 characters: 64 and an ellipsis
        assert_eq!(title(Authority::Ssh("a".repeat(300))), format!("{}\u{2026} \u{2014} Terminal", "a".repeat(64)));
        // multi-byte characters are never split
        assert_eq!(title(Authority::Ssh("\u{e9}".repeat(300))), format!("{}\u{2026} \u{2014} Terminal", "\u{e9}".repeat(64)));
        assert_eq!(title(Authority::Ssh("\u{1f600}".repeat(65))), format!("{}\u{2026} \u{2014} Terminal", "\u{1f600}".repeat(64)));
        // exactly 64: not cut
        assert_eq!(title(Authority::Ssh("b".repeat(64))), format!("{} \u{2014} Terminal", "b".repeat(64)));
        // bidi, control and zero-width characters are revealed, not passed on
        let t = title(Authority::Container { name: "web\u{202e}evil\n\u{200b}x\u{7}".into(), user: None });
        assert!(t.ends_with(" \u{2014} Terminal") && t.starts_with("web"), "{t:?}");
        assert!(!t.chars().any(|c| c.is_control() || matches!(c, '\u{202e}' | '\u{200b}')), "{t:?}");
        assert!(t.contains("evil"), "{t:?}");
        // nothing known: the bare name
        assert_eq!(shell_title_at(""), "Terminal");
        assert_eq!(shell_title_at("  "), "Terminal");
        // an escape that straddles the cut is cut whole, never half of it
        for pad in WHERE_MAX - 8..=WHERE_MAX {
            let name = format!("{}\u{200b}\u{200b}", "a".repeat(pad));
            let t = shell_title_at(&name);
            let head = t.strip_suffix(" \u{2014} Terminal").unwrap_or_else(|| panic!("{t}"));
            let head = head.strip_suffix('\u{2026}').unwrap_or_else(|| panic!("{t}"));
            assert_eq!(head.matches("\\u{").count(), head.matches('}').count(), "half an escape: {t}");
        }
    }
    /// The Learn more page of the Terminal entry names the real settings and says nothing
    /// of the removed definitions.
    #[test]
    fn the_learn_more_page_describes_the_terminal_entry() {
        let t = learn_more_shell_text();
        for must in ["terminal.integrated.shell.linux", "terminal.integrated.shellArgs.linux", "PowerShell or Command Prompt", "Review lists", "background jobs", "Vault", "bash when there is none", "zsh when there is none", "can outlive", "distribution"] {
            assert!(t.contains(must), "{must}: {t}");
        }
        let lower = t.to_lowercase();
        for never in ["terminal agent", "terminalagents", "add a terminal"] {
            assert!(!lower.contains(never), "{never}: {t}");
        }
        assert!(ABOUT_TEXT.starts_with("Terminal runs your own shell"));
    }
}

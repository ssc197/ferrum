//! AI agents in the app: the agent service over the headless
//! `ferrum-agent` crate, the Chat view in the Secondary Side Bar, activity / follow /
//! presence, the Review surface, inline chat (Ctrl+I) and the status item.
//!
//! Energy: nothing here exists until the user opens the chat or runs an agent command:
//! no thread, no timer, no wake. Detection runs once on a short-lived thread; a connected
//! idle agent costs nothing (its connection threads block; the UI is woken only by its
//! messages); during a turn the chat repaints at most every [`REPAINT_MS`] and only while
//! it is visible.

pub mod added;
pub mod ask;
pub mod attach;
pub mod attribution;
pub mod chat;
pub mod chat_layout;
pub mod customize;
pub mod follow;
pub mod perf;
pub mod guard;
pub mod handoff;
pub mod history;
pub mod history_tab;
pub mod host;
pub mod hostfs;
pub mod inline;
pub mod menu;
pub mod modes;
pub mod open_file;
pub mod remote;
pub mod review;
pub mod send;
pub mod settings;
mod status;
pub mod subagents;
pub mod termchat;
pub mod update;
pub mod welcome;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use crossbeam_channel::{Receiver, unbounded};
use ferrum_agent::activity::{Kind, Provenance, TurnId};
use ferrum_agent::audit::AuditFlag;
use ferrum_agent::connection::{AgentConnection, ConnectionConfig};
use ferrum_agent::policy::{FsProbe, Policy, PolicyConfig, StdFs};
use ferrum_agent::registry::{self, AgentEntry, Detection, Installed, SignedIn};
use ferrum_agent::runtime::{AgentRuntime, Choice, PermissionPrompt, PromptId, Purpose, RuntimeConfig, RuntimeEvent};
use ferrum_gfx::Cx;
use ferrum_text::oplog::AgentId;
use serde_json::{Value, json};

use crate::commands::Command;
use crate::notify::{Level, ToastAction};
use crate::workbench::{TIMER_USER_BASE, Workbench};

pub use settings::AgentSettings;

/// The chat view's id (VS Code's chat view container id).
pub const VIEW_ID: &str = "workbench.panel.chat";
/// Repaint coalescing timer for the chat (streaming).
pub const TIMER_REPAINT: u64 = TIMER_USER_BASE + 0xA6E0;
/// Background work tick (attribution batches, follow hops, status throttle).
pub const TIMER_WORK: u64 = TIMER_USER_BASE + 0xA6E1;
/// Shortest interval between two chat frames while a turn streams.
pub const REPAINT_MS: u64 = 50;
/// Streamed chat text is laid out only after the keyboard was quiet this long (input wins)...
pub const TYPING_QUIET_MS: u64 = 150;
/// ...or, while typing goes on, at least this often (in a frame of its own, budgeted).
pub const CHAT_MAX_STALE_MS: u64 = 1000;
/// Shortest interval between two changes of the status item's step count.
pub const STATUS_MS: u64 = 1000;
/// Agent messages handled per wake (the rest on the next wake, after pending input).
pub const POLL_BATCH: usize = 150;

/// What is known about an agent's availability.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Avail {
    Unknown,
    Detecting,
    /// Installed and (as its own CLI reports, or without a sign-in check) usable.
    Ready { program: PathBuf, note: Option<String> },
    NotInstalled { hint: String },
    Refused { reason: String },
    NotSignedIn { hint: String },
}

/// One running agent process (one connection; chat and inline sessions on it).
pub struct Conn {
    pub id: String,
    pub name: String,
    pub agent: AgentId,
    /// Taken out while the runtime runs with `&mut Workbench` as its Host.
    pub rt: Option<AgentRuntime>,
    pub ready: bool,
    pub exited: Option<String>,
    /// The chat session shown in the view (newest), and earlier chats of this window.
    pub session: Option<String>,
    pub history: Vec<String>,
    pub creating_session: bool,
    /// Sessions whose remembered effort level waits for the agent's options (Codex lists its
    /// models after the session exists; a remembered model pick is still being applied).
    pub effort_wait: Vec<String>,
    /// A prompt sent before the session existed.
    pub queued: Option<(String, Vec<Value>)>,
    /// A prompt NOT sent because the agent refused the switch to the asking mode: it waits
    /// for the user's choice (a mode picked and confirmed, or Agent: Send Held Message).
    pub held: Option<(String, Vec<Value>)>,
    /// The asking mode the agent refused (why the next prompt is held).
    pub mode_refused: Option<String>,
    /// The mode the user picked while a prompt was held: the prompt is sent once the agent
    /// reports exactly this mode (and only in it); a refusal clears it.
    pub release_held: Option<String>,
    /// The mode the held-message notice named ("send it in mode X"): Send Held Message
    /// sends only while the agent still reports it.
    pub held_mode: Option<String>,
    pub inline_session: Option<String>,
    pub creating_inline: bool,
    /// The newest activity entry already looked at (preloading of announced files). An id,
    /// not an index: whole old turns are evicted from the log.
    pub scanned: u64,
    pub started_ms: u64,
    /// Number of this connection in the window (card identities).
    pub seq: u64,
}

/// Identity of a card: the connection (its number in this window) and the runtime's prompt
/// id (per connection). Two connected agents' prompts never collide.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CardId {
    pub conn: u64,
    pub prompt: PromptId,
}

impl CardId {
    /// The toast key of the card.
    pub fn toast_key(&self) -> String {
        format!("agent.permission.{}.{}", self.conn, self.prompt.0)
    }
}

/// The key of a session's extra rows: connection and session (session ids of two agents
/// can collide).
pub fn extras_key(conn: &str, session: &str) -> String {
    format!("{conn}/{session}")
}

/// A permission request shown as a card (and a toast while the chat is hidden).
#[derive(Clone, Debug)]
pub struct Card {
    pub conn: String,
    pub prompt: PermissionPrompt,
    /// When the card first became visible (the input guard starts then).
    pub shown_at: Option<Duration>,
    pub answer: Option<String>,
    /// An answer the user gave, as the card's one line says it ("You allowed it"); None:
    /// the card says `answer` (an ending no one chose).
    pub said: Option<String>,
    /// A request card's ending mark, from the outcome (never from the label's words): the check,
    /// the warning of a write that may have been applied, or (None) the cross of one not sent
    /// (B).
    pub answer_end: Option<crate::vault::hub::End>,
    /// A connection card of a protected write: what the user typed into its field (Allow Once
    /// is answered only when it equals the environment's name exactly).
    pub typed: String,
    /// Index into the transcript when it arrived (rendering position).
    pub at_item: usize,
    pub session: String,
    /// Everything shown (the card says what it hides until expanded).
    pub expanded: bool,
    /// A question card: what is selected so far (empty for a permission card).
    pub q: ask::QState,
}

/// An extra transcript row the runtime does not keep (stop reasons, errors, notices).
#[derive(Clone, Debug, PartialEq)]
pub enum Extra {
    Stop { turn: TurnId, reason: String, ok: bool },
    Error(String),
    Notice(String),
    /// A notice with a link that runs one of Ferrum's own commands at the user's click (the
    /// Vault's notice rows: never a command named by an agent).
    Link { text: String, label: &'static str, command: &'static str },
    /// A Vault call's record that no tool row took (the call had no `tool_use`, no row of the
    /// chat has its id, or that id holds a record already): a row of its own, Ferrum's.
    /// Shared, so a paint copies no record.
    VaultCall(std::sync::Arc<crate::vault::hub::Record>),
    /// A key an agent proposed: an id into `vault::propose`'s rows, which
    /// live in memory only (never in the chat's history or an export).
    KeyProposal(u64),
    Card(CardId),
    /// The card a Ferrum slash command shows (`/usage`, `/status`:).
    Command(Box<ferrum_agent::slash::Card>),
}

/// Context-audit results and flags per finished turn.
#[derive(Clone, Debug, Default)]
pub struct TurnAudit {
    pub flags: Vec<AuditFlag>,
    /// Editor-side flags (conflicts with unsaved changes, external changes).
    pub notes: Vec<String>,
}

pub struct AgentService {
    pub installed: bool,
    pub settings: AgentSettings,
    pub entries: Vec<AgentEntry>,
    pub avail: BTreeMap<String, Avail>,
    detect_rx: Option<Receiver<Vec<Detected>>>,
    pub detect_runs: u64,
    pub conns: BTreeMap<String, Conn>,
    /// The agent picked in the chat.
    pub selected: String,
    pub cards: BTreeMap<CardId, Card>,
    pub extras: BTreeMap<String, Vec<(usize, Extra)>>,
    pub audits: BTreeMap<(String, TurnId), TurnAudit>,
    pub attribution: attribution::Tracker,
    pub terms: host::Terminals,
    /// The terminal agents of the user settings and their chats (`termchat`).
    pub term: termchat::TermChats,
    /// The Add a terminal agent form, while it is open in the chat's body.
    pub add_form: Option<termchat::form::Form>,
    /// The custom agents skipped for their name were told in this window.
    pub skipped_told: bool,
    /// Their lines (the About page's section repeats them).
    pub skipped_lines: Vec<String>,
    /// Documents the agent service keeps open without a tab (files an agent announced it
    /// will write: their history must exist before the write lands).
    pub kept: BTreeSet<crate::docs::DocId>,
    /// The agents' `open_file` calls and the connections told its server.
    pub open_file: open_file::OpenFiles,
    pub follow: follow::Follow,
    pub review: review::ReviewState,
    pub inline: inline::InlineState,
    pub decor: Rc<RefCell<follow::Decor>>,
    pub decor_dirty: bool,
    /// Something the chat shows changed (repaint when visible, coalesced).
    pub chat_dirty: bool,
    /// Requests that need the user and arrived while the chat was hidden (a card: its
    /// id; a routine waiting for approval: `None`), keyed by the toast key. The title
    /// bar's Chat button shows how many are still pending; showing the chat clears them.
    pub attention: BTreeMap<String, Option<CardId>>,
    /// Paints of the chat view (tests: none while it is hidden).
    pub chat_paints: u64,
    /// Debug builds: wakes that ended with a runtime's events not handled, which would wait
    /// for an unrelated wake ([`count_left_events`]).
    pub events_left: u64,
    /// Stops asked of subagents (pending, refused).
    pub subagent_stops: subagents::Stops,
    /// `Workbench::frame_count` of the last paint of the chat view (an anchored dropdown
    /// closes when its chat is not on screen).
    pub chat_frame: u64,
    last_chat_frame_ms: u64,
    repaint_armed: bool,
    /// The next paint may lay out new chat text (its throttled frame is due and no key was
    /// typed: see [`chat_frame_due`]). Every other paint shows the chat's last layout.
    pub chat_layout_due: bool,
    /// When the last key was painted (ms): the chat's streaming layout waits for a pause.
    pub last_key_ms: u64,
    /// The step of the dot before "Working…" ([`subagents::arm_pulse`]).
    pub pulse: u8,
    /// Bytes of chat text not laid out yet (the visible session), and the catch-up time
    /// after the last turn ended (ms; measurements).
    pub chat_behind: usize,
    pub turn_ended_ms: Option<u64>,
    pub chat_catch_up_ms: Option<u64>,
    pub want_work_timer: bool,
    /// Catch-up: when the user stopped looking (window unfocused / chat hidden) while an
    /// agent worked; the banner shows what happened since.
    pub away_since: Option<u64>,
    pub catchup: Option<(u64, ferrum_agent::catchup::Catchup)>,
    pub status_shown: (String, u64),
    pub chat_frames: u64,
    pub chat_skipped: u64,
    /// The chat view requested focus of a card (from the toast / command).
    pub focus_card: Option<CardId>,
    pub focus_input: bool,
    pub last_error: Option<String>,
    pub turns_started: u64,
    /// The chat view's state mirrored at paint (dump-state).
    pub view_state: Value,
    /// A new chat (or a handoff's new chat) with two or more agents available: the inline
    /// "Start a chat with..." choice.
    pub choice: Option<ChoicePurpose>,
    /// The agent last chosen there: preselected the next time.
    pub last_choice: Option<String>,
    /// The project-configuration gate before the first start in a folder.
    pub project: guard::ProjectGate,
    /// Folder snapshots around chat turns (what changed, attributed or not).
    pub scans: guard::TurnScans,
    /// Per connection: the project-configuration gate its bridge checks before every
    /// process it starts itself.
    pub gates: BTreeMap<String, std::sync::Arc<ferrum_agent::project_config::SpawnGate>>,
    /// The search for nested instruction files of this machine's folder, done once and
    /// reused by every project-configuration check (`project_config::WalkCache`).
    pub walks: std::sync::Arc<ferrum_agent::project_config::WalkCache>,
    /// `agent.test.refuseStarts` before the gate exists: given to the next gate created.
    pub test_refuse_starts: u32,
    pub next_conn_seq: u64,
    /// Most connection messages one wake handled (tests: bounded by [`POLL_BATCH`]).
    pub wake_events_max: usize,
    /// Files Ferrum's own save pipeline wrote (path, the file's stamp right after the write,
    /// when, how): a turn's Review attributes such a change with certainty when the file
    /// still has exactly that stamp.
    pub saves: std::collections::VecDeque<SavedByFerrum>,
    /// Remote saves whose stamp the server has not reported yet: (path, when, how).
    pub saves_pending: Vec<(PathBuf, u64, &'static str)>,
    /// The message on its way to the agent and its phase (see `send.rs`).
    pub send: send::Outbox,
    /// The first-run flow (see `welcome.rs`).
    pub welcome: welcome::Welcome,
    /// Installed agents this window cannot start, with the reason (an installed `claude`
    /// that lacks the launch limits): found by the detection thread, shown by the welcome.
    pub unsupported: BTreeMap<String, String>,
    /// Commands Ferrum started in a terminal tab that exited: (tag, exit code).
    pub task_exits: Vec<(String, Option<i32>)>,
    /// Agent Mode's `@` search over the Review snapshot (`chat::at_files`).
    pub at: chat::at_files::AtSearch,
    /// "Learn more" pages opened (tests, diagnostics).
    pub learn_more_opened: u64,
    /// The agent host of a window on a remote host (a WSL distribution): everything that
    /// touches the agent's files and processes goes through it (`remote.rs`). `None` in a
    /// local window, and while the remote folder is not connected / trusted / supported.
    pub remote: Option<std::sync::Arc<remote::RemoteAgents>>,
    /// Folder default modes waiting for the remote host's identity of the folder (agent,
    /// mode): stored once the server reported it (`modes::set_folder_mode`).
    pub pending_folder_modes: Vec<(String, Option<String>)>,
    /// Why the remote host's agent service failed, when it did (shown in the chat).
    pub remote_error: Option<String>,
    /// The Agent Customizations view (`customize`).
    pub custom: customize::Custom,
    /// Context handoff (`handoff.rs`).
    pub handoff: handoff::Handoff,
    /// The chat's mode before a handoff's notes request switched it (the Facts state it).
    pub handoff_prev_mode: Option<String>,
    /// The agent refused the handoff's read-only mode: (conn, session), handled on the wake.
    pub handoff_failed_mode: Option<(String, String)>,
    /// Chat history: past chats of the folder, the one reopened, Ferrum's index (`history`).
    pub history: history::History,
    /// Ferrum's slash commands waiting for their bridge's answer (`customize::slash`).
    pub slash: customize::slash::Requests,
    /// A chat without a project: its scratch folder (`agent_mode::scratch`).
    pub scratch: crate::agent_mode::scratch::ScratchChat,
}

/// One agent's detection result: (id, what was found, why it cannot be started here).
type Detected = (String, Detection, Option<String>);

/// Why agents cannot run in this window at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unavailable {
    /// `ferrum.agent.enabled` is false.
    Off,
    NoFolder,
    /// A window on a remote host that is not connected (yet, or any more).
    RemoteOffline,
    /// The connected Ferrum server has no agent service (an older build).
    RemoteTooOld,
    /// The server's agent service failed (the reason is in `AgentService::remote_error`).
    RemoteFailed,
    /// Restricted Mode: the folder is not trusted.
    Restricted,
    /// A chat without a project, and this run has no scratch folder
    /// (`agent_mode::scratch::NOT_CONFIGURED`).
    NoScratch,
}

impl Unavailable {
    pub fn name(&self) -> &'static str {
        match self {
            Unavailable::Off => "off",
            Unavailable::NoFolder => "noFolder",
            Unavailable::RemoteOffline => "remoteOffline",
            Unavailable::RemoteTooOld => "remoteTooOld",
            Unavailable::RemoteFailed => "remoteFailed",
            Unavailable::Restricted => "restricted",
            Unavailable::NoScratch => "noScratch",
        }
    }

    /// A short title and the explanation.
    pub fn text(&self) -> (&'static str, &'static str) {
        match self {
            Unavailable::Off => ("Agents are turned off", crate::features::Feature::Agents.off_text()),
            Unavailable::NoFolder => (
                "Open a folder to chat with an agent",
                "Open a folder to work with an agent. The agent starts in that folder, but it reads, writes and runs commands with your user's permissions anywhere your account can reach.",
            ),
            Unavailable::RemoteOffline => (
                "Agents need the connection to the remote host",
                "This folder is on a remote host that is not connected. Agents run there, with that host's files and sign-in: reconnect to use them.",
            ),
            Unavailable::RemoteTooOld => (
                "The Ferrum server on the remote host is too old for agents",
                "Agents run on the remote host, started by the Ferrum server there, and the server that answered does not offer the agent service (it is an older build). Reconnect to install the server that belongs to this Ferrum.",
            ),
            Unavailable::RemoteFailed => (
                "The agent service of the remote host failed",
                "Agents run on the remote host, started by the Ferrum server there, and its agent service is not answering. Reconnect to start it again.",
            ),
            Unavailable::Restricted => (
                "Agents need a trusted folder",
                "Agents need a trusted folder. This one is in Restricted Mode. An agent reads, changes and runs code in its folder, so trust it only if you trust its authors.",
            ),
            Unavailable::NoScratch => ("No scratch folder", "No scratch folder is configured for this run. Open a folder to work with an agent."),
        }
    }
}

/// One write of Ferrum's save pipeline.
#[derive(Clone, Debug)]
pub struct SavedByFerrum {
    pub path: PathBuf,
    pub stamp: ferrum_agent::manifest::Stamp,
    pub ms: u64,
    pub how: &'static str,
}

impl Default for AgentService {
    fn default() -> Self {
        AgentService {
            installed: false,
            settings: AgentSettings::default(),
            entries: Vec::new(),
            avail: BTreeMap::new(),
            detect_rx: None,
            detect_runs: 0,
            conns: BTreeMap::new(),
            selected: String::new(),
            cards: BTreeMap::new(),
            extras: BTreeMap::new(),
            audits: BTreeMap::new(),
            attribution: Default::default(),
            terms: Default::default(),
            term: Default::default(),
            add_form: None,
            skipped_told: false,
            skipped_lines: Vec::new(),
            kept: BTreeSet::new(),
            open_file: Default::default(),
            follow: Default::default(),
            review: Default::default(),
            inline: Default::default(),
            decor: Rc::new(RefCell::new(follow::Decor::default())),
            decor_dirty: false,
            chat_dirty: false,
            attention: BTreeMap::new(),
            chat_paints: 0,
            events_left: 0,
            subagent_stops: Default::default(),
            chat_frame: 0,
            last_chat_frame_ms: 0,
            repaint_armed: false,
            chat_layout_due: false,
            last_key_ms: 0,
            pulse: 0,
            chat_behind: 0,
            turn_ended_ms: None,
            chat_catch_up_ms: None,
            want_work_timer: false,
            away_since: None,
            catchup: None,
            status_shown: (String::new(), 0),
            chat_frames: 0,
            chat_skipped: 0,
            focus_card: None,
            focus_input: false,
            last_error: None,
            turns_started: 0,
            view_state: Value::Null,
            choice: None,
            last_choice: None,
            project: Default::default(),
            scans: Default::default(),
            gates: BTreeMap::new(),
            walks: ferrum_agent::project_config::WalkCache::new(),
            test_refuse_starts: 0,
            next_conn_seq: 1,
            wake_events_max: 0,
            saves: std::collections::VecDeque::new(),
            saves_pending: Vec::new(),
            send: Default::default(),
            welcome: Default::default(),
            unsupported: BTreeMap::new(),
            task_exits: Vec::new(),
            at: Default::default(),
            learn_more_opened: 0,
            remote: None,
            pending_folder_modes: Vec::new(),
            remote_error: None,
            custom: Default::default(),
            handoff: Default::default(),
            handoff_prev_mode: None,
            handoff_failed_mode: None,
            history: Default::default(),
            slash: Default::default(),
            scratch: Default::default(),
        }
    }
}

impl AgentService {
    pub fn entry(&self, id: &str) -> Option<&AgentEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    pub fn conn(&self, id: &str) -> Option<&Conn> {
        self.conns.get(id)
    }

    pub fn rt(&self, id: &str) -> Option<&AgentRuntime> {
        self.conns.get(id).and_then(|c| c.rt.as_ref())
    }

    /// The selected agent's runtime and chat session.
    pub fn current(&self) -> Option<(&Conn, &AgentRuntime, &str)> {
        let c = self.conns.get(&self.selected)?;
        let rt = c.rt.as_ref()?;
        Some((c, rt, c.session.as_deref()?))
    }

    pub fn any_running(&self) -> bool {
        self.conns.values().any(|c| c.rt.as_ref().is_some_and(|rt| rt.running_turn().is_some_and(|t| is_chat_turn(rt, t.id))))
    }

    /// The agent's name as Ferrum prints it. A built-in's is its own; any other (a configured
    /// custom agent's, or the bare id of one with no entry, e.g. a removed agent's from the chat
    /// index: untrusted) is revealed and, when it reads as a built-in's (`mark::reads_as_builtin`),
    /// followed by " (custom)". A built-in's own id is never called custom.
    pub fn display_name(&self, id: &str) -> String {
        let name = match self.entry(id) {
            Some(e) if e.builtin => return e.display_name.clone(),
            Some(e) => ferrum_agent::policy::reveal(&e.display_name),
            None if id == ferrum_agent::history::CLAUDE || id == ferrum_agent::history::CODEX => return id.to_string(),
            None => ferrum_agent::policy::reveal(id),
        };
        if crate::mark::reads_as_builtin(&name) { format!("{name} (custom)") } else { name }
    }
}

/// Turns of chat sessions (inline-edit turns are not "agent activity").
pub fn is_chat_turn(rt: &AgentRuntime, t: TurnId) -> bool {
    rt.turn(t).and_then(|t| rt.session(&t.session)).is_some_and(|s| s.purpose != Some(Purpose::InlineEdit))
}

/// Register commands, keybindings, the chat view and the editor decorations. Cheap: no
/// thread, no timer; the registry is read from the user settings.
pub fn install(wb: &mut Workbench) {
    wb.agent.installed = true;
    reload_settings(wb);
    wb.register_aux_view(Box::new(chat::ChatView::new()));
    wb.register_aux_view(Box::new(review::ReviewView::new()));
    wb.file_decorations.insert(0, Box::new(follow::AgentFileDecorations::new(wb.agent.decor.clone())));
    wb.add_extension(Box::new(follow::AgentDecorations::new(wb.agent.decor.clone())));
    register_commands(wb);
    handoff::register(wb);
    history::register(wb);
    customize::install(wb);
    crate::agent_mode::scratch::register_commands(wb);
}

/// The custom agents skipped for their name, one line each (the notice and the About page).
pub(crate) fn skipped_custom_lines(skipped: &[(String, String)]) -> Vec<String> {
    skipped
        .iter()
        .filter_map(|(id, why)| {
            // "a built-in agent's name" only for a built-in's name or a look-alike of one
            let what = match why.as_str() {
                registry::CUSTOM_RESERVED_REASON => "a built-in agent's name",
                registry::CUSTOM_RESERVED_OTHER_REASON => "a reserved name",
                _ => return None,
            };
            Some(format!("A custom agent in your settings was skipped: \u{201c}{}\u{201d} uses {what}.", ferrum_agent::terminal_agent::quoted_notice(id)))
        })
        .collect()
}

/// Tell the user once per window about the custom agents skipped for their name, with
/// Show (the user settings at `ferrum.agent.customAgents`).
fn tell_skipped_custom(wb: &mut Workbench, skipped: &[(String, String)]) {
    let lines = skipped_custom_lines(skipped);
    wb.agent.skipped_lines = lines.clone();
    if wb.agent.skipped_told || lines.is_empty() {
        return;
    }
    wb.agent.skipped_told = true;
    let show = crate::notify::ToastAction::new("Show", "workbench.action.chat.manageCustomAgents", Value::Null);
    wb.toasts.push_keyed("agent.customAgents.skipped", Level::Info, &lines.join("\n"), vec![show], false);
}

/// User settings changed (or first read): registry, selection.
pub fn reload_settings(wb: &mut Workbench) {
    let s = AgentSettings::from_user(&wb.settings);
    let builtin = registry::with_claude_transport(registry::with_codex_transport(registry::builtin(), s.codex_transport.as_deref()), s.claude_transport.as_deref());
    let (entries, skipped) = registry::with_user_agents_noted(builtin, &s.nested());
    if wb.agent.selected.is_empty() || !entries.iter().any(|e| e.id == wb.agent.selected) {
        wb.agent.selected = if entries.iter().any(|e| e.id == s.default_agent) { s.default_agent.clone() } else { entries.first().map(|e| e.id.clone()).unwrap_or_default() };
    }
    if wb.agent.entries != entries {
        wb.agent.avail.clear();
    }
    wb.agent.entries = entries;
    if wb.agent.follow.mode_from_settings.is_none() {
        wb.agent.follow.set_default(s.follow);
    }
    // the agent marks: Claude Code's and Codex's logos, or Ferrum's drawn marks
    crate::mark::set_vendor_logos(s.vendor_logos);
    let open_file_changed = wb.agent.settings.open_file_tool != s.open_file_tool;
    wb.agent.settings = s;
    // the agents' `open_file` turned on or off: what each Claude Code process is told
    if open_file_changed {
        open_file::refresh(wb);
    }
    // the registry gives the ids as the settings hold them; the list keeps
    // them revealed, the notice quotes them
    wb.agent.term.skipped_custom = skipped.iter().map(|(id, why)| (ferrum_agent::policy::reveal(id), why.clone())).collect();
    tell_skipped_custom(wb, &skipped);
    // every reload of the settings (the file's change event among them): the terminal agents
    // from the user layer, after the other agents' names they must not take
    termchat::reload(wb, true);
    added::migrate_once(wb);
    // Claude Code's safe launch turned off closes the local address: its waiting local calls end
    // now
    crate::vault::hub::local_doors_check(wb);
}

// ---------------------------------------------------------------- availability

/// Why agents cannot run in this window at all (no folder, Restricted Mode, WSL, off).
pub fn unavailable(wb: &Workbench) -> Option<Unavailable> {
    // The feature switch comes first: with Agents off nothing below is asked, and every caller
    // that starts a probe, a connection or a remote agent host asks this.
    if !wb.features.on(crate::features::Feature::Agents) || !wb.agent.settings.enabled {
        return Some(Unavailable::Off);
    }
    let Some(ws) = wb.workspace.as_ref() else {
        // a chat without a project: its scratch folder comes with the first message
        if wb.agent.scratch.pending {
            return crate::agent_mode::scratch::root().err().map(|_| Unavailable::NoScratch);
        }
        return Some(Unavailable::NoFolder);
    };
    if ws.root.is_remote() {
        // The agent runs INSIDE the remote host (started and supervised by the Ferrum
        // server there): it needs the connection and a server that hosts agents.
        let Some(conn) = wb.host.conn() else { return Some(Unavailable::RemoteOffline) };
        // protocol 6: the server enforces its own rules on agent spawns
        if !conn.server_has(ferrum_remote::version::CAP_AGENTS) || !conn.server_has(ferrum_remote::version::CAP_AGENT_GUARD) {
            return Some(Unavailable::RemoteTooOld);
        }
        if wb.agent.remote_error.is_some() || wb.agent.remote.as_ref().is_some_and(|r| r.host.dead().is_some()) {
            return Some(Unavailable::RemoteFailed);
        }
    }
    // a scratch folder: agents run (and nothing else that runs a folder's content does)
    if !wb.agents_trusted() {
        return Some(Unavailable::Restricted);
    }
    None
}

/// The agent settings that apply in the open folder: the user's, except that in a scratch
/// folder Claude Code always gets Ferrum's safe launch (`ferrum.agent.claude.projectSettings`
/// is not honoured there: nothing in a scratch folder is the user's configuration).
pub fn settings_here(wb: &Workbench) -> std::borrow::Cow<'_, AgentSettings> {
    if wb.workspace.is_some() && wb.trust.scratch && wb.agent.settings.claude_project_settings {
        let mut s = wb.agent.settings.clone();
        s.claude_project_settings = false;
        return std::borrow::Cow::Owned(s);
    }
    std::borrow::Cow::Borrowed(&wb.agent.settings)
}

/// [`unavailable`] as the sentence shown to the user (with the host's name and, when the
/// remote agent service failed, the reason it gave).
pub fn unavailable_reason(wb: &Workbench) -> Option<String> {
    let u = unavailable(wb)?;
    let text = u.text().1.to_string();
    Some(match u {
        Unavailable::RemoteOffline | Unavailable::RemoteTooOld => format!("{text} ({})", wb.host.label()),
        Unavailable::RemoteFailed => {
            let why = wb.agent.remote_error.clone().or_else(|| wb.agent.remote.as_ref().and_then(|r| r.host.dead())).unwrap_or_default();
            format!("{text} ({}: {why})", wb.host.label())
        }
        _ => text,
    })
}

/// Where the window's agents run, for the user: `Some("WSL: Ubuntu")` in a remote window.
pub fn host_label(wb: &Workbench) -> Option<String> {
    hostfs::folder_is_remote(wb).then(|| wb.host.label())
}

/// The agent host of a remote window: opened on first use (nothing exists before the chat
/// or an agent command is used), for the current connection, folder and trust; dropped
/// (its channel closes, the server kills what it started) when any of them changes.
pub fn ensure_remote(wb: &mut Workbench) -> Option<std::sync::Arc<remote::RemoteAgents>> {
    let generation = wb.host.generation();
    let root = wb.workspace.as_ref().and_then(|w| w.root.as_remote().cloned());
    let usable = root.is_some() && unavailable(wb).is_none();
    if let Some(r) = &wb.agent.remote
        && (!usable || r.generation != generation || Some(&r.root_remote) != root.as_ref())
    {
        wb.agent.remote = None;
    }
    if !usable {
        return None;
    }
    if wb.agent.remote.is_none() {
        let conn = wb.host.conn()?.clone();
        let home = wb.host.remote().and_then(|r| r.env.as_ref()).map(|e| remote::from_remote(&e.home));
        let host = ferrum_remote::RemoteAgentHost::open(&conn, root.as_ref()?, true);
        wb.agent.remote = Some(remote::RemoteAgents::new(host, generation, wb.host.label(), home, wb.waker.clone()));
    }
    wb.agent.remote.clone()
}

/// The program host of the window: this machine, or the remote host.
fn program_host(wb: &mut Workbench) -> Option<std::sync::Arc<dyn ferrum_agent::hostops::ProgramHost>> {
    if hostfs::folder_is_remote(wb) {
        return ensure_remote(wb).map(|r| r as std::sync::Arc<dyn ferrum_agent::hostops::ProgramHost>);
    }
    Some(std::sync::Arc::new(ferrum_agent::hostops::LocalPrograms))
}

/// The probe runner for the `claude` at `program` on the window's agent host (cached
/// results only when used on the UI thread: `limits_probe_cached_on`).
pub(crate) fn probe_runner(wb: &Workbench) -> std::sync::Arc<dyn registry::ProbeRunner + Send + Sync> {
    match hostfs::remote(wb) {
        Some(r) if hostfs::folder_is_remote(wb) => r.clone(),
        _ => std::sync::Arc::new(registry::StdRunner),
    }
}

/// Start detection (once; `force` re-runs it). Runs on a short-lived thread. Never in a
/// window where agents are unavailable (Restricted Mode, no folder, WSL, turned off): a
/// probe runs the agent's CLI, which reads configuration. Probes run with a neutral
/// working directory and a PATH without relative entries (`registry::StdRunner`).
pub fn ensure_detect(wb: &mut Workbench, force: bool) {
    // the terminal agents' programs (nothing is run for them: resolved only; once per list, host and folder)
    if force {
        termchat::forget_resolution(wb);
    }
    termchat::ensure_resolved(wb);
    if wb.agent.detect_rx.is_some() || (!force && !wb.agent.avail.is_empty()) || unavailable_reason(wb).is_some() {
        return;
    }
    // Programs are resolved and probed on the AGENT's host (in a WSL window: by the server
    // inside the distribution, with its login PATH and its own program policy).
    let Some(host) = program_host(wb) else { return };
    let roots: Vec<PathBuf> = hostfs::root_display(wb).into_iter().collect();
    let entries = wb.agent.entries.clone();
    for e in &entries {
        wb.agent.avail.insert(e.id.clone(), Avail::Detecting);
    }
    // The Claude bridge refuses an installed `claude` that lacks the launch limits: found
    // here too (its `--help`, in the user's home, on this thread) so the welcome can say so.
    let claude_limits: BTreeMap<String, registry::LaunchLimits> = entries
        .iter()
        .filter(|e| matches!(e.kind, registry::AgentKind::Native { bridge: ferrum_agent::bridge::BridgeKind::Claude, .. }))
        .map(|e| (e.id.clone(), settings_here(wb).claude_options(&e.id).limits))
        .collect();
    let (tx, rx) = unbounded();
    let waker = wb.waker.clone();
    wb.agent.detect_rx = Some(rx);
    wb.agent.detect_runs += 1;
    let spawned = std::thread::Builder::new().name("ferrum-agent-detect".into()).spawn(move || {
        let out: Vec<Detected> = entries
            .iter()
            .map(|e| {
                let (d, _) = registry::detect_on(e, &roots, &*host);
                let unsupported = match (&d.installed, claude_limits.get(&e.id)) {
                    (Installed::Yes { program }, Some(limits)) => ferrum_agent::bridge::claude::limits_probe_blocking_on(program, limits, &*host).err(),
                    _ => None,
                };
                (e.id.clone(), d, unsupported)
            })
            .collect();
        let _ = tx.send(out);
        waker();
    });
    if spawned.is_err() {
        wb.agent.detect_rx = None;
    }
}

fn avail_of(d: Detection) -> Avail {
    match (d.installed, d.signed_in) {
        (Installed::No { hint }, _) => Avail::NotInstalled { hint },
        (Installed::Refused { reason }, _) => Avail::Refused { reason },
        (Installed::Yes { .. }, SignedIn::No { hint }) => Avail::NotSignedIn { hint },
        (Installed::Yes { program }, SignedIn::Yes) => Avail::Ready { program, note: None },
        (Installed::Yes { program }, SignedIn::Unknown { why }) => Avail::Ready { program, note: Some(why) },
    }
}

// ---------------------------------------------------------------- connections

/// The folder agents work in, as a path of the folder's host (see `hostfs::root`).
pub(crate) fn root(wb: &Workbench) -> Option<PathBuf> {
    hostfs::root(wb)
}

/// [`policy_config`] for the chat's attachment rules (`attach`).
pub(crate) fn policy_config_for(wb: &Workbench, root: &Path) -> PolicyConfig {
    policy_config(wb, root)
}

fn policy_config(wb: &Workbench, root: &Path) -> PolicyConfig {
    let (editor_dirs, home) = hostfs::policy_places(wb);
    let mut cfg = PolicyConfig {
        trusted: wb.agents_trusted(),
        roots: vec![root.to_path_buf()],
        editor_dirs,
        home,
        // the rules of the host the paths belong to, never this machine's for a remote folder
        rules: hostfs::rules(wb),
        ..Default::default()
    };
    wb.agent.settings.apply_policy(&mut cfg);
    cfg
}

/// Start the agent process for `id` (if not running). Errors are user-facing text.
pub fn start(wb: &mut Workbench, id: &str) -> Result<(), String> {
    if let Some(why) = unavailable_reason(wb) {
        return Err(why);
    }
    if wb.agent.conns.get(id).is_some_and(|c| c.exited.is_none()) {
        return Ok(());
    }
    let entry = wb.agent.entry(id).cloned().ok_or_else(|| format!("unknown agent `{id}`"))?;
    let program = match wb.agent.avail.get(id) {
        Some(Avail::Ready { program, .. }) => program.clone(),
        Some(Avail::NotInstalled { hint }) => return Err(format!("{} is not installed. {hint}", entry.display_name)),
        Some(Avail::NotSignedIn { hint }) => return Err(format!("{} is not signed in. {hint}", entry.display_name)),
        Some(Avail::Refused { reason }) => return Err(format!("{}: {reason}", entry.display_name)),
        _ => {
            ensure_detect(wb, false);
            return Err(format!("Checking whether {} is installed…", entry.display_name));
        }
    };
    let root = root(wb).ok_or("no folder")?;
    // The folder's own agent configuration is checked (a fresh scan) and shown (and must
    // be accepted) before EVERY start of a process: first start, restart after an exit.
    let key = guard::project_gate(wb, id)?;
    let gate = guard::spawn_gate(wb, id);
    if let Some(g) = &gate {
        // the first process of this connection is the one just decided for
        g.accept(key, true);
        g.force_refusals.store(std::mem::take(&mut wb.agent.test_refuse_starts), std::sync::atomic::Ordering::SeqCst);
        wb.agent.gates.insert(id.to_string(), g.clone());
    }
    // Where the process runs: this machine, or (a WSL window) inside the distribution,
    // started and supervised by the Ferrum server there. The bridge, the ACP client and
    // the UI stay here either way.
    let remote = if hostfs::folder_is_remote(wb) { Some(ensure_remote(wb).ok_or("the remote host is not connected")?) } else { None };
    let mut host_seams = ferrum_agent::bridge::HostSeams { rules: hostfs::rules(wb), ..Default::default() };
    let mut connection_cfg = ConnectionConfig::default();
    // The Vault: the servers Ferrum hosts for this connection (Claude Code's native bridge only)
    let mut hub: Option<(ferrum_agent::bridge::claude::hub::HubCell, Vec<ferrum_agent::bridge::claude::hub::HubServer>)> = None;
    // the editor tools' server given with it (`open_file`)
    let mut editor: Option<ferrum_agent::bridge::claude::hub::HubServer> = None;
    let mut spec = match &remote {
        Some(r) => {
            let program_name = match &entry.kind {
                registry::AgentKind::Native { program, .. } => program.clone(),
                registry::AgentKind::Acp => entry.programs.first().cloned().unwrap_or_default(),
            };
            // the server resolves the program itself at every spawn; the client names it
            let pref = registry::program_ref(&program_name, false);
            let spawner: std::sync::Arc<dyn ferrum_agent::hostops::Spawner> = std::sync::Arc::new(remote::RemoteSpawner {
                agents: r.clone(),
                program: pref,
                expect: Some(program.clone()),
                env_programs: entry.env_programs.iter().map(|ep| (ep.var.clone(), registry::program_ref(&ep.program, false))).collect(),
            });
            host_seams.spawner = Some(spawner);
            host_seams.runner = Some(r.clone());
            // path facts for the policy are fetched on the reader thread, before a message
            // reaches the UI (the UI thread never waits on the link)
            connection_cfg.inspect = Some(r.inspector());
            registry::spawn_spec_remote(&entry, program, &root, &r.label)
        }
        None => {
            let mut spec = registry::spawn_spec(&entry, program, &root, std::slice::from_ref(&root), &registry::resolve_program)
                .map_err(|e| format!("{} could not be started: {e}", entry.display_name))?;
            // Linux: through the reaper (this binary), so every descendant dies with the agent and
            // the agent with Ferrum, also after a crash (`ferrum_agent::transport`).
            spec.reaper = std::env::current_exe().ok().filter(|_| cfg!(target_os = "linux"));
            spec
        }
    };
    // The local Vault address of Codex: its ONE process
    // serves every chat of the connection, so the address is the connection's, in this spawn's
    // environment (never on `session/new`), under the local door's rules
    // (`vault::hub::codex_door_refusal`; not in a remote window). Only the built-in Codex through
    // Ferrum's bridge: never another agent.
    let codex_door = remote.is_none() && matches!(&entry.kind, registry::AgentKind::Native { bridge: ferrum_agent::bridge::BridgeKind::Codex, .. });
    let codex_address = if codex_door { crate::vault::endpoint::conn_address(wb, id) } else { None };
    let codex_local = codex_address.is_some();
    if let Some(url) = codex_address {
        spec.env.set.push((crate::vault::endpoint::VARIABLE.into(), url.into()));
    }
    let transport = match &entry.kind {
        // Claude Code and Codex through a bridge built into Ferrum: the user's own CLI speaks
        // its native protocol, the bridge presents it as an ACP agent.
        registry::AgentKind::Native { bridge, .. } => {
            // Old text for card diffs is read through Ferrum's own policy (never a
            // sensitive file, never outside the folder, regular files, bounded).
            let view: std::sync::Arc<dyn ferrum_agent::bridge::paths::FileView> = match &remote {
                Some(r) => std::sync::Arc::new(remote::RemoteView { agents: r.clone(), cfg: policy_config(wb, &root) }),
                None => std::sync::Arc::new(PolicyFileView { cfg: policy_config(wb, &root) }),
            };
            // The bridge checks the project-configuration gate right before EVERY process
            // it starts itself (Claude Code: one per session, resumes).
            let mut opts = ferrum_agent::bridge::BridgeOptions { client_version: env!("CARGO_PKG_VERSION").into(), claude: settings_here(wb).claude_options(id), file_view: Some(view), gate: gate.clone(), host: host_seams.clone() };
            // "Load this project's skills, commands and subagents" (per folder): the project
            // setting source too (MCP strict and hooks off stay)
            opts.claude.limits.project_source = opts.claude.limits.user_settings_only && customize::launch_ctx(wb).loads_project_skills();
            // the MCP servers of each `claude`: the user's own and the project servers they
            // turned on, computed from a fresh scan right before it starts (`customize`)
            if matches!(bridge, ferrum_agent::bridge::BridgeKind::Claude) {
                opts.claude.mcp.set_source(customize::mcp_source(wb));
                opts.claude.settings.set_source(customize::settings_source(wb));
                opts.claude.instructions.set_source(customize::instructions_source(wb));
                // the `ferrum` server, only when the hub may be attached now (checked again
                // at every call)
                let servers = crate::vault::hub::servers_for(wb);
                // and after it the editor tools' server, on its own condition (`open_file`)
                editor = open_file::server_for(wb);
                opts.claude.hub.set(servers.iter().cloned().chain(editor.clone()).collect());
                hub = Some((opts.claude.hub.clone(), servers));
            }
            ferrum_agent::bridge::spawn_native(*bridge, &spec, &opts, connection_cfg.max_message_bytes)
        }
        registry::AgentKind::Acp => {
            // local: the app's gate decided this start; remote: the server checks it again
            // in the same step as the spawn
            let spawner = ferrum_agent::hostops::spawner_or_local(host_seams.spawner.as_ref());
            spawner.spawn(&spec, gate.as_deref().filter(|_| remote.is_some()), &|| false).map_err(|e| anyhow::anyhow!("{e}"))
        }
    }
    .map_err(|e| format!("{} could not be started: {e:#}", entry.display_name));
    drop(spec);
    let conn = transport.and_then(|t| AgentConnection::start(t, connection_cfg, wb.waker.clone()).map_err(|e| format!("{e:#}")));
    let conn = match conn {
        Ok(c) => c,
        Err(e) => {
            // the address given to a process that did not start goes
            if codex_local {
                crate::vault::endpoint::conn_ended(wb, id);
            }
            return Err(e);
        }
    };
    let index = wb.agent.entries.iter().position(|e| e.id == id).unwrap_or(0);
    let agent = AgentId(index as u64 + 1);
    let mut rc = RuntimeConfig::new(agent, &entry.display_name);
    if wb.start.test_mode {
        // scripted tests move the runtime's clock ahead (`agent.test.skewClock`)
        rc.clock = std::sync::Arc::new(|| ferrum_agent::util::now_ms().saturating_add(TEST_CLOCK_SKEW.load(std::sync::atomic::Ordering::Relaxed)));
    }
    // the folder's "Load this project's skills" (the Codex bridge sends a project skill's
    // `/name` as Codex's skill input only then)
    let lc = customize::launch_ctx(wb);
    rc.project_skills = lc.project_skills && lc.trusted && !lc.project_off;
    // the user's choice: folder override, default-mode setting, per-agent mode, the asking mode
    rc.preferred_mode = modes::start_mode(wb, id);
    rc.restrictive_modes = if entry.quirks.restrictive_modes.is_empty() { entry.quirks.preferred_mode.iter().cloned().collect() } else { entry.quirks.restrictive_modes.clone() };
    rc.uses_client_fs = entry.quirks.uses_client_fs;
    // `_ferrum/mcp` stays closed unless this connection's process was told the server
    rc.mcp_servers = hub.as_ref().map(|(_, s)| s.iter().chain(editor.iter()).map(|x| x.name.clone()).collect()).unwrap_or_default();
    // The local address: only Claude Code through
    // Ferrum's own bridge (it takes the address in its exact shape and keeps it off the wire), in
    // a local window or a remote one (whose server relays it; the window's
    // conditions, the server's `vault-relay` included, are `vault::hub::why_not`'s). The runtime
    // then sends a chat's extras and takes local calls; whether a chat gets the address is
    // decided again at each session (`vault::endpoint::extras_for`) and at each call
    // (`vault::hub`).
    let local_door = hub.is_some() && entry.builtin && entry.id == "claude-code";
    rc.session_env = local_door;
    rc.local_servers = if local_door || codex_local { vec![ferrum_agent::bridge::claude::hub::RESERVED_SERVER.to_string()] } else { Vec::new() };
    // Codex whose process got the address: local calls and a chat's note, never a chat's
    // environment (`session_env` stays false: the token never travels on `session/new`)
    rc.local_calls = codex_local;
    // The policy's view of the file system: this machine's, or the remote host's facts
    // (never a request on the UI thread: `remote::RemoteFs`).
    let fs: Box<dyn FsProbe> = match &remote {
        Some(r) => Box::new(remote::RemoteFs { agents: r.clone(), blocking: false }),
        None => Box::new(StdFs),
    };
    if let Some(r) = &remote {
        r.set_policy(policy_config(wb, &root));
    }
    let rt = AgentRuntime::new(conn, Policy::new(policy_config(wb, &root)), fs, rc);
    let seq = wb.agent.next_conn_seq;
    wb.agent.next_conn_seq += 1;
    wb.agent.conns.insert(
        id.to_string(),
        Conn {
            id: id.to_string(),
            name: entry.display_name.clone(),
            agent,
            rt: Some(rt),
            ready: false,
            exited: None,
            session: None,
            history: Vec::new(),
            creating_session: false,
            effort_wait: Vec::new(),
            queued: None,
            held: None,
            mode_refused: None,
            release_held: None,
            held_mode: None,
            inline_session: None,
            creating_inline: false,
            scanned: 0,
            started_ms: ferrum_agent::util::now_ms(),
            seq,
        },
    );
    // the folder's key from the root resolved above (no second file-system call)
    let folder = customize::root_key_of(wb, &root);
    if codex_local {
        crate::vault::hub::codex_started(wb, id, folder.clone());
    }
    crate::vault::hub::started(wb, id, hub.as_ref().map(|(c, _)| c.clone()), hub.as_ref().map(|(_, s)| s.as_slice()).unwrap_or(&[]), folder, local_door);
    if hub.is_some() {
        open_file::started(wb, id);
    }
    wb.agent.chat_dirty = true;
    Ok(())
}

/// The bridges' file reads (old text for card diffs) through Ferrum's policy: only what
/// the policy may show without asking (inside the folder, not denied, not a sensitive path),
/// then the bridge's own checks (regular file, size bound, UTF-8).
pub struct PolicyFileView {
    pub cfg: PolicyConfig,
}

impl ferrum_agent::bridge::paths::FileView for PolicyFileView {
    fn read(&self, roots: &[PathBuf], path: &Path, max: u64) -> Result<String, ferrum_agent::bridge::paths::NotRead> {
        use ferrum_agent::bridge::paths::NotRead;
        let p = Policy::new(self.cfg.clone());
        if !p.may_show(&StdFs, path) {
            return Err(NotRead::Refused("Ferrum's policy does not show this file".into()));
        }
        if !matches!(p.check_read(&StdFs, path).0, ferrum_agent::policy::Verdict::Allow) {
            return Err(NotRead::Refused("Ferrum's policy asks before this file is read (sensitive)".into()));
        }
        ferrum_agent::bridge::paths::FileView::read(&ferrum_agent::bridge::paths::RootsFileView, roots, path, max)
    }
}

/// Stop every agent (folder switch, host switch, trust change): each connection's stdin is
/// closed, and at most `connection::STOP_BOUND` (1 s) later its process group and every
/// descendant are killed (a background thread per connection; never waits here). ALL
/// per-folder agent state goes with it, also when no agent is connected: queued and held
/// messages, the project-configuration gate (scans, decisions in memory, the message
/// waiting for it), turn snapshots, inline state, availability: nothing typed for one
/// folder is ever sent in another.
pub fn stop_all(wb: &mut Workbench, why: &str) {
    log::info!("stopping agents / resetting agent state: {why}");
    // every terminal chat ends (hangup, then kill), a start waiting for an answer without one,
    // and their toasts go (`agent.terminal.`)
    termchat::stop_all(wb, why);
    // the vault service lets go of every chat's calls
    crate::vault::hub::all_ended(wb);
    open_file::all_ended(wb);
    for (_, mut c) in std::mem::take(&mut wb.agent.conns) {
        drop(c.rt.take()); // AgentConnection::drop: close stdin, bounded kill
    }
    wb.agent.terms.kill_all();
    wb.agent.cards.clear();
    // a stop still unanswered goes with its agent (a later agent's request of the same id is
    // another request)
    wb.agent.subagent_stops = Default::default();
    for t in wb.toasts.list.iter().filter_map(|t| t.key.clone()).filter(|k| k.starts_with("agent.permission.")).collect::<Vec<_>>() {
        wb.toasts.dismiss_key(&t);
    }
    wb.agent.inline = Default::default();
    wb.agent.kept.clear();
    wb.agent.scans = Default::default();
    wb.agent.project = Default::default();
    wb.agent.gates.clear();
    wb.agent.saves.clear();
    wb.agent.saves_pending.clear();
    wb.agent.extras.clear();
    wb.agent.audits.clear();
    wb.agent.focus_card = None;
    wb.agent.catchup = None;
    wb.agent.away_since = None;
    wb.agent.review.invalidate();
    // What was detected belongs to the old folder / trust state.
    wb.agent.avail.clear();
    wb.agent.unsupported.clear();
    wb.agent.detect_rx = None;
    // The remote agent host goes too: its channel closes, and the server kills whatever
    // it still runs for this window.
    wb.agent.remote = None;
    wb.agent.remote_error = None;
    // The message on its way is dropped with the rest (a caller that stays in the same
    // folder puts it back into the input box: `stop_keeping_message`).
    send::drop_queue(wb, why);
    wb.agent.send = Default::default();
    let w = &mut wb.agent.welcome;
    (w.step, w.note, w.proceed, w.signing_in) = (None, None, None, None);
    // what the chat view shows on top of the chat belongs to the old folder / session
    wb.dropdown = None;
    history_tab::close(wb);
    wb.agent.chat_dirty = true;
}

/// The feature Terminal agents (or Agents, which it needs) was turned on or off
/// (`features::turn_on` / `turn_off`): the terminal agents are read again, or every terminal
/// chat ends (hangup, then kill) and the list is emptied without reading the setting.
pub fn terminal_agents_changed(wb: &mut Workbench, _cx: &mut Cx, on: bool) {
    if !on {
        termchat::stop_all_resuming(wb, termchat::TURNED_OFF_TEXT);
        // an open add form closes; nothing of it is written
        termchat::form::close(wb);
    }
    termchat::reload(wb, false);
    wb.agent.chat_dirty = true;
}

/// [`stop_all`] for a change that keeps the folder (trust, availability): a message that
/// was on its way goes back into the input box instead of being lost.
fn stop_keeping_message(wb: &mut Workbench, why: &str) {
    let held = wb.agent.send.phase().holds_message();
    let back = wb.agent.send.message.take().filter(|_| held).map(|m| (m.text, m.attachments)).or(wb.agent.send.restore.take());
    stop_all(wb, why);
    wb.agent.send.restore = back;
}

/// Quit, step 1: close every agent's stdin now (they stop while the rest shuts down).
pub fn begin_shutdown(wb: &mut Workbench) -> Vec<AgentRuntime> {
    let rts: Vec<AgentRuntime> = std::mem::take(&mut wb.agent.conns).into_values().filter_map(|mut c| c.rt.take()).collect();
    for rt in &rts {
        rt.connection().begin_stop();
    }
    wb.agent.terms.kill_all();
    rts
}

/// Quit, step 2: wait until `deadline` at most for the agents to exit, then kill each
/// process group and every tracked descendant (also after a clean exit).
pub fn finish_shutdown(rts: Vec<AgentRuntime>, deadline: std::time::Instant) {
    while rts.iter().any(|rt| !rt.connection().has_exited()) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    for rt in &rts {
        rt.connection().kill();
    }
}

/// Trust of the open folder changed: the runtime policies never keep a stale trust flag,
/// and revoking trust stops every agent at once.
pub fn trust_changed(wb: &mut Workbench, trusted: bool) {
    // Either way the per-folder agent state starts over (nothing decided or queued under
    // the other trust state carries over).
    stop_keeping_message(wb, if trusted { "workspace trust granted" } else { "workspace trust revoked" });
    if !trusted {
        guard::forget_accepted(wb);
    }
    sync_trust(wb);
    // what the next Claude Code process is told follows the trust state
    crate::vault::hub::refresh_attachments(wb);
}

/// Bring every runtime's policy in line with the window's trust decision.
fn sync_trust(wb: &mut Workbench) {
    let trusted = wb.agents_trusted();
    for c in wb.agent.conns.values_mut() {
        if let Some(rt) = c.rt.as_mut()
            && rt.policy().config().trusted != trusted
        {
            let mut cfg = rt.policy().config().clone();
            cfg.trusted = trusted;
            rt.policy_mut().set_config(cfg);
        }
    }
}

/// Run `f` with the runtime of `id` taken out of the workbench (it needs `&mut Workbench`
/// as its Host).
pub fn with_rt<R>(wb: &mut Workbench, id: &str, f: impl FnOnce(&mut AgentRuntime, &mut Workbench) -> R) -> Option<R> {
    let mut rt = wb.agent.conns.get_mut(id)?.rt.take()?;
    let r = f(&mut rt, wb);
    if let Some(c) = wb.agent.conns.get_mut(id) {
        c.rt = Some(rt);
    }
    Some(r)
}

/// Re-apply the remembered effort level (`ferrum.agent.agents.<id>.effort`) to a chat session,
/// the way the remembered model is: only when the session offers an effort option whose values
/// include it (so only if the session's current model supports that level). Returns false while
/// the options are not there yet (no options at all, or a remembered model is still being
/// applied: the levels may change with it); true when it is settled.
fn apply_remembered_effort(wb: &mut Workbench, id: &str, session: &str, level: &str) -> bool {
    let Some(opts) = wb.agent.rt(id).and_then(|rt| rt.session(session)).map(|s| s.config_options.clone()) else { return true };
    if opts.is_empty() {
        return false;
    }
    if let Some(m) = wb.agent.settings.model_for(id)
        && opts.iter().any(|o| o.id == "model" && o.current.as_deref() != Some(m.as_str()) && o.values.iter().any(|v| v.0 == m))
    {
        return false;
    }
    let Some(o) = opts.iter().find(|o| o.id == "effort") else { return true };
    if o.current.as_deref() != Some(level) && o.values.iter().any(|v| v.0 == level) {
        let (session, level) = (session.to_string(), level.to_string());
        with_rt(wb, id, move |rt, _| rt.set_config_option(&session, "effort", &level));
    }
    true
}

/// Keep `doc` open without a tab (an agent announced it will write it).
pub fn keep_doc(wb: &mut Workbench, id: crate::docs::DocId, path: &Path) {
    // No tab, no view count: a document with views == 0 stays open until a tab of it is
    // closed (then the normal close prompt applies and its review history is gone, which
    // the review says).
    if wb.agent.kept.insert(id) {
        hostfs::watch_file(wb, path);
        if let Some(p) = hostfs::parent(wb, path) {
            hostfs::watch_dir(wb, &p);
        }
    }
}

/// The running chat turn (or the most recent one that ended within the grace period).
pub fn live_turn(wb: &Workbench, now: u64) -> Option<(String, TurnId)> {
    let mut best: Option<(String, TurnId, u64)> = None;
    for (id, c) in &wb.agent.conns {
        let Some(rt) = c.rt.as_ref() else { continue };
        for t in rt.turns().iter().rev().take(4) {
            if !is_chat_turn(rt, t.id) {
                continue;
            }
            let end = t.ended_ms.unwrap_or(u64::MAX);
            if t.ended_ms.is_none() || now.saturating_sub(end) <= attribution::GRACE_MS {
                if best.as_ref().is_none_or(|b| end > b.2) {
                    best = Some((id.clone(), t.id, end));
                }
                break;
            }
        }
    }
    best.map(|(c, t, _)| (c, t))
}

/// Ferrum's save pipeline wrote document `doc` (`silent`: auto save). Recorded only while
/// an agent is connected (cheap: one `lstat`), bounded.
pub fn note_saved(wb: &mut Workbench, doc: crate::docs::DocId, silent: bool) {
    if wb.agent.conns.is_empty() {
        return;
    }
    let Some(path) = wb.docs.get(doc).and_then(hostfs::doc_path) else { return };
    if let Some(r) = hostfs::remote(wb) {
        // the stamp the save left is the server's to tell: asked for now, recorded when
        // it arrives (`note_saved_arrived`)
        r.want_observed(vec![path.clone()]);
        let formatted = wb.is_trusted() && wb.settings.get_bool("editor.formatOnSave") && !crate::agent_mode::is_agent(wb);
        let how = match (silent, formatted) {
            (_, true) => "saved by format on save",
            (true, false) => "saved by auto save",
            (false, false) => "saved by you",
        };
        wb.agent.saves_pending.push((path, ferrum_agent::util::now_ms(), how));
        return;
    }
    let Some(stamp) = hostfs::stamp(wb, &path) else { return };
    let formatted = wb.is_trusted() && wb.settings.get_bool("editor.formatOnSave") && !crate::agent_mode::is_agent(wb);
    let how = match (silent, formatted) {
        (_, true) => "saved by format on save",
        (true, false) => "saved by auto save",
        (false, false) => "saved by you",
    };
    wb.agent.saves.push_back(SavedByFerrum { path, stamp, ms: ferrum_agent::util::now_ms(), how });
    while wb.agent.saves.len() > 512 {
        wb.agent.saves.pop_front();
    }
}

/// A remote save's stamp arrived from the server: recorded like a local one.
fn note_saved_arrived(wb: &mut Workbench) {
    if wb.agent.saves_pending.is_empty() {
        return;
    }
    let Some(r) = wb.agent.remote.clone() else {
        wb.agent.saves_pending.clear();
        return;
    };
    let now = ferrum_agent::util::now_ms();
    let pending = std::mem::take(&mut wb.agent.saves_pending);
    for (path, ms, how) in pending {
        match r.facts.get(&path).filter(|f| f.at_ms >= ms).and_then(|f| f.stamp) {
            Some(stamp) => wb.agent.saves.push_back(SavedByFerrum { path, stamp, ms, how }),
            // not answered yet: kept for a while
            None if now.saturating_sub(ms) < 30_000 => wb.agent.saves_pending.push((path, ms, how)),
            None => {}
        }
    }
    while wb.agent.saves.len() > 512 {
        wb.agent.saves.pop_front();
    }
}

/// Attach an editor-side note to a turn (shown in the activity and the turn summary).
pub fn flag_turn(wb: &mut Workbench, conn: &str, turn: TurnId, note: String) {
    let a = wb.agent.audits.entry((conn.to_string(), turn)).or_default();
    if !a.notes.contains(&note) {
        a.notes.push(note);
    }
    wb.agent.chat_dirty = true;
}

/// Is the chat on screen?
pub fn chat_visible(wb: &Workbench) -> bool {
    // Agent Mode: not on a page, nor while the side pane is on screen instead of it (a
    // narrow window)
    wb.aux.visible && wb.aux.active_id() == Some(VIEW_ID) && !crate::agent_mode::pages::on_page(wb) && !crate::agent_mode::pane::replaces_centre(wb)
}

/// How many requests that arrived while the chat was hidden still wait for the user (the
/// title bar's Chat badge). Zero while the chat is shown. Nothing is answered from here.
pub fn attention_count(wb: &Workbench) -> usize {
    if chat_visible(wb) {
        return 0;
    }
    wb.agent
        .attention
        .iter()
        .filter(|(k, c)| match c {
            Some(pid) => wb.agent.cards.get(pid).is_some_and(|c| c.answer.is_none()),
            // a terminal chat's toast key counts while its program still waits
            None if k.starts_with(termchat::TOAST_PREFIX) => termchat::signals::waits(wb, k),
            None => true,
        })
        .count()
}

/// Something needs the user while the chat may be hidden: badge it (cleared when the chat
/// is shown). `key` may be a terminal chat's toast key (`termchat::signals::toast_key`, no
/// card): it counts while that chat's program waits.
pub fn note_attention(wb: &mut Workbench, key: &str, card: Option<CardId>) {
    if !chat_visible(wb) {
        wb.agent.attention.insert(key.to_string(), card);
    }
}

/// The chat is on screen: the user has seen what waits there.
pub fn clear_attention(wb: &mut Workbench) {
    wb.agent.attention.clear();
}

// ---------------------------------------------------------------- user actions

/// Open the chat (and focus its input).
pub fn open_chat(wb: &mut Workbench, cx: &mut Cx) {
    // Agent Mode: the chat replaces a page in the centre.
    wb.am.pages.page = crate::agent_mode::pages::AgentPage::Chat;
    if let Some(i) = wb.aux.index_of(VIEW_ID) {
        wb.aux.active = i;
    }
    wb.aux.visible = true;
    clear_attention(wb);
    wb.focus_aux(cx);
    wb.agent.focus_input = true;
    ensure_detect(wb, false);
    cx.request_redraw();
}

/// The title bar's Chat button.
pub fn toggle_chat(wb: &mut Workbench, cx: &mut Cx) {
    if chat_visible(wb) {
        hide_chat(wb, cx);
    } else {
        open_chat(wb, cx);
    }
}

/// Hide the Secondary Side Bar (the chat's own close button, "Hide Chat"). Nothing that
/// waits there is answered: cards stay pending and badge the title bar's Chat button.
pub fn hide_chat(wb: &mut Workbench, cx: &mut Cx) {
    // Agent Mode: the chat is the window.
    if wb.mode == crate::agent_mode::WindowMode::Agent {
        return;
    }
    wb.aux.visible = false;
    if wb.focus == crate::workbench::Focus::Aux {
        wb.focus_editor(cx);
    }
    cx.request_redraw();
}

/// A new chat with the selected agent (the old one stays in the history list).
pub fn new_chat(wb: &mut Workbench, cx: &mut Cx) {
    history_tab::close(wb);
    // the agent is fixed per chat: with one agent available the chat is its; with two or
    // more the empty chat offers the choice (the last one chosen preselected); with none
    // the setup flow shows as before
    let avail = available_agents(wb);
    wb.agent.choice = None;
    match avail.len() {
        0 => {}
        1 => wb.agent.selected = avail[0].clone(),
        _ => {
            let pre = wb.agent.last_choice.clone().filter(|c| avail.contains(c)).or_else(|| Some(wb.agent.selected.clone()).filter(|s| avail.contains(s))).unwrap_or_else(|| avail[0].clone());
            wb.agent.selected = pre;
            wb.agent.choice = Some(ChoicePurpose::NewChat);
        }
    }
    new_chat_for_selected(wb, cx);
}

/// A new chat with the agent `id` (the id of the Terminal entry: a terminal chat). The chat is that
/// agent's; with two or more agents available the empty chat still shows the choice with it
/// preselected, as `new_chat` does. An agent that is not ready shows only the step `added::show_add`
/// shows for it (sign-in, install, why not usable): no new chat, the selection stays; an id Ferrum
/// does not know changes nothing.
pub fn new_chat_with(wb: &mut Workbench, cx: &mut Cx, id: &str) {
    start_chat_with(wb, cx, id, true);
}

/// [`new_chat_with`]; `cards`: with two or more agents available the empty chat shows the choice
/// with `id` preselected (the command with an argument). The agent menu passes false: the choice
/// was made there.
pub(crate) fn start_chat_with(wb: &mut Workbench, cx: &mut Cx, id: &str, cards: bool) {
    if termchat::is_terminal(id) {
        history_tab::close(wb);
        wb.agent.choice = None;
        if termchat::is_shell(id) {
            let at = menu_control(wb);
            pick_terminal(wb, cx, at, true);
        } else if termchat::old_definitions_on(wb) {
            termchat::new_chat(wb, cx, id);
        }
        // else: an old definition's id in a build without them: nothing is made and nothing is said
        return;
    }
    if wb.agent.entry(id).is_none() {
        return;
    }
    history_tab::close(wb);
    if welcome::row_state(wb, id) != welcome::RowState::Ready {
        // its own step (sign-in, install, why not usable), exactly as `added::show_add` shows it: the
        // selection and the chat on screen are not touched
        wb.agent.welcome.forced = true;
        welcome::pick(wb, cx, id);
        open_chat(wb, cx);
        wb.agent.chat_dirty = true;
        return;
    }
    let avail = available_agents(wb);
    wb.agent.selected = id.to_string();
    wb.agent.choice = (cards && avail.len() > 1 && avail.iter().any(|a| a == id)).then_some(ChoicePurpose::NewChat);
    new_chat_for_selected(wb, cx);
}

/// The control the agent menu opens at, and where it is: the + button of the chat header (IDE), or in
/// Agent Mode the nav's "New chat", else the title-bar + (shown while the nav is hidden); `None`:
/// no control is painted.
pub(crate) fn menu_control(wb: &mut Workbench) -> Option<(menu::Control, ferrum_gfx::Rect)> {
    let candidates: &[menu::Control] = match wb.mode == crate::agent_mode::WindowMode::Agent {
        true => &[menu::Control::NavNewChat, menu::Control::TitleNewChat],
        false => &[menu::Control::ChatPlus],
    };
    candidates.iter().find_map(|c| menu::control_rect(wb, c).map(|r| (c.clone(), r)))
}

/// The one route of every user-facing start of the Terminal entry: the agent menu's pick, the
/// command with the entry's id, New Terminal. `at` is the control the menu was opened at and where
/// it is (the plus button, Agent Mode's New chat; `None`: no control on screen, the Windows question
/// then opens at the Quick Pick) and `keyboard` whether it was opened by a key.
pub(crate) fn pick_terminal(wb: &mut Workbench, cx: &mut Cx, at: Option<(menu::Control, ferrum_gfx::Rect)>, keyboard: bool) {
    // the shell is the body of a chat that is on screen: the chat opens first; a control that was not
    // there before (the + of the header) is looked for again, else the question opens at the Quick Pick
    let was_open = chat_visible(wb);
    open_chat(wb, cx);
    let at = at.or_else(|| if was_open { None } else { menu_control(wb) });
    termchat::new_chat_at(wb, cx, ferrum_agent::terminal_agent::SHELL_ID, at, keyboard);
}

/// New Chat with no argument (the key, the palette) and Select Agent...: the agent menu at the
/// + button, the agent used last highlighted. Nothing starts until a row is picked.
pub fn open_menu_by_command(wb: &mut Workbench, cx: &mut Cx) {
    let at = menu_control(wb);
    menu::open_agent_menu(wb, cx, at, true);
}

/// What the inline agent choice is for.
#[derive(Clone, Debug, PartialEq)]
pub enum ChoicePurpose {
    NewChat,
    /// "Continue in New Session" of a handoff: the document goes to the chosen agent.
    Handoff,
}

/// The agents that can start a chat now (added, installed, signed in, usable), in the list
/// order. An installed agent the user has not added is never one (`added.rs`).
pub fn available_agents(wb: &Workbench) -> Vec<String> {
    // not a terminal agent: they are started from their own rows, never by a handoff
    welcome::rows(wb).into_iter().filter(|r| r.state == welcome::RowState::Ready && added::is_added(wb, &r.id) && !termchat::is_terminal(&r.id)).map(|r| r.id).collect()
}

/// The inline choice: `id` was picked. A new chat with it (the choice stays shown until the
/// first message), or the handoff continues there.
pub fn choose_agent(wb: &mut Workbench, cx: &mut Cx, id: &str) {
    wb.agent.last_choice = Some(id.to_string());
    match wb.agent.choice.clone() {
        Some(ChoicePurpose::Handoff) => {
            wb.agent.choice = None;
            handoff::continue_with(wb, cx, id);
        }
        // a terminal agent: a terminal chat of its own (the first-run dialog, the gate); it is
        // never the selected ACP agent
        _ if termchat::is_terminal(id) => {
            wb.agent.choice = None;
            termchat::new_chat(wb, cx, id);
        }
        _ => {
            wb.agent.selected = id.to_string();
            new_chat_for_selected(wb, cx);
            wb.agent.choice = Some(ChoicePurpose::NewChat);
        }
    }
    wb.agent.chat_dirty = true;
}

/// A new chat with the selected agent (no choice).
pub fn new_chat_for_selected(wb: &mut Workbench, cx: &mut Cx) {
    let id = wb.agent.selected.clone();
    if termchat::is_terminal(&id) {
        return termchat::new_chat(wb, cx, &id);
    }
    let old = wb.agent.conns.get_mut(&id).and_then(|c| c.session.take());
    if let Some(s) = old {
        // the chat it replaces on this connection ends for the vault hub
        crate::vault::hub::end_session(wb, &id, &s);
        if let Some(c) = wb.agent.conns.get_mut(&id)
            && !c.history.contains(&s)
        {
            c.history.push(s);
        }
    }
    wb.agent.catchup = None;
    wb.agent.review.selected_turn = None;
    history::on_new_chat(wb);
    open_chat(wb, cx);
    wb.agent.chat_dirty = true;
}

/// Submit a prompt from the chat input. `blocks`: attached context (resource links /
/// embedded resources).
pub fn submit(wb: &mut Workbench, text: &str, blocks: Vec<Value>) -> Result<(), String> {
    submit_with(wb, text, blocks, Vec::new())
}

/// [`submit`] with the attachments the blocks were made from (they come back into the
/// input box with the text when the message cannot be sent). `Err`: nothing was taken, the
/// text is still in the input box.
pub fn submit_with(wb: &mut Workbench, text: &str, blocks: Vec<Value>, attachments: Vec<chat::Attachment>) -> Result<(), String> {
    submit_how(wb, text, blocks, attachments, false)
}

/// [`submit_with`]; `now`: "Send Now" (Ctrl+Enter): while the agent is busy the message is
/// steered into the running turn where the agent supports it, else the turn is stopped and
/// the message sent after it. Plain Enter while busy QUEUES the message (never refused).
pub fn submit_how(wb: &mut Workbench, text: &str, blocks: Vec<Value>, attachments: Vec<chat::Attachment>, now: bool) -> Result<(), String> {
    let id = wb.agent.selected.clone();
    if text.trim().is_empty() {
        return Ok(());
    }
    // a message fixes the new chat's agent: the inline choice goes
    if wb.agent.choice == Some(ChoicePurpose::NewChat) {
        wb.agent.choice = None;
    }
    // a chat that was handed off is read-only (it stays in the history)
    if let Some((c, _, s)) = wb.agent.current()
        && let Some(h) = handoff::handed_off(wb, &c.id, s)
    {
        return Err(format!("This chat was handed off at {}: it is read-only. Continue in the new chat (New Chat).", h.at));
    }
    // a Ferrum command (`/usage`, `/status`, `/model`) of the chat's agent runs at once when
    // the chat's agent runs (also during a turn); otherwise it starts the agent like a message
    // and runs when the session is there (`prompt_now`)
    if blocks.is_empty() && customize::slash::run_now(wb, &id, text) {
        return Ok(());
    }
    if send::busy(wb, &id) {
        send::enqueue(wb, send::Message { agent: id.clone(), text: text.to_string(), blocks, attachments });
        if now && let Some(k) = wb.agent.send.queued.last().map(|q| q.key) {
            send::act(wb, k, send::QueueAction::SendNow);
        }
        return Ok(());
    }
    send_message(wb, &id, text, blocks, attachments)
}

/// Send a message to `id` now (nothing is in its way): the gate, the process, the session,
/// the prompt. `Err`: nothing was taken.
pub(crate) fn send_message(wb: &mut Workbench, id: &str, text: &str, blocks: Vec<Value>, attachments: Vec<chat::Attachment>) -> Result<(), String> {
    let id = id.to_string();
    let message = send::Message { agent: id.clone(), text: text.to_string(), blocks: blocks.clone(), attachments };
    if !send::begin(wb, message, false) {
        return Err(send::BUSY.into());
    }
    match drive(wb, &id, text, blocks) {
        Ok(()) => {
            send::reconcile(wb);
            Ok(())
        }
        Err(e) => {
            // an immediate failure: the text never left the input box
            send::abandon(wb);
            Err(e)
        }
    }
}

/// Move the message on its way one step further: the configuration gate, the process, the
/// session, the prompt. `Err`: this attempt is over (the caller restores the message).
fn drive(wb: &mut Workbench, id: &str, text: &str, blocks: Vec<Value>) -> Result<(), String> {
    if let Err(e) = start(wb, id) {
        if e.starts_with(guard::GATE_PENDING) {
            // sent once the user decided about the folder's agent configuration
            wb.agent.project.queued = Some((text.to_string(), blocks));
            send::on(wb, send::Event::GateWaits, None);
            return Ok(());
        }
        return Err(e);
    }
    send::on(wb, send::Event::GatePassed, None);
    let c = wb.agent.conns.get_mut(id).ok_or("the agent is not running")?;
    if let Some(e) = &c.exited {
        return Err(e.clone());
    }
    match c.session.clone() {
        Some(sid) if c.ready => {
            send::on(wb, send::Event::SessionReady, None);
            guard::send_prompt(wb, id, &sid, text.to_string(), blocks)
        }
        _ => {
            c.queued = Some((text.to_string(), blocks));
            let need = c.ready && !c.creating_session;
            if need {
                create_session(wb, id)?;
            }
            wb.agent.chat_dirty = true;
            Ok(())
        }
    }
}

/// The user's decision about the folder's configuration (or a fresh scan with nothing to
/// ask) lets the waiting message go on. A failure puts it back into the input box.
pub(crate) fn resume(wb: &mut Workbench, text: String, blocks: Vec<Value>) {
    let id = wb.agent.send.message.as_ref().map(|m| m.agent.clone()).unwrap_or_else(|| wb.agent.selected.clone());
    if wb.agent.send.message.is_none() {
        // a message that waited without being recorded (not expected): recorded now, so a
        // failure still returns it to the input box
        wb.agent.send.machine = Default::default();
        send::begin(wb, send::Message { agent: id.clone(), text: text.clone(), blocks: blocks.clone(), attachments: Vec::new() }, false);
    }
    if let Err(e) = drive(wb, &id, &text, blocks) {
        push_extra(wb, &id, Extra::Error(e));
        send::on(wb, send::Event::StartFailed, None);
    }
}

fn create_session(wb: &mut Workbench, id: &str) -> Result<(), String> {
    if root(wb).is_none() || wb.agent.rt(id).is_none() {
        return Err("the agent is not running".into());
    }
    guard::new_session(wb, id, Purpose::Chat)?;
    if let Some(c) = wb.agent.conns.get_mut(id) {
        c.creating_session = true;
    }
    Ok(())
}

/// Stop the selected agent's running turn (Escape / Stop button / Agent: Stop).
pub fn cancel(wb: &mut Workbench) -> bool {
    let id = wb.agent.selected.clone();
    // A message that is not with the agent yet: the attempt ends, the text is back in the
    // input box (the process that was starting keeps starting; nothing is sent).
    if wb.agent.send.phase().holds_message() {
        send::on(wb, send::Event::Cancel, None);
        // the project-configuration dialog waited for this message: nothing is left to
        // authorise (a Start Agent pressed now must not carry over to a later message)
        guard::withdraw_dialog(wb);
        return true;
    }
    let Some(sid) = wb.agent.conns.get(&id).and_then(|c| c.session.clone()) else { return false };
    stop_chat(wb, &id, &sid)
}

/// Stop chat `sid` of connection `id` while its turn runs (the Stop of [`cancel`], and Stop on
/// a Vault limit card): Ferrum's tool calls of the chat are answered first (a waiting request
/// card's call `denied`: the user stopped it), then the runtime ends the turn and every other
/// pending call. `false`: no turn of that chat runs.
pub fn stop_chat(wb: &mut Workbench, id: &str, sid: &str) -> bool {
    let running = wb.agent.rt(id).is_some_and(|rt| rt.running_turn().is_some_and(|t| t.session == sid));
    if !running {
        return false;
    }
    crate::vault::hub::chat_closed(wb, id, sid);
    with_rt(wb, id, |rt, _| rt.cancel(sid));
    for c in wb.agent.cards.values_mut().filter(|c| c.conn == id && c.answer.is_none()) {
        c.answer = Some("Cancelled (the turn was stopped)".into());
    }
    wb.agent.chat_dirty = true;
    true
}

/// What a card the agent withdrew says (until Ferrum knows better: a Vault card says why).
pub const WITHDRAWN: &str = "Withdrawn by the agent";

/// Answer permission card `id` with `choice` (an identity; the view enforced the input
/// rules). The answer carries the signature of the content the card showed: the runtime
/// refuses it for any other content. Deny is always accepted.
pub fn answer(wb: &mut Workbench, id: CardId, choice: &Choice) {
    let sig = wb.agent.cards.get(&id).map(|c| c.prompt.sig);
    answer_shown(wb, id, choice, sig);
}

/// [`answer`] with the signature `shown` (None: refused) as the answer's: the scripted tests'
/// `agent.test.answer` may name another card's. A connection card (Vault) is answered through
/// `answer_connection` with what the user typed into its field: an allow of a protected write
/// only when that is exactly the environment's name.
fn answer_shown(wb: &mut Workbench, id: CardId, choice: &Choice, shown: Option<u64>) {
    let Some(sig) = shown else { return };
    let Some(card) = wb.agent.cards.get(&id).cloned() else { return };
    // identity: (connection, session, prompt id, content signature)
    if wb.agent.conns.get(&card.conn).map(|c| c.seq) != Some(id.conn) || card.prompt.session != card.session {
        return;
    }
    if card.answer.is_some() {
        return;
    }
    let name = wb.agent.display_name(&card.conn);
    let Some(mut label) = chat::card_options(&card.prompt, &name).into_iter().find(|o| o.1 == *choice).map(|o| o.0) else { return };
    let said = card.prompt.questions.is_empty().then(|| said(choice, &label, &name));
    if !card.prompt.questions.is_empty() {
        // a question card's Deny is Skip: the agent is told the user declined to answer
        label = "Skipped (you declined to answer)".into();
    }
    let ok = match card.prompt.connection.as_deref() {
        Some(c) => {
            // the typed name, compared exactly (no trimming, no case folding): Allow is
            // impossible until it matches
            let typed = card.typed.clone();
            if choice.allows() && c.typed_env.as_ref().is_some_and(|env| typed != *env) {
                return;
            }
            with_rt(wb, &card.conn, |rt, _| rt.answer_connection(id.prompt, choice, sig, &typed)).unwrap_or(false)
        }
        None => with_rt(wb, &card.conn, |rt, wb| rt.answer(id.prompt, choice, Some(sig), &mut host::AppHost { wb })).unwrap_or(false),
    };
    if !ok {
        return;
    }
    // a request card says what happened (Denied; an allow on its way until the service
    // answers), never an allow button's label
    let mut end = None;
    if let Some(k) = card.prompt.connection.as_deref()
        && let Some(l) = crate::vault::cards::answered_label(k, choice)
    {
        label = l;
        end = crate::vault::cards::answered_end(k, choice);
    }
    if let Some(c) = wb.agent.cards.get_mut(&id) {
        c.answer = Some(label);
        c.said = said;
        c.answer_end = end;
    }
    wb.toasts.dismiss_key(&id.toast_key());
    wb.agent.chat_dirty = true;
    // what the answer set off is handled now, not at the window's next wake: a Vault card's
    // decision goes to the service from here (the agent waits for it in silence: no output of
    // its own would wake the window)
    flush_events(wb, &card.conn);
}

/// An answered permission card's line: what the user did, and how far it reaches when
/// that is further than this once.
fn said(choice: &Choice, label: &str, agent: &str) -> String {
    use ferrum_agent::protocol::PermissionKind;
    match choice {
        Choice::Deny | Choice::Agent { kind: PermissionKind::RejectOnce, .. } => "You denied it".into(),
        Choice::AllowOnce | Choice::Agent { kind: PermissionKind::AllowOnce, .. } => "You allowed it".into(),
        Choice::AllowSession => "You allowed it for this chat (this exact target)".into(),
        Choice::Agent { kind: PermissionKind::AllowAlways, .. } => format!("You allowed it always (kept by {agent})"),
        Choice::Agent { kind: PermissionKind::RejectAlways, .. } => format!("You denied it always (kept by {agent})"),
        // a Vault request card's own choices, and a kind Ferrum does not know: its words
        _ => format!("You chose \u{201c}{label}\u{201d}"),
    }
}

/// The card of connection `conn`'s prompt `p`.
pub fn card_id(wb: &Workbench, conn: &str, p: PromptId) -> CardId {
    CardId { conn: wb.agent.conns.get(conn).map(|c| c.seq).unwrap_or(0), prompt: p }
}

/// A card named by a command's arguments (`conn` = connection number, `id` = prompt id;
/// without `conn`: the newest card with that prompt id).
fn card_from_args(wb: &Workbench, a: &Value) -> Option<CardId> {
    let p = PromptId(a.get("id").and_then(Value::as_u64)?);
    match a.get("conn").and_then(Value::as_u64) {
        Some(c) => Some(CardId { conn: c, prompt: p }),
        None => wb.agent.cards.keys().filter(|k| k.prompt == p).max_by_key(|k| k.conn).copied(),
    }
}

/// Run control (Pause / Step / Resume): only where gating works (see `Caps`).
/// Milliseconds the runtimes' clocks run ahead (`agent.test.skewClock`, scripted tests only:
/// a normal run never reads it).
static TEST_CLOCK_SKEW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn run_control(wb: &mut Workbench, what: &str) {
    let id = wb.agent.selected.clone();
    with_rt(wb, &id, |rt, wb| match what {
        "pause" => rt.pause(),
        "step" => rt.step(&mut host::AppHost { wb }),
        _ => rt.resume(&mut host::AppHost { wb }),
    });
    wb.agent.chat_dirty = true;
    // the calls Step or Resume let through are handled now (a Vault call goes to the service
    // from here; its agent waits in silence), not at the window's next wake
    flush_events(wb, &id);
}

/// [`push_extra`] into chat `session` of `conn` (not necessarily the one on screen).
pub fn push_extra_in(wb: &mut Workbench, conn: &str, session: &str, e: Extra) {
    let at = wb.agent.rt(conn).and_then(|rt| rt.session(session)).map(|s| s.transcript.len()).unwrap_or(0);
    wb.agent.extras.entry(extras_key(conn, session)).or_default().push((at, e));
    wb.agent.chat_dirty = true;
}

pub fn push_extra(wb: &mut Workbench, conn: &str, e: Extra) {
    let sid = wb.agent.conns.get(conn).and_then(|c| c.session.clone()).unwrap_or_else(|| format!("~{conn}"));
    let at = wb.agent.rt(conn).and_then(|rt| rt.session(&sid)).map(|s| s.transcript.len()).unwrap_or(0);
    let list = wb.agent.extras.entry(extras_key(conn, &sid)).or_default();
    // The same notice twice in a row at the same place says nothing new (a refused start and
    // the check before the prompt both said it).
    if let (Extra::Notice(n), Some((a, Extra::Notice(last)))) = (&e, list.last())
        && *a == at
        && n == last
    {
        return;
    }
    list.push((at, e));
    wb.agent.chat_dirty = true;
}

// ---------------------------------------------------------------- what each agent allows

/// What Ferrum can observe and gate for an agent in its current mode (shown in the UI,
/// computed from the registry quirks and the session mode, never from what the agent
/// says about itself).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caps {
    /// Reads go through Ferrum (observed) or are only reported by the agent (claimed).
    pub reads_observed: bool,
    /// Writes go through Ferrum's buffers (mediated) or are observed on disk.
    pub writes_mediated: bool,
    /// Every edit / command waits for an answer Ferrum relays (pause / step possible).
    pub gated: bool,
    /// The mode lets the agent edit files at all.
    pub can_edit: bool,
    /// The full explanation (shown by "Learn more").
    pub summary: String,
}

/// The second line of every chat's introduction.
pub const INTRO_FERRUM: &str = "Ferrum shows what it does and lets you review or undo its changes.";

/// The intro's second line: [`INTRO_FERRUM`], or for a chat without a project where it works
/// (`agent_mode::scratch::INTRO`).
pub fn intro_second(wb: &Workbench) -> &'static str {
    if crate::agent_mode::scratch::chat_without_project(wb) { crate::agent_mode::scratch::INTRO } else { INTRO_FERRUM }
}

/// The first line of a chat's introduction: the agent, its mode, and the one thing that
/// matters about that mode, in plain words. The full statement is [`Caps::summary`].
pub fn intro(wb: &Workbench, id: &str) -> String {
    let e = wb.agent.entry(id);
    let name = e.map(|e| e.display_name.clone()).unwrap_or_else(|| id.to_string());
    if e.is_some_and(|e| e.quirks.uses_client_fs) {
        return format!("{name} \u{2014} its edits arrive in your editor as unsaved changes, and you can pause it before any action.");
    }
    let sess = wb.agent.conns.get(id).and_then(|c| c.rt.as_ref().zip(c.session.as_ref())).and_then(|(rt, s)| rt.session(s));
    let mode = sess.and_then(|s| s.mode.clone()).or_else(|| modes::start_mode(wb, id));
    let shown = |m: &str| -> String {
        let n = sess.and_then(|s| s.mode_names.iter().find(|(i, _)| i == m).map(|(_, n)| n.clone())).unwrap_or_else(|| m.to_string());
        ferrum_agent::policy::reveal(&n)
    };
    let native_codex = id == "codex" && e.is_some_and(|e| matches!(e.kind, registry::AgentKind::Native { .. }));
    match (id, mode.as_deref()) {
        ("claude-code", Some("default") | None) => "Claude Code \u{00b7} Manual mode \u{2014} it asks before editing files or running commands.".into(),
        ("claude-code", Some("plan")) => "Claude Code \u{00b7} Plan mode \u{2014} it reads and plans, and changes nothing.".into(),
        ("claude-code", Some("auto")) => "Claude Code \u{00b7} Auto mode \u{2014} its own safety check lets what it judges safe run WITHOUT asking you; the rest still asks. Stop interrupts it.".into(),
        ("claude-code", Some(m)) => format!("Claude Code \u{00b7} {} mode \u{2014} it may act WITHOUT asking you. Only Stop interrupts it.", shown(m)),
        ("codex", Some("read-only")) if native_codex => "Codex \u{00b7} Read-only mode \u{2014} it reads and runs read-only commands, and asks before anything else.".into(),
        ("codex", Some("auto-sandboxed")) if native_codex => "Codex \u{00b7} Auto (sandboxed) \u{2014} it never asks: it edits and runs commands inside its workspace sandbox (no network). Stop interrupts it.".into(),
        ("codex", Some("auto-edit")) if native_codex => "Codex \u{00b7} Auto-edit mode \u{2014} it edits files and runs sandboxed commands WITHOUT asking you.".into(),
        ("codex", _) if native_codex => "Codex \u{00b7} Manual mode \u{2014} it asks before editing files or running commands that could change something.".into(),
        ("codex", Some("read-only") | None) => "Codex \u{00b7} Read-only mode \u{2014} it reads and runs read-only commands without asking, and cannot edit.".into(),
        ("codex", Some(m)) => format!("Codex \u{00b7} {} mode \u{2014} it edits and runs commands WITHOUT asking you. Only Stop interrupts it.", shown(m)),
        _ => format!("{name} \u{2014} it works on the files itself."),
    }
}

pub fn caps(wb: &Workbench, id: &str) -> Caps {
    let e = wb.agent.entry(id);
    let fs = e.is_some_and(|e| e.quirks.uses_client_fs);
    let name = e.map(|e| e.display_name.clone()).unwrap_or_default();
    let mode = wb.agent.conns.get(id).and_then(|c| c.rt.as_ref().zip(c.session.as_ref())).and_then(|(rt, s)| rt.session(s)).and_then(|s| s.mode.clone());
    let mode = mode.or_else(|| modes::start_mode(wb, id));
    if fs {
        return Caps {
            reads_observed: true,
            writes_mediated: true,
            gated: true,
            can_edit: true,
            summary: format!("{name} reads and writes through Ferrum: edits land in your editor as unsaved changes; every action can be paused."),
        };
    }
    if id == "codex" && e.is_some_and(|e| matches!(e.kind, registry::AgentKind::Native { .. })) {
        return codex_bridge_caps(mode.as_deref());
    }
    match (id, mode.as_deref()) {
        ("claude-code", Some("default")) | ("claude-code", None) => Caps {
            reads_observed: false,
            writes_mediated: false,
            gated: true,
            can_edit: true,
            summary: "Claude Code (mode Manual) asks before edits and commands, except what its settings pre-approve (yours; this project's only when `ferrum.agent.claude.projectSettings` is on or the fallback adapter is used): Ferrum shows each request it receives and can hold it (Pause / Step). It reads and searches files itself (what it reports is shown as claimed) and writes files itself (Ferrum observes the writes in this folder and attributes them to the turn).".into(),
        },
        ("claude-code", Some("plan")) => Caps {
            reads_observed: false,
            writes_mediated: false,
            gated: true,
            can_edit: false,
            summary: "Claude Code in mode Plan reads and plans only; it changes nothing until you choose another mode.".into(),
        },
        ("claude-code", Some("auto")) => Caps {
            reads_observed: false,
            writes_mediated: false,
            gated: false,
            can_edit: true,
            summary: "Claude Code is in its auto mode (your choice): its own safety check lets what it judges safe run WITHOUT asking; what it does not judge safe still comes to you as a card. Ferrum observes the writes in this folder, attributes them to the turn and lets you review or revert them; Stop interrupts it.".into(),
        },
        ("claude-code", Some(m)) => Caps {
            reads_observed: false,
            writes_mediated: false,
            gated: m == "plan",
            can_edit: m != "plan",
            summary: format!("Claude Code in mode \u{201c}{}\u{201d} may act without asking: Ferrum can only observe its writes on disk and stop the turn.", ferrum_agent::terminal_agent::quoted_notice(m)),
        },
        ("codex", Some("read-only")) | ("codex", None) => Caps {
            reads_observed: false,
            writes_mediated: false,
            gated: false,
            can_edit: false,
            summary: "Codex is in mode Read-only: it reads files and runs read-only commands without asking, and its own sandbox keeps it from editing. To let it edit, choose the mode Workspace (workspace-write) knowingly: it then edits files and runs sandboxed commands WITHOUT asking; Ferrum observes the writes in this folder, attributes them to the turn and lets you review or revert them, but can only stop it, not hold single actions.".into(),
        },
        ("codex", Some(m)) => Caps {
            reads_observed: false,
            writes_mediated: false,
            gated: m.starts_with("permission-profile"),
            can_edit: true,
            summary: format!("Codex in mode \u{201c}{}\u{201d} edits and runs commands without asking Ferrum: its writes are observed on disk and attributed to the turn; only Stop can interrupt it.", ferrum_agent::terminal_agent::quoted_notice(m)),
        },
        _ => Caps {
            reads_observed: false,
            writes_mediated: false,
            gated: e.is_some_and(|e| e.quirks.asks_before_tools),
            can_edit: true,
            summary: format!("{name} works on the files itself: its writes are observed on disk."),
        },
    }
}

/// Codex through the built-in bridge (`ferrum_agent::bridge::codex::Mode`).
fn codex_bridge_caps(mode: Option<&str>) -> Caps {
    match mode {
        Some("read-only") => Caps {
            reads_observed: false,
            writes_mediated: false,
            gated: true,
            can_edit: false,
            summary: "Codex is in mode Read-only: it reads files and runs read-only commands without asking; its sandbox keeps it from editing, and every edit or escalation asks you first (Ferrum shows each request and can hold it).".into(),
        },
        Some("auto-sandboxed") => Caps {
            reads_observed: false,
            writes_mediated: false,
            gated: false,
            can_edit: true,
            summary: "Codex is in mode Auto (sandboxed): it never asks. It edits files in this folder and runs commands inside its sandbox (no network, no other writable folders); what the sandbox blocks fails and goes back to Codex. Ferrum observes the writes in this folder, attributes them to the turn and lets you review or revert them; Stop interrupts it.".into(),
        },
        Some("auto-edit") => Caps {
            reads_observed: false,
            writes_mediated: false,
            gated: false,
            can_edit: true,
            summary: "Codex is in mode Auto-edit: it edits files in this folder and runs sandboxed commands WITHOUT asking (no network); it asks only to leave its sandbox. Ferrum observes the writes in this folder, attributes them to the turn and lets you review or revert them; Stop interrupts it.".into(),
        },
        _ => Caps {
            reads_observed: false,
            writes_mediated: false,
            gated: true,
            can_edit: true,
            summary: "Codex is in mode Manual: it asks before every edit and every command it does not know to be read-only (each request shows its diff or command; Ferrum can hold it). Approved commands run in its workspace sandbox without network. Ferrum never offers full access.".into(),
        },
    }
}

// ---------------------------------------------------------------- wake

/// Poll detection and every agent. Returns true when something visible changed.
pub fn on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    if !wb.agent.installed {
        return false;
    }
    let mut visible = customize::on_wake(wb, cx);
    visible |= history::on_wake(wb, cx);
    modes::store_pending(wb);
    if !wb.agent.conns.is_empty() {
        if unavailable_reason(wb).is_some() {
            stop_keeping_message(wb, "agents became unavailable in this window");
        } else {
            sync_trust(wb);
        }
    }
    visible |= chat::at_files::poll(wb);
    for (tag, code) in std::mem::take(&mut wb.agent.task_exits) {
        crate::agent_mode::pane::task_ended(wb, cx, &tag);
        if !update::task_exited(wb, &tag, code) && !crate::host::connect::task_exited(wb, &tag, code) && !crate::lsp::gopls::task_exited(wb, &tag, code) {
            welcome::task_exited(wb, &tag, code);
        }
    }
    // A remote window: the agent host follows the connection, the folder and the trust
    // decision (dropped when one of them changed: the server then kills what it started).
    if hostfs::folder_is_remote(wb) {
        if wb.host.conn().is_none() {
            // not connected: nothing of the old connection is kept (a reconnect starts over)
            wb.agent.remote = None;
            wb.agent.remote_error = None;
        } else if let Some(why) = wb.agent.remote.as_ref().and_then(|r| r.host.dead()) {
            wb.agent.remote_error = Some(why);
            wb.agent.remote = None;
        }
        if wb.agent.remote.is_some() {
            ensure_remote(wb);
            note_saved_arrived(wb);
        }
    } else if wb.agent.remote.is_some() {
        wb.agent.remote = None;
    }
    visible |= termchat::on_wake(wb, cx);
    if let Some(rx) = &wb.agent.detect_rx
        && let Ok(results) = rx.try_recv()
    {
        wb.agent.detect_rx = None;
        for (id, d, unsupported) in results {
            match unsupported {
                Some(why) => wb.agent.unsupported.insert(id.clone(), why),
                None => wb.agent.unsupported.remove(&id),
            };
            wb.agent.avail.insert(id, avail_of(d));
        }
        welcome::detected(wb);
        wb.agent.chat_dirty = true;
    }
    let ids: Vec<String> = wb.agent.conns.keys().cloned().collect();
    for id in ids {
        // Bounded work per frame: a flood is drained in batches, input is handled between them.
        let before = wb.agent.rt(&id).map(AgentRuntime::polled).unwrap_or(0);
        let (events, more) = with_rt(wb, &id, |rt, wb| rt.poll_max(&mut host::AppHost { wb }, POLL_BATCH)).unwrap_or_default();
        let handled = wb.agent.rt(&id).map(AgentRuntime::polled).unwrap_or(0).saturating_sub(before);
        wb.agent.wake_events_max = wb.agent.wake_events_max.max(handled as usize);
        if more {
            (wb.waker)();
        }
        if !events.is_empty() {
            handle_events(wb, &id, events);
        }
        // a file a pending card's diff was recomputed from changed: recompute (cheap: a
        // version / stat per diff path, only while a card waits)
        if wb.agent.cards.values().any(|c| c.conn == id && c.answer.is_none()) {
            let ev = with_rt(wb, &id, |rt, wb| {
                rt.recheck_prompts(&mut host::AppHost { wb });
                rt.take_events()
            })
            .unwrap_or_default();
            if !ev.is_empty() {
                handle_events(wb, &id, ev);
            }
        }
        scan_activity(wb, &id);
    }
    if !wb.agent.conns.is_empty() {
        handoff::on_wake(wb, cx);
    }
    guard::poll_gate(wb);
    // a terminal agent's start that waited for the folder's scan goes on
    termchat::gate_polled(wb, cx);
    if let Some(ms) = guard::poll_scans(wb)
        && !wb.timers.list.iter().any(|t| t.1 == TIMER_WORK)
    {
        wb.timers.request(cx, Duration::from_millis(ms.clamp(10, attribution::GRACE_MS + 100)), TIMER_WORK);
    }
    // Attribution work for files that are not open.
    if wb.agent.attribution.has_pending() && attribution::process(wb) {
        wb.agent.want_work_timer = true;
    }
    // reloads that waited for the agent's messages (the watermark): applied now
    for ev in attribution::take_released(wb) {
        wb.handle_doc_event(ev, cx);
        visible = true;
    }
    if !wb.agent.kept.is_empty() {
        if live_turn(wb, ferrum_agent::util::now_ms()).is_none() {
            release_preloaded(wb);
        } else if !wb.agent.any_running() && !wb.timers.list.iter().any(|t| t.1 == TIMER_WORK) {
            // look again once the grace period is over (one timer, not a tick)
            wb.timers.request(cx, Duration::from_millis(attribution::GRACE_MS + 100), TIMER_WORK);
        }
    }
    if follow::tick(wb, cx) {
        visible = true;
    }
    // the agents' `open_file` calls received above (or waiting on a load)
    visible |= open_file::on_wake(wb, cx);
    inline::poll(wb, cx);
    // Away tracking for the catch-up banner.
    let now = ferrum_agent::util::now_ms();
    let looking = chat_visible(wb) && wb.window_focused;
    if wb.agent.any_running() && !looking && wb.agent.away_since.is_none() {
        wb.agent.away_since = Some(now);
    }
    if wb.agent.decor_dirty {
        wb.agent.decor_dirty = false;
        visible |= follow::refresh_decor(wb);
    }
    send::reconcile(wb);
    // the queue: the next message once nothing is in its way (no work when it is empty)
    send::pump(wb);
    status::update(wb, cx);
    visible |= chat_frame(wb, cx, now);
    if wb.agent.repaint_armed && !wb.timers.list.iter().any(|t| t.1 == TIMER_REPAINT) {
        wb.agent.repaint_armed = false;
    }
    let work_due = wb.agent.want_work_timer || follow::next_deadline(wb).is_some();
    if work_due && !wb.timers.list.iter().any(|t| t.1 == TIMER_WORK) {
        let ms = follow::next_deadline(wb).map(|d| d.saturating_sub(now).clamp(10, 2000)).unwrap_or(100);
        wb.agent.want_work_timer = false;
        wb.timers.request(cx, Duration::from_millis(ms), TIMER_WORK);
    }
    visible
}

/// The chat's frame for what changed in it (`chat_dirty`): now, or a timer for when it is due;
/// a hidden chat paints nothing. True when the chat is painted now.
fn chat_frame(wb: &mut Workbench, cx: &mut Cx, now: u64) -> bool {
    if !wb.agent.chat_dirty {
        return false;
    }
    if !chat_visible(wb) {
        // Hidden: nothing to paint (the status item shows the activity).
        wb.agent.chat_dirty = false;
        wb.agent.chat_skipped += 1;
        return false;
    }
    match chat_frame_due(wb, now) {
        0 => {
            wb.agent.chat_dirty = false;
            wb.agent.last_chat_frame_ms = now;
            wb.agent.chat_frames += 1;
            wb.agent.chat_layout_due = true;
            true
        }
        wait => {
            arm_chat_frame(wb, cx, wait);
            false
        }
    }
}

/// The Vault's part of a wake runs after [`on_wake`] (`vault::on_wake_all`): the runtime
/// events its answers set off (the card a request needs, a card's end, a call let through)
/// are handled in this same wake, and the chat gets its frame for what changed, as
/// [`on_wake`] gives it for the agents' own events. Left for a later wake, they would wait
/// for one that may never come: an agent waiting for its tool's answer is silent. No work
/// when nothing is left.
pub fn after_vault(wb: &mut Workbench, cx: &mut Cx) -> bool {
    if !wb.agent.installed || wb.agent.conns.is_empty() {
        return false;
    }
    let ids: Vec<String> = wb.agent.conns.keys().cloned().collect();
    // handling an event may set off another (bounded: what is still left goes with the next wake)
    for _ in 0..4 {
        let mut handled = false;
        for id in &ids {
            let events = with_rt(wb, id, |rt, _| rt.take_events()).unwrap_or_default();
            if !events.is_empty() {
                handled = true;
                handle_events(wb, id, events);
            }
        }
        if !handled {
            break;
        }
    }
    chat_frame(wb, cx, ferrum_agent::util::now_ms())
}

/// When the chat's next frame (the one that lays out streamed text) may come: 0 = now;
/// else in that many ms. At most every [`REPAINT_MS`], and while keys are being typed only
/// after [`TYPING_QUIET_MS`] without a key (at least every [`CHAT_MAX_STALE_MS`]): a key's
/// frame never lays out chat text (the chat view shows its last layout in it).
pub fn chat_frame_due(wb: &Workbench, now: u64) -> u64 {
    let since = now.saturating_sub(wb.agent.last_chat_frame_ms);
    let rate = REPAINT_MS.saturating_sub(since);
    let typing = (wb.agent.last_key_ms + TYPING_QUIET_MS).saturating_sub(now);
    if since >= CHAT_MAX_STALE_MS { 0 } else { rate.max(typing) }
}

/// Ask for a chat frame in `ms` (one timer; its firing runs the wake, which decides again).
pub(crate) fn arm_chat_frame(wb: &mut Workbench, cx: &mut Cx, ms: u64) {
    wb.agent.chat_dirty = true;
    if !wb.agent.repaint_armed || !wb.timers.list.iter().any(|t| t.1 == TIMER_REPAINT) {
        wb.agent.repaint_armed = true;
        wb.timers.request(cx, Duration::from_millis(ms.max(1)), TIMER_REPAINT);
    }
}

/// Documents preloaded for agent-announced writes (all agents together): at most this many...
pub const PRELOAD_MAX_DOCS: usize = 64;
/// ...this many bytes in all...
pub const PRELOAD_MAX_BYTES: u64 = 32 << 20;
/// ...and files of at most this size.
pub const PRELOAD_FILE_BYTES: u64 = 4 << 20;

/// Look at new activity entries: preload documents the agent announced it will write
/// (their history must exist before the write lands), feed follow / presence.
fn scan_activity(wb: &mut Workbench, id: &str) {
    let Some(root) = root(wb) else { return };
    let (new, upto): (Vec<PathBuf>, u64) = {
        let Some(c) = wb.agent.conns.get(id) else { return };
        let Some(rt) = c.rt.as_ref() else { return };
        let entries = rt.activity().entries();
        let last = entries.last().map_or(0, |e| e.id.0);
        if last <= c.scanned {
            return;
        }
        let from = entries.partition_point(|e| e.id.0 <= c.scanned);
        let mut paths = Vec::new();
        for e in &entries[from..] {
            if e.provenance != Provenance::Claimed || !is_chat_turn(rt, e.turn) {
                continue;
            }
            if let Kind::Tool { tool_kind, locations, diffs, .. } = &e.kind
                && (tool_kind.writes() || !diffs.is_empty())
            {
                for p in locations.iter().map(|l| l.path.clone()).chain(diffs.iter().map(|d| d.0.clone())) {
                    if rt.policy().config().rules.is_within(&p, &root) && !paths.contains(&p) && rt.policy().may_show(rt.fs(), &p) {
                        paths.push(p);
                    }
                }
            }
        }
        (paths, last)
    };
    if let Some(c) = wb.agent.conns.get_mut(id) {
        c.scanned = upto;
    }
    preload(wb, new);
    wb.agent.decor_dirty = true;
    wb.agent.chat_dirty = true;
}

/// Open (without a tab) files an agent announced it will write, so their history exists
/// before the write lands. Agent-supplied paths are untrusted: the caller passed only paths
/// the policy may show inside the folder; here only REGULAR files (no FIFO / device /
/// directory), within the global count and byte budget; a path that does not exist creates
/// nothing (its folder is watched instead).
fn preload(wb: &mut Workbench, paths: Vec<PathBuf>) {
    let mut bytes: u64 = wb.agent.kept.iter().filter_map(|d| wb.docs.get(*d)).map(|d| d.buffer.len_bytes() as u64).sum();
    for p in paths {
        if hostfs::doc_of(wb, &p).is_some() {
            hostfs::watch_file(wb, &p);
            continue;
        }
        // what is there, as the folder's host says (a remote host: the facts fetched when
        // the agent's message named the path)
        let m = match hostfs::info(wb, &p) {
            Some(m) if m.exists => m,
            _ => {
                if let Some(dir) = hostfs::parent(wb, &p).filter(|d| hostfs::info(wb, d).is_some_and(|i| i.is_dir)) {
                    hostfs::watch_dir(wb, &dir);
                }
                continue;
            }
        };
        if !m.is_file || m.len > PRELOAD_FILE_BYTES || bytes + m.len > PRELOAD_MAX_BYTES || wb.agent.kept.len() >= PRELOAD_MAX_DOCS {
            continue;
        }
        bytes += m.len;
        let Some(doc) = hostfs::open_background(wb, &p) else { continue };
        keep_doc(wb, doc, &p);
    }
}

/// After a turn and its grace period: drop the preloaded documents the agent did not
/// change and the user never opened (a document a turn changed stays: it holds what
/// Review shows and reverts).
fn release_preloaded(wb: &mut Workbench) {
    let changed: BTreeSet<PathBuf> = wb.agent.conns.values().filter_map(|c| c.rt.as_ref()).flat_map(|rt| rt.turns().iter().flat_map(|t| t.files.keys().cloned())).collect();
    let ids: Vec<crate::docs::DocId> = wb.agent.kept.iter().copied().collect();
    for id in ids {
        let Some(d) = wb.docs.get(id) else {
            wb.agent.kept.remove(&id);
            continue;
        };
        if d.views > 0 || d.is_dirty() || hostfs::doc_path(d).is_some_and(|p| changed.contains(&p)) {
            if d.views > 0 {
                wb.agent.kept.remove(&id); // the user's now
            }
            continue;
        }
        wb.agent.kept.remove(&id);
        wb.drop_doc(id);
    }
}

/// Open (without a tab) the files the session's unfinished write-kind tool calls name
/// (agents like Claude Code send the paths and the diff with the permission request): their
/// history must exist before the agent writes them.
fn preload_announced(wb: &mut Workbench, id: &str, session: &str) {
    let Some(root) = root(wb) else { return };
    let paths: Vec<PathBuf> = {
        let Some(rt) = wb.agent.rt(id) else { return };
        let Some(s) = rt.session(session) else { return };
        let mut v = Vec::new();
        for tc in s.tool_calls.values() {
            if tc.status.as_ref().is_some_and(|x| x.is_final()) {
                continue;
            }
            let diffs: Vec<PathBuf> = tc.content.iter().flatten().filter_map(|c| match c {
                ferrum_agent::protocol::ToolContent::Diff { path, .. } => Some(path.clone()),
                _ => None,
            }).collect();
            if !(tc.kind.as_ref().is_some_and(|k| k.writes()) || !diffs.is_empty()) {
                continue;
            }
            for p in tc.locations.iter().flatten().map(|l| l.path.clone()).chain(diffs) {
                if rt.policy().config().rules.is_within(&p, &root) && !v.contains(&p) && rt.policy().may_show(rt.fs(), &p) {
                    v.push(p);
                }
            }
        }
        v
    };
    preload(wb, paths);
}

/// Debug builds: count a wake whose agents' and Vault's work left a runtime's events for a
/// later wake (`eventsLeft` in the dump).
#[cfg(debug_assertions)]
pub fn count_left_events(wb: &mut Workbench) {
    if wb.agent.conns.values().any(|c| c.rt.as_ref().is_some_and(AgentRuntime::has_events)) {
        wb.agent.events_left += 1;
    }
}

/// The runtime's events of connection `id` now, in this wake: a local call the Vault endpoint
/// just handed to the runtime reaches the hub without waiting for another wake.
pub fn flush_events(wb: &mut Workbench, id: &str) {
    let events = with_rt(wb, id, |rt, _| rt.take_events()).unwrap_or_default();
    if !events.is_empty() {
        handle_events(wb, id, events);
    }
}

fn handle_events(wb: &mut Workbench, id: &str, events: Vec<RuntimeEvent>) {
    for ev in events {
        match ev {
            RuntimeEvent::Ready(init) => {
                let entry = wb.agent.entry(id).cloned();
                if let Some(e) = &entry
                    && let Err(msg) = registry::check_version(e, &init)
                {
                    push_extra(wb, id, Extra::Notice(msg));
                }
                if let Some(c) = wb.agent.conns.get_mut(id) {
                    c.ready = true;
                }
                let queued = wb.agent.conns.get(id).is_some_and(|c| c.queued.is_some() || c.session.is_none());
                if queued && let Err(e) = create_session(wb, id) {
                    // no session: a message that waited for it comes back
                    let waiting = wb.agent.conns.get_mut(id).is_some_and(|c| c.queued.take().is_some());
                    push_extra(wb, id, Extra::Error(e));
                    if waiting {
                        send::on_agent(wb, id, send::Event::StartFailed, Some(NOT_SENT.into()));
                    }
                }
            }
            RuntimeEvent::Failed(e) => {
                if let Some(c) = wb.agent.conns.get_mut(id) {
                    c.exited = Some(e.clone());
                    c.creating_session = false;
                }
                push_extra(wb, id, Extra::Error(e));
                send::on_agent(wb, id, send::Event::AgentExited, Some(NOT_SENT.into()));
                send::pause_all(wb, id, &format!("Waiting: {} stopped", wb.agent.display_name(id)));
            }
            RuntimeEvent::SessionReady { extras, session } => {
                // the Vault address given to this request belongs to this session from now on
                if let Some(x) = extras {
                    crate::vault::endpoint::bind(wb, id, x, &session);
                }
                let purpose = wb.agent.rt(id).and_then(|rt| rt.session(&session)).and_then(|s| s.purpose);
                // the chats this connection has had since its process started (a Codex card's "which chat" line)
                if purpose == Some(Purpose::Chat) {
                    crate::vault::endpoint::chat_ready(wb, id, &session);
                }
                if purpose == Some(Purpose::InlineEdit) {
                    inline::session_ready(wb, id, &session);
                    continue;
                }
                history::on_session_ready(wb, id, &session);
                let model = wb.agent.settings.model_for(id);
                let mut queued = None;
                let mut replaced = None;
                if let Some(c) = wb.agent.conns.get_mut(id) {
                    c.creating_session = false;
                    replaced = c.session.replace(session.clone());
                    if let Some(old) = &replaced
                        && !c.history.contains(old)
                    {
                        c.history.push(old.clone());
                    }
                    queued = c.queued.take();
                }
                // a chat replaced on this connection (or its key used again) ends for the
                // vault hub before the new one can call
                if let Some(old) = replaced {
                    crate::vault::hub::end_session(wb, id, &old);
                }
                if let Some(m) = model {
                    with_rt(wb, id, |rt, _| {
                        if rt.session(&session).is_some_and(|s| s.config_options.iter().any(|o| o.id == "model" && o.values.iter().any(|v| v.0 == m))) {
                            rt.set_config_option(&session, "model", &m);
                        }
                    });
                }
                if let Some(e) = wb.agent.settings.effort_for(id)
                    && !apply_remembered_effort(wb, id, &session, &e)
                    && let Some(c) = wb.agent.conns.get_mut(id)
                {
                    c.effort_wait.push(session.clone());
                    let extra = c.effort_wait.len().saturating_sub(8);
                    c.effort_wait.drain(..extra);
                }
                let refused = wb.agent.conns.get(id).and_then(|c| c.mode_refused.clone());
                if let Some((text, blocks)) = queued {
                    if let Some(wanted) = refused {
                        // Never a prompt in a mode the user did not confirm.
                        let mode = wb.agent.rt(id).and_then(|rt| rt.session(&session)).and_then(|s| s.mode.clone()).unwrap_or_else(|| "its own default".into());
                        let name = wb.agent.display_name(id);
                        let reported = wb.agent.rt(id).and_then(|rt| rt.session(&session)).and_then(|s| s.mode.clone());
                        if let Some(c) = wb.agent.conns.get_mut(id) {
                            c.held = Some((text, blocks));
                            c.held_mode = reported;
                        }
                        send::on_agent(wb, id, send::Event::Held, None);
                        let (wanted, mode) = (ferrum_agent::policy::reveal(&wanted), ferrum_agent::policy::reveal(&mode));
                        push_extra(
                            wb,
                            id,
                            Extra::Error(format!(
                                "{name} did not switch to the mode that asks before changes (`{wanted}`); it is in mode `{mode}`. Your message was NOT sent. Choose a mode in the mode picker (the message is sent once {name} confirms it), or run Agent: Send Held Message to send it in mode `{mode}`."
                            )),
                        );
                    } else {
                        send::on_agent(wb, id, send::Event::SessionReady, None);
                        send_queued(wb, id, &session, text, blocks);
                    }
                }
            }
            RuntimeEvent::SessionFailed { extras, error } => {
                // the Vault address given to the failed request goes
                if let Some(x) = extras {
                    crate::vault::endpoint::unbind(wb, id, x);
                }
                let mut queued = None;
                if let Some(c) = wb.agent.conns.get_mut(id) {
                    c.creating_session = false;
                    queued = c.queued.take();
                    c.creating_inline = false;
                }
                if error.contains(ferrum_agent::project_config::GATE_CHANGED) {
                    // The bridge refused to start a process: ask again; the message is
                    // sent after the decision.
                    let name = wb.agent.display_name(id);
                    if !guard::is_accepted(wb, id) {
                        push_extra(wb, id, Extra::Notice(format!("This folder's agent configuration is not the one you accepted, so Ferrum asks you again before it starts {name}.")));
                    }
                    // (in a folder accepted for good the inline request waits for the fresh check and
                    // goes on by itself)
                    if wb.agent.inline.pending && queued.is_none() && !guard::is_accepted(wb, id) {
                        inline::failed(wb, id, "Not started: this folder's agent configuration changed just now. Send again.");
                    }
                    guard::regate(wb, id, queued);
                    continue;
                }
                inline::failed(wb, id, &error);
                push_extra(wb, id, Extra::Error(error));
                if queued.is_some() {
                    send::on_agent(wb, id, send::Event::StartFailed, Some(NOT_SENT.into()));
                }
            }
            RuntimeEvent::TurnStarted { turn, session, .. } => {
                history::on_turn_started(wb, id, &session);
                wb.agent.follow.turn_started(turn);
                wb.agent.decor_dirty = true;
            }
            RuntimeEvent::TurnEnded { session, turn, stop, error } => {
                crate::scm::worktrees::on_agent_turn_end(wb);
                let inline_turn = wb.agent.rt(id).is_some_and(|rt| !is_chat_turn(rt, turn));
                if inline_turn {
                    inline::turn_ended(wb, id, &session, turn, error);
                    continue;
                }
                let at = wb.agent.rt(id).and_then(|rt| rt.session(&session)).map(|s| s.transcript.len()).unwrap_or(0);
                let (reason, ok) = match (&stop, &error) {
                    (_, Some(e)) => (format!("Stopped: {e}"), false),
                    (Some(ferrum_agent::protocol::StopReason::EndTurn), _) => ("Done".to_string(), true),
                    (Some(ferrum_agent::protocol::StopReason::Cancelled), _) => ("Stopped (cancelled)".to_string(), false),
                    (Some(ferrum_agent::protocol::StopReason::MaxTokens), _) => ("Stopped: the agent reached its output limit".to_string(), false),
                    (Some(ferrum_agent::protocol::StopReason::MaxTurnRequests), _) => ("Stopped: the agent reached its request limit for one turn".to_string(), false),
                    (Some(ferrum_agent::protocol::StopReason::Refusal), _) => ("The agent refused".to_string(), false),
                    (Some(ferrum_agent::protocol::StopReason::Other(o)), _) => (format!("Stopped: {o}"), false),
                    (None, None) => ("Done".to_string(), true),
                };
                send::on_agent(wb, id, send::Event::TurnEnded, None);
                // the queue: the next message goes when the turn ended normally (pump);
                // an error or a stop leaves it waiting for the user, saying why
                send::turn_ended(wb, id, ok, &format!("Waiting: the turn before it did not finish ({reason})"));
                if error.as_deref().is_some_and(|e| e.contains(ferrum_agent::project_config::GATE_CHANGED)) {
                    // The agent process was not restarted for this prompt: the message was
                    // not delivered. It goes back into the input box; the configuration is
                    // shown again, and the user sends it after deciding.
                    let text = wb.agent.rt(id).and_then(|rt| rt.session(&session)).and_then(|s| {
                        s.transcript.iter().rev().find_map(|t| if let ferrum_agent::runtime::TranscriptItem::User(u) = t { Some(u.clone()) } else { None })
                    });
                    if let Some(t) = text
                        && wb.agent.send.restore.is_none()
                        && !wb.agent.send.phase().holds_message()
                    {
                        wb.agent.send.restore = Some((t, Vec::new()));
                        wb.agent.send.restored += 1;
                    }
                    let name = wb.agent.display_name(id);
                    push_extra(wb, id, Extra::Notice(format!("{name} was not restarted because this folder's agent configuration is not the one you accepted. Your message was not delivered and is back in the message box.")));
                    guard::regate(wb, id, None);
                }
                wb.agent.turn_ended_ms = Some(ferrum_agent::util::now_ms());
                wb.agent.chat_catch_up_ms = None;
                wb.agent.extras.entry(extras_key(id, &session)).or_default().push((at, Extra::Stop { turn, reason, ok }));
                for c in wb.agent.cards.values_mut().filter(|c| c.conn == id && c.answer.is_none() && c.prompt.turn == Some(turn)) {
                    c.answer = Some("Withdrawn (the turn ended)".into());
                }
                end_of_turn(wb, id, turn);
                guard::turn_ended(wb, id, turn);
                crate::vault::hub::turn_ended(wb, id, turn);
                // the session's own process is gone: its chat ends for the vault hub
                if error.as_deref().is_some_and(crate::vault::hub::session_lost) {
                    crate::vault::hub::session_gone(wb, id, &session);
                }
            }
            RuntimeEvent::ModeRefused { session: _, wanted, error } => {
                log::warn!("agent {id} refused mode {wanted}: {error}");
                if let Some(c) = wb.agent.conns.get_mut(id) {
                    c.mode_refused = Some(wanted);
                }
            }
            RuntimeEvent::ModeChanged { session, mode } => {
                // Only the mode the user picked, reported by the agent for this session,
                // releases a held prompt (a mode the agent reports by itself never does);
                // it is sent in that mode or not at all.
                let reported = wb.agent.rt(id).and_then(|rt| rt.session(&session)).and_then(|s| s.mode.clone());
                let release = wb.agent.conns.get(id).is_some_and(|c| {
                    c.held.is_some() && c.session.as_deref() == Some(session.as_str()) && c.release_held.as_deref() == Some(mode.as_str()) && reported.as_deref() == Some(mode.as_str())
                });
                if release && let Some(c) = wb.agent.conns.get_mut(id) {
                    c.release_held = None;
                    c.mode_refused = None;
                    c.held_mode = None;
                    if let Some((text, blocks)) = c.held.take() {
                        send_released(wb, id, &session, text, blocks);
                    }
                }
                // Plan confirmed: the chat's waiting write cards end
                crate::vault::hub::mode_changed(wb, id, &session, &mode);
                wb.agent.chat_dirty = true;
            }
            RuntimeEvent::Steered { key, .. } => send::steered(wb, key, Ok(())),
            RuntimeEvent::SteerFailed { key, error, .. } => send::steered(wb, key, Err(error)),
            RuntimeEvent::UserModeFailed { session, mode, .. } => {
                if wb.agent.handoff.job.as_ref().is_some_and(|j| j.conn == id && j.session == session) {
                    wb.agent.handoff_failed_mode = Some((id.to_string(), session.clone()));
                }
                if let Some(c) = wb.agent.conns.get_mut(id)
                    && c.session.as_deref() == Some(session.as_str())
                    && c.release_held.as_deref() == Some(mode.as_str())
                {
                    c.release_held = None;
                }
                if wb.agent.conns.get(id).is_some_and(|c| c.held.is_some()) {
                    let name = wb.agent.display_name(id);
                    push_extra(wb, id, Extra::Error(format!("{name} did not switch to mode `{}`: your message is still held (not sent).", ferrum_agent::policy::reveal(&mode))));
                }
                wb.agent.chat_dirty = true;
            }
            RuntimeEvent::SessionChanged { session } => {
                wb.agent.chat_dirty = true;
                // a remembered effort level that waited for the agent's options
                if wb.agent.conns.get(id).is_some_and(|c| c.effort_wait.contains(&session))
                    && let Some(e) = wb.agent.settings.effort_for(id)
                    && apply_remembered_effort(wb, id, &session, &e)
                    && let Some(c) = wb.agent.conns.get_mut(id)
                {
                    c.effort_wait.retain(|s| *s != session);
                }
            }
            RuntimeEvent::PermissionNeeded(p) => {
                preload_announced(wb, id, &p.session);
                let sid = p.session.clone();
                let at = wb.agent.rt(id).and_then(|rt| rt.session(&sid)).map(|s| s.transcript.len()).unwrap_or(0);
                let pid = card_id(wb, id, p.id);
                let title = p.title.clone();
                let q = ask::QState::new(&p.questions);
                let asking = !p.questions.is_empty();
                // a request card of an agent that is not the selected one waits out of sight:
                // the toast leads to it
                let elsewhere = p.connection.is_some() && wb.agent.selected != id;
                // a limit card's Deny stops the whole chat: its toast says so
                let deny = if p.connection.as_ref().is_some_and(|c| c.limit) { "Stop" } else { "Deny" };
                wb.agent.cards.insert(pid, Card { conn: id.to_string(), prompt: p, shown_at: None, answer: None, said: None, answer_end: None, typed: String::new(), at_item: at, session: sid.clone(), expanded: false, q });
                wb.agent.extras.entry(extras_key(id, &sid)).or_default().push((at, Extra::Card(pid)));
                note_attention(wb, &pid.toast_key(), Some(pid));
                if asking && (!chat_visible(wb) || !wb.window_focused) {
                    // a question is never answered from the toast: it only leads to the card
                    let name = wb.agent.display_name(id);
                    wb.toasts.push_keyed(
                        &pid.toast_key(),
                        Level::Info,
                        &format!("{name} is asking you a question"),
                        vec![ToastAction::new("Show", "agent.showPermission", json!({ "conn": pid.conn, "id": pid.prompt.0 }))],
                        true,
                    );
                } else if !chat_visible(wb) || !wb.window_focused || elsewhere {
                    let name = wb.agent.display_name(id);
                    wb.toasts.push_keyed(
                        &pid.toast_key(),
                        Level::Warning,
                        &format!("{name} is waiting for you: {title}"),
                        vec![
                            ToastAction::new("Show Request", "agent.showPermission", json!({ "conn": pid.conn, "id": pid.prompt.0 })),
                            ToastAction::new(deny, "agent.denyPermission", json!({ "conn": pid.conn, "id": pid.prompt.0 })),
                        ],
                        true,
                    );
                }
                wb.agent.chat_dirty = true;
            }
            RuntimeEvent::PermissionSuperseded { old, new, why } => {
                let old = card_id(wb, id, old);
                // The old card is inert: its content is no longer what the agent asks.
                if let Some(c) = wb.agent.cards.get_mut(&old)
                    && c.answer.is_none()
                {
                    c.answer = Some(format!("Superseded: {why}{}", if new.is_some() { " (see the new request below)" } else { "" }));
                }
                wb.toasts.dismiss_key(&old.toast_key());
                wb.agent.chat_dirty = true;
            }
            // The Vault: the hub's tool calls (`vault::hub`: Claude Code only, re-checked here)
            // the editor tools' `open_file` (`open_file`: never the Vault's)
            RuntimeEvent::McpRequest { req, turn, server, local: false, message, .. } if server == ferrum_agent::editor_tools::SERVER_NAME => open_file::on_request(wb, id, req, turn, message),
            RuntimeEvent::McpNotification { server, .. } if server == ferrum_agent::editor_tools::SERVER_NAME => {}
            RuntimeEvent::McpCancelled { req, .. } if open_file::cancelled(wb, id, req) => {}
            RuntimeEvent::McpRequest { req, session, received, turn, server, local, tool_use, message } => {
                // how long Pause held it: the agent's wait began when the runtime received it
                let held = wb.agent.rt(id).map_or(0, |rt| rt.now_ms().saturating_sub(received));
                crate::vault::hub::on_mcp_request(wb, id, req, &session, Duration::from_millis(held), turn, &server, local, tool_use, message)
            }
            RuntimeEvent::McpNotification { session, message, .. } => crate::vault::hub::on_mcp_notification(wb, id, &session, &message),
            RuntimeEvent::McpCancelled { req, why } => crate::vault::hub::on_mcp_cancelled(wb, id, req, why),
            // the user's answer on a connection card (only `answer_connection` emits it)
            RuntimeEvent::ConnectionAnswered { prompt, card, req, choice } => crate::vault::cards::on_connection_answered(wb, id, prompt, req, &choice, &card),
            RuntimeEvent::PermissionResolved { id: pid } => {
                let pid = card_id(wb, id, pid);
                if let Some(c) = wb.agent.cards.get_mut(&pid)
                    && c.answer.is_none()
                {
                    c.answer = Some(WITHDRAWN.into());
                }
                wb.toasts.dismiss_key(&pid.toast_key());
                wb.agent.chat_dirty = true;
            }
            RuntimeEvent::Notice(n) => push_extra(wb, id, Extra::Notice(n)),
            RuntimeEvent::ExtDone { req, result } => {
                if !subagents::ext_done(wb, id, req, &result) && !customize::slash::ext_done(wb, id, req, &result) {
                    history::ext_done(wb, id, req, result)
                }
            }
            RuntimeEvent::AgentExited { info, expected } => {
                let name = wb.agent.display_name(id);
                let msg = if expected {
                    format!("{name} stopped.")
                } else {
                    format!(
                        "{name} exited unexpectedly ({}). Its partial changes stay in the turn and can be reviewed or reverted. Send a message to start it again.",
                        match (info.code, info.signal) {
                            (Some(c), _) => format!("exit code {c}"),
                            (_, Some(s)) => format!("signal {s}"),
                            _ => "no status".into(),
                        }
                    )
                };
                if let Some(c) = wb.agent.conns.get_mut(id) {
                    c.exited = Some(msg.clone());
                    c.ready = false;
                }
                for c in wb.agent.cards.values_mut().filter(|c| c.conn == id && c.answer.is_none()) {
                    c.answer = Some("Withdrawn (the agent exited)".into());
                }
                inline::failed(wb, id, &msg);
                push_extra(wb, id, Extra::Error(msg));
                if let Some(c) = wb.agent.conns.get_mut(id) {
                    c.creating_session = false;
                    c.creating_inline = false;
                }
                send::on_agent(wb, id, send::Event::AgentExited, Some(NOT_SENT.into()));
                send::pause_all(wb, id, &format!("Waiting: {} stopped", wb.agent.display_name(id)));
                wb.agent.terms.kill_all();
                crate::vault::hub::conn_ended(wb, id);
                open_file::conn_ended(wb, id);
            }
        }
    }
}

/// What the chat says when a message that was on its way comes back.
pub const NOT_SENT: &str = "Your message was not sent. It is back in the message box.";

fn send_queued(wb: &mut Workbench, id: &str, session: &str, text: String, blocks: Vec<Value>) {
    if let Err(e) = guard::send_prompt(wb, id, session, text, blocks) {
        push_extra(wb, id, Extra::Error(e));
        send::on_agent(wb, id, send::Event::PromptFailed, None);
    }
}

/// A held message the user released (a mode picked and confirmed, or Send Held Message):
/// it is on its way like any other. With another message already on its way it stays held.
fn send_released(wb: &mut Workbench, id: &str, session: &str, text: String, blocks: Vec<Value>) {
    let message = send::Message { agent: id.to_string(), text: text.clone(), blocks: blocks.clone(), attachments: Vec::new() };
    if !send::begin(wb, message, true) {
        if let Some(c) = wb.agent.conns.get_mut(id) {
            c.held = Some((text, blocks));
        }
        push_extra(wb, id, Extra::Notice("Your previous message is still being sent. The held message stays held: release it again when the first is on its way.".into()));
        return;
    }
    send_queued(wb, id, session, text, blocks);
}

/// Send a chat prompt now (`guard::send_prompt` calls this once the folder snapshot that
/// precedes it exists).
pub(crate) fn prompt_now(wb: &mut Workbench, id: &str, session: &str, text: &str, blocks: Vec<Value>, before: Option<remote::Snap>) -> Result<(), String> {
    // a Ferrum command that waited for the agent to start: it runs now, nothing is sent
    if blocks.is_empty() && customize::slash::run_in_session(wb, id, session, text) {
        if let Some(g) = wb.agent.gates.get(id) {
            g.message_sent();
        }
        send::on_agent(wb, id, send::Event::PromptSent, None);
        send::on_agent(wb, id, send::Event::TurnEnded, None);
        wb.agent.chat_dirty = true;
        return Ok(());
    }
    let r = with_rt(wb, id, |rt, _| rt.prompt_with(session, text, blocks)).unwrap_or(Err("the agent is not running".into()));
    match r {
        Ok(turn) => {
            wb.agent.turns_started += 1;
            if let Some(m) = before {
                guard::note_before(wb, id, turn, m);
            }
            // the message the user's once-only decision was for is with the agent
            if let Some(g) = wb.agent.gates.get(id) {
                g.message_sent();
            }
            send::on_agent(wb, id, send::Event::PromptSent, None);
            wb.agent.chat_dirty = true;
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Agent: Send Held Message (the user's explicit choice to send it in the mode the notice
/// named): re-validated like a release: only while the agent still reports that mode.
pub fn send_held(wb: &mut Workbench) {
    let id = wb.agent.selected.clone();
    let Some(c) = wb.agent.conns.get(&id) else { return };
    let (Some(sid), true) = (c.session.clone(), c.held.is_some()) else { return };
    let named = c.held_mode.clone();
    let now = wb.agent.rt(&id).and_then(|rt| rt.session(&sid)).and_then(|s| s.mode.clone());
    if now != named {
        let name = wb.agent.display_name(&id);
        let show = |m: &Option<String>| m.as_deref().map(ferrum_agent::policy::reveal).unwrap_or_else(|| "its own default".into());
        push_extra(
            wb,
            &id,
            Extra::Error(format!("Not sent: {name} is now in mode `{}`, not `{}` as the notice said. Choose a mode in the mode picker, or run Send Held Message again to send it in mode `{}`.", show(&now), show(&named), show(&now))),
        );
        if let Some(c) = wb.agent.conns.get_mut(&id) {
            c.held_mode = now;
        }
        return;
    }
    let Some(c) = wb.agent.conns.get_mut(&id) else { return };
    let Some((text, blocks)) = c.held.take() else { return };
    c.mode_refused = None;
    c.release_held = None;
    c.held_mode = None;
    send_released(wb, &id, &sid, text, blocks);
}

/// A chat turn ended: context audit, review data, follow / presence dimming.
fn end_of_turn(wb: &mut Workbench, id: &str, turn: TurnId) {
    let flags = {
        let Some(rt) = wb.agent.rt(id) else { return };
        let Some(t) = rt.turn(turn) else { return };
        let mut overlaps = Vec::new();
        for p in t.files.keys() {
            if let Some(d) = hostfs::doc_of(wb, p).and_then(|i| wb.docs.get(i)) {
                let o = ferrum_agent::audit::user_overlaps(&d.buffer, t.group, t.started_ms, t.ended_ms.unwrap_or(u64::MAX));
                if !o.is_empty() {
                    overlaps.push((p.clone(), o));
                }
            }
        }
        let input = ferrum_agent::audit::AuditInput { client_fs_agent: wb.agent.entry(id).is_some_and(|e| e.quirks.uses_client_fs), user_overlaps: overlaps };
        ferrum_agent::audit::audit(rt.activity(), turn, &input)
    };
    // One flag per finding (the audit can report the same finding from several entries).
    let mut uniq: Vec<AuditFlag> = Vec::new();
    for f in flags {
        match uniq.iter_mut().find(|u| u.flag == f.flag) {
            Some(u) => u.evidence.extend(f.evidence),
            None => uniq.push(f),
        }
    }
    let a = wb.agent.audits.entry((id.to_string(), turn)).or_default();
    a.flags = uniq;
    wb.agent.review.invalidate();
    wb.agent.follow.turn_ended();
    wb.agent.decor_dirty = true;
    wb.agent.chat_dirty = true;
}

// ---------------------------------------------------------------- reload hooks

/// The document store is about to apply a reload: the agent's context if it is the agent's.
pub fn reload_context(wb: &mut Workbench, doc: crate::docs::DocId, new: &ferrum_text::Buffer) -> Option<attribution::ReloadToken> {
    if wb.agent.conns.is_empty() {
        return None;
    }
    attribution::reload_context(wb, doc, &new.text())
}

// ---------------------------------------------------------------- commands

fn register_commands(wb: &mut Workbench) {
    let c = &mut wb.commands;
    c.register(Command::new("workbench.action.chat.open", "Open Chat", |wb, cx, _| open_chat(wb, cx)).category("Chat"));
    // The title bar's Chat button: shows the chat (focused), or hides the Secondary Side Bar
    // when the chat is what it shows.
    c.register(Command::new("workbench.action.chat.toggle", "Toggle Chat", |wb, cx, _| toggle_chat(wb, cx)).category("Chat"));
    c.register(Command::new("workbench.action.chat.close", "Hide Chat", |wb, cx, _| hide_chat(wb, cx)).category("Chat"));
    // with {"agent": "<id>"}: a new chat with that agent; with no argument: the agent menu at the + button
    // (nothing starts until a row is picked; `new_chat` itself is what the flows of Agent Mode call)
    c.register(
        Command::new("workbench.action.chat.newChat", "New Chat", |wb, cx, a| match a.get("agent").and_then(Value::as_str) {
            Some(id) => new_chat_with(wb, cx, id),
            None => open_menu_by_command(wb, cx),
        })
        .category("Chat"),
    );
    c.register(Command::new("workbench.action.chat.history", "Show Chats...", |wb, cx, _| chat::show_history(wb, cx)).category("Chat"));
    c.register(Command::new("workbench.action.chat.filterHistoryByAgent", "Filter History by Agent...", |wb, cx, _| history::filter_by_agent(wb, cx)).category("Chat"));
    c.register(Command::new("workbench.action.chat.attachFile", "Attach File...", |wb, cx, _| chat::attach_file(wb, cx)).category("Chat"));
    c.register(Command::new("workbench.action.chat.attachSelection", "Attach Selection", |wb, cx, _| chat::attach_selection(wb, cx)).category("Chat"));
    c.register(Command::new("workbench.action.chat.selectAgent", "Select Agent...", |wb, cx, _| open_menu_by_command(wb, cx)).category("Chat"));
    c.register(Command::new("workbench.action.chat.addAgent", "Add Agent...", |wb, _cx, _| added::show_add(wb)).category("Chat"));
    // the Show of the notice about skipped custom agents: the user settings at their list
    c.register(
        Command::new("workbench.action.chat.manageCustomAgents", "Manage Custom Agents...", |wb, cx, _| termchat::form::open_user_settings_at(wb, cx, "ferrum.agent.customAgents"))
            .category("Chat")
            .hidden(),
    );
    c.register(Command::new("workbench.action.chat.chooseAgent", "Choose Agent...", |wb, cx, _| welcome::reopen(wb, cx)).category("Chat"));
    c.register(Command::new("workbench.action.chat.learnMore", "Learn More About Agents in Ferrum", |wb, cx, _| chat::learn_more(wb, cx)).category("Chat"));
    c.register(
        Command::new("agent.test.welcome", "Welcome Action (test)", |wb, cx, a| {
            // Scripted tests: the welcome's actions by name (the view's buttons call the same functions).
            let id = a.get("agent").and_then(Value::as_str).unwrap_or("").to_string();
            match a.get("do").and_then(Value::as_str).unwrap_or("") {
                "pick" => welcome::pick(wb, cx, &id),
                "signIn" => welcome::sign_in(wb, cx, &id),
                "signedIn" | "checkAgain" => welcome::check_again(wb, &id),
                "installPage" => welcome::open_install_page(wb, &id),
                "back" => welcome::back(wb),
                _ => {}
            }
        })
        .test_only(),
    );
    c.register(Command::new(history_tab::ACTION, "History Tab Action", history_tab::action).hidden());
    c.register(Command::new("workbench.action.chat.selectMode", "Select Mode...", |wb, cx, _| chat::pick_mode(wb, cx)).category("Chat"));
    c.register(Command::new("workbench.action.chat.selectEffort", "Select Effort...", |wb, cx, _| chat::pick_option(wb, cx, "effort")).category("Chat"));
    c.register(Command::new("workbench.action.chat.selectModel", "Select Model...", |wb, cx, _| chat::pick_model(wb, cx)).category("Chat"));
    c.register(
        Command::new("workbench.action.chat.submit", "Send", |wb, cx, a| {
            let text = a.get("text").and_then(Value::as_str).map(str::to_string);
            chat::submit_from_view(wb, cx, text);
        })
        .category("Chat"),
    );
    c.register(
        Command::new("workbench.action.chat.sendNow", "Send Now (Into the Running Turn)", |wb, cx, a| {
            let text = a.get("text").and_then(Value::as_str).map(str::to_string);
            chat::submit_now_from_view(wb, cx, text);
        })
        .category("Chat"),
    );
    c.register(
        Command::new("agent.test.queueAction", "Queued Message Action (test)", |wb, _cx, a| {
            // Scripted tests only: a queued message's Edit / Remove / Send / Send Now (by
            // position in the queue).
            let i = a.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
            let Some(k) = wb.agent.send.queued.get(i).map(|q| q.key) else { return };
            let act = match a.get("action").and_then(Value::as_str) {
                Some("edit") => send::QueueAction::Edit,
                Some("remove") => send::QueueAction::Remove,
                Some("send") => send::QueueAction::Send,
                _ => send::QueueAction::SendNow,
            };
            send::act(wb, k, act);
        })
        .test_only(),
    );
    c.register(Command::new("workbench.action.chat.cancel", "Stop", |wb, _cx, _| {
        cancel(wb);
    })
    .category("Chat"));
    c.register(Command::new("agent.stop", "Stop", |wb, _cx, _| {
        cancel(wb);
    })
    .category("Agent"));
    c.register(Command::new("agent.sendHeldMessage", "Send Held Message in the Current Mode", |wb, _cx, _| send_held(wb)).category("Agent"));
    c.register(Command::new("agent.discardHeldMessage", "Discard Held Message", |wb, _cx, _| {
        let id = wb.agent.selected.clone();
        if let Some(c) = wb.agent.conns.get_mut(&id) {
            c.held = None;
            c.release_held = None;
            c.held_mode = None;
        }
        wb.agent.chat_dirty = true;
    })
    .category("Agent"));
    c.register(Command::new("agent.pause", "Pause Before Next Action", |wb, _cx, _| run_control(wb, "pause")).category("Agent"));
    c.register(Command::new("agent.step", "Allow One Action, Then Pause", |wb, _cx, _| run_control(wb, "step")).category("Agent"));
    c.register(Command::new("agent.resume", "Resume", |wb, _cx, _| run_control(wb, "resume")).category("Agent"));
    c.register(Command::new("agent.followInSideGroup", "Follow in Side Group", |wb, cx, _| follow::set_mode(wb, cx, follow::Mode::Side)).category("Agent"));
    c.register(Command::new("agent.followPeek", "Follow in Peek", |wb, cx, _| follow::set_mode(wb, cx, follow::Mode::Peek)).category("Agent"));
    c.register(Command::new("agent.followOff", "Stop Following", |wb, cx, _| follow::set_mode(wb, cx, follow::Mode::Off)).category("Agent"));
    c.register(Command::new("agent.toggleFollow", "Toggle Follow Agent", |wb, cx, _| follow::toggle(wb, cx)).category("Agent"));
    c.register(Command::new("agent.resumeFollowing", "Resume Following", |wb, cx, _| follow::resume(wb, cx)).category("Agent"));
    c.register(Command::new("agent.reviewLastTurn", "Review Last Turn", |wb, cx, _| review::open_last(wb, cx)).category("Agent"));
    c.register(Command::new("agent.revertTurn", "Revert This Turn", review::revert_turn_cmd).category("Agent"));
    c.register(Command::new("agent.keepTurn", "Keep Changes of This Turn", review::keep_turn_cmd).category("Agent"));
    c.register(Command::new("agent.revertFile", "Revert File (Agent Turn)", review::revert_file_cmd).category("Agent").hidden());
    c.register(Command::new("agent.revertHunk", "Revert Hunk (Agent Turn)", review::revert_hunk_cmd).category("Agent").hidden());
    c.register(Command::new("agent.deleteCreatedFiles", "Delete Files the Agent Created", review::delete_created_cmd).category("Agent"));
    c.register(Command::new("agent.replayTurn", "Replay Turn", review::replay_cmd).category("Agent"));
    c.register(Command::new("agent.refreshAgents", "Check Installed Agents", |wb, _cx, _| {
        ensure_detect(wb, true);
        wb.agent.chat_dirty = true;
    })
    .category("Agent"));
    c.register(Command::new("inlineChat.start", "Start in Editor", |wb, cx, _| inline::start(wb, cx)).category("Inline Chat"));
    c.register(Command::new("inlineChat.accept", "Accept Changes", |wb, cx, _| inline::accept(wb, cx)).category("Inline Chat"));
    c.register(Command::new("inlineChat.discard", "Discard", |wb, cx, _| inline::discard(wb, cx)).category("Inline Chat"));
    c.register(Command::new("inlineChat.regenerate", "Regenerate", |wb, cx, _| inline::regenerate(wb, cx)).category("Inline Chat"));
    c.register(
        Command::new("agent.showPermission", "Show Permission Request", |wb, cx, a| {
            let id = card_from_args(wb, a);
            // a card of another agent's chat on screen of its connection: that chat is shown
            // (showing answers nothing)
            if let Some(c) = id.and_then(|id| wb.agent.cards.get(&id))
                && c.answer.is_none()
                && c.conn != wb.agent.selected
                && wb.agent.conns.get(&c.conn).is_some_and(|k| k.session.as_deref() == Some(c.session.as_str()))
            {
                wb.agent.selected = c.conn.clone();
                wb.agent.choice = None;
                wb.agent.chat_dirty = true;
            }
            open_chat(wb, cx);
            wb.agent.focus_input = false;
            wb.agent.focus_card = id;
        })
        .hidden(),
    );
    c.register(
        Command::new("agent.denyPermission", "Deny Permission Request", |wb, _cx, a| {
            // Deny always answers Deny (the agent's reject-once option, else `cancelled`),
            // never an option chosen by position.
            if let Some(id) = card_from_args(wb, a) {
                answer(wb, id, &Choice::Deny);
            }
        })
        .hidden(),
    );
    c.register(Command::new(chat::COPY_SELECTION, "Copy", |wb, cx, _| chat::copy_selection(wb, cx)).category("Chat"));
    c.register(Command::new(chat::COPY_MESSAGE, "Copy Message", |wb, cx, a| chat::copy_message(wb, cx, a.get("text").and_then(Value::as_str).map(str::to_string))).category("Chat"));
    c.register(Command::new(chat::SELECT_ALL, "Select All", |wb, cx, _| chat::select_all(wb, cx)).category("Chat"));
    c.register(
        Command::new("agent.copyText", "Copy", |_wb, cx, a| {
            if let Some(t) = a.get("text").and_then(Value::as_str) {
                cx.clipboard_set(t.to_string());
            }
        })
        .hidden(),
    );
    c.register(
        // Scripted tests only: the configuration check before the next `n` process starts of
        // the default agent refuses as if the folder had changed in between (the refusal
        // loop of an accepted decision that was refused again).
        Command::new("agent.test.refuseStarts", "Refuse Agent Starts (test)", |wb, _cx, a| {
            let n = a.get("n").and_then(Value::as_u64).unwrap_or(1) as u32;
            wb.agent.test_refuse_starts = n;
            for g in wb.agent.gates.values() {
                g.force_refusals.store(n, std::sync::atomic::Ordering::SeqCst);
            }
        })
        .test_only(),
    );
    c.register(
        // Scripted tests only: the bridge of the live connection `agent` refused to start a
        // process because the folder's configuration changed (`GATE_CHANGED`, as a turn that
        // ended with it reports), with no message waiting: the gate asks again (a live connection that asked again behind a terminal question).
        Command::new("agent.test.regate", "Ask the Gate Again (test)", |wb, _cx, a| {
            if let Some(id) = a.get("agent").and_then(Value::as_str).filter(|id| wb.agent.conns.get(*id).is_some_and(|c| c.exited.is_none())) {
                let id = id.to_string();
                guard::regate(wb, &id, None);
                wb.agent.chat_dirty = true;
            }
        })
        .test_only(),
    );
    // scripted tests: end the selected agent's connection (stdin closed, as a bridge or agent
    // that goes away), so the app sees the agent exit
    c.register(
        Command::new("agent.test.endConnection", "End Agent Connection (test)", |wb, _cx, _| {
            let id = wb.agent.selected.clone();
            if let Some(rt) = wb.agent.rt(&id) {
                rt.connection().begin_stop();
            }
        })
        .test_only(),
    );
    // scripted tests: `n` snapshots on the window's agent host that nobody releases
    // (`{"n": 16}`), so the server bounds its slots and drops its oldest
    c.register(
        Command::new("agent.test.fillSnapshots", "Take Unkept Host Snapshots (test)", |wb, _cx, a| {
            let n = a.get("n").and_then(Value::as_u64).unwrap_or(16);
            if let Some(r) = hostfs::remote(wb).cloned() {
                let waker = wb.waker.clone();
                let _ = std::thread::Builder::new().name("ferrum-agent-test-fill".into()).spawn(move || {
                    // (each also carries the slots let go so far, as any snapshot message does)
                    for _ in 0..n {
                        let _ = r.snapshot(None, false);
                    }
                    waker();
                });
            }
        })
        .test_only(),
    );
    c.register(
        Command::new("agent.test.expandCard", "Expand Permission Card (test)", |wb, _cx, a| {
            if let Some(id) = card_from_args(wb, a)
                && let Some(c) = wb.agent.cards.get_mut(&id)
            {
                c.expanded = !c.expanded;
                wb.agent.chat_dirty = true;
            }
        })
        .test_only(),
    );
    c.register(
        Command::new("agent.test.answer", "Answer Permission (test)", |wb, _cx, a| {
            // Scripted tests only: bypasses the card's input guard on purpose to test the runtime path.
            // `"sig"`: the signature the answer carries (another card's, to test the refusal);
            // `"sigOf"`: the signature of the card with that prompt id.
            let idx = a.get("option").and_then(Value::as_u64).unwrap_or(0) as usize;
            let Some(id) = card_from_args(wb, a) else { return };
            if let Some(ch) = wb.agent.cards.get(&id).and_then(|c| c.prompt.options.get(idx)).map(|o| o.choice.clone()) {
                let of = a.get("sigOf").and_then(Value::as_u64).map(|p| wb.agent.cards.iter().filter(|(k, _)| k.prompt.0 == p).max_by_key(|(k, _)| k.conn).map_or(0, |(_, c)| c.prompt.sig));
                let sig = a.get("sig").and_then(Value::as_u64).or(of).or_else(|| wb.agent.cards.get(&id).map(|c| c.prompt.sig));
                answer_shown(wb, id, &ch, sig);
            }
        })
        .test_only(),
    );
    c.register(
        Command::new("agent.test.typeConfirm", "Type Into a Request Card (test)", |wb, _cx, a| {
            // Scripted tests only: what typing into a protected write's field does (the
            // field is painted by the card): the text replaces the field's, and the card's
            // input guard starts again.
            let Some(id) = card_from_args(wb, a) else { return };
            let text = a.get("text").and_then(Value::as_str).unwrap_or_default().to_string();
            let now = wb.clock.now();
            if let Some(c) = wb.agent.cards.get_mut(&id)
                && c.answer.is_none()
                && c.prompt.connection.as_ref().is_some_and(|k| k.typed_env.is_some())
            {
                c.typed = text;
                if c.shown_at.is_some() {
                    c.shown_at = Some(now);
                }
                wb.agent.chat_dirty = true;
            }
        })
        .test_only(),
    );
    c.register(
        Command::new("agent.test.skewClock", "Move the Runtime Clock Ahead (test)", |_wb, _cx, a| {
            // Scripted tests only: every runtime's clock (taken in test mode only) runs `ms`
            // ahead from now on, e.g. a call held by Pause for longer than the agent waits.
            let ms = a.get("ms").and_then(Value::as_u64).unwrap_or(0);
            TEST_CLOCK_SKEW.store(ms, std::sync::atomic::Ordering::Relaxed);
        })
        .test_only(),
    );
    c.register(
        Command::new("agent.test.cardMode", "Card Mode Button (test)", |wb, cx, a| {
            // Scripted tests only: the card's mode button past its input guard.
            let Some(id) = card_from_args(wb, a) else { return };
            let cm = match a.get("action").and_then(Value::as_str) {
                Some("auto") => modes::CardMode::SwitchToAuto,
                _ => modes::CardMode::AllowEdits,
            };
            modes::answer_with_mode(wb, cx, id, cm);
        })
        .test_only(),
    );
    c.register(
        Command::new("agent.test.chooseMode", "Choose Mode (test)", |wb, cx, a| {
            // Scripted tests only: what picking a mode in the picker does.
            let id = wb.agent.selected.clone();
            let Some(sid) = wb.agent.conns.get(&id).and_then(|c| c.session.clone()) else { return };
            if let Some(m) = a.get("mode").and_then(Value::as_str) {
                modes::choose(wb, cx, &id, &sid, m);
            }
        })
        .test_only(),
    );
    c.register(Command::new("agent.setFolderDefaultMode", "Set Default Mode for This Folder...", modes::pick_folder_default_cmd).category("Agent"));
}

// ---------------------------------------------------------------- dump

pub fn dump(wb: &Workbench) -> Value {
    let a = &wb.agent;
    let conns: Vec<Value> = a
        .conns
        .values()
        .map(|c| {
            let rt = c.rt.as_ref();
            let sess = rt.zip(c.session.as_ref()).and_then(|(rt, s)| rt.session(s));
            let turns: Vec<Value> = rt
                .map(|rt| {
                    rt.turns()
                        .iter()
                        .filter(|t| is_chat_turn(rt, t.id))
                        .map(|t| {
                            json!({
                                "id": t.id.0,
                                "group": crate::workbench::history::group_str(t.group),
                                "running": t.is_running(),
                                "stop": t.stop.as_ref().map(|s| format!("{s:?}")),
                                "error": t.error,
                                "files": t.files.keys().map(|p| p.display().to_string()).collect::<Vec<_>>(),
                                "flags": a.audits.get(&(c.id.clone(), t.id)).map(|x| x.flags.iter().map(|f| format!("{:?}", f.flag).split([' ', '{']).next().unwrap_or("").to_string()).collect::<Vec<_>>()).unwrap_or_default(),
                                "notes": a.audits.get(&(c.id.clone(), t.id)).map(|x| x.notes.clone()).unwrap_or_default(),
                                "scanned": guard::unannounced(wb, &c.id, t.id).is_some(),
                                "approx": wb.agent.scans.approx.contains(&(c.id.clone(), t.id)),
                                "unannounced": guard::unannounced(wb, &c.id, t.id).map(|(v, _)| v.iter().map(|u| json!({"path": u.path.display().to_string(), "change": u.change, "dangerous": u.dangerous.is_some(), "why": u.dangerous})).collect::<Vec<_>>()),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            json!({
                "id": c.id,
                "ready": c.ready,
                "exited": c.exited,
                "creatingSession": c.creating_session,
                "session": c.session,
                "held": c.held.as_ref().map(|h| h.0.clone()),
                "history": c.history,
                "mode": sess.and_then(|s| s.mode.clone()),
                "modes": sess.map(|s| s.modes.clone()),
                "configOptions": sess.map(|s| s.config_options.iter().map(|o| json!({"id": o.id, "current": o.current, "values": o.values.iter().map(|v| v.0.clone()).collect::<Vec<_>>()})).collect::<Vec<_>>()),
                "transcript": sess.map(|s| s.transcript.iter().enumerate().map(|(i, t)| match t {
                    ferrum_agent::runtime::TranscriptItem::User(x) => json!({"user": x}),
                    ferrum_agent::runtime::TranscriptItem::Agent { text, .. } => json!({"agent": text.chars().take(4000).collect::<String>()}),
                    ferrum_agent::runtime::TranscriptItem::Thought { text, .. } => json!({"thought": text.chars().take(400).collect::<String>()}),
                    // `source`: the row is painted from Ferrum's record of the call, or it is the agent's report
                    ferrum_agent::runtime::TranscriptItem::Tool(id) => json!({"tool": id, "title": s.tool_calls.get(id).and_then(|t| t.title.as_deref()).map(crate::vault::cards::one_line), "status": s.tool_calls.get(id).and_then(|t| t.status.as_ref()).map(|x| format!("{x:?}")),
                        "source": if c.session.as_deref().and_then(|sid| crate::vault::hub::claim(wb, &c.id, sid, id, i)).is_some() { "ferrum" } else { "agent" }}),
                }).collect::<Vec<_>>()),
                // the subagents, by the id of the tool call that started each
                "subagents": sess.map(|s| s.subagents.iter().map(|(id, r)| (id.clone(), json!({
                    "state": r.state.as_str(),
                    "label": r.label(),
                    "background": r.background,
                    "endUnknown": r.end_unknown,
                    "stoppable": r.can_stop(),
                    "description": r.description,
                    "subagentType": r.subagent_type,
                    "steps": r.steps.iter().collect::<Vec<_>>(),
                    "droppedSteps": r.dropped_steps,
                    "answerLen": r.answer.len(),
                    "startedMs": r.started_ms,
                    "endedMs": r.ended_ms,
                    "taskId": r.task_id,
                }))).collect::<serde_json::Map<String, Value>>()),
                "usage": sess.and_then(|s| s.usage),
                "plan": sess.map(|s| s.plan.iter().map(|p| json!([p.content, p.status])).collect::<Vec<_>>()),
                "turns": turns,
                "runState": rt.map(|rt| format!("{:?}", rt.run_state())),
                "activity": rt.map(|rt| rt.activity().entries().len()),
                "stats": rt.map(|rt| { let s = rt.connection().stats(); json!({"wakes": s.wakes, "in": s.messages_in, "ticks": s.ticks, "coalesced": s.coalesced}) }),
            })
        })
        .collect();
    // where the agents of this window run (a WSL window: inside the distribution)
    let remote_v = json!({
        "host": host_label(wb),
        "unavailableKind": unavailable(wb).map(|u| u.name()),
        "error": a.remote_error,
        "open": a.remote.is_some(),
        "label": a.remote.as_ref().map(|r| r.label.clone()),
        "root": a.remote.as_ref().map(|r| r.root.display().to_string()),
        "home": a.remote.as_ref().and_then(|r| r.home.as_ref().map(|h| h.display().to_string())),
        "requests": a.remote.as_ref().map(|r| r.host.requests()),
        "facts": a.remote.as_ref().map(|r| r.facts.count()),
        "factMisses": a.remote.as_ref().map(|r| r.facts.misses.load(std::sync::atomic::Ordering::Relaxed)),
        "factFetches": a.remote.as_ref().map(|r| r.facts.fetches.load(std::sync::atomic::Ordering::Relaxed)),
        "factPaths": a.remote.as_ref().map(|r| r.facts.fetched_paths.load(std::sync::atomic::Ordering::Relaxed)),
    });
    json!({
        "installed": a.installed,
        "selected": a.selected,
        "autoModeAccepted": a.settings.auto_mode_accepted,
        "startMode": modes::start_mode(wb, &a.selected),
        "enabled": a.settings.enabled,
        "unavailable": unavailable_reason(wb),
        "remote": remote_v,
        "avail": a.avail.iter().map(|(k, v)| (k.clone(), Value::from(format!("{v:?}")))).collect::<serde_json::Map<String, Value>>(),
        "availKind": a.avail.iter().map(|(k, v)| (k.clone(), Value::from(match v { Avail::Unknown => "unknown", Avail::Detecting => "detecting", Avail::Ready { .. } => "ready", Avail::NotInstalled { .. } => "notInstalled", Avail::Refused { .. } => "refused", Avail::NotSignedIn { .. } => "notSignedIn" }))).collect::<serde_json::Map<String, Value>>(),
        "detecting": a.detect_rx.is_some(),
        "detectRuns": a.detect_runs,
        "conns": conns,
        "handoff": handoff::state(wb),
        "cards": a.cards.values().map(|c| json!({
            "id": c.prompt.id.0, "conn": c.conn, "session": c.session, "expanded": c.expanded, "title": c.prompt.title, "facts": c.prompt.facts, "claims": c.prompt.claims,
            "options": c.prompt.options.iter().map(|o| o.label.clone()).collect::<Vec<_>>(),
            "kinds": c.prompt.options.iter().map(|o| o.choice.key()).collect::<Vec<_>>(),
            "checked": c.prompt.facts, "reported": c.prompt.claims,
            "toolCall": c.prompt.tool_call, "diff": chat::card_diff(c).iter().map(|l| l.0.clone()).collect::<Vec<_>>(),
            "diffSource": match c.prompt.diff_source { ferrum_agent::runtime::DiffSource::Ferrum => "ferrum", ferrum_agent::runtime::DiffSource::Agent => "agent", ferrum_agent::runtime::DiffSource::None => "none" },
            "default": c.prompt.default_option, "dangerous": c.prompt.dangerous, "agentSide": c.prompt.agent_side,
            "answer": c.answer, "shown": c.shown_at.is_some(),
            "questions": c.prompt.questions.iter().map(|q| q.question.clone()).collect::<Vec<_>>(),
            "picked": c.q.picked, "otherOn": c.q.other_on, "other": c.q.other, "summary": c.q.summary,
            "notShown": chat::card_shown(wb, c).0, "diffLinesShown": chat::card_shown(wb, c).1,
            "offered": chat::card_options(&c.prompt, &c.conn).iter().map(|o| o.0.clone()).collect::<Vec<_>>(),
            "modeButtons": modes::card_modes(wb, c).iter().map(|m| m.label()).collect::<Vec<_>>(),
            "modeNote": modes::card_note(&modes::card_modes(wb, c)),
            // a Vault request card: what it shows (agent text revealed, never a key)
            "connection": c.prompt.connection.as_deref().map(|k| json!({
                "reference": k.reference, "method": k.method, "url": k.url, "protected": k.protected, "write": k.write,
                "limit": k.limit, "typed": k.typed_env.as_ref().map(|_| c.typed.clone()), "typedOk": k.typed_env.as_ref().map(|e| *e == c.typed),
                "bodyLines": k.body.len(), "hiddenLines": k.body.len() - crate::vault::cards::shown_lines(k, c.expanded),
                "moreFact": crate::vault::cards::more_lines_fact(k, c.expanded),
                "ended": c.answer.is_some(), "body": k.body, "headers": k.headers, "deletes": k.deletes, "rpcId": k.rpc_id,
            })),
        })).collect::<Vec<_>>(),
        "slash": a.slash.dump(),
        "extras": a.extras.iter().map(|(k, v)| (k.clone(), Value::from(v.iter().map(|(i, e)| format!("{i}:{e:?}")).collect::<Vec<_>>()))).collect::<serde_json::Map<String, Value>>(),
        "attribution": a.attribution.dump(),
        "kept": a.kept.len(),
        "saves": a.saves.iter().map(|s| json!({"path": s.path.display().to_string(), "how": s.how})).collect::<Vec<_>>(),
        "savedCount": a.saves.len(),
        "attach": chat::attach_dump(wb),
        "terminals": a.terms.len(),
        "terminal": termchat::dump(wb),
        "follow": follow::dump(wb),
        "review": review::dump(wb),
        "inline": inline::dump(wb),
        "openFile": open_file::dump(wb),
        "chatFrames": a.chat_frames,
        "chatBehind": a.chat_behind,
        "pulse": {"step": a.pulse, "armed": wb.timers.list.iter().any(|t| t.1 == subagents::TIMER_PULSE)},
        "chatCatchUpMs": a.chat_catch_up_ms,
        "rssKb": std::fs::read_to_string("/proc/self/status").ok().and_then(|s| s.lines().find(|l| l.starts_with("VmRSS:")).and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())),
        "chatSkipped": a.chat_skipped,
        "chatPaints": a.chat_paints,
        "eventsLeft": a.events_left,
        "subagentStops": a.subagent_stops.len(),
        "attention": a.attention.keys().collect::<Vec<_>>(),
        "chatVisible": chat_visible(wb),
        "awaySince": a.away_since,
        "catchup": a.catchup.as_ref().map(|(_, c)| json!({
            "filesRead": c.files_read, "filesEdited": c.files_edited, "commandsRun": c.commands_run, "commandsFailed": c.commands_failed,
            "flags": c.flags, "claimedOnly": c.claimed_only, "text": chat::catchup_text(c),
        })),
        "caps": a.entries.iter().map(|e| (e.id.clone(), Value::from(caps(wb, &e.id).summary))).collect::<serde_json::Map<String, Value>>(),
        "status": wb.status.get(status::ID).map(|s| s.text.clone()),
        "lastError": a.last_error,
        "gate": json!({
            "dialogs": a.project.dialogs,
            "withdrawn": a.project.withdrawn,
            "gaveUp": a.project.gave_up,
            "scans": a.project.scans,
            "spawnChecks": a.gates.values().map(|g| g.checks.load(std::sync::atomic::Ordering::Relaxed)).sum::<u64>(),
            "spawnRefused": a.gates.values().map(|g| g.refused.load(std::sync::atomic::Ordering::Relaxed)).sum::<u64>(),
            // the search for nested instruction files: walks made, the last one's wall time,
            // and the last check's wall time (the cost a message waits for)
            "walks": a.walks.walks.load(std::sync::atomic::Ordering::Relaxed),
            "lastWalkUs": a.walks.last_walk_us.load(std::sync::atomic::Ordering::Relaxed),
            "lastCheckUs": a.gates.values().map(|g| g.last_scan_wall_us.load(std::sync::atomic::Ordering::Relaxed)).max().unwrap_or(0),
            "rechecks": a.scans.rechecks,
        }),
        "snapshots": guard::snapshot_stats(wb),
        "turnsStarted": a.turns_started,
        "send": send::dump(wb),
        "customize": customize::dump(wb),
        "welcome": welcome::dump(wb),
        "unavailableKind": unavailable(wb).map(|u| u.name()),
        "unsupported": a.unsupported,
        "intro": a.entries.iter().map(|e| (e.id.clone(), Value::from(intro(wb, &e.id)))).collect::<serde_json::Map<String, Value>>(),
        "learnMoreOpened": a.learn_more_opened,
        "threadsAlive": a.conns.len(),
        // Threads of this process that belong to agents (Linux; read only when dumped).
        "agentThreads": std::fs::read_dir("/proc/self/task").map(|d| d.flatten().filter(|t| std::fs::read_to_string(t.path().join("comm")).is_ok_and(|c| c.starts_with("acp-") || c.starts_with("ferrum-agent"))).count()).unwrap_or(0),
        "view": chat::dump_view(wb),
        "history": history::dump(wb),
    })
}

/// `when` keys: chat / inline chat state.
pub fn context_keys(wb: &Workbench, k: &mut crate::keymap::ContextKeys) {
    k.set("inlineChatVisible", wb.agent.inline.visible);
    k.set("inlineChatHasProposal", wb.agent.inline.has_proposal);
    k.set("inlineChatHasProvider", wb.agent.installed && wb.agent.settings.enabled);
    k.set("chatIsRunning", wb.agent.any_running());
}

#[cfg(test)]
mod display_name_tests {
    use super::AgentService;
    use ferrum_agent::registry;

    /// An agent id with no entry (a removed agent's, from the chat index: untrusted)
    /// is printed revealed, and never as a built-in's name; the built-ins and configured agents are
    /// printed as their entries say.
    #[test]
    fn a_missing_agent_never_reads_as_a_builtin() {
        // built in one initializer (clippy field_reassign_with_default)
        let a = AgentService { entries: registry::with_user_agents(registry::builtin(), &serde_json::json!({"agent.customAgents": [{"id": "zeta", "name": "Zeta", "command": "zeta"}]})), ..Default::default() };
        assert_eq!(a.display_name("claude-code"), "Claude Code");
        assert_eq!(a.display_name("codex"), "Codex");
        assert_eq!(a.display_name("zeta"), "Zeta");
        assert_eq!(a.display_name("gone"), "gone");
        for id in ["Claude Code", "claude code", "codex ", "CODEX", "\u{0421}laude Code", "C0dex"] {
            let n = a.display_name(id);
            assert!(n.ends_with(" (custom)"), "{id:?}: {n}");
            assert!(n != "Claude Code" && n != "Codex", "{id:?}");
        }
        // revealed: a hidden character is shown as its escape
        assert_eq!(a.display_name("ze\u{202e}ta"), "ze\\u{202e}ta");
        // with no entries at all a built-in's own id is not called custom
        let empty = AgentService::default();
        assert_eq!(empty.display_name("codex"), "codex");
        assert_eq!(empty.display_name("claude-code"), "claude-code");
    }
}

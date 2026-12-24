//! The Chat view in the Secondary Side Bar (VS Code's Copilot Chat layout): title row
//! "CHAT" with New Chat / History / Follow / Review actions, the transcript (streamed
//! Markdown with highlighted code blocks, collapsible thoughts, tool-call rows with
//! expandable diff / output, plan, stop reasons and errors, permission cards), the
//! ACTIVITY section, the run-control row, Peek, and the input (multi-line; Enter sends,
//! Shift+Enter newline, Up recalls history, `@` attaches a file) with the agent / mode /
//! model pickers and Send / Stop.
//!
//! Everything is keyboard-reachable: Tab / Shift+Tab walk every button and row, Enter /
//! Space activate, Escape stops the turn (or returns to the input). The transcript is
//! virtualised (heights cached, only visible rows painted); the service coalesces repaints.
//!
//! Permission cards follow the app's dialog rules (`modal.rs`): Deny is the default; for
//! 400 ms after the card first appears on screen every key and click on it is ignored;
//! an allow option is taken by Enter only after a focus move made after that guard, or by
//! a click whose press came after it. "Always" options are never offered for dangerous
//! actions. What Ferrum computed (real paths, the exact command, the diff, why it asks) is
//! shown apart from what the agent says.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ferrum_agent::activity::{Entry, Kind, Provenance, Status, TurnId};
use ferrum_agent::audit::Flag;
use ferrum_agent::protocol::{PermissionKind, ToolContent, ToolKind, ToolStatus};
use ferrum_agent::runtime::{Choice, TranscriptItem};
use ferrum_gfx::{Color, Cx, Event, FontId, Key, MouseButton, Point, Rect, Scene, ShapedLine, TextStyle};
use serde_json::{Value, json};

mod ask;
pub(crate) mod at_files;
mod centre;
mod links;
mod run_code;
mod select;
mod subagent;
mod turn_card;

use super::{CardId, Extra, VIEW_ID};
use select::{RowKey, SelLine, SelPress, SelRow, Sel, Span, Src};
use crate::icons::{self, Icon};
use crate::keymap::ContextKeys;
use crate::lsp::markdown;
use crate::quick_input::QuickItem;
use crate::view_kit::{self, TextArea};
use crate::workbench::views::SidebarView;
use crate::workbench::{OpenOptions, Workbench};

#[derive(Clone, Debug, PartialEq)]
enum Act {
    NewChat,
    /// The header's `···`: a menu with Follow Agent, Review Changes, Start Fresh with
    /// Handoff (with a session) and Hide Chat.
    More,
    /// The composer's context gauge: opens the context popover.
    Gauge,
    /// The context popover's "Start Fresh with Handoff" (the only way the gauge hands off).
    GaugeHandoff,
    /// The context popover's close button.
    GaugeClose,
    /// A handed-off chat's banner: open its document.
    OpenHandoff(PathBuf),
    /// The header's History tab: the chat list in the panel (`history_tab.rs`).
    History,
    /// The header's Chat tab while the History tab shows: back to the chat.
    ChatTab,
    /// The header's eye, shown while following: toggles following.
    Follow,
    ReviewTab,
    Input,
    Send,
    Stop,
    Pause,
    Step,
    Resume,
    PickMode,
    PickModel,
    /// One of the agent's other select config options (effort and the like), by its id.
    PickOption(String),
    /// The inline "Start a chat with..." choice: this agent.
    ChooseAgent(String),
    /// Close the handoff's agent choice (the document stays for later).
    CancelChoice,
    /// "+ Add another agent" (the agents installed but not added: `added.rs`).
    AddAgent,
    /// "Add a terminal agent..." (the form in the chat's body).
    AddTerminalAgent,
    Attach,
    RemoveAttachment(usize),
    ToggleTool(String),
    /// A subagent row's "Show more" / "Show less" of its task text.
    ToggleTask(String),
    /// A subagent row's stop button, by its launching call's id.
    StopSubagent(String),
    /// A row of the list of running subagents: show (and open) that subagent in the chat.
    GoToSubagent(String),
    /// The stop button of a row of that list, by its launching call's id.
    StopRunning(String),
    ToggleThought(usize),
    Open(PathBuf, u32),
    /// A card button: the prompt and the option's identity (never a position).
    Card(CardId, Choice),
    /// A card's mode button ("Allow Edits This Session", "Switch to Auto"): allow-type,
    /// so it needs a deliberate focus move after the guard, like an allow option.
    CardMode(CardId, super::modes::CardMode),
    /// A queued message's action (Edit, Remove, Send, Send Now), by its key.
    Queue(u64, super::send::QueueAction),
    /// Show everything a card holds (paths, diff lines, command text it hides).
    ExpandCard(CardId),
    /// A request card's field for the protected environment's name (Vault): typing, never
    /// an answer.
    CardField(CardId),
    /// A request card's Open Request: its whole request in a read-only tab (Vault).
    OpenRequest(CardId),
    /// A question card: option `.2` of question `.1` (a radio button / checkbox), the
    /// "Other" choice of question `.1`, and Submit.
    QOption(CardId, usize, usize),
    QOther(CardId, usize),
    QSubmit(CardId),
    Copy(String),
    /// Run a code block's command in a new terminal (`run_code`): a press of the user's only.
    RunCode(run_code::Offer),
    /// A notice row's link: one of Ferrum's own commands (`Extra::Link`), run at the row.
    Command(&'static str),
    /// A key proposal's row, by its id: "Review in Add key…", "Dismiss"
    /// and "Open again". Behind the cards' input guard; never focused by the row's arrival.
    ProposalReview(u64),
    ProposalDismiss(u64),
    ProposalOpenAgain(u64),
    /// The welcome: an agent's row, its own sign-in command, checking again, the vendor's
    /// install page, back to the list, Manage Workspace Trust.
    Agent(String),
    SignIn(String),
    SignedIn(String),
    CheckAgain(String),
    InstallPage(String),
    Back,
    Trust,
    /// The full statement of what Ferrum does and does not control.
    LearnMore,
    ToggleActivity,
    CatchupToggle,
    CatchupDismiss,
    /// Agent Mode's header: the title (rename), the project chip,
    /// Changes (the side pane on the turn's review).
    TitleRename,
    ProjectChip,
    Changes,
    /// The change card: a file row (the review on that file), Review, Keep, Undo.
    ChangeFile(TurnId, PathBuf),
    KeepAll(TurnId),
    ReviewTurn(TurnId),
    Undo(TurnId),
}

impl Act {
    fn focusable(&self) -> bool {
        !matches!(self, Act::Input)
    }
    /// The act as the state dump names it (tests): its kind first and, for a long one, the
    /// END too (a link's file name survives a long folder path: tests once failed
    /// with a long temp folder).
    fn label(&self) -> String {
        let s: Vec<char> = format!("{self:?}").chars().collect();
        if s.len() <= 120 {
            return s.into_iter().collect();
        }
        let head: String = s[..60].iter().collect();
        let tail: String = s[s.len() - 50..].iter().collect();
        format!("{head}\u{2026}{tail}")
    }
}

/// The conversation's selection commands (`select.rs`).
pub(crate) const COPY_SELECTION: &str = "workbench.action.chat.copySelection";
pub(crate) const COPY_MESSAGE: &str = "workbench.action.chat.copyMessage";
pub(crate) const SELECT_ALL: &str = "workbench.action.chat.selectAll";

/// Context attached to the next prompt.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Attachment {
    pub label: String,
    pub path: PathBuf,
    /// 0-based line range of a selection.
    pub lines: Option<Range<u32>>,
    pub text: Option<String>,
    /// A folder (sent as a reference the agent can read: `@path` / "Referenced file").
    pub dir: bool,
    /// Outside the open folder (allowed; the chip says so).
    pub outside: bool,
    /// A pasted or dropped image, sent as an image content block (never written to disk).
    pub image: Option<Arc<super::attach::AttachedImage>>,
}

use super::chat_layout::MdLayout;

/// A text button's weight.
#[derive(Clone, Copy, PartialEq)]
enum Btn {
    Primary,
    Secondary,
    Ghost,
}

/// Thread CPU one chat frame may spend laying out new text (more follows in the next chat
/// frames; the chat shows what is laid out so far).
pub(crate) const CHAT_LAYOUT_BUDGET_NS: u64 = 4_000_000;

/// An activity row: text, status, provenance, location, flag, color.
type ActRow = (String, ActMark, &'static str, Option<(PathBuf, u32)>, Option<String>, Color);

/// What an Activity row draws in its status column (A): the agent's
/// status glyph for an ordinary step; for a Vault call, the Vault mark (and the record's end
/// after its text) or the hollow mark of the agent's claim, never the agent's status.
#[derive(Clone, Copy, Debug)]
enum ActMark {
    None,
    Status(Status),
    Vault(crate::vault::hub::End),
    Hollow,
}

/// The `@` popup of the chat input: the `@` at byte `start` of the text, the query is the text
/// between it and the caret; its rows live in `Workbench::agent.at` (the walk's results).
#[derive(Default)]
struct AtPopup {
    open: bool,
    /// The input lost the focus while the popup was open: the next mirror closes its state.
    lost: bool,
    /// Rows the last paint had room for (at most [`AT_ROWS`]; fewer in a small panel).
    fit: usize,
    start: usize,
    /// The first row shown.
    scroll: usize,
    /// The selected row the last paint scrolled into view (the wheel moves `scroll` alone).
    revealed: usize,
    /// The box and its rows as last painted.
    rect: Option<Rect>,
    hits: Vec<(Rect, usize)>,
    caret: Rect,
    input_rect: Rect,
    /// What the last paint showed (dump-state).
    shown: Vec<String>,
    message: String,
    selected: usize,
    query: String,
}

/// The query of an `@` popup: the text between the `@` at byte `start` and the caret. `None`
/// when that is not an `@` span any more (the `@` is gone or moved, the caret is not after it,
/// a selection exists). Checked at every edit and again when a row is accepted.
fn at_query(text: &str, start: usize, cursor: usize, no_selection: bool) -> Option<&str> {
    (cursor > start && no_selection && text.get(start..start + 1) == Some("@")).then(|| text.get(start + 1..cursor)).flatten()
}

/// Where index `i` of the acts goes when those from `from` on are kept or dropped by `kept` (the
/// ones after `kept` are all kept): `None` for a dropped one.
fn remap_index(i: usize, from: usize, kept: &[bool]) -> Option<usize> {
    if i < from {
        return Some(i);
    }
    let off = i - from;
    match kept.get(off) {
        Some(false) => None,
        _ => Some(from + kept[..off.min(kept.len())].iter().filter(|k| **k).count() + off.saturating_sub(kept.len())),
    }
}

/// Rows the `@` popup shows at once (the list scrolls beyond).
const AT_ROWS: usize = 8;

/// The marks the chat view paints, by agent id, valid for one key: `nav::marks_signature` (what
/// the settings name the agents) and the history's version (what the index stores).
#[derive(Default)]
struct MarkCache {
    sig: (u64, u64),
    by_agent: HashMap<String, Arc<crate::mark::Mark>>,
}

impl MarkCache {
    /// The mark of `agent` for `sig`: kept while `cacheable`; nothing is kept while the history
    /// index is not loaded (a removed agent's stored name is not known yet: its id would be
    /// cached as its name).
    fn get(&mut self, sig: (u64, u64), cacheable: bool, agent: &str, build: impl FnOnce() -> Arc<crate::mark::Mark>) -> Arc<crate::mark::Mark> {
        if self.sig != sig {
            *self = MarkCache { sig, by_agent: HashMap::new() };
        }
        if let Some(m) = self.by_agent.get(agent) {
            return m.clone();
        }
        let m = build();
        if cacheable {
            self.by_agent.insert(agent.to_string(), m.clone());
        }
        m
    }
}

/// The chat panel's background: the editor's colour in Agent Mode, the side bar's in the IDE
/// (what a mark in the header, the transcript or a card sits on).
fn panel_bg(wb: &Workbench) -> Color {
    if centre::is_agent(wb) { wb.theme.editor_bg } else { wb.theme.sidebar_bg }
}

/// The agent whose mark heads the chat on screen: a terminal chat's own, else the chat's.
fn header_agent(wb: &Workbench) -> String {
    super::termchat::shown(wb).map_or_else(|| chat_agent(wb), |c| c.agent.clone())
}

pub struct ChatView {
    /// The context meter as painted: (used, window, %).
    meter: Option<(u64, u64, u64)>,
    /// The context popover of the gauge is open.
    gauge_pop: bool,
    /// The folder whose first Review snapshot was started when the chat was shown.
    warmed_root: Option<PathBuf>,
    input: TextArea,
    /// `/` suggestions (slash commands and skills).
    slash: super::customize::slash::Slash,
    /// The message box as painted, while the `/` suggestions may show: they are painted last,
    /// above the conversation (and so below no row of it).
    slash_anchor: Option<Rect>,
    /// The `@` popup at the caret of the input (files and folders to mention).
    at: AtPopup,
    /// The message box and the panel as painted, while the `@` popup may show.
    at_anchor: Option<(Rect, Rect)>,
    /// Popups over the chat as painted: (how many actions were pushed before the popup, its
    /// rect). What lies under a popup is not hit: no hover, press, selection or tooltip.
    covers: Vec<(usize, Rect)>,
    scroll: f32,
    stick_bottom: bool,
    /// While a permission card is held: (the scroll as the last paint left it, the card's top as an
    /// offset from the conversation's top then).
    hold_anchor: Option<(f32, f32)>,
    content_h: f32,
    transcript_rect: Rect,
    acts: Vec<(Rect, Act)>,
    hover: Option<usize>,
    /// The focused action, as an IDENTITY (`None` = the input). Re-resolved against the
    /// actions of every paint: when that action is gone the focus returns to the input.
    focus: Option<Act>,
    /// Where the focus was last placed (only to tell equal actions apart).
    focus_slot: usize,
    focused: bool,
    /// The body of a terminal chat: what the view keeps between frames, and whether the
    /// last paint was a terminal chat's (the composer's acts do not exist then).
    term_ui: super::termchat::view::Ui,
    term_body: bool,
    /// The marks of the agents the view paints (the chat header, the transcript, the cards),
    /// built when what names the agents changes, not at every paint.
    marks: MarkCache,
    pressed: Option<(usize, Duration)>,
    expanded_tools: HashSet<String>,
    /// Subagent rows whose task text is shown whole ("Show more").
    expanded_tasks: HashSet<String>,
    /// The subagent row the "N subagents running" line asked to be shown: the next layout
    /// scrolls to it.
    reveal: Option<String>,
    /// When each running subagent row on screen started (this paint): what the elapsed-time
    /// timer is armed for.
    counting_seen: Vec<u64>,
    /// The same for the list above the message box, whose times are in minutes.
    counting_minutes: Vec<u64>,
    /// The dot before "Working…" was painted in this frame.
    working_seen: bool,
    /// The subagent whose stop button in that list was clicked once, and when (the window's
    /// clock): a second click stops it ([`subagent::stop_click`]).
    stop_asked: Option<(String, std::time::Duration)>,
    expanded_thoughts: HashSet<usize>,
    activity_open: bool,
    activity_scroll: f32,
    cache: HashMap<(String, usize), MdLayout>,
    /// The conversation's selection (`select.rs`): two positions in the transcript model, the
    /// press that may become a drag, whether the transcript (not the box) has the keys.
    sel: Option<Sel>,
    sel_press: Option<SelPress>,
    /// The clickable targets of the last paint, the hovered one, the one a press began on.
    links: links::Links,
    text_focus: bool,
    /// The focused action was set by a press of the mouse: it has no keyboard ring until a key moves the focus.
    mouse_focus: bool,
    /// What the last paint recorded: the visible lines of selectable text, each row's key
    /// (None: not selectable) and the selectable rows in order; the rows' sources only while a
    /// selection exists (`rows_valid`: they are those of the selection as it is).
    sel_lines: Vec<SelLine>,
    sel_keys: Vec<Option<(usize, RowKey)>>,
    row_keys: Vec<RowKey>,
    sel_rows: Vec<SelRow>,
    span: Option<Span>,
    rows_valid: bool,
    /// A copy asked for before the paint that knows the selection's rows.
    copy_pending: bool,
    /// The code blocks on screen (their copy button shows under the pointer) and the pointer.
    code_blocks: Vec<Rect>,
    /// The row being painted is an agent's finished message in a window that may run commands.
    offer_run: bool,
    /// The Run buttons on screen, by command: since when, and the last frame that painted it.
    run_armed: HashMap<String, (Duration, u64)>,
    /// The Run button pressed, until the release: the same one must be under both.
    run_press: Option<Act>,
    /// When a command was last run from the chat.
    ran_at: Option<Duration>,
    pointer: Option<Point>,
    code_hover: Option<usize>,
    /// This paint may lay out new chat text (a chat frame; never a key's frame), and the
    /// thread-CPU time after which it starts no further unit.
    layout_now: bool,
    deadline: Option<u64>,
    /// The transcript items the last chat frame laid out, per session: frames in between
    /// show exactly those (new items appear with the next chat frame; cards at once).
    shown_items: Option<(String, usize)>,
    /// A chat frame is due (set from `Agent::chat_layout_due` when the chat paints).
    layout_due: bool,
    /// This frame wanted to lay out but a key came first (the chat frame follows later).
    skipped_for_key: bool,
    key_seen_ms: u64,
    force_layout: bool,
    /// `Workbench::frame_count` of the last paint of this view.
    last_frame: u64,
    history: Vec<String>,
    hist_pos: Option<usize>,
    pub attachments: Vec<Attachment>,
    /// The card button a deliberate focus move landed on after that card's input guard
    /// (an allow option takes Enter only then). Cleared whenever the card is re-armed.
    card_moved: Option<Act>,
    /// Files dragged from the Explorer are over the chat (the drop target is shown).
    drop_hover: bool,
    /// What each card looked like when last painted (content signature, typed-name hash, place
    /// on screen): any change re-arms its input guard.
    card_layout: HashMap<CardId, (u64, u64, [i32; 4])>,
    /// The window frame each card was last painted in: a card not painted in the frame
    /// before (another agent's chat, another view, scrolled away) is armed again when it is
    /// back, at the same place too.
    card_frame: HashMap<CardId, u64>,
    /// Per Vault request card: (its header row, its whole request line) each fully painted
    /// inside the transcript at some paint since the card was last armed (it appeared, its
    /// content changed, it came back after frames without it). Its allows wait for both;
    /// a move still re-arms the input guard.
    card_seen: HashMap<CardId, (bool, bool)>,
    /// Per key proposal row on screen (its id): when its buttons' input guard started, what it
    /// looked like then (its state and place) and the frame it was last painted in. A row that
    /// appears, changes, moves or comes back after frames without it is armed again, as a card.
    proposal_armed: HashMap<u64, (Duration, PropKey, u64)>,
    /// The transcript's visible rect of the paint under way (what "in view" means).
    card_view: Rect,
    catchup_open: bool,
    last_width: f32,
    /// `UiTheme::id` of the theme `cache` was laid out with (its colours are baked in).
    theme_seen: u64,
    session_seen: Option<String>,
    /// Card option labels as shown (dump-state).
    shown_cards: Vec<Value>,
    /// Agent-supplied paths checked for links (policy + regular file), per session.
    link_ok: HashMap<PathBuf, bool>,
    /// The welcome is shown instead of the chat (no input box): what it showed last, so
    /// the row Enter starts with is focused when the page or the detection state changes.
    welcome_showing: bool,
    welcome_key: Option<String>,
    /// Queued messages' text rects and full text (their tooltip).
    queued_tips: Vec<(Rect, String)>,
    /// What this paint drew, for dump-state `/chat`: header, gauge,
    /// composer, queued messages.
    painted: Painted,
    /// Agent Mode: the height of the inline agent choice in the empty state (last frame).
    empty_choice_h: f32,
    /// Agent Mode: the change card's files per (conn, turn), with the documents' versions
    /// they were computed from.
    change_cache: HashMap<(String, u64), (u64, turn_card::Card)>,
    /// Whether a finished turn ran any check (`turn_card`), looked for once.
    turn_checked: HashMap<ferrum_text::oplog::GroupId, bool>,
    /// The lines of the turns' results that say more on hover, as last painted.
    result_tips: Vec<(Rect, String)>,
}

/// The Forge chat's painted parts (dump-state `/chat`).
#[derive(Default, Clone)]
struct Painted {
    header: Rect,
    /// (label, rect, active)
    tabs: Vec<(&'static str, Rect, bool)>,
    /// The labels of the tabs painted with the keyboard focus ring.
    tab_ring: Vec<&'static str>,
    review_count: usize,
    more: Rect,
    /// The + button (New Chat): where the agent menu opens.
    new_chat: Rect,
    follow: bool,
    /// (used, size, %, warning)
    gauge: Option<(u64, u64, u64, bool, Rect)>,
    /// The context popover as painted.
    gauge_pop: Option<Rect>,
    composer: Rect,
    placeholder: String,
    /// The suggested next message shown in the empty box: Tab takes exactly this one.
    suggestion: Option<String>,
    send: Option<(Rect, bool)>,
    stop: Option<Rect>,
    /// (act label, rect)
    chips: Vec<(String, Rect)>,
    /// The status line of the message on its way ("Starting Codex...").
    pending: Option<String>,
    /// The inline agent choice as painted: purpose, cards (id, rect, selected).
    choice: Option<Value>,
    /// The notice rows with a link as painted: text, label, command, the link's rect.
    notices: Vec<Value>,
    /// The key proposal rows as painted, by id: state, texts, the host's rows, the buttons'
    /// rects and whether their input guard is over.
    proposals: serde_json::Map<String, Value>,
    /// The tool rows as painted: whose account each is (`source`: `ferrum`
    /// from a record, `agent`), what its status column holds and the texts it painted.
    tools: Vec<Value>,
    /// The subagent rows as painted: state, elapsed time, sections, stop button.
    subagents: Vec<Value>,
    /// The "N subagents running" line as painted.
    subagent_line: Option<Value>,
    /// The text the conversation's selection covers (test mode only).
    sel_text: String,
    /// The Activity rows as painted: text, label, column mark.
    activity: Vec<Value>,
    /// The Activity section's header line.
    activity_header: Option<Value>,
    /// The catch-up banner and its open list's lines as painted.
    catchup_banner: Option<Rect>,
    catchup: Vec<Value>,
    queued: Vec<Value>,
    /// The tables in the visible messages: body rows, columns, rect.
    tables: Vec<Value>,
    /// Agent Mode: the header, its project chip, the empty state,
    /// the change cards.
    agent_header: Option<Value>,
    chip: Rect,
    empty: Option<Value>,
    changes: Vec<Value>,
    /// The warnings of the finished turns that have no card, as painted.
    warnings: Vec<Value>,
}

impl ChatView {
    /// The mark of `agent` (its configured name and icon, else the name its chats stored): built
    /// once per change of what names the agents or of the history index, then shared. Every call
    /// hashes the agents' names and ids (`nav::marks_signature`: a small hash per paint, no
    /// allocation); nothing is rebuilt unless the key changed.
    fn agent_mark(&mut self, wb: &Workbench, agent: &str) -> Arc<crate::mark::Mark> {
        let sig = (crate::agent_mode::nav::marks_signature(wb), wb.agent.history.version);
        let loaded = super::history::index_loaded(wb);
        self.marks.get(sig, loaded, agent, || {
            // a chat of this agent in the index names it when the settings no longer do
            let stored = super::history::stored_agent_name(wb, agent);
            Arc::new(crate::agent_mode::nav::mark_in(&crate::agent_mode::nav::configured_agents(wb), agent, stored.as_deref()))
        })
    }

    /// Where the + button was painted (`None`: it is not on screen).
    pub fn new_chat_rect(&self) -> Option<Rect> {
        Some(self.painted.new_chat).filter(|r| r.w > 0.0 && r.h > 0.0)
    }

    pub fn new() -> ChatView {
        let mut input = TextArea::new();
        input.max_lines = 10;
        // a long line wraps at the box's width (the box grows, up to its 10 rows)
        input.wrap = true;
        ChatView {
            meter: None,
            gauge_pop: false,
            warmed_root: None,
            input,
            scroll: 0.0,
            stick_bottom: true,
            hold_anchor: None,
            content_h: 0.0,
            transcript_rect: Rect::ZERO,
            acts: Vec::new(),
            hover: None,
            focus: None,
            focus_slot: 0,
            focused: false,
            term_ui: super::termchat::view::Ui::new(),
            term_body: false,
            marks: MarkCache::default(),
            pressed: None,
            expanded_tools: HashSet::new(),
            expanded_tasks: HashSet::new(),
            reveal: None,
            counting_seen: Vec::new(),
            counting_minutes: Vec::new(),
            working_seen: false,
            stop_asked: None,
            expanded_thoughts: HashSet::new(),
            activity_open: false,
            activity_scroll: 0.0,
            cache: HashMap::new(),
            sel: None,
            sel_press: None,
            links: Default::default(),
            text_focus: false,
            mouse_focus: false,
            sel_lines: Vec::new(),
            sel_keys: Vec::new(),
            row_keys: Vec::new(),
            sel_rows: Vec::new(),
            span: None,
            rows_valid: false,
            copy_pending: false,
            code_blocks: Vec::new(),
            offer_run: false,
            run_armed: HashMap::new(),
            run_press: None,
            ran_at: None,
            pointer: None,
            code_hover: None,
            layout_now: true,
            deadline: None,
            shown_items: None,
            layout_due: true,
            skipped_for_key: false,
            key_seen_ms: 0,
            force_layout: false,
            last_frame: 0,
            history: Vec::new(),
            hist_pos: None,
            slash: Default::default(),
            slash_anchor: None,
            at: AtPopup::default(),
            at_anchor: None,
            covers: Vec::new(),
            attachments: Vec::new(),
            card_moved: None,
            drop_hover: false,
            card_layout: HashMap::new(),
            card_frame: HashMap::new(),
            card_seen: HashMap::new(),
            proposal_armed: HashMap::new(),
            card_view: Rect::ZERO,
            catchup_open: false,
            last_width: 0.0,
            theme_seen: 0,
            session_seen: None,
            shown_cards: Vec::new(),
            link_ok: HashMap::new(),
            welcome_showing: false,
            welcome_key: None,
            queued_tips: Vec::new(),
            painted: Painted::default(),
            empty_choice_h: 0.0,
            change_cache: HashMap::new(),
            turn_checked: HashMap::new(),
            result_tips: Vec::new(),
        }
    }
}

impl ChatView {
    /// Put `t` into the input (Inline Chat: Open in Chat).
    pub fn set_input(&mut self, t: &str) {
        self.input.set_text(t);
        self.focus = None;
    }

    /// The message box's selection for the dump: byte range and the selected text.
    fn input_selection(&self) -> Value {
        let r = self.input.selection();
        json!({"start": r.start, "end": r.end, "text": self.input.selected_text()})
    }

    /// A message that could not be sent comes back into the input box (before anything
    /// typed since), with its attachments.
    fn take_back(&mut self, wb: &mut Workbench) {
        let Some((text, attachments)) = wb.agent.send.restore.take() else { return };
        // the text changes under the `@query` span
        self.at_close(wb);
        let cur = self.input.text().to_string();
        if cur.trim().is_empty() {
            self.input.set_text(&text);
        } else if cur != text {
            self.input.set_text(&format!("{text}\n{cur}"));
        }
        for a in attachments.into_iter().rev() {
            if !self.attachments.contains(&a) {
                self.attachments.insert(0, a);
            }
        }
        self.hist_pos = None;
        self.focus = None;
    }
}

impl Default for ChatView {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------- small paint helpers

fn shape(cx: &mut Cx, t: &str, size: f32, c: Color) -> Arc<ShapedLine> {
    cx.text().shape(t, FontId::UI, size, c)
}

fn shape_bold(cx: &mut Cx, t: &str, size: f32, c: Color) -> Arc<ShapedLine> {
    cx.text().shape_line(t, FontId::UI, size, &[(0..t.len(), TextStyle::color(c).bold())])
}

/// Truncate `t` with an ellipsis to fit `w`.
fn fit(cx: &mut Cx, t: &str, size: f32, c: Color, w: f32) -> Arc<ShapedLine> {
    let l = shape(cx, t, size, c);
    if l.width() <= w || t.is_empty() {
        return l;
    }
    let mut n = t.chars().count();
    while n > 1 {
        n = n * 9 / 10;
        let s: String = t.chars().take(n).collect::<String>() + "\u{2026}";
        let l = shape(cx, &s, size, c);
        if l.width() <= w {
            return l;
        }
    }
    shape(cx, "\u{2026}", size, c)
}

fn rel(wb: &Workbench, p: &std::path::Path) -> String {
    let root = super::hostfs::root_display(wb);
    let s = match root.as_ref().and_then(|r| super::hostfs::rel(wb, p, r)) {
        Some(r) => r,
        None => p.display().to_string(),
    };
    crate::pathfmt::escape(&s)
}

fn running_dot(scene: &mut Scene, r: Rect, color: Color) {
    let d = (r.w.min(r.h) * 0.43).round().max(4.0);
    scene.fill_rounded(Rect::new((r.x + (r.w - d) * 0.5).round(), (r.y + (r.h - d) * 0.5).round(), d, d), d * 0.5, color);
}

fn status_glyph(scene: &mut Scene, r: Rect, s: Status, th: &crate::theme::UiTheme) {
    let (cx, cy, z) = (r.x + r.w * 0.5, r.y + r.h * 0.5, r.w.min(r.h));
    let p = |x: f32, y: f32| Point::new(cx + x * z, cy + y * z);
    let lw = (z / 10.0).max(1.2);
    match s {
        Status::Done => {
            let c = th.state_success;
            scene.line(p(-0.3, 0.02), p(-0.08, 0.24), lw, c);
            scene.line(p(-0.08, 0.24), p(0.32, -0.22), lw, c);
        }
        Status::Failed | Status::Denied => {
            let c = th.error_icon;
            scene.line(p(-0.25, -0.25), p(0.25, 0.25), lw, c);
            scene.line(p(0.25, -0.25), p(-0.25, 0.25), lw, c);
        }
        Status::Cancelled => {
            let c = th.desc_fg;
            scene.line(p(-0.25, 0.0), p(0.25, 0.0), lw, c);
        }
        Status::Pending | Status::Running => {
            // A static 6 px Brass dot (no animation, no timer).
            running_dot(scene, r, th.state_warning);
        }
    }
}

/// The Vault mark in a tool row's status column, drawn (never a glyph of
/// text): a lock, its body filled, only on a row painted from Ferrum's record. `hollow`: the
/// agent's claim of a Vault call (an outline only, muted), never the filled mark.
fn vault_mark(scene: &mut Scene, r: Rect, hollow: bool, th: &crate::theme::UiTheme) {
    let (cx, cy, z) = (r.x + r.w * 0.5, r.y + r.h * 0.5, r.w.min(r.h));
    let lw = (z / 10.0).max(1.2);
    let body = Rect::new(cx - 0.34 * z, cy - 0.06 * z, 0.68 * z, 0.46 * z);
    let shackle = Rect::new(cx - 0.2 * z, cy - 0.44 * z, 0.4 * z, 0.46 * z);
    if hollow {
        scene.border(shackle, lw, 0.2 * z, th.desc_fg);
        scene.border(body, lw, 0.1 * z, th.desc_fg);
    } else {
        scene.border(shackle, lw, 0.2 * z, th.fg);
        scene.fill_rounded(body, 0.1 * z, th.fg);
    }
}

/// What a record row ends with, after its outcome, drawn: Ferrum's check, its cross, or (a
/// write that may have been sent) an exclamation in the warning colour.
fn record_end(scene: &mut Scene, r: Rect, end: crate::vault::hub::End, th: &crate::theme::UiTheme) {
    use crate::vault::hub::End;
    match end {
        End::Check => status_glyph(scene, r, Status::Done, th),
        End::Pending => status_glyph(scene, r, Status::Pending, th),
        End::Cross => status_glyph(scene, r, Status::Failed, th),
        End::Unsure => {
            let (cx, cy, z) = (r.x + r.w * 0.5, r.y + r.h * 0.5, r.w.min(r.h));
            let lw = (z / 10.0).max(1.2);
            scene.line(Point::new(cx, cy - 0.32 * z), Point::new(cx, cy + 0.08 * z), lw, th.state_warning);
            let d = lw * 1.4;
            scene.fill_rounded(Rect::new(cx - d * 0.5, cy + 0.22 * z, d, d), d * 0.5, th.state_warning);
        }
    }
}

/// An agent's line in a Vault row's expanded box: a character that draws a bar or a block (as
/// Ferrum's gutter rule does) written as its code.
fn escape_bars(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    for ch in t.chars() {
        if crate::vault::actions::draws_a_bar(ch) {
            out.push_str(&format!("\\u{{{:x}}}", ch as u32));
        } else {
            out.push(ch);
        }
    }
    out
}

/// A monospace line in `w`: cut with "…" when it does not fit.
fn fit_mono(cx: &mut Cx, t: &str, size: f32, c: Color, w: f32) -> Arc<ShapedLine> {
    let shape = |cx: &mut Cx, s: &str| cx.text().shape_line(s, FontId::MONO, size, &[(0..s.len(), TextStyle::color(c))]);
    let l = shape(cx, t);
    if l.width() <= w || t.is_empty() {
        return l;
    }
    let mut n = t.chars().count();
    while n > 1 {
        n = n * 9 / 10;
        let s: String = t.chars().take(n).collect::<String>() + "\u{2026}";
        let l = shape(cx, &s);
        if l.width() <= w {
            return l;
        }
    }
    shape(cx, "\u{2026}")
}

/// The label of what a Vault row shows of the agent's own report.
pub const REPORTED: &str = crate::vault::hub::REPORTED;

/// A tool row named like one of Ferrum's tools (`mcp__ferrum__*`, the agent's own name): without
/// a record it is the agent's claim.
fn ferrum_named(tc: &ferrum_agent::protocol::ToolCallFields) -> bool {
    tc.name.as_deref().is_some_and(|n| n.starts_with("mcp__ferrum__"))
}

/// The lines of an expanded tool row: a record's fields first, then (`tc`, not for a row of its
/// own) the agent's report under [`REPORTED`]; a claim's report under the same label.
fn expanded_count(rec: Option<&crate::vault::hub::Record>, tc: Option<&ferrum_agent::protocol::ToolCallFields>, sub: &[(String, char)]) -> usize {
    let theirs = || (sub.len() + tool_detail_lines(tc).len()).min(24);
    match rec {
        Some(r) => r.fields.len() + if tc.is_some() { 1 + theirs() } else { 0 },
        None if tc.is_some_and(ferrum_named) => 1 + theirs(),
        None => theirs(),
    }
}

/// The context gauge's ring: a `w` px track, and the used arc from 12
/// o'clock clockwise as `ceil(pct × 24 / 100)` segments of a 24-gon.
fn draw_gauge(scene: &mut Scene, c: Point, r: f32, w: f32, pct: u64, track: Color, arc: Color) {
    scene.border(Rect::new(c.x - r - w * 0.5, c.y - r - w * 0.5, (r + w * 0.5) * 2.0, (r + w * 0.5) * 2.0), w, r + w * 0.5, track);
    let n = (pct.min(100) * 24).div_ceil(100) as usize;
    let at = |k: usize| {
        let a = std::f32::consts::TAU * k as f32 / 24.0 - std::f32::consts::FRAC_PI_2;
        Point::new(c.x + r * a.cos(), c.y + r * a.sin())
    };
    for k in 0..n {
        scene.line(at(k), at(k + 1), w, arc);
    }
}


/// The catch-up line (also used by dump-state).
pub fn catchup_text(c: &ferrum_agent::catchup::Catchup) -> String {
    let mut parts = Vec::new();
    if c.files_read > 0 {
        parts.push(format!("read {} file{}", c.files_read, if c.files_read == 1 { "" } else { "s" }));
    }
    if c.files_edited > 0 {
        parts.push(format!("edited {}", c.files_edited));
    }
    if c.files_created > 0 {
        parts.push(format!("created {}", c.files_created));
    }
    if c.files_deleted > 0 {
        parts.push(format!("deleted {}", c.files_deleted));
    }
    if c.commands_run > 0 {
        let failed = if c.commands_failed > 0 { format!(" ({} failed)", c.commands_failed) } else { String::new() };
        parts.push(format!("ran {} command{}{failed}", c.commands_run, if c.commands_run == 1 { "" } else { "s" }));
    }
    if c.permissions_asked > 0 {
        parts.push(format!("asked {} time{}", c.permissions_asked, if c.permissions_asked == 1 { "" } else { "s" }));
    }
    if c.flags > 0 {
        parts.push(format!("{} flag{}", c.flags, if c.flags == 1 { "" } else { "s" }));
    }
    if parts.is_empty() {
        parts.push("no file or command activity".into());
    }
    let mut s = format!("While you were away: {}", parts.join(", "));
    if c.claimed_only > 0 {
        s.push_str(&format!(" ({} only as the agent reports it)", c.claimed_only));
    }
    s
}

/// Short user-facing text of an audit flag.
pub fn flag_text(wb: &Workbench, f: &Flag) -> String {
    match f {
        Flag::EditedWithoutRead { path } => format!("edited {} without reading it", rel(wb, path)),
        Flag::EditOutsideReadRanges { path, .. } => format!("edited lines of {} it had not read", rel(wb, path)),
        Flag::StaleRead { path, refused, .. } => {
            format!("worked from a stale read of {}{}", rel(wb, path), if *refused { " (its write was refused)" } else { "" })
        }
        Flag::PartialReadThenEditBelow { path, read_up_to, edit_line, .. } => {
            format!("read {} only up to line {read_up_to}, then edited line {}", rel(wb, path), edit_line + 1)
        }
        Flag::CommandOutputTruncated { argv } => format!("output of `{}` was cut off", argv.join(" ")),
        Flag::CommandOutputIgnored { argv } => format!("never looked at the output of `{}`", argv.join(" ")),
        Flag::NoVerification { files } => format!("changed {files} file(s) and ran no test, build or check afterwards"),
        Flag::UserEditedSameLines { path, .. } => format!("you edited the same lines of {} during the turn", rel(wb, path)),
        Flag::ClaimedReadNotObserved { path, .. } => format!("said it read {} but Ferrum saw no such read", rel(wb, path)),
    }
}

/// The account of activity entry `e` of connection `conn` when it is a Vault call's: Ferrum's
/// record of it, or the agent's claim (`vault::hub::account`, the one rule of every surface).
fn entry_account(wb: &Workbench, conn: &str, e: &Entry) -> Option<crate::vault::hub::Account> {
    let Kind::Tool { name, .. } = &e.kind else { return None };
    let id = e.tool_call.as_deref()?;
    let session = wb.agent.rt(conn).and_then(|rt| rt.turn(e.turn)).map(|t| t.session.clone());
    match session {
        Some(s) => crate::vault::hub::account(wb, conn, &s, id, name.as_deref()),
        None => name.as_deref().is_some_and(|n| n.starts_with("mcp__ferrum__")).then_some(crate::vault::hub::Account::Claim),
    }
}

/// The subagent that activity entry `e` of connection `conn` is the launching call of.
fn entry_subagent<'a>(wb: &'a Workbench, conn: &str, e: &Entry) -> Option<&'a ferrum_agent::subagent::SubagentRun> {
    let Kind::Tool { .. } = &e.kind else { return None };
    let id = e.tool_call.as_deref()?;
    let rt = wb.agent.rt(conn)?;
    let session = rt.turn(e.turn)?.session.clone();
    rt.session(&session)?.subagents.get(id)
}

/// Who an activity row's account is: the record's, the agent's claim, or the entry's provenance.
fn entry_label(wb: &Workbench, conn: &str, e: &Entry) -> &'static str {
    match entry_account(wb, conn, e) {
        Some(crate::vault::hub::Account::Ferrum(_)) => "Ferrum's record",
        Some(crate::vault::hub::Account::Claim) => "claimed",
        None => provenance_label(e),
    }
}

/// One activity row's text (connection `conn`'s entry): a Vault call's from its account (the
/// record's facts and outcome, or "Reported by the agent: <title>"), never the agent's title as
/// fact.
pub fn entry_text(wb: &Workbench, conn: &str, e: &Entry) -> Option<String> {
    if let (Some(a), Kind::Tool { title, .. }) = (entry_account(wb, conn, e), &e.kind) {
        return Some(crate::vault::hub::account_text(&a, title));
    }
    // the call that started a subagent: the subagent's row, as the chat shows it
    if let Some(run) = entry_subagent(wb, conn, e) {
        return Some(format!("{} \u{2014} {}", subagent::title(run), run.state_text(ferrum_agent::util::now_ms())));
    }
    Some(match &e.kind {
        Kind::Read { path, lines, total_lines, source, .. } => {
            let l = match lines {
                Some(r) => format!(" (lines {}-{} of {total_lines})", r.start + 1, r.end),
                None => String::new(),
            };
            let src = match source {
                Some(ferrum_agent::host::ReadSource::Buffer { dirty: true }) => " \u{2014} your unsaved buffer",
                _ => "",
            };
            format!("Read {}{l}{src}", rel(wb, path))
        }
        Kind::Search { query, results } => format!("Search{}{}", query.as_ref().map(|q| format!(" \u{201c}{q}\u{201d}")).unwrap_or_default(), results.map(|n| format!(" ({n} results)")).unwrap_or_default()),
        Kind::Edit { path, lines_added, lines_removed, created, .. } => {
            format!("{} {} +{lines_added} \u{2212}{lines_removed}", if *created { "Create" } else { "Edit" }, rel(wb, path))
        }
        Kind::Create { path } => format!("Create {}", rel(wb, path)),
        Kind::Delete { path } => format!("Delete {}", rel(wb, path)),
        Kind::Rename { from, to } => format!("Rename {} \u{2192} {}", rel(wb, from), rel(wb, to)),
        Kind::DiskChange { path } => format!("Changed {} on disk", rel(wb, path)),
        Kind::Command { argv, exit, .. } => format!("Run `{}`{}", ferrum_agent::policy::display_argv(argv), exit.map(|x| format!(" \u{2192} exit {}", x.code.map_or("?".into(), |c| c.to_string()))).unwrap_or_default()),
        Kind::Tool { tool_kind, title, command, locations, .. } => {
            let verb = match tool_kind {
                ToolKind::Read => "Read",
                ToolKind::Edit => "Edit",
                ToolKind::Delete => "Delete",
                ToolKind::Move => "Move",
                ToolKind::Search => "Search",
                ToolKind::Execute => "Command",
                ToolKind::Fetch => "Fetch",
                ToolKind::Think => "Think",
                _ => "Tool",
            };
            let what = command.as_deref().map(|c| format!("`{}`", ferrum_agent::policy::reveal(c))).or_else(|| locations.first().map(|l| rel(wb, &l.path))).unwrap_or_else(|| ferrum_agent::policy::reveal(title));
            format!("{verb} {what}")
        }
        Kind::Permission { what, answer, .. } => format!("{}{}", ferrum_agent::policy::reveal(what), answer.as_ref().map(|a| format!(" \u{2014} {a}")).unwrap_or_default()),
        Kind::Plan { entries, completed } => format!("Plan: {completed}/{entries} done"),
        Kind::Coalesced { what, count, paths, .. } => format!("{count} more {what} reports ({paths} files), folded"),
        Kind::Overflow { dropped } => format!("{dropped} older entries dropped"),
        Kind::Message { .. } | Kind::TurnStart { .. } | Kind::TurnEnd { .. } => return None,
    })
}

fn provenance_label(e: &Entry) -> &'static str {
    match e.provenance {
        Provenance::Observed => "observed",
        Provenance::ObservedDisk => "observed on disk",
        Provenance::Claimed if !e.confirmed_by.is_empty() => "claimed, confirmed",
        Provenance::Claimed => "claimed",
    }
}

/// What Ferrum does and does not do with an agent (first-run panel, README).
pub const PLAIN_STATEMENT: &str = "With Claude Code and Codex, Ferrum starts the agent you installed with your own login, in this folder, and relays its questions to you. The agent reads files, writes files and runs commands itself, with your user's permissions, anywhere your account can reach; Ferrum cannot confine it to this folder (Codex's own sandbox does limit it in its Read-only, Manual and Auto-edit modes). A permission card is the agent asking: allowing lets it act, denying relies on the agent honouring the answer. A project can ship its own agent configuration (CLAUDE.md, .claude/, .mcp.json, AGENTS.md, .codex/): Ferrum shows what it found before every start of the agent. Claude Code through Ferrum's bridge starts without the project's settings, MCP servers and hooks (where the installed claude supports those switches); its instruction files may still be read, and Codex still reads AGENTS.md and, once it trusts the project, parts of .codex/config.toml: open agents only in repositories whose configuration you have read. Ferrum observes the files the agent changes in this folder and lets you review and revert them in the editor; it cannot see changes outside the folder, cannot undo commands, and reverting changes the editor buffers until you save. Ferrum stores no key. What you type and attach, plus whatever the agent reads, goes to the agent's provider.";

/// Displayed permission options: (label, choice, needs a deliberate action), in the
/// prompt's order, which option KINDS decide (Deny first; never the agent's order or
/// labels). "Always Allow" is never offered for a dangerous action.
pub fn card_options(p: &ferrum_agent::runtime::PermissionPrompt, agent: &str) -> Vec<(String, Choice, bool)> {
    let mut out = Vec::new();
    // the limit card's own words (made by the runtime, never the agent's): Stop, Allow 200 More
    let limit = p.connection.as_ref().is_some_and(|k| k.limit);
    for o in &p.options {
        let label = match &o.choice {
            _ if limit => o.label.clone(),
            Choice::Deny => "Deny".to_string(),
            Choice::AllowOnce => "Allow Once".to_string(),
            Choice::AllowSession => "Allow for This Chat Session (this exact target)".to_string(),
            Choice::AllowReadsInFolder | Choice::AllowPathAlways => o.label.clone(),
            Choice::Agent { kind, .. } => match kind {
                PermissionKind::AllowOnce => "Allow Once".to_string(),
                PermissionKind::AllowAlways => format!("Always Allow (kept by {agent})"),
                PermissionKind::RejectOnce => "Deny".to_string(),
                PermissionKind::RejectAlways => format!("Always Deny (kept by {agent})"),
                PermissionKind::Other(_) => o.label.clone(),
            },
        };
        let always_allow = matches!(&o.choice, Choice::AllowSession | Choice::Agent { kind: PermissionKind::AllowAlways, .. });
        if always_allow && p.dangerous {
            continue;
        }
        out.push((label, o.choice.clone(), o.choice.needs_deliberate()));
    }
    out
}

// ---------------------------------------------------------------- the view

impl ChatView {
    fn push(&mut self, r: Rect, a: Act) -> usize {
        self.acts.push((r, a));
        self.acts.len() - 1
    }

    /// May an agent-supplied path be offered as a link? Only what the agent's policy may
    /// show (inside the folder, not editor / credential data) and only a regular file
    /// (never a FIFO, device or directory). Cached per path for the session.
    fn link_allowed(&mut self, wb: &Workbench, p: &std::path::Path) -> bool {
        if let Some(ok) = self.link_ok.get(p) {
            return *ok;
        }
        let ok = link_allowed(wb, p);
        if self.link_ok.len() < 4096 {
            self.link_ok.insert(p.to_path_buf(), ok);
        }
        ok
    }

    fn is_hot(&self, i: usize) -> bool {
        self.hover == Some(i) || self.is_focus(i)
    }

    /// Is action `i` (of this paint) the focused one?
    fn is_focus(&self, i: usize) -> bool {
        self.focused && !self.mouse_focus && self.focus.is_some() && self.acts.get(i).map(|a| &a.1) == self.focus.as_ref()
    }

    /// The index of the focused action in this paint's actions (of equal actions, the one
    /// nearest to where the focus was last placed).
    fn focus_index(&self) -> Option<usize> {
        let f = self.focus.as_ref()?;
        self.acts.iter().enumerate().filter(|(_, (_, a))| a == f).map(|(i, _)| i).min_by_key(|i| i.abs_diff(self.focus_slot))
    }

    fn focus_at(&mut self, i: Option<usize>) {
        self.focus = i.and_then(|i| self.acts.get(i)).map(|a| a.1.clone());
        self.focus_slot = i.unwrap_or(0);
    }

    /// A text button: radius 8; primary is Rust (only where a surface
    /// has no other accent), secondary the control fill, ghost no fill. The keyboard focus
    /// ring is 2 px `focusBorder`, 2 px outside.
    #[allow(clippy::too_many_arguments)]
    fn button(&mut self, scene: &mut Scene, cx: &mut Cx, wb: &Workbench, r: Rect, label: &str, act: Act, kind: Btn, enabled: bool) {
        let th = &wb.theme;
        let m = wb.m;
        let i = self.push(r, act);
        let hot = self.is_hot(i) && enabled;
        let rad = m.px(8.0).min(r.h * 0.5);
        let (bg, fg) = match kind {
            Btn::Primary => (if hot { th.button_hover_bg } else { th.button_bg }, th.button_fg),
            Btn::Secondary => (if hot { th.button_secondary_hover_bg } else { th.button_secondary_bg }, th.button_secondary_fg),
            Btn::Ghost => (if hot { th.button_secondary_bg } else { Color::TRANSPARENT }, if hot { th.button_secondary_fg } else { th.desc_fg }),
        };
        if bg.a > 0.0 {
            scene.fill_rounded(r, rad, if enabled { bg } else { bg.fade(0.45) });
        }
        if self.is_focus(i) {
            view_kit::focus_ring(scene, th, &m, r, rad);
        }
        let l = shape(cx, label, m.ui, if enabled { fg } else { fg.fade(0.5) });
        scene.draw_text_line(&l, Point::new((r.x + (r.w - l.width()) * 0.5).round(), r.y), r.h);
    }

    /// The tooltip text of action `a` (`None`: it names itself with its own text). Every
    /// action painted through [`ChatView::icon_act`] (an icon-only button) must have one.
    fn act_tip(&self, wb: &Workbench, a: &Act) -> Option<String> {
        Some(match a {
            Act::More => "More Actions...".to_string(),
            Act::NewChat => wb.tip_with_key("New Chat", "workbench.action.chat.newChat"),
            Act::History => wb.tip_with_key("Show Chats...", "workbench.action.chat.history"),
            Act::Follow => "Stop Following the Agent".to_string(),
            Act::ReviewTab => "Review Changes".to_string(),
            Act::Gauge => {
                let (used, size, _) = self.meter?;
                let k = |n: u64| if n >= 1000 { format!("{}k", n / 1000) } else { n.to_string() };
                format!("Context used: {} of {} tokens \u{2014} click for details", k(used), k(size))
            }
            Act::Send if self.painted.stop.is_some() => "Send (queues while busy)".to_string(),
            Act::Send => "Send (Enter)".to_string(),
            Act::Stop => {
                let sel = &wb.agent.selected;
                if super::caps(wb, sel).gated {
                    "Stop (Escape)".to_string()
                } else {
                    format!("Stop (Escape). Ferrum cannot pause {} in this mode.", wb.agent.display_name(sel))
                }
            }
            Act::Attach => "Attach File".to_string(),
            Act::Undo(_) => turn_card::undo_tooltip(wb).to_string(),
            Act::Changes => wb.tip_with_key("Show or Hide Changes", crate::agent_mode::pane::TOGGLE_CHANGES),
            Act::ProjectChip => "Project".to_string(),
            Act::TitleRename => "Rename (F2)".to_string(),
            Act::Copy(_) => "Copy".to_string(),
            Act::RunCode(_) => "Run in New Terminal".to_string(),
            Act::StopRunning(id) if self.stop_is_asked(wb, id) => "Click again to stop this subagent".to_string(),
            Act::StopSubagent(_) | Act::StopRunning(_) => super::subagents::STOP_TIP.to_string(),
            Act::Queue(_, q) => match q {
                super::send::QueueAction::Edit => "Edit".to_string(),
                super::send::QueueAction::Remove => "Remove".to_string(),
                super::send::QueueAction::Send => "Send".to_string(),
                super::send::QueueAction::SendNow => "Send Now".to_string(),
            },
            Act::GaugeClose => "Close".to_string(),
            Act::CatchupDismiss => "Dismiss".to_string(),
            _ => return None,
        })
    }

    /// A 22 x 22 icon button: `ferrum.icon.subtle`, the toolbar hover, radius 6.
    fn icon_act(&mut self, scene: &mut Scene, wb: &Workbench, r: Rect, act: Act, active: bool, draw: impl FnOnce(&mut Scene, Rect, Color)) {
        // an icon-only button names itself on hover: painting one with no tooltip is a bug
        // (`every_icon_act_has_a_tooltip` checks the sources too)
        debug_assert!(self.act_tip(wb, &act).is_some(), "the icon button {act:?} has no tooltip");
        let i = self.push(r, act);
        let th = &wb.theme;
        let m = wb.m;
        let rad = m.px(6.0);
        if self.is_hot(i) {
            scene.fill_rounded(r, rad, th.get("toolbar.hoverBackground", th.surface_active));
        }
        if self.is_focus(i) {
            view_kit::focus_ring(scene, th, &m, r, rad);
        }
        let c = if active { th.state_info } else if self.is_hot(i) { th.fg } else { th.icon_subtle };
        draw(scene, r.inset(r.w * 0.22), c);
    }

    #[allow(clippy::too_many_arguments)]
    /// The layout of `text` for `key`. In a frame that is not a chat frame (a key's frame,
    /// a scroll, a hover) the last layout is shown as it is, whatever arrived since: no
    /// keystroke pays for laying out streamed text. In a chat frame new text is laid out
    /// incrementally (`chat_layout`: only what follows the last final unit), within the
    /// frame's budget. Text never laid out before (a new notice, an expanded thought) is
    /// laid out at once.
    fn md(&mut self, cx: &mut Cx, wb: &Workbench, key: (String, usize), text: &str, w: f32, fg: Color, plain: bool) -> MdLayout {
        if !self.layout_now
            && let Some(l) = self.cache.get(&key)
            && l.width() == w as u32
        {
            return l.clone();
        }
        let st = markdown::Style { th: &wb.theme, m: &wb.m, fg, default_lang: None };
        let c0 = ferrum_platform::process::thread_cpu_ns();
        let prev = self.cache.remove(&key);
        let (l, laid) = MdLayout::update(prev, cx, &st, w, plain, text, self.deadline);
        if laid > 0
            && let (Some(a), Some(b)) = (c0, ferrum_platform::process::thread_cpu_ns())
        {
            super::perf::note_chat_layout(b.saturating_sub(a), laid);
        }
        self.cache.insert(key, l.clone());
        l
    }

    fn md_height(parts: &MdLayout, gap: f32, pad: f32) -> f32 {
        let n = parts.blocks().count();
        parts.blocks().map(|(l, c)| l.height + if *c { pad * 2.0 } else { 0.0 }).sum::<f32>() + gap * n.saturating_sub(1) as f32
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_md(scene: &mut Scene, wb: &Workbench, parts: &MdLayout, x: f32, mut y: f32, w: f32, gap: f32, pad: f32, clip: Rect, hl: Option<(&[SelLine], &Range<usize>, Color)>) {
        let th = &wb.theme;
        for (l, code) in parts.blocks() {
            let top = y;
            let shade = |scene: &mut Scene, h: f32| {
                if let Some((lines, r, c)) = &hl {
                    select::highlight(scene, lines.iter().filter(|ln| ln.rect.y >= top - 0.5 && ln.rect.bottom() <= top + h + 0.5), r, *c);
                }
            };
            if *code {
                let r = Rect::new(x, y, w, l.height + pad * 2.0);
                if r.bottom() >= clip.y && r.y <= clip.bottom() {
                    scene.fill_rounded(r, wb.m.px(8.0), th.get("textCodeBlock.background", th.editor_bg.lerp(th.fg, 0.04)));
                    scene.border(r, 1.0, wb.m.px(8.0), th.widget_border.fade(0.6));
                    shade(scene, r.h);
                    markdown::paint(scene, l, Point::new(x + pad, y + pad), 0.0, clip.intersect(&r));
                }
                y += l.height + pad * 2.0 + gap;
            } else {
                if y + l.height >= clip.y && y <= clip.bottom() {
                    shade(scene, l.height);
                    markdown::paint(scene, l, Point::new(x, y), 0.0, clip);
                }
                y += l.height + gap;
            }
        }
    }
}

impl SidebarView for ChatView {
    fn id(&self) -> &'static str {
        VIEW_ID
    }
    fn title(&self) -> String {
        "Chat".into()
    }
    fn icon(&self) -> Icon {
        Icon::Info
    }

    fn on_focus(&mut self, wb: &mut Workbench, focused: bool) {
        self.focused = focused;
        if focused && wb.agent.focus_input {
            self.focus = None;
        }
        self.input.set_focused(focused && self.focus.is_none() && !self.text_focus);
    }

    fn context_keys(&self, focused: bool, keys: &mut ContextKeys) {
        keys.set("chatFocus", focused);
        // a terminal chat has no input box; its terminal has the keys
        keys.set("chatInputFocus", focused && self.focus.is_none() && !self.term_body);
        keys.set("inChat", focused);
        let term = self.term_body && focused && self.focus.is_none() && self.term_ui.terminal_focused();
        keys.set("chatTerminalFocus", term);
        if term {
            // (never set to false here: the panel's terminal sets this key for itself)
            keys.set("terminalFocus", true);
        }
    }

    fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, focused: bool) {
        self.focused = focused;
        self.term_body = false;
        // on screen: what waited for the user while it was hidden is seen now
        super::clear_attention(wb);
        wb.agent.chat_paints += 1;
        wb.agent.chat_frame = wb.frame_count;
        // The shown terminal chat's program is looked at (a program of another chat, or of
        // a History tab or choice in its place, is not)
        super::termchat::sync_visibility(wb, true);
        // a History tab painted in this view is a list of the chats' rows
        super::termchat::sync_lists(wb, true);
        if std::mem::take(&mut wb.agent.chat_layout_due) {
            self.layout_due = true;
        }
        // shown again after frames without it (hidden, another view): what arrived meanwhile
        // is laid out now
        if wb.frame_count != self.last_frame + 1 {
            self.layout_due = true;
        }
        self.last_frame = wb.frame_count;
        if wb.agent.focus_input {
            wb.agent.focus_input = false;
            self.focus = None;
        }
        self.take_back(wb);
        self.input.set_focused(focused && self.focus.is_none() && !self.text_focus);
        let th = wb.theme.clone();
        let m = wb.m;
        let now = wb.clock.now();
        self.acts.clear();
        self.covers.clear();
        self.slash_anchor = None;
        self.at_anchor = None;
        let w = rect.w;
        if (w - self.last_width).abs() > 0.5 || self.theme_seen != wb.theme.id {
            self.cache.clear();
            self.last_width = w;
            self.theme_seen = wb.theme.id;
        }
        super::ensure_detect(wb, false);
        // A folder on a network share (a WSL folder opened from Windows): the walk for the
        // first message's Review snapshot starts when the chat is shown, not when Send is
        // pressed (every later message uses the last complete snapshot: `guard::send_prompt`).
        if let Some(root) = super::root(wb)
            && self.warmed_root.as_ref() != Some(&root)
            && super::unavailable(wb).is_none()
            && super::hostfs::on_network_share(wb)
        {
            self.warmed_root = Some(root);
            super::guard::warm(wb);
        }
        // Catch-up: the user is looking again.
        if let Some(since) = wb.agent.away_since
            && wb.window_focused
        {
            wb.agent.away_since = None;
            let sel = wb.agent.selected.clone();
            if let Some(rt) = wb.agent.rt(&sel) {
                let flags: Vec<_> = wb.agent.audits.iter().filter(|((c, _), _)| *c == sel).flat_map(|(_, a)| a.flags.clone()).collect();
                let c = ferrum_agent::catchup::since(rt.activity(), since, &flags);
                if c.files_read + c.files_edited + c.commands_run + c.permissions_asked + c.files_created + c.files_deleted > 0 {
                    wb.agent.catchup = Some((since, c));
                    self.catchup_open = false;
                }
            }
        }

        // ---- header: Chat / Review / History, then the eye while
        // following, `+` and `···`; 44 px with the divider at its bottom
        let header = super::review::header_rect(&m, rect);
        // a terminal chat's body is the whole area under the header, also in Agent Mode
        let full_body = super::review::below_header(&m, rect);
        // Agent Mode: the header spans the panel; the transcript and the composer sit in a
        // centred column. The IDE paints as before.
        let rect = crate::agent_mode::layout::column(wb, super::review::below_header(&m, rect));
        self.painted = Painted { header, ..Default::default() };
        self.counting_seen.clear();
        self.counting_minutes.clear();
        self.working_seen = false;
        self.queued_tips.clear();
        self.result_tips.clear();
        let agent_mode = centre::is_agent(wb);
        if agent_mode {
            // the Agent header replaces the tabs (History is the nav, Review the pane)
            self.paint_agent_header(wb, scene, cx, header);
        }
        if !agent_mode {
            let tabs = super::review::header_tabs(wb, cx, header);
            // while the History tab shows, the Chat tab is a button back to the chat
            let history = wb.agent.history.tab.is_some();
            let k_chat = history.then(|| self.push(tabs.chat, Act::ChatTab));
            let k_review = self.push(tabs.review, Act::ReviewTab);
            let k_hist = self.push(tabs.history, Act::History);
            let hot = [k_chat.is_some_and(|k| self.is_hot(k)), self.is_hot(k_review), self.is_hot(k_hist)];
            let foc = [k_chat.is_some_and(|k| self.is_focus(k)), self.is_focus(k_review), self.is_focus(k_hist)];
            let active = if history { super::review::Tab::History } else { super::review::Tab::Chat };
            super::review::paint_header(wb, scene, cx, header, &tabs, active, hot, foc);
            self.painted.tabs = vec![("Agent", tabs.chat, !history), ("Review", tabs.review, false), ("History", tabs.history, history)];
            self.painted.tab_ring = self.painted.tabs.iter().zip(foc).filter(|(_, f)| *f).map(|(t, _)| t.0).collect();
            self.painted.review_count = tabs.count;
            let b = m.px(26.0);
            let follow_on = wb.agent.follow.mode != super::follow::Mode::Off;
            let y0 = (header.y + (header.h - b) * 0.5).round();
            let more_r = Rect::new(header.right() - m.px(16.0) - b, y0, b, b);
            let new_r = Rect::new(more_r.x - m.px(4.0) - b, y0, b, b);
            if follow_on {
                let eye = Rect::new(new_r.x - m.px(4.0) - b, y0, b, b);
                self.icon_act(scene, wb, eye, Act::Follow, true, super::follow::draw_eye);
            }
            self.painted.new_chat = new_r;
            // New Chat and More are the header's main actions: drawn larger than a plain
            // toolbar icon (the plus about 14 px wide, the dots 3 px, in a 26 px button)
            self.icon_act(scene, wb, new_r, Act::NewChat, false, |s, r, c| view_kit::draw_glyph(s, view_kit::Glyph::Plus, r.inset(-r.w * 0.3), c));
            self.icon_act(scene, wb, more_r, Act::More, false, |s, r, c| {
                let r = r.inset(-r.w * 0.12);
                let d = (r.w * 0.17).round().max(3.0);
                for k in 0..3 {
                    let cx2 = r.x + r.w * (0.15 + 0.35 * k as f32);
                    s.fill_rounded(Rect::new((cx2 - d * 0.5).round(), (r.y + (r.h - d) * 0.5).round(), d, d), d * 0.5, c);
                }
            });
            self.painted.more = more_r;
            self.painted.follow = follow_on;
        }
        // the context use as the agent last reported it (no polling): the gauge in the
        // composer; `meter` stays in dump-state
        self.meter = wb.agent.current().and_then(|(_, rt, s)| rt.session(s)).and_then(|s| s.usage).filter(|u| u.1 > 0).map(|(used, size)| (used, size, used * 100 / size));

        // ---- the Add a terminal agent form: the chat's body, in place of the chat
        if super::termchat::form::is_open(wb) {
            self.input.set_focused(false);
            self.transcript_rect = Rect::ZERO;
            self.content_h = 0.0;
            if self.focus.is_some() && self.focus_index().is_none() {
                self.focus = None;
            }
            super::termchat::form::paint(wb, scene, cx, full_body, focused && self.focus.is_none());
            self.mirror(wb, None);
            wb.agent.view_state["inputShown"] = json!(false);
            wb.agent.view_state["forge"]["composer"] = Value::Null;
            return;
        }

        // ---- the History tab: the chat list under the header, in place of the chat
        if !agent_mode && wb.agent.history.tab.is_some() {
            self.input.set_focused(false);
            self.transcript_rect = Rect::ZERO;
            self.content_h = 0.0;
            scene.push_clip(rect);
            super::history_tab::paint(wb, scene, cx, rect, focused && self.focus.is_none());
            scene.pop_clip();
            self.mirror(wb, None);
            wb.agent.view_state["inputShown"] = json!(false);
            wb.agent.view_state["forge"]["composer"] = Value::Null;
            return;
        }

        // ---- a handoff's agent choice (two or more agents can take it): the whole view
        if wb.agent.choice == Some(super::ChoicePurpose::Handoff) {
            self.welcome_showing = true;
            self.input.set_focused(false);
            self.transcript_rect = rect;
            self.content_h = 0.0;
            scene.push_clip(rect);
            self.paint_choice(wb, scene, cx, Point::new(rect.x + m.px(16.0), rect.y + m.px(22.0)), rect.w - m.px(32.0), &super::ChoicePurpose::Handoff);
            scene.pop_clip();
            if self.focus.is_none() || self.focus_index().is_none() {
                let want = wb.agent.last_choice.clone().map(Act::ChooseAgent);
                let at = want.and_then(|w| self.acts.iter().position(|(_, a)| *a == w));
                self.focus_at(at);
                self.mouse_focus = true;
            }
            self.mirror(wb, None);
            return;
        }

        // the folder's open chat is a terminal chat: its past page, before the welcome
        if super::termchat::shown(wb).is_none() && wb.agent.current().is_none() {
            super::history::maybe_reopen_terminal(wb);
        }
        // ---- a terminal chat: the body is the program's terminal; no composer, gauge, mode,
        // model, attach, queue or run control is painted and none of their acts is registered
        if super::termchat::shown(wb).is_some() {
            self.term_body = true;
            // a button of the page this replaces had the focus: it is gone, the terminal has it
            if self.focus.is_some() && self.focus_index().is_none() {
                self.focus = None;
            }
            self.transcript_rect = Rect::ZERO;
            self.content_h = 0.0;
            self.input.set_focused(false);
            scene.push_clip(full_body);
            self.term_ui.paint(wb, scene, cx, full_body, focused && self.focus.is_none());
            scene.pop_clip();
            self.mirror(wb, None);
            wb.agent.view_state["inputShown"] = json!(false);
            wb.agent.view_state["forge"]["composer"] = Value::Null;
            wb.agent.view_state["forge"]["terminal"] = self.term_ui.dump.clone();
            return;
        }

        // ---- the welcome (no agent chosen yet, or the chosen one cannot be used): the whole
        // view, no input box
        if let Some(screen) = super::welcome::screen(wb) {
            self.welcome_showing = true;
            self.input.set_focused(false);
            self.transcript_rect = rect;
            self.content_h = 0.0;
            scene.push_clip(rect);
            self.paint_welcome(wb, scene, cx, rect, &screen);
            scene.pop_clip();
            self.welcome_focus(wb, &screen);
            self.mirror(wb, Some(&screen));
            return;
        }
        self.welcome_showing = false;
        self.welcome_key = None;

        // ---- bottom: the composer (padding 12 16 16; a raised box, radius 12, padding 12,
        // rows 10 apart: attachment chips, the text area, the footer)
        let sel = wb.agent.selected.clone();
        let pending = wb.agent.send.pending_for(&sel).is_some();
        let running = wb.agent.current().is_some_and(|(_, rt, s)| rt.running_turn().is_some_and(|t| t.session == s));
        let lh = m.px(20.0);
        let bpad = m.px(12.0);
        let row_gap = m.px(10.0);
        let chip_fs = m.px(12.0);
        let chip_h = if self.attachments.iter().any(|a| a.image.is_some()) { m.px(40.0) } else { m.px(22.0) };
        // Agent Mode: the composer spans the column (padding 12 0 20)
        let box_w = if agent_mode { rect.w.max(m.px(80.0)) } else { (rect.w - m.px(32.0)).max(m.px(80.0)) };
        let chips_w = (box_w - bpad * 2.0).max(m.px(60.0));
        let mut chip_pos: Vec<(f32, f32, f32)> = Vec::new();
        {
            let (mut x, mut row) = (0.0f32, 0.0f32);
            for a in &self.attachments {
                let label = if a.outside { format!("@ {} \u{2014} outside the folder", a.label) } else { format!("@ {}", a.label) };
                let thumb_w = if a.image.is_some() { chip_h } else { 0.0 };
                let w = (shape(cx, &label, chip_fs, th.fg).width() + m.px(16.0) + m.px(18.0) + thumb_w).min(chips_w).max(m.px(40.0));
                if x > 0.0 && x + w > chips_w {
                    x = 0.0;
                    row += 1.0;
                }
                chip_pos.push((x, row, w));
                x += w + m.px(6.0);
            }
        }
        let rows = chip_pos.last().map(|c| c.1 + 1.0).unwrap_or(0.0);
        let att_h = if self.attachments.is_empty() { 0.0 } else { rows * chip_h + (rows - 1.0).max(0.0) * m.px(6.0) + row_gap };
        let mut style = view_kit::input_style(&th, &m);
        style.background = Color::TRANSPARENT;
        style.border = Color::TRANSPARENT;
        style.focus_border = Color::TRANSPARENT;
        style.padding = 0.0;
        self.input.style = style;
        // (the text area spans the box less its padding: see `ta` below)
        self.input.wrap_to(cx, box_w - bpad * 2.0);
        let ta_h = self.input.height(lh, 0.0);
        let tool_h = m.px(28.0);
        let box_h = bpad + att_h + ta_h + row_gap + tool_h + bpad;
        // Agent Mode's empty state places it under the heading
        let empty = agent_mode && centre::is_empty(wb);
        let box_x = if agent_mode { rect.x } else { rect.x + m.px(16.0) };
        let box_y = if empty { self.empty_composer_y(wb, rect, box_h) } else { rect.bottom() - m.px(if agent_mode { 20.0 } else { 16.0 }) - box_h };
        let input_box = Rect::new(box_x, box_y, box_w, box_h);
        let box_r = m.px(12.0);
        scene.fill_rounded(input_box, box_r, th.surface_raised);
        scene.border(input_box, 1.0, box_r, if focused && self.focus.is_none() { th.focus_border } else { th.popup_border });
        self.painted.composer = input_box;
        let mut iy = input_box.y + bpad;
        if !self.attachments.is_empty() {
            for (i, a) in self.attachments.clone().iter().enumerate() {
                let (ox, row, w) = chip_pos[i];
                let label = if a.outside { format!("@ {} \u{2014} outside the folder", a.label) } else { format!("@ {}", a.label) };
                let l = shape(cx, &label, chip_fs, if a.outside { th.state_warning } else { th.editor_fg });
                // an image: its thumbnail (PNG) or a placeholder square, then the name
                let thumb_w = if a.image.is_some() { chip_h - m.px(4.0) } else { 0.0 };
                let r = Rect::new(input_box.x + bpad + ox, iy + row * (chip_h + m.px(6.0)), w, chip_h);
                let k = self.push(r, Act::RemoveAttachment(i));
                let hot = self.is_hot(k) || self.is_focus(k);
                scene.fill_rounded(r, m.px(6.0), if self.is_hot(k) { th.surface_chip.lerp(th.fg, 0.06) } else { th.surface_chip });
                if self.is_focus(k) {
                    view_kit::focus_ring(scene, &th, &m, r, m.px(6.0));
                }
                let mut tx = r.x + m.px(8.0);
                if let Some(img) = &a.image {
                    let tr = Rect::new(r.x + m.px(2.0), r.y + m.px(2.0), thumb_w, thumb_w);
                    match &img.thumb {
                        Some(t) => {
                            let s = (tr.w / t.width().max(t.height()) as f32).min(1.0);
                            let (iw, ih) = (t.width() as f32 * s, t.height() as f32 * s);
                            scene.image(Rect::new(tr.x + (tr.w - iw) * 0.5, tr.y + (tr.h - ih) * 0.5, iw, ih), t);
                        }
                        None => scene.fill_rounded(tr, 2.0, th.fg.fade(0.15)),
                    }
                    tx = tr.right() + m.px(6.0);
                }
                scene.push_clip(Rect::new(tx, r.y, r.right() - m.px(18.0) - tx, r.h));
                scene.draw_text_line(&l, Point::new(tx, r.y), r.h);
                scene.pop_clip();
                // the remove cross: on hover (and keyboard focus)
                if hot {
                    icons::draw(scene, Icon::Close, Rect::new(r.right() - m.px(16.0), r.y + (r.h - m.px(12.0)) * 0.5, m.px(12.0), m.px(12.0)), th.fg);
                }
            }
            iy += att_h;
        }
        // (the text area draws its text 3 px inside its rect)
        let ta = Rect::new(input_box.x + bpad, iy - 3.0, input_box.w - bpad * 2.0, ta_h + 6.0);
        self.push(ta, Act::Input);
        // the chat's own agent names it (a resumed chat included)
        let name = wb.agent.display_name(&chat_agent(wb));
        let suggested = suggested_next(wb).filter(|_| !running && !pending && self.input.text().is_empty() && self.attachments.is_empty());
        self.painted.suggestion = suggested.clone();
        self.input.placeholder = if running || pending {
            format!("Queue a message for {name} (Enter) \u{00b7} Send now: Ctrl+Enter")
        } else if let Some(t) = &suggested {
            format!("{t}  (Tab)")
        } else if agent_mode {
            centre::PLACEHOLDER.to_string()
        } else {
            format!("Message {name} \u{2014} @ to add context, / for commands")
        };
        self.painted.placeholder = self.input.placeholder.clone();
        self.input.paint(scene, cx, ta, lh);
        if self.focus.is_none() {
            // (painted after the conversation, see the end of this paint)
            self.slash_anchor = Some(input_box);
            self.at_anchor = Some((input_box, rect));
        } else {
            self.slash.shown.clear();
            self.slash.rect = None;
            self.slash.hits.clear();
        }
        // footer (as in Zed): left `+` (attach) and the context gauge; right,
        // in order, the permission mode, the agent's other select options (effort and the
        // like), the model, then Stop / Send. Only what the chat's agent offers through its
        // bridge is shown: the session's modes and select config options (Ferrum parses no
        // boolean options yet, so there are no toggles).
        let ty = input_box.bottom() - bpad - tool_h;
        let small_y = ty + (tool_h - m.px(22.0)) * 0.5;
        let left = input_box.x + bpad;
        let plus = Rect::new(left - m.px(4.0), small_y, m.px(22.0), m.px(22.0));
        let mut tx = plus.right() + m.px(6.0);
        // Agent Mode, an empty chat: the footer's first chip is the project chip
        let footer_chip = empty.then(|| {
            let (t, _) = centre::chip_text(wb);
            let l = shape(cx, &format!("{t} \u{25be}"), chip_fs, th.desc_fg);
            let r = Rect::new(tx, small_y, (l.width() + m.px(16.0)).min(m.px(180.0)).ceil(), m.px(22.0));
            tx = r.right() + m.px(6.0);
            (r, l)
        });
        // what the session offers: (act, label)
        let mut drops: Vec<(Act, String)> = Vec::new();
        if let Some(s) = wb.agent.current().and_then(|(_, rt, s)| rt.session(s)) {
            if let Some(mode) = &s.mode {
                drops.push((Act::PickMode, ferrum_agent::policy::reveal(&s.mode_names.iter().find(|(i, _)| i == mode).map(|(_, n)| n.clone()).unwrap_or_else(|| mode.clone()))));
            }
            let is_model = |o: &ferrum_agent::protocol::ConfigOption| o.id == "model" || o.category.as_deref() == Some("model");
            let is_mode = |o: &ferrum_agent::protocol::ConfigOption| o.id == "mode" || o.category.as_deref() == Some("mode");
            let label = |o: &ferrum_agent::protocol::ConfigOption| {
                let cur = o.current.clone().unwrap_or_default();
                ferrum_agent::policy::reveal(&o.values.iter().find(|v| v.0 == cur).map(|v| v.1.clone()).unwrap_or(cur))
            };
            for o in s.config_options.iter().filter(|o| !is_model(o) && !is_mode(o) && !o.values.is_empty()) {
                // "Effort: High": a bare "Default" or "High" would not say which control it is
                drops.push((Act::PickOption(o.id.clone()), option_chip_label(&ferrum_agent::policy::reveal(&o.name), &label(o))));
            }
            if let Some(o) = s.config_options.iter().find(|o| is_model(o)) {
                drops.push((Act::PickModel, label(o)));
            }
        }
        // right to left: Send, Stop (while a turn runs)
        let sb = m.px(28.0);
        let srad = m.px(8.0);
        let by = ty + (tool_h - sb) * 0.5;
        let send = Rect::new(input_box.right() - bpad - sb, by, sb, sb);
        let mut right = send.x - m.px(6.0);
        let stop = (running || pending).then(|| {
            let r = Rect::new(right - sb, by, sb, sb);
            right = r.x - m.px(6.0);
            r
        });
        // the gauge (left, after `+`)
        let thr = wb.agent.settings.handoff_auto.unwrap_or(90);
        let gauge = self.meter.map(|(used, size, pct)| {
            let warn = pct >= thr;
            let col = if warn { th.state_warning } else { th.desc_fg };
            let l = shape(cx, &format!("{pct}%"), chip_fs, col);
            let ring = m.px(14.0);
            let gr = Rect::new(tx, small_y, ring + m.px(6.0) + l.width() + m.px(8.0), m.px(22.0));
            tx = gr.right() + m.px(6.0);
            (used, size, pct, warn, col, l, gr)
        });
        // the dropdowns share what is left; the model's label gives way first
        let shaped: Vec<(Act, String, Arc<ShapedLine>)> = drops
            .into_iter()
            .map(|(a, l)| {
                let t = format!("{l} \u{25be}");
                let sl = shape(cx, &t, chip_fs, th.desc_fg);
                (a, t, sl)
            })
            .collect();
        let pad_d = m.px(16.0);
        let room = (right - tx).max(0.0);
        let mut widths: Vec<f32> = shaped.iter().map(|(_, _, l)| (l.width() + pad_d).min(m.px(150.0))).collect();
        let mut over = widths.iter().sum::<f32>() + m.px(2.0) * widths.len().saturating_sub(1) as f32 - room;
        for w in widths.iter_mut().rev() {
            if over <= 0.0 {
                break;
            }
            let cut = (*w - m.px(48.0)).max(0.0).min(over);
            *w -= cut;
            over -= cut;
        }
        // still too wide (a very narrow panel): the leftmost chips are left out, then the last
        // one is cut to what is left; a chip never reaches under Stop / Send
        let gap_d = m.px(2.0);
        let min_d = m.px(24.0);
        let used = |ws: &[f32]| {
            let shown: Vec<f32> = ws.iter().copied().filter(|w| *w >= min_d).collect();
            shown.iter().sum::<f32>() + gap_d * shown.len().saturating_sub(1) as f32
        };
        for i in 0..widths.len().saturating_sub(1) {
            if used(&widths) <= room {
                break;
            }
            widths[i] = 0.0;
        }
        if let Some(w) = widths.iter_mut().rev().find(|w| **w >= min_d) {
            *w = w.min(room);
        }
        // paint left to right (the keyboard order): +, gauge, dropdowns, Stop, Send
        self.icon_act(scene, wb, plus, Act::Attach, false, |s, r, c| view_kit::draw_glyph(s, view_kit::Glyph::Plus, r, c));
        self.painted.chips.push((Act::Attach.label(), plus));
        if let Some((r, l)) = footer_chip {
            let i = self.push(r, Act::ProjectChip);
            scene.fill_rounded(r, m.px(6.0), if self.is_hot(i) { th.surface_chip.lerp(th.fg, 0.06) } else { th.surface_chip });
            if self.is_focus(i) {
                view_kit::focus_ring(scene, &th, &m, r, m.px(6.0));
            }
            scene.push_clip(r);
            scene.draw_text_line(&l, Point::new(r.x + m.px(8.0), r.y), r.h);
            scene.pop_clip();
            self.painted.chips.push((Act::ProjectChip.label(), r));
            self.painted.chip = r;
        }
        if let Some((used, size, pct, warn, col, l, gr)) = gauge {
            let i = self.push(gr, Act::Gauge);
            if self.is_hot(i) {
                scene.fill_rounded(gr, m.px(6.0), th.get("toolbar.hoverBackground", th.surface_active));
            }
            if self.is_focus(i) {
                view_kit::focus_ring(scene, &th, &m, gr, m.px(6.0));
            }
            let ring = m.px(14.0);
            let c = Point::new(gr.x + m.px(4.0) + ring * 0.5, gr.y + gr.h * 0.5);
            draw_gauge(scene, c, ring * 0.5 - m.px(1.0), m.px(2.0), pct, th.get("ferrum.gauge.track", th.sash_hover), col);
            scene.draw_text_line(&l, Point::new(gr.x + m.px(4.0) + ring + m.px(6.0), gr.y), gr.h);
            self.painted.gauge = Some((used, size, pct, warn, gr));
        }
        let total = used(&widths);
        let mut dx = (right - total).max(tx);
        for ((act, text, l), w) in shaped.into_iter().zip(widths) {
            if w < m.px(24.0) {
                continue;
            }
            let r = Rect::new(dx, small_y, w, m.px(22.0));
            let label = act.label();
            let i = self.push(r, act);
            let rad = m.px(6.0);
            if self.is_hot(i) {
                scene.fill_rounded(r, rad, th.get("toolbar.hoverBackground", th.surface_active));
            }
            if self.is_focus(i) {
                view_kit::focus_ring(scene, &th, &m, r, rad);
            }
            scene.push_clip(r);
            let shown = if l.width() + pad_d > w { fit(cx, &text, chip_fs, th.desc_fg, w - pad_d) } else { l };
            scene.draw_text_line(&shown, Point::new(r.x + m.px(8.0), r.y), r.h);
            scene.pop_clip();
            self.painted.chips.push((label, r));
            dx = r.right() + m.px(2.0);
        }
        if let Some(stop) = stop {
            let i = self.push(stop, Act::Stop);
            scene.fill_rounded(stop, srad, if self.is_hot(i) { th.button_secondary_hover_bg } else { th.button_secondary_bg });
            if self.is_focus(i) {
                view_kit::focus_ring(scene, &th, &m, stop, srad);
            }
            let q = m.px(9.0);
            scene.fill_rounded(Rect::new((stop.x + (sb - q) * 0.5).round(), (stop.y + (sb - q) * 0.5).round(), q, q), m.px(2.0), th.text_strong);
            self.painted.stop = Some(stop);
        }
        {
            let can_send = !self.input.text().trim().is_empty();
            let i = self.push(send, Act::Send);
            let (bg, fg) = if can_send { (th.accent_mark, th.button_fg) } else { (th.button_secondary_bg, th.icon_subtle) };
            scene.fill_rounded(send, srad, if self.is_hot(i) && can_send { bg.lerp(th.button_hover_bg, 0.5) } else { bg });
            if self.is_focus(i) {
                view_kit::focus_ring(scene, &th, &m, send, srad);
            }
            // a 14 px up arrow
            let (ax, a0, a1) = (send.x + sb * 0.5, send.y + (sb - m.px(14.0)) * 0.5, send.y + (sb + m.px(14.0)) * 0.5);
            let w = m.px(1.8);
            scene.line(Point::new(ax, a0 + 1.0), Point::new(ax, a1), w, fg);
            scene.line(Point::new(ax - m.px(5.5), a0 + m.px(6.0)), Point::new(ax, a0 + 0.5), w, fg);
            scene.line(Point::new(ax + m.px(5.5), a0 + m.px(6.0)), Point::new(ax, a0 + 0.5), w, fg);
            self.painted.send = Some((send, can_send));
        }
        if empty {
            // the empty state: the mark, the heading, the composer, the intro lines; no
            // transcript (a past chat may still be reopened from the history)
            super::history::maybe_reopen(wb);
            self.transcript_rect = rect;
            self.content_h = 0.0;
            self.paint_empty(wb, scene, cx, rect, input_box);
            self.paint_slash(wb, scene, cx);
            self.paint_at(wb, scene, cx);
            if self.focus.is_some() && self.focus_index().is_none() {
                self.focus = None;
                self.input.set_focused(focused);
            }
            self.mirror(wb, None);
            return;
        }
        let mut bottom = input_box.y - m.px(8.0);

        // ---- a handed-off chat: read-only, with its document
        if let Some(h) = wb.agent.current().and_then(|(c, _, s)| super::handoff::handed_off(wb, &c.id, s)) {
            let h_ = m.px(24.0);
            let row = Rect::new(rect.x + m.px(16.0), bottom - h_, rect.w - m.px(32.0), h_);
            let k = self.push(row, Act::OpenHandoff(h.doc.clone()));
            scene.fill_rounded(row, m.px(6.0), th.badge_bg.fade(if self.is_hot(k) { 0.45 } else { 0.25 }));
            let l = shape(cx, &format!("Handed off at {} \u{2014} open the handoff document (this chat is read-only)", h.at), m.ui_small, th.fg);
            scene.push_clip(row);
            scene.draw_text_line(&l, Point::new(row.x + m.px(8.0), row.y), row.h);
            scene.pop_clip();
            bottom = row.y - m.px(4.0);
        }

        // ---- run control (while a turn runs, for an agent Ferrum can hold; Stop is in the
        // message box)
        if running && super::caps(wb, &sel).gated {
            let h = m.px(28.0);
            let row = Rect::new(rect.x + m.px(16.0), bottom - h, rect.w - m.px(32.0), h);
            let mut bx = row.x;
            let paused = wb.agent.rt(&sel).is_some_and(|rt| rt.run_state() != ferrum_agent::runtime::RunState::Running);
            let bw = |cx: &mut Cx, t: &str| shape(cx, t, m.ui, th.fg).width() + m.px(28.0);
            if paused {
                let w = bw(cx, "Resume");
                self.button(scene, cx, wb, Rect::new(bx, row.y, w, h), "Resume", Act::Resume, Btn::Secondary, true);
                bx += w + m.px(8.0);
                let w = bw(cx, "Step");
                self.button(scene, cx, wb, Rect::new(bx, row.y, w, h), "Step", Act::Step, Btn::Secondary, true);
            } else {
                let w = bw(cx, "Pause");
                self.button(scene, cx, wb, Rect::new(bx, row.y, w, h), "Pause", Act::Pause, Btn::Secondary, true);
            }
            bottom = row.y - m.px(8.0);
        }

        // ---- the subagents that run (also after the agent's own turn ended)
        bottom = self.paint_running_list(wb, scene, cx, rect, bottom);

        // ---- Peek
        if wb.agent.follow.mode == super::follow::Mode::Peek
            && let Some(p) = wb.agent.follow.peek.clone()
        {
            let code = (m.editor_font - 1.0).max(8.0);
            let clh = (code * 1.45).round();
            let rows = p.lines.len().max(1) as f32;
            let h = m.px(22.0) + rows * clh + m.px(8.0);
            let r = Rect::new(rect.x + m.px(16.0), bottom - h, rect.w - m.px(32.0), h);
            markdown::frame(scene, r, &th);
            let head = fit(cx, &format!("{} \u{2014} {}", rel(wb, &p.path), format!("{:?}", p.doing).to_lowercase()), m.ui_small, th.desc_fg, r.w - m.px(12.0));
            scene.draw_text_line(&head, Point::new(r.x + m.px(6.0), r.y + m.px(2.0)), m.px(20.0));
            let lang = wb.docs.registry.detect(Some(&p.path), None);
            let text = p.lines.join("\n");
            let runs = markdown::highlight(&text, Some(lang), &th, th.editor_fg);
            scene.push_clip(r);
            for (k, (line, run)) in p.lines.iter().zip(runs).enumerate() {
                let row = p.first_line + k as u32;
                let yy = r.y + m.px(22.0) + k as f32 * clh;
                if p.target.contains(&row) {
                    scene.fill_rect(Rect::new(r.x + 1.0, yy, r.w - 2.0, clh), th.line_highlight.lerp(th.progress, 0.18));
                }
                let run = if run.last().map(|x| x.0.end).unwrap_or(0) == line.len() { run } else { vec![(0..line.len(), TextStyle::color(th.editor_fg))] };
                let sl = cx.text().shape_line(line, FontId::MONO, code, &run);
                scene.draw_text_line(&sl, Point::new(r.x + m.px(8.0), yy), clh);
            }
            if let Some(n) = &p.note {
                let l = shape(cx, n, m.ui_small, th.desc_fg);
                scene.draw_text_line(&l, Point::new(r.x + m.px(8.0), r.y + m.px(22.0)), clh);
            }
            scene.pop_clip();
            bottom = r.y - m.px(4.0);
        }

        // ---- ACTIVITY section
        let turn = wb.agent.current().and_then(|(_, rt, s)| rt.turns().iter().rev().find(|t| t.session == s).map(|t| t.id));
        if let Some(turn) = turn {
            bottom = self.paint_activity(wb, scene, cx, rect, bottom, turn, now);
        }

        // ---- transcript
        let tr = Rect::new(rect.x, rect.y, rect.w, (bottom - rect.y).max(0.0));
        self.transcript_rect = tr;
        scene.push_clip(tr);
        self.paint_transcript(wb, scene, cx, tr, now);
        // the one timer of the elapsed times on screen (none when no running row is shown)
        let asked = self.stop_asked.as_ref().and_then(|(_, at)| subagent::STOP_ASKED.checked_sub(wb.clock.now().saturating_sub(*at)));
        super::subagents::arm(wb, cx, &self.counting_seen, &self.counting_minutes, asked);
        super::subagents::arm_pulse(wb, cx, self.working_seen);
        wb.agent.last_key_ms = wb.agent.last_key_ms.max(self.key_seen_ms);
        if self.skipped_for_key {
            // the key won this frame: the chat frame follows once typing pauses
            super::arm_chat_frame(wb, cx, super::TYPING_QUIET_MS);
        } else if self.layout_now && wb.agent.chat_behind > 0 {
            // the frame's budget ran out: the rest in the next chat frame
            super::arm_chat_frame(wb, cx, super::REPAINT_MS);
        }
        scene.pop_clip();
        self.paint_gauge_popover(wb, scene, cx, rect);
        // the `/` suggestions: the last thing painted, an opaque box above everything else
        self.paint_slash(wb, scene, cx);
        self.paint_at(wb, scene, cx);

        // focus requested from outside (toast "Show Request")
        if let Some(pid) = wb.agent.focus_card
            && self.acts.iter().any(|(_, a)| *a == Act::QOption(pid, 0, 0))
        {
            // a question: its first choice (never Skip)
            wb.agent.focus_card = None;
            self.focus = Some(Act::QOption(pid, 0, 0));
            self.input.set_focused(false);
        } else if let Some(pid) = wb.agent.focus_card.take()
            && self.acts.iter().any(|(_, a)| *a == Act::Card(pid, Choice::Deny))
        {
            // the request's Deny (the safe default); not a deliberate move
            self.focus = Some(Act::Card(pid, Choice::Deny));
            self.input.set_focused(false);
        }
        if self.focus.is_some() && self.focus_index().is_none() {
            // the focused action is gone (answered card, scrolled away): back to the input
            self.focus = None;
            self.input.set_focused(focused);
        }
        if self.drop_hover && wb.file_drag.is_some() {
            // VS Code's chat drop target: the view tinted, a dashed-look border, the words
            let th = &wb.theme;
            let r = rect.inset(m.px(4.0));
            scene.fill_rounded(r, 4.0, th.focus_border.fade(0.12));
            scene.border(r, 2.0, 4.0, th.focus_border);
            let n = wb.file_drag.as_ref().map(Vec::len).unwrap_or(0);
            let l = shape(cx, &format!("Drop to attach {} as context", if n == 1 { "1 item".to_string() } else { format!("{n} items") }), m.ui, th.fg);
            scene.draw_text_line(&l, Point::new(r.x + (r.w - l.width()) * 0.5, r.y + r.h * 0.5 - m.px(11.0)), m.px(22.0));
        } else if wb.file_drag.is_none() {
            self.drop_hover = false;
        }
        self.mirror(wb, None);
    }

    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, _rect: Rect) -> bool {
        let now = wb.clock.now();
        self.take_back(wb);
        if matches!(ev, Event::KeyDown { .. }) {
            self.mouse_focus = false;
        }
        // the add form takes the keys and the text while no header button has the
        // focus, and the pointer in its area (a press there takes the focus from the header)
        if super::termchat::form::is_open(wb) {
            if matches!(ev, Event::MouseDown { .. }) && super::termchat::form::event(wb, ev, cx, false) {
                self.focus_at(None);
                return true;
            }
            let keys = self.focus.is_none();
            if !matches!(ev, Event::MouseDown { .. }) && super::termchat::form::event(wb, ev, cx, keys) {
                return true;
            }
            if keys && let Event::KeyDown { .. } | Event::TextInput(_) = ev {
                return true;
            }
        }
        // the History tab takes the keys, the text and the mouse in its area
        if wb.agent.history.tab.is_some() && !centre::is_agent(wb) {
            let keyish = matches!(ev, Event::KeyDown { .. } | Event::TextInput(_) | Event::ImePreedit { .. });
            if keyish && self.focus.is_some() {
                // a header button has the focus: the chat's own keys (Enter, arrows, Escape);
                // Tab past the last button (before the first) goes back into the tab
                if let Event::KeyDown { key: Key::Tab, mods, .. } = ev {
                    let order: Vec<usize> = (0..self.acts.len()).filter(|&i| self.acts[i].1.focusable()).collect();
                    let pos = self.focus_index().and_then(|f| order.iter().position(|&o| o == f));
                    if (!mods.shift && pos == order.len().checked_sub(1)) || (mods.shift && pos == Some(0)) {
                        self.focus_at(None);
                        super::history_tab::enter_from_buttons(wb, !mods.shift);
                        cx.request_redraw();
                        return true;
                    }
                }
            } else if let Event::KeyDown { key: Key::Tab, mods, .. } = ev {
                if !super::history_tab::tab_move(wb, mods.shift) {
                    // out of the tab: the first (last) header button
                    let mut order = (0..self.acts.len()).filter(|&i| self.acts[i].1.focusable());
                    let to = if mods.shift { order.next_back() } else { order.next() };
                    self.focus_at(to);
                }
                cx.request_redraw();
                return true;
            } else if super::history_tab::event(wb, ev, cx) {
                return true;
            }
        }
        // a terminal chat: its body is the program's terminal: keys and the pointer in the
        // body are its own; the header's buttons go on as for every chat
        if super::termchat::shown(wb).is_some() {
            match self.term_ui.event(wb, ev, cx, self.focus.is_none()) {
                super::termchat::view::Out::Handled => return true,
                super::termchat::view::Out::ToHeader { first } => {
                    let mut order = (0..self.acts.len()).filter(|&i| self.acts[i].1.focusable());
                    let to = if first { order.next() } else { order.next_back() };
                    self.focus_at(to);
                    cx.request_redraw();
                    return true;
                }
                super::termchat::view::Out::Pass => {}
            }
        }
        match ev {
            Event::MouseMove { pos, .. } => {
                // a drag that started in the message box goes on selecting wherever the pointer is
                if self.input.is_dragging() {
                    self.input.event(ev, cx);
                }
                self.pointer = Some(*pos);
                // over a row of the `@` popup: it is the selected one
                if self.at.open
                    && let Some(k) = self.at.hits.iter().find(|(r, _)| r.contains(*pos)).map(|(_, k)| *k)
                {
                    if wb.agent.at.selected != k {
                        wb.agent.at.selected = k;
                        cx.request_redraw();
                    }
                    return true;
                }
                // a press on text that moves is a selection (past the edge the chat scrolls)
                if self.sel_press.is_some() {
                    self.sel_drag(wb, *pos);
                    cx.request_redraw();
                }
                // a code block's copy button shows while the pointer is over the block
                if !self.under_popup(*pos) && self.code_hover_at(*pos) {
                    cx.request_redraw();
                }
                // a web address or a path under the pointer: the hand, an underline, a tooltip
                self.link_hover_at(wb, cx, *pos);
                let h = self.act_at(*pos);
                if h != self.hover {
                    self.hover = h;
                    cx.request_redraw();
                }
                // an Explorer drag over the chat: the drop target shows
                let over = wb.file_drag.is_some() && wb.layout.aux.contains(*pos);
                if over != self.drop_hover {
                    self.drop_hover = over;
                    cx.request_redraw();
                }
                false
            }
            Event::MouseDown { button: MouseButton::Left, pos, .. } => {
                if self.at.open {
                    if let Some(k) = self.at.hits.iter().find(|(r, _)| r.contains(*pos)).map(|(_, k)| *k) {
                        wb.agent.at.selected = k;
                        self.at_accept(wb, cx);
                        return true;
                    }
                    if self.at.rect.is_some_and(|r| r.contains(*pos)) {
                        return true;
                    }
                    // a click elsewhere closes it (and acts on what is under it)
                    self.at_close(wb);
                    cx.request_redraw();
                }
                if self.slash.rect.is_some_and(|r| r.contains(*pos)) && !self.slash.hits.iter().any(|(r, _)| r.contains(*pos)) {
                    // the box's border or padding: the popup owns the click
                    return true;
                }
                if let Some(k) = self.slash.hits.iter().find(|(r, _)| r.contains(*pos)).map(|(_, k)| *k) {
                    self.slash.selected = k;
                    if let Some(t) = self.slash.accept() {
                        self.input.set_text(&t);
                    }
                    self.slash.shown.clear();
                    self.slash.rect = None;
                    self.slash.hits.clear();
                    self.input.set_focused(true);
                    cx.request_redraw();
                    return true;
                }
                let hit = self.act_at(*pos);
                // text of the conversation (a tool row too: its click still toggles it when the
                // pointer does not move): a selection starts; a press on any other action, or
                // on nothing, clears it
                let on_text_act = hit.is_some_and(|i| matches!(self.acts[i].1, Act::ToggleTool(_)));
                let in_view = self.transcript_rect.contains(*pos) && !self.under_popup(*pos);
                let (clicks, shift) = match ev {
                    Event::MouseDown { click_count, mods, .. } => (*click_count, mods.shift),
                    _ => (1, false),
                };
                let text_down = in_view && (hit.is_none() || on_text_act) && self.sel_down(wb, *pos, clicks, shift, on_text_act);
                self.link_down(*pos, clicks, shift, text_down && hit.is_none());
                if !text_down {
                    self.clear_sel();
                    if hit.is_some() || in_view {
                        self.text_focus = false;
                    }
                }
                if self.gauge_pop && !self.painted.gauge_pop.is_some_and(|r| r.contains(*pos)) && !hit.is_some_and(|i| self.acts[i].1 == Act::Gauge) {
                    self.gauge_pop = false;
                }
                match hit {
                    _ if text_down && hit.is_none() => {}
                    Some(i) if self.acts[i].1 == Act::Input => {
                        self.text_focus = false;
                        self.focus = None;
                        self.input.set_focused(true);
                        self.input.event(ev, cx);
                    }
                    Some(i) => {
                        self.pressed = Some((i, now));
                        self.run_press = Some(self.acts[i].1.clone()).filter(|a| matches!(a, Act::RunCode(_)) && self.run_ready(a, now));
                        if !text_down && matches!(self.acts[i].1, Act::RunCode(_)) {
                            // a press on Run never gives it the keyboard: a press taken back by
                            // moving off would leave the next Space typed to run the command
                            self.focus = None;
                        } else if !text_down {
                            self.focus_at(Some(i));
                            self.mouse_focus = true;
                            self.input.set_focused(false);
                        }
                    }
                    None => {}
                }
                cx.request_redraw();
                true
            }
            Event::MouseUp { button: MouseButton::Left, pos, .. } => {
                if self.input.is_dragging() {
                    self.input.event(ev, cx);
                }
                // the end of a drag over text: no button acts on the release
                let pressed_text = self.sel_press.is_some();
                if self.sel_up() {
                    self.links.down = None;
                    self.pressed = None;
                    cx.request_redraw();
                    return true;
                }
                // a click (no movement) on a web address or a path acts
                if pressed_text && self.link_up(wb, cx, *pos) {
                    self.pressed = None;
                    return true;
                }
                self.links.down = None;
                if let Some((i, at)) = self.pressed.take()
                    && self.acts.get(i).is_some_and(|(r, _)| r.contains(*pos))
                {
                    let act = self.acts[i].1.clone();
                    if let Act::Card(pid, _) | Act::CardMode(pid, _) = &act
                        && !card_press_ok(wb, *pid, at)
                    {
                        return true;
                    }
                    // No allow before the card's header and request line were seen
                    if let Act::Card(pid, choice) = &act
                        && *choice != Choice::Deny
                        && !self.request_seen(pid)
                    {
                        return true;
                    }
                    if let Act::QOption(pid, ..) | Act::QOther(pid, _) | Act::QSubmit(pid) = &act
                        && !ask::guard_ok(wb, *pid, at)
                    {
                        return true;
                    }
                    // Run: the button pressed is the one released on, and was there long enough
                    if matches!(act, Act::RunCode(_)) && self.run_press.take().as_ref() != Some(&act) {
                        return true;
                    }
                    // a proposal's buttons: only a press made after the row's guard
                    if let Some(id) = proposal_of(&act)
                        && !self.proposal_ok(id, at)
                    {
                        return true;
                    }
                    self.activate(wb, cx, act, true);
                }
                true
            }
            Event::Scroll { delta, pos, .. } => {
                // the wheel over the `@` popup scrolls its rows (not the conversation behind it)
                if self.at.open && self.at.rect.is_some_and(|r| r.contains(*pos)) {
                    let max = wb.agent.at.items.len().saturating_sub(self.at.fit.clamp(1, AT_ROWS));
                    self.at.scroll = if delta.y > 0.0 { (self.at.scroll + 1).min(max) } else { self.at.scroll.saturating_sub(1) };
                    cx.request_redraw();
                    return true;
                }
                if self.transcript_rect.contains(*pos) || (centre::is_agent(wb) && wb.layout.aux.contains(*pos)) {
                    let max = (self.content_h - self.transcript_rect.h).max(0.0);
                    self.scroll = (self.scroll + delta.y).clamp(0.0, max);
                    self.stick_bottom = self.scroll >= max - 1.0;
                    cx.request_redraw();
                }
                true
            }
            Event::MouseDown { button: MouseButton::Right, pos, .. } => {
                // a change card's file row: Open in Editor, Copy path
                if let Some(Act::ChangeFile(_, p)) = self.act_at(*pos).map(|i| self.acts[i].1.clone()) {
                    use crate::menu::MenuEntry;
                    let f = p.to_string_lossy().into_owned();
                    // the menu carries the path as text: a name that is not
                    // Unicode has no Open in Editor (its lossy spelling could name another file)
                    let mut entries = Vec::new();
                    if let Some(exact) = p.to_str() {
                        entries.push(MenuEntry::with_args("Open in Editor", crate::agent_mode::OPEN_IN_EDITOR, json!({"file": exact})));
                    }
                    entries.push(MenuEntry::with_args("Copy Path", "agent.copyText", json!({"text": f})));
                    wb.open_context_menu(*pos, entries);
                    cx.request_redraw();
                    return true;
                }
                if self.under_popup(*pos) {
                    return true;
                }
                if self.transcript_rect.contains(*pos) {
                    return self.sel_menu(wb, cx, *pos);
                }
                false
            }
            Event::KeyDown { key: Key::F(2), .. } if centre::is_agent(wb) && !self.welcome_showing => {
                centre::rename(wb, cx);
                true
            }
            Event::KeyDown { key, mods, text, .. } => {
                // a click on the conversation's text gave it the keys: Ctrl+A, Ctrl+C, Escape
                if self.text_focus && self.focus.is_none() && !self.welcome_showing && self.sel_key(cx, key, mods) {
                    return true;
                }
                // a request card's field for the environment's name: text and paste type into
                // it, Backspace deletes, Enter never answers, Escape denies; Tab and the arrows
                // move the focus as from any card control
                if let Some(Act::CardField(pid)) = self.focus.clone()
                    && self.focus_index().is_some()
                {
                    let paste = (matches!(key, Key::Char('v')) && mods.ctrl && !mods.alt) || (matches!(key, Key::Insert) && mods.shift);
                    match key {
                        Key::Enter => return true,
                        Key::Escape => {
                            if card_key_ok(wb, pid, &Choice::Deny, false, now) {
                                super::answer(wb, pid, &Choice::Deny);
                            }
                            cx.request_redraw();
                            return true;
                        }
                        Key::Backspace => {
                            self.edit_field(wb, pid, None, now);
                            cx.request_redraw();
                            return true;
                        }
                        _ if paste => {
                            if let Some(t) = cx.clipboard_get() {
                                self.edit_field(wb, pid, Some(&t), now);
                            }
                            cx.request_redraw();
                            return true;
                        }
                        Key::Tab | Key::Up | Key::Down | Key::Left | Key::Right => {}
                        _ => {
                            if let Some(t) = text.as_deref()
                                && !mods.has_command_mods()
                            {
                                self.edit_field(wb, pid, Some(t), now);
                            }
                            cx.request_redraw();
                            return true;
                        }
                    }
                }
                // the `@` popup takes its keys (Enter and Tab accept: nothing is sent, the focus stays)
                if self.focus.is_none() && !self.welcome_showing && self.at_key(wb, cx, *key, *mods) {
                    return true;
                }
                // the `/` suggestions take the keys they need while they are open
                if self.focus.is_none() && !self.welcome_showing && self.slash.open(self.input.text()) {
                    match key {
                        Key::Up => {
                            self.slash.selected = self.slash.selected.saturating_sub(1);
                            cx.request_redraw();
                            return true;
                        }
                        Key::Down => {
                            self.slash.selected += 1;
                            cx.request_redraw();
                            return true;
                        }
                        Key::Tab | Key::Enter if !mods.shift => {
                            if let Some(t) = self.slash.accept() {
                                self.input.set_text(&t);
                            }
                            self.slash.shown.clear();
                            self.slash.rect = None;
                            cx.request_redraw();
                            return true;
                        }
                        Key::Escape => {
                            self.slash.dismissed = Some(self.input.text().to_string());
                            cx.request_redraw();
                            return true;
                        }
                        _ => {}
                    }
                }
                let n = self.acts.len();
                match key {
                    // the welcome has no input box and nothing to stop
                    Key::Escape if self.welcome_showing => return true,
                    Key::Escape if self.gauge_pop => {
                        self.gauge_pop = false;
                        self.focus = Some(Act::Gauge);
                        cx.request_redraw();
                        return true;
                    }
                    // a selection in the message box: Escape drops it (the turn goes on)
                    Key::Escape if self.focus.is_none() && !self.input.selection().is_empty() => {
                        self.input.collapse();
                        cx.request_redraw();
                        return true;
                    }
                    Key::Escape => {
                        // Stops the turn only from the input (a picker, toast or dialog took
                        // its Escape before it got here); on a focused button or card it only
                        // returns to the input. The Stop button / Agent: Stop always work.
                        if self.focus.is_some() {
                            self.focus = None;
                            self.card_moved = None;
                            self.input.set_focused(true);
                        } else {
                            super::cancel(wb);
                        }
                        cx.request_redraw();
                        return true;
                    }
                    Key::Tab if self.gauge_pop => {
                        // the open context popover holds Tab: its button, its close button
                        let order: Vec<usize> = (0..n).filter(|&i| self.acts[i].1 == Act::GaugeHandoff).chain((0..n).filter(|&i| self.acts[i].1 == Act::GaugeClose)).collect();
                        let pos = self.focus_index().and_then(|f| order.iter().position(|&o| o == f));
                        let to = match (pos, mods.shift) {
                            (None, _) => order.first().copied(),
                            (Some(p), false) => order.get((p + 1) % order.len().max(1)).copied(),
                            (Some(p), true) => order.get((p + order.len() - 1) % order.len().max(1)).copied(),
                        };
                        self.focus_at(to);
                        self.input.set_focused(self.focus.is_none());
                        cx.request_redraw();
                        return true;
                    }
                    // the suggested next message goes into the box, to edit or send; nothing is sent
                    Key::Tab
                        if self.focus.is_none()
                            && !mods.shift
                            && !mods.has_command_mods()
                            && self.input.text().is_empty()
                            && self.painted.suggestion.is_some()
                            && self.painted.suggestion == suggested_next(wb) =>
                    {
                        if let Some(t) = self.painted.suggestion.take() {
                            self.input.set_text(&t);
                        }
                        cx.request_redraw();
                        return true;
                    }
                    Key::Tab => {
                        // on a question card Tab goes question by question (arrows go row by row)
                        let f = self.focus_index();
                        let fg = f.and_then(|f| ask::group(&self.acts[f].1));
                        let mut order: Vec<usize> = Vec::new();
                        let mut last: Option<(CardId, usize)> = None;
                        for i in (0..n).filter(|&i| self.acts[i].1.focusable()) {
                            match ask::group(&self.acts[i].1) {
                                Some(g) if Some(g) == last => {}
                                Some(g) => {
                                    last = Some(g);
                                    order.push(if Some(g) == fg { f.unwrap_or(i) } else { i });
                                }
                                None => {
                                    last = None;
                                    order.push(i);
                                }
                            }
                        }
                        let pos = self.focus_index().and_then(|f| order.iter().position(|&o| o == f));
                        let to = match (pos, mods.shift) {
                            (None, false) => order.first().copied(),
                            (None, true) => order.last().copied(),
                            (Some(p), false) => order.get(p + 1).copied(),
                            (Some(p), true) => if p == 0 { None } else { order.get(p - 1).copied() },
                        };
                        self.focus_at(to);
                        self.note_focus_move(wb, now);
                        self.input.set_focused(self.focus.is_none());
                        cx.request_redraw();
                        return true;
                    }
                    _ => {}
                }
                if let Some(f) = self.focus_index() {
                    // typing into the "Other" field of a question card (a space included)
                    if let Some((_, Act::QOther(pid, qi))) = self.acts.get(f).cloned()
                        && wb.agent.cards.get(&pid).is_some_and(|c| c.answer.is_none() && c.q.other_on.get(qi) == Some(&true))
                        && let Some(t) = text
                        && !mods.has_command_mods()
                        && !matches!(key, Key::Enter | Key::Tab | Key::Escape | Key::Backspace)
                    {
                        if ask::guard_ok(wb, pid, now) {
                            super::ask::edit_other(wb, pid, qi, Some(t));
                        }
                        cx.request_redraw();
                        return true;
                    }
                    match key {
                        Key::Up | Key::Left => {
                            let to = (0..f).rev().find(|&i| self.acts[i].1.focusable()).or(Some(f));
                            self.focus_at(to);
                            self.note_focus_move(wb, now);
                        }
                        Key::Down | Key::Right => {
                            let to = (f + 1..n).find(|&i| self.acts[i].1.focusable()).or(Some(f));
                            self.focus_at(to);
                            self.note_focus_move(wb, now);
                        }
                        Key::Backspace if matches!(self.acts.get(f), Some((_, Act::QOther(..)))) => {
                            if let Some((_, Act::QOther(pid, qi))) = self.acts.get(f).cloned()
                                && ask::guard_ok(wb, pid, now)
                            {
                                super::ask::edit_other(wb, pid, qi, None);
                            }
                        }
                        Key::Enter | Key::Char(' ') | Key::Space => {
                            if let Some((_, act)) = self.acts.get(f).cloned() {
                                if let Act::QOption(pid, ..) | Act::QOther(pid, _) | Act::QSubmit(pid) = &act
                                    && !ask::guard_ok(wb, *pid, now)
                                {
                                    return true;
                                }
                                if let Act::Card(pid, choice) = &act
                                    && (!card_key_ok(wb, *pid, choice, self.card_moved.as_ref() == Some(&act), now) || (*choice != Choice::Deny && !self.request_seen(pid)))
                                {
                                    return true;
                                }
                                if let Act::CardMode(pid, _) = &act
                                    && !card_key_ok(wb, *pid, &Choice::AllowOnce, self.card_moved.as_ref() == Some(&act), now)
                                {
                                    return true;
                                }
                                if let Some(id) = proposal_of(&act)
                                    && !self.proposal_ok(id, now)
                                {
                                    return true;
                                }
                                self.activate(wb, cx, act, false);
                            }
                        }
                        _ => {}
                    }
                    cx.request_redraw();
                    return true;
                }
                if self.welcome_showing {
                    // no input box: nothing is typed anywhere
                    return true;
                }
                // the input
                match key {
                    // an image on the clipboard: an image attachment (text pastes as before)
                    Key::Char('v') if mods.ctrl && !mods.alt && !mods.shift && self.paste_image(wb, cx) => {
                        cx.request_redraw();
                        true
                    }
                    Key::Enter if !mods.shift && !mods.ctrl && !mods.alt => {
                        submit_from_view_inner(self, wb, cx, None, false);
                        cx.request_redraw();
                        true
                    }
                    // Send Now: into the running turn (or Stop, then send)
                    Key::Enter if mods.ctrl && !mods.shift && !mods.alt => {
                        submit_from_view_inner(self, wb, cx, None, true);
                        // (the text is gone: the popup goes with it)
                        self.at_edited(wb, cx);
                        cx.request_redraw();
                        true
                    }
                    Key::Enter if mods.shift => {
                        let r = self.input.event(&Event::TextInput("\n".into()), cx);
                        let _ = r;
                        // a new line ends the word: the popup closes
                        self.at_edited(wb, cx);
                        true
                    }
                    Key::Up if !mods.shift && self.input.selection().is_empty() && !self.history.is_empty() && self.input.caret_on_first_row(cx) => {
                        let i = match self.hist_pos {
                            None => self.history.len() - 1,
                            Some(0) => 0,
                            Some(p) => p - 1,
                        };
                        self.hist_pos = Some(i);
                        let t = self.history[i].clone();
                        self.input.set_text(&t);
                        cx.request_redraw();
                        true
                    }
                    Key::Down if !mods.shift && self.input.selection().is_empty() && self.hist_pos.is_some() && self.input.caret_on_last_row(cx) => {
                        let p = self.hist_pos.unwrap_or(0) + 1;
                        if p >= self.history.len() {
                            self.hist_pos = None;
                            self.input.set_text("");
                        } else {
                            self.hist_pos = Some(p);
                            let t = self.history[p].clone();
                            self.input.set_text(&t);
                        }
                        cx.request_redraw();
                        true
                    }
                    _ => {
                        self.input.set_focused(true);
                        // (what precedes the text: before a selection it replaces, not before the caret)
                        let before = self.input.text()[..self.input.selection().start].to_string();
                        self.input.event(ev, cx);
                        // the keyboard types `@` as a key press that carries text (the
                        // text-input event is only the IME's): the same `@` as below
                        if text.as_deref() == Some("@") {
                            self.at_typed(wb, cx, &before);
                        } else {
                            self.at_edited(wb, cx);
                        }
                        true
                    }
                }
            }
            Event::TextInput(t) => {
                // (only into a field on screen, as the key branch: never a hidden card's)
                if let Some(Act::CardField(pid)) = self.focus.clone()
                    && self.focus_index().is_some()
                {
                    self.edit_field(wb, pid, Some(t), now);
                    cx.request_redraw();
                    return true;
                }
                if let Some(Act::QOther(pid, qi)) = self.focus.clone() {
                    if ask::guard_ok(wb, pid, now) {
                        super::ask::edit_other(wb, pid, qi, Some(t));
                        cx.request_redraw();
                    }
                    return true;
                }
                if self.focus.is_some() || self.welcome_showing {
                    return true;
                }
                self.text_focus = false;
                self.input.set_focused(true);
                // (what precedes the text: before a selection it replaces, not before the caret)
                let before = self.input.text()[..self.input.selection().start].to_string();
                self.input.event(ev, cx);
                // the folder snapshot the next message needs walks now if it must walk
                super::guard::warm(wb);
                if t == "/" && before.is_empty() && wb.agent.custom.inv.is_none() {
                    // the command and skill files join the agent's own list
                    super::customize::rescan(wb);
                }
                if t == "@" {
                    self.at_typed(wb, cx, &before);
                } else {
                    self.at_edited(wb, cx);
                }
                true
            }
            _ => false,
        }
    }

    fn tooltip_at(&mut self, wb: &Workbench, pos: Point) -> Option<crate::tooltip::Target> {
        // a row of the History tab
        if let Some(t) = super::history_tab::tooltip_at(wb, pos) {
            return Some(t);
        }
        // a terminal chat's strip
        if self.term_body
            && super::termchat::shown(wb).is_some()
            && let Some(t) = self.term_ui.tooltip_at(wb, pos)
        {
            return Some(t);
        }
        if self.transcript_rect.contains(pos)
            && !self.under_popup(pos)
            && let Some((r, t)) = self.result_tips.iter().find(|(r, _)| r.contains(pos))
        {
            return Some(crate::tooltip::Target::new(*r, t.clone(), crate::tooltip::Place::Above));
        }
        if let Some((r, t)) = self.queued_tips.iter().find(|(r, _)| r.contains(pos)) {
            return Some(crate::tooltip::Target::new(*r, t.clone(), crate::tooltip::Place::Above));
        }
        // a web address or a path of the conversation (an act lies over it where one is)
        if self.act_at(pos).is_none()
            && self.transcript_rect.contains(pos)
            && !self.under_popup(pos)
            && let Some((r, t)) = self.links.tip_at(pos)
        {
            return Some(crate::tooltip::Target::new(r, t.to_string(), crate::tooltip::Place::Below));
        }
        // the topmost act, as a click finds it (the catch-up banner's Dismiss lies over the banner's own act)
        let (r, a) = &self.acts[self.act_at(pos)?];
        let t = self.act_tip(wb, a)?;
        Some(crate::tooltip::Target::new(*r, t, crate::tooltip::Place::Below))
    }

    fn dump_state(&self) -> Value {
        json!({ "input": self.input.text(), "inputSelection": self.input_selection(), "focus": self.focus.as_ref().map(Act::label), "slash": self.slash.dump(), "at": self.at_dump() })
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

/// See [`ChatView::link_allowed`].
pub fn link_allowed(wb: &Workbench, p: &std::path::Path) -> bool {
    let sel = wb.agent.selected.clone();
    let Some(rt) = wb.agent.rt(&sel) else { return false };
    // a regular file, as the folder's host says (a remote host: as it last reported)
    rt.policy().may_show(rt.fs(), p) && super::hostfs::info(wb, p).is_some_and(|i| i.is_file)
}

/// A hash of the text typed into a request card's field (0 for none).
fn typed_hash(t: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    if t.is_empty() {
        return 0;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    t.hash(&mut h);
    h.finish()
}

/// Keep only the entries of the cards still waiting (`waiting`) in the view's per-card maps:
/// an answered or removed card is never painted as waiting again, so its entries would only
/// grow the maps (one per card ever shown).
fn prune_card_maps<V>(layout: &mut HashMap<CardId, V>, frame: &mut HashMap<CardId, u64>, waiting: impl Fn(&CardId) -> bool) {
    layout.retain(|k, _| waiting(k));
    frame.retain(|k, _| waiting(k));
}

/// A click on a card option counts only when its press came after the guard.
impl ChatView {
    /// A request card's header row and request line were each fully in view since it was
    /// armed; other cards: always.
    /// The `/` suggestions, painted after everything else of the panel.
    fn paint_slash(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx) {
        if let Some(anchor) = self.slash_anchor.take() {
            let txt = self.input.text().to_string();
            self.slash.paint(wb, scene, cx, anchor, &txt);
            if let Some(r) = self.slash.rect {
                self.covers.push((self.acts.len(), r));
            }
        } else {
            self.slash.rect = None;
        }
    }

    /// A popup painted over the chat is at `pos`.
    fn under_popup(&self, pos: Point) -> bool {
        self.covers.iter().any(|(_, r)| r.contains(pos))
    }

    /// Action `i` (pushed before a popup that is at `pos`) lies under that popup.
    fn covered(&self, i: usize, pos: Point) -> bool {
        self.covers.iter().any(|(from, r)| i < *from && r.contains(pos))
    }

    /// The topmost action at `pos`, never one a popup covers there.
    fn act_at(&self, pos: Point) -> Option<usize> {
        (0..self.acts.len()).rev().find(|&i| self.acts[i].0.contains(pos) && !self.covered(i, pos))
    }

    fn request_seen(&self, pid: &CardId) -> bool {
        self.card_seen.get(pid).is_none_or(|(h, l)| *h && *l)
    }

    /// A key proposal row's button pressed (or Enter given) at `at`: only after the row's input
    /// guard, counted from when the row was last armed on screen (a row never painted: never).
    fn proposal_ok(&self, id: u64, at: Duration) -> bool {
        self.proposal_armed.get(&id).is_some_and(|(s, _, _)| at >= *s + crate::modal::INPUT_GUARD)
    }
}

/// The key proposal row a button act belongs to.
fn proposal_of(act: &Act) -> Option<u64> {
    match act {
        Act::ProposalReview(id) | Act::ProposalDismiss(id) | Act::ProposalOpenAgain(id) => Some(*id),
        _ => None,
    }
}

fn card_press_ok(wb: &Workbench, pid: CardId, pressed_at: Duration) -> bool {
    let Some(c) = wb.agent.cards.get(&pid) else { return false };
    c.answer.is_none() && c.shown_at.is_some_and(|s| pressed_at >= s + crate::modal::INPUT_GUARD)
}

/// Enter on a card option: after the guard; an option that may allow only when a
/// deliberate focus move made after the guard landed on exactly this option.
fn card_key_ok(wb: &Workbench, pid: CardId, choice: &Choice, moved_here_after_guard: bool, now: Duration) -> bool {
    let Some(c) = wb.agent.cards.get(&pid) else { return false };
    if c.answer.is_some() || c.shown_at.is_none_or(|s| now < s + crate::modal::INPUT_GUARD) {
        return false;
    }
    !choice.needs_deliberate() || moved_here_after_guard
}

impl ChatView {
    /// Type `text` into request card `pid`'s field (None: delete the last character). A paste
    /// is typing. Every edit re-arms the card's input guard here, in the input handler (a
    /// click handled with the last keystroke never counts), and forgets a deliberate move.
    fn edit_field(&mut self, wb: &mut Workbench, pid: CardId, text: Option<&str>, now: Duration) {
        let Some(c) = wb.agent.cards.get_mut(&pid) else { return };
        if c.answer.is_some() || !c.prompt.connection.as_ref().is_some_and(|k| k.typed_env.is_some()) {
            return;
        }
        if !type_into(&mut c.typed, &mut c.shown_at, text, now) {
            return;
        }
        self.card_moved = None;
        wb.agent.chat_dirty = true;
    }

    /// A focus move by the user (Tab / arrows): deliberate when made after the card's guard.
    fn note_focus_move(&mut self, wb: &Workbench, now: Duration) {
        self.card_moved = None;
        if let Some(act @ (Act::Card(pid, _) | Act::CardMode(pid, _))) = self.focus.clone() {
            let after = wb.agent.cards.get(&pid).and_then(|c| c.shown_at).is_some_and(|s| now >= s + crate::modal::INPUT_GUARD);
            if after {
                self.card_moved = Some(act);
            }
        }
    }

    /// Ctrl+V with an image on the clipboard: an image attachment (`true`); otherwise the
    /// paste is text, handled by the input as before (`false`).
    fn paste_image(&mut self, wb: &mut Workbench, cx: &mut Cx) -> bool {
        // the clipboard tools (wl-paste / xclip) are never the folder's programs
        ferrum_gfx::clipimage::set_workspace_roots(super::hostfs::root_display(wb).into_iter().collect());
        let Some(img) = cx.clipboard_image() else { return false };
        let n = self.attachments.iter().filter(|a| a.image.is_some()).count() + 1;
        let ext = super::attach::IMAGE_TYPES.iter().find(|(_, m)| *m == img.mime).map(|(e, _)| *e).unwrap_or("png");
        match super::attach::image(&format!("Pasted image {n}.{ext}"), &img.mime, img.bytes) {
            Ok(a) => self.attachments.push(a),
            Err(e) => super::push_extra(wb, &wb.agent.selected.clone(), Extra::Notice(e)),
        }
        true
    }

    /// An `@` was just typed: at the start of the input or after a space it is the mention
    /// key and the file and folder list opens at once (Claude Code, Cursor): a popup at the
    /// caret on a local folder, the server's / the in-app pick elsewhere.
    /// `before` is what preceded the typed text.
    fn at_typed(&mut self, wb: &mut Workbench, cx: &mut Cx, before: &str) {
        if !(before.is_empty() || before.ends_with(char::is_whitespace)) {
            // a second `@` in the word (`@@`, `@foo@`): the query is the text since the first
            self.at_edited(wb, cx);
            return;
        }
        let at = self.input.cursor().saturating_sub(1);
        if self.input.text().get(at..self.input.cursor()) == Some("@") && at_files::open_popup(wb) {
            self.at = AtPopup { open: true, start: at, ..Default::default() };
            cx.request_redraw();
            return;
        }
        // the `@` stays in the input until something is picked (Esc leaves it as typed text)
        attach_file(wb, cx);
        wb.agent.at.typed = wb.quick.is_some();
    }

    /// The popup closes; the text stays as typed.
    fn at_close(&mut self, wb: &mut Workbench) {
        if self.at.open {
            self.at = AtPopup::default();
            at_files::close_popup(wb);
        }
    }

    /// After the input changed or the caret moved: the text between the `@` and the caret is
    /// the query; the popup closes when the `@` is gone, the caret left the word, or a space
    /// ended it.
    fn at_edited(&mut self, wb: &mut Workbench, cx: &mut Cx) {
        if !self.at.open {
            return;
        }
        let span = at_query(self.input.text(), self.at.start, self.input.cursor(), self.input.selection().is_empty());
        match span {
            Some(q) if !q.contains(char::is_whitespace) => {
                let q = q.to_string();
                if at_files::asked(wb) != Some(q.trim()) {
                    at_files::query_popup(wb, &q);
                    self.at.scroll = 0;
                }
            }
            _ => self.at_close(wb),
        }
        cx.request_redraw();
    }

    /// Accept the selected row: the `@query` span becomes the attachment (a file, or a folder
    /// reference), by the rules of a drop.
    fn at_accept(&mut self, wb: &mut Workbench, cx: &mut Cx) {
        let Some(it) = wb.agent.at.items.get(wb.agent.at.selected).cloned() else {
            // no row (nothing found, no folder, still indexing): Enter / Tab close the popup, the text stays
            // and nothing is sent
            self.at_close(wb);
            cx.request_redraw();
            return;
        };
        // the `@query` span is checked again now: text restored or inserted in front, a send, a
        // moved caret all make it something else, and then nothing is deleted
        if at_query(self.input.text(), self.at.start, self.input.cursor(), self.input.selection().is_empty()).is_none() {
            self.at_close(wb);
            cx.request_redraw();
            return;
        }
        self.input.replace_range(self.at.start..self.input.cursor(), "");
        self.at_close(wb);
        let path = PathBuf::from(&it.id);
        self.attach_paths(wb, std::slice::from_ref(&path));
        // a folder of the list is a folder chip ("src/") whatever the host's facts say yet (a remote
        // folder's facts may not have arrived)
        if it.label.ends_with('/')
            && let Some(a) = self.attachments.last_mut()
            && a.path == path
            && a.image.is_none()
        {
            a.dir = true;
            if !a.label.ends_with('/') {
                a.label.push('/');
            }
        }
        self.input.set_focused(true);
        cx.request_redraw();
    }

    /// The `@` popup's keys while it is open. `Some`: the key is its own.
    fn at_key(&mut self, wb: &mut Workbench, cx: &mut Cx, key: Key, mods: ferrum_gfx::Modifiers) -> bool {
        if !self.at.open {
            return false;
        }
        if at_query(self.input.text(), self.at.start, self.input.cursor(), self.input.selection().is_empty()).is_none() {
            // the span is not there any more: the key is the input's
            self.at_close(wb);
            return false;
        }
        let n = wb.agent.at.items.len();
        let page = self.at.fit.clamp(1, AT_ROWS).saturating_sub(1).max(1);
        match key {
            Key::Up if n > 0 => wb.agent.at.selected = wb.agent.at.selected.saturating_sub(1),
            Key::Down if n > 0 => wb.agent.at.selected = (wb.agent.at.selected + 1).min(n - 1),
            Key::PageUp if n > 0 => wb.agent.at.selected = wb.agent.at.selected.saturating_sub(page),
            Key::PageDown if n > 0 => wb.agent.at.selected = (wb.agent.at.selected + page).min(n - 1),
            Key::Up | Key::Down | Key::PageUp | Key::PageDown => {}
            // Enter and Tab accept, and never send / move the focus while the popup is open
            Key::Tab | Key::Enter if !mods.shift && !mods.ctrl && !mods.alt => self.at_accept(wb, cx),
            Key::Escape => self.at_close(wb),
            _ => return false,
        }
        cx.request_redraw();
        true
    }

    fn at_dump(&self) -> Value {
        let j = |r: Rect| json!([r.x, r.y, r.w, r.h]);
        json!({
            "open": self.at.open,
            "query": self.at.query,
            "items": self.at.shown,
            "message": self.at.message,
            "selected": self.at.selected,
            "scroll": self.at.scroll,
            "fit": self.at.fit,
            "rect": self.at.rect.map(j),
            "inputRect": j(self.at.input_rect),
            "caret": j(self.at.caret),
            "rows": self.at.hits.iter().map(|(r, k)| json!({"rect": j(*r), "index": k})).collect::<Vec<_>>(),
        })
    }

    /// The `@` popup, painted last: a box above the caret (below the input when there is no
    /// room above), at most [`AT_ROWS`] rows, the selected one scrolled into view.
    fn paint_at(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx) {
        self.at.rect = None;
        self.at.hits.clear();
        let Some((input_box, panel)) = self.at_anchor.take() else { return };
        if !self.at.open || !self.input.is_focused() {
            if self.at.open && !self.input.is_focused() {
                // the input lost the focus: the popup goes with it (its list state is closed at the
                // next mirror, which may change the workbench)
                self.at.open = false;
                self.at.lost = true;
            }
            return;
        }
        let m = wb.m;
        let th = &wb.theme;
        let items = &wb.agent.at.items;
        let sel = wb.agent.at.selected.min(items.len().saturating_sub(1));
        self.at.input_rect = self.input.rect();
        let caret = self.input.caret_rect();
        self.at.caret = caret;
        self.at.shown = items.iter().map(|i| i.label.clone()).collect();
        self.at.message = wb.agent.at.message.clone();
        self.at.selected = sel;
        self.at.query = self.input.text().get(self.at.start + 1..self.input.cursor()).unwrap_or("").to_string();
        let row = m.px(24.0);
        // a line under the rows says what the list is (still indexing, cut short, a failure)
        let footer = usize::from(!items.is_empty() && !wb.agent.at.message.is_empty());
        let mut rows = items.len().clamp(1, AT_ROWS);
        let mut h = (rows + footer) as f32 * row + m.px(4.0);
        let w = m.px(420.0).min(panel.w - m.px(16.0)).max(m.px(160.0));
        let cx0 = if caret.w > 0.0 { caret.x } else { input_box.x };
        let x = cx0.min(panel.right() - m.px(8.0) - w).max(panel.x + m.px(8.0)).round();
        let anchor_top = if caret.h > 0.0 { caret.y.min(input_box.y) } else { input_box.y };
        let mut y = anchor_top - h - m.px(4.0);
        if y < panel.y + m.px(4.0) {
            // no room above: under the input, fewer rows when the panel ends before the box does
            y = input_box.bottom() + m.px(4.0);
            let room = panel.bottom() - y - m.px(4.0);
            if h > room {
                rows = (((room - m.px(4.0)) / row).floor() as usize).saturating_sub(footer).clamp(1, rows);
                h = (rows + footer) as f32 * row + m.px(4.0);
            }
            y = y.min(panel.bottom() - h - m.px(2.0)).max(panel.y);
        }
        self.at.fit = rows;
        let r = Rect::new(x, y.round(), w, h);
        if sel != self.at.revealed {
            self.at.revealed = sel;
            if sel < self.at.scroll {
                self.at.scroll = sel;
            } else if sel >= self.at.scroll + rows {
                self.at.scroll = sel + 1 - rows;
            }
        }
        self.at.scroll = self.at.scroll.min(items.len().saturating_sub(rows));
        scene.push_layer();
        crate::view_kit::popup_box(scene, th, &m, r, m.px(6.0), th.menu_bg, th.menu_border, 1);
        self.at.rect = Some(r);
        if items.is_empty() {
            let msg = if wb.agent.at.message.is_empty() { super::chat::at_files::LISTING } else { wb.agent.at.message.as_str() };
            let l = cx.text().shape(msg, FontId::UI, m.ui, th.text_subtle);
            scene.draw_text_line(&l, Point::new(r.x + m.px(8.0), r.y + m.px(2.0)), row);
        }
        for (k, it) in items.iter().enumerate().skip(self.at.scroll).take(rows) {
            let y = r.y + m.px(2.0) + (k - self.at.scroll) as f32 * row;
            let rr = Rect::new(r.x + 1.0, y, r.w - 2.0, row);
            if k == sel {
                scene.fill_rect(rr, th.get("editorSuggestWidget.selectedBackground", th.list_active_bg));
            }
            let fg = if k == sel { th.list_active_fg } else { th.fg };
            let l = crate::view_kit::ellipsize(cx, &it.label, FontId::UI, m.ui, (rr.w * 0.6).max(0.0), fg);
            scene.draw_text_line(&l, Point::new(rr.x + m.px(8.0), y), row);
            let dx = rr.x + m.px(16.0) + l.width();
            if !it.description.is_empty() && dx < rr.right() - m.px(8.0) {
                let d = cx.text().shape(&it.description, FontId::UI, m.ui_small, th.desc_fg);
                scene.push_clip(Rect::new(dx, y, rr.right() - dx - m.px(8.0), row));
                scene.draw_text_line(&d, Point::new(dx, y), row);
                scene.pop_clip();
            }
            self.at.hits.push((rr, k));
        }
        if footer == 1 {
            let l = crate::view_kit::ellipsize(cx, &wb.agent.at.message, FontId::UI, m.ui_small, r.w - m.px(16.0), th.text_subtle);
            scene.draw_text_line(&l, Point::new(r.x + m.px(8.0), r.y + m.px(2.0) + rows as f32 * row), row);
        }
        scene.pop_layer();
        self.covers.push((self.acts.len(), r));
    }

    /// A pick of the `@` list: the `@` the user typed is taken out of the input.
    pub fn take_typed_at(&mut self) {
        let mut s = self.input.text().to_string();
        let c = self.input.cursor();
        if c > 0 && s.get(c - 1..c) == Some("@") {
            s.replace_range(c - 1..c, "");
            self.input.set_text(&s);
        }
    }

    /// Attach dropped / dragged paths (each refused one says why in the chat).
    pub fn attach_paths(&mut self, wb: &mut Workbench, paths: &[PathBuf]) {
        let sel = wb.agent.selected.clone();
        for p in paths.iter().take(64) {
            match super::attach::dropped(wb, p) {
                Ok(a) => {
                    if a.image.is_some() || !self.attachments.iter().any(|x| x.path == a.path && x.lines.is_none() && x.image.is_none()) {
                        self.attachments.push(a);
                    }
                }
                Err(e) => super::push_extra(wb, &sel, Extra::Notice(e)),
            }
        }
        self.drop_hover = false;
        wb.agent.chat_dirty = true;
    }

    /// Has the Run button `a` been on screen for the input guard at `at`?
    fn run_ready(&self, a: &Act, at: Duration) -> bool {
        matches!(a, Act::RunCode(o) if self.run_armed.get(&o.command).is_some_and(|(s, _)| at >= *s + crate::modal::INPUT_GUARD))
    }

    fn activate(&mut self, wb: &mut Workbench, cx: &mut Cx, act: Act, clicked: bool) {
        match act {
            // the menu opens at this button and starts nothing: the user picks (a click: no row is
            // highlighted; Enter on the focused button: the agent used last is)
            Act::NewChat => {
                super::termchat::form::close(wb);
                super::menu::open_agent_menu(wb, cx, Some((super::menu::Control::ChatPlus, self.painted.new_chat)), !clicked)
            }
            Act::More if centre::is_agent(wb) => centre::header_menu(wb, self.painted.more, !clicked),
            Act::TitleRename => centre::rename(wb, cx),
            Act::ProjectChip => centre::chip_clicked(wb, self.painted.chip),
            Act::Changes => crate::agent_mode::pane::toggle_changes(wb, cx),
            // a click opens the pane without moving the keyboard; Enter gives it the pane
            Act::ChangeFile(t, p) => self.open_turn_review(wb, cx, t, Some(p), !clicked),
            Act::ReviewTurn(t) => self.open_turn_review(wb, cx, t, None, !clicked),
            Act::KeepAll(t) => super::review::keep_turn_cmd(wb, cx, &json!({"turn": t.0})),
            Act::Undo(t) => super::review::revert_turn_cmd(wb, cx, &json!({"turn": t.0})),
            Act::More => {
                // the title actions VS Code shows, in its order: each
                // entry runs the command the old button ran
                use crate::menu::MenuEntry;
                let follow_on = wb.agent.follow.mode != super::follow::Mode::Off;
                let mut entries = vec![MenuEntry::item("Follow Agent", "agent.toggleFollow"), MenuEntry::item("Review Changes", "agent.reviewLastTurn")];
                if wb.agent.current().is_some() {
                    entries.push(MenuEntry::with_args("Start Fresh with Handoff", "workbench.action.chat.handoff", json!({})));
                }
                if crate::scm::worktrees::can_show(wb) {
                    entries.push(MenuEntry::item("Free Up Space from Agent Copies...", "git.worktrees.show"));
                }
                entries.push(MenuEntry::item("Hide Chat", "workbench.action.chat.close"));
                let r = self.painted.more;
                wb.open_context_menu(Point::new(r.x, r.bottom() + wb.m.px(4.0)), entries);
                if let Some(menu) = wb.context_menu.as_mut() {
                    if follow_on {
                        menu.checked = vec![0];
                    }
                    // opened from the keyboard: its first entry is selected
                    if !clicked {
                        menu.selected = Some(0);
                    }
                }
            }
            Act::Gauge => {
                // a click opens (or closes) the popover; the handoff starts only from its button
                self.gauge_pop = !self.gauge_pop;
                if self.gauge_pop && !clicked {
                    self.focus = Some(Act::GaugeHandoff);
                }
            }
            Act::GaugeHandoff => {
                self.gauge_pop = false;
                self.focus = None;
                wb.run_command(cx, "workbench.action.chat.handoff", &serde_json::json!({}));
            }
            Act::GaugeClose => {
                self.gauge_pop = false;
                self.focus = Some(Act::Gauge);
            }
            // Agent Mode: the handoff document in the side pane
            Act::OpenHandoff(p) if centre::is_agent(wb) => {
                let text = super::handoff::current_text(wb, &p).unwrap_or_default();
                crate::agent_mode::pane::open_doc(wb, cx, crate::agent_mode::pane::Doc { title: "Handoff".into(), text, file: None, code: None, line: None, handoff: None });
            }
            Act::OpenHandoff(p) => {
                wb.open_file(cx, &p, OpenOptions::default());
            }
            Act::History => {
                if clicked {
                    self.focus = None;
                }
                show_history_tab(wb, cx)
            }
            Act::ChatTab => {
                if clicked {
                    self.focus = None;
                }
                super::history_tab::close(wb);
                // back to the chat: the add form closes, nothing written
                super::termchat::form::close(wb);
            }
            Act::Follow => super::follow::toggle(wb, cx),
            Act::ReviewTab => {
                if clicked {
                    self.focus = None;
                }
                super::review::open_last(wb, cx)
            }
            Act::Input => {}
            Act::Send => submit_from_view_inner(self, wb, cx, None, false),
            Act::Queue(k, a) => super::send::act(wb, k, a),
            Act::Stop => {
                super::cancel(wb);
            }
            Act::Pause => super::run_control(wb, "pause"),
            Act::Step => super::run_control(wb, "step"),
            Act::Resume => super::run_control(wb, "resume"),
            Act::PickOption(_) | Act::PickMode | Act::PickModel => {
                let at = self.acts.iter().find(|(_, a)| *a == act).map(|(r, _)| *r).unwrap_or(Rect::ZERO);
                open_dropdown(wb, &act, at);
            }
            Act::ChooseAgent(id) => {
                super::choose_agent(wb, cx, &id);
                // back to the input: the next keys type the message
                self.focus = None;
            }
            Act::CancelChoice => wb.agent.choice = None,
            Act::AddAgent => super::added::show_add(wb),
            Act::AddTerminalAgent => super::termchat::form::open(wb, cx),
            // the plus icon: the system's file dialog; the in-app list where there is none
            Act::Attach => {
                if !crate::dialogs::attach_chat(wb, cx) {
                    attach_file(wb, cx)
                }
            }
            Act::RemoveAttachment(i) => {
                if i < self.attachments.len() {
                    self.attachments.remove(i);
                }
            }
            Act::ToggleTool(id) => {
                if !self.expanded_tools.remove(&id) {
                    self.expanded_tools.insert(id);
                }
            }
            Act::ToggleTask(id) => {
                if !self.expanded_tasks.remove(&id) {
                    self.expanded_tasks.insert(id);
                }
            }
            Act::StopRunning(id) if !self.stop_click(wb, &id) => {}
            Act::StopSubagent(id) | Act::StopRunning(id) => {
                let sel = wb.agent.selected.clone();
                if let Some(sid) = wb.agent.current().map(|(_, _, s)| s.to_string()) {
                    super::subagents::stop(wb, &sel, &sid, &id);
                }
            }
            Act::GoToSubagent(id) => {
                self.expanded_tools.insert(id.clone());
                self.reveal = Some(id);
                self.stick_bottom = false;
            }
            Act::ToggleThought(i) => {
                if !self.expanded_thoughts.remove(&i) {
                    self.expanded_thoughts.insert(i);
                }
            }
            Act::Open(p, _) if !link_allowed(wb, &p) => {}
            // Agent Mode: the pane on that file when the turn's review has it, else
            // Open in Editor on it
            Act::Open(p, _) if centre::is_agent(wb) => {
                let in_turn = super::review::compute(wb).is_some_and(|c| c.review.files.iter().any(|f| f.path == p));
                if in_turn {
                    crate::agent_mode::pane::open_review(wb, cx, None, Some(p), !clicked);
                } else {
                    // the path as it is, never a lossy spelling of it
                    crate::agent_mode::open_path_in_editor(wb, cx, &p, Default::default());
                }
            }
            Act::Open(p, line) => {
                // A click moves focus to the file; Enter from the chat keeps typing focus here.
                super::hostfs::open_in_editor(wb, cx, &p, OpenOptions { preview: true, goto: Some((line.max(1), 1)), focus: clicked, ..Default::default() });
                if !clicked {
                    wb.focus = crate::workbench::Focus::Aux;
                }
            }
            Act::Card(pid, choice) => super::answer(wb, pid, &choice),
            Act::CardMode(pid, cm) => super::modes::answer_with_mode(wb, cx, pid, cm),
            Act::QOption(pid, qi, oi) => super::ask::pick(wb, pid, qi, oi),
            Act::QOther(pid, qi) => super::ask::pick_other(wb, pid, qi),
            Act::QSubmit(pid) => super::ask::submit(wb, pid),
            Act::ExpandCard(pid) => {
                if let Some(c) = wb.agent.cards.get_mut(&pid) {
                    c.expanded = !c.expanded;
                }
                wb.agent.chat_dirty = true;
            }
            // the field only takes the focus (its keys are handled in `event`)
            Act::CardField(_) => {}
            Act::OpenRequest(pid) => crate::vault::cards::open_request(wb, cx, pid),
            Act::Copy(t) => cx.clipboard_set(t),
            Act::RunCode(o) => {
                let now = wb.clock.now();
                if self.run_ready(&Act::RunCode(o.clone()), now) && self.ran_at.is_none_or(|t| now >= t + run_code::AGAIN) {
                    self.ran_at = Some(now);
                    self.focus = None;
                    run_code::pressed(wb, cx, o);
                }
            }
            Act::Agent(id) => super::welcome::pick(wb, cx, &id),
            Act::SignIn(id) => super::welcome::sign_in(wb, cx, &id),
            Act::SignedIn(id) | Act::CheckAgain(id) => super::welcome::check_again(wb, &id),
            Act::InstallPage(id) => super::welcome::open_install_page(wb, &id),
            Act::Back => super::welcome::back(wb),
            Act::Trust => wb.manage_trust(),
            Act::LearnMore => learn_more(wb, cx),
            Act::ToggleActivity => self.activity_open = !self.activity_open,
            Act::CatchupToggle => self.catchup_open = !self.catchup_open,
            Act::CatchupDismiss => wb.agent.catchup = None,
            // a Ferrum constant (`Extra::Link`), run here at the row
            Act::Command(id) => {
                wb.run_command(cx, id, &Value::Null);
            }
            // a proposal's row: the user's click (its guard was checked where it was pressed)
            Act::ProposalReview(id) => crate::vault::propose::review(wb, cx, id),
            Act::ProposalDismiss(id) => crate::vault::propose::dismiss(wb, id),
            Act::ProposalOpenAgain(id) => crate::vault::propose::open_again(wb, cx, id),
        }
        wb.agent.chat_dirty = true;
        cx.request_redraw();
    }

    /// Mirror of the view for dump-state.
    fn mirror(&mut self, wb: &mut Workbench, welcome: Option<&super::welcome::Screen>) {
        if std::mem::take(&mut self.at.lost) {
            // the input lost the focus: the popup's list state (and its walk) goes too
            at_files::close_popup(wb);
        }
        wb.agent.view_state = json!({
            "acts": self.acts.iter().map(|(r, a)| json!({"act": a.label(), "rect": [r.x, r.y, r.w, r.h]})).collect::<Vec<_>>(),
            "focus": self.focus.as_ref().map(Act::label),
            "ring": self.focus.as_ref().filter(|_| self.focused && !self.mouse_focus).map(Act::label),
            "at": self.at_dump(),
            "transcriptRect": [self.transcript_rect.x, self.transcript_rect.y, self.transcript_rect.w, self.transcript_rect.h],
            "input": self.input.text(),
            "inputSelection": self.input_selection(),
            "attachmentKinds": self.attachments.iter().map(|a| json!({"label": a.label, "path": a.path.display().to_string(), "dir": a.dir, "outside": a.outside, "image": a.image.as_ref().map(|i| json!({"mime": i.mime, "bytes": i.bytes.len(), "thumb": i.thumb.as_ref().map(|t| [t.width(), t.height()])})), "content": a.text.is_some()})).collect::<Vec<_>>(),
            "dropHover": self.drop_hover,
            "attachments": self.attachments.iter().map(|a| a.label.clone()).collect::<Vec<_>>(),
            "scroll": self.scroll,
            "contentHeight": self.content_h,
            "activityOpen": self.activity_open,
            "cards": self.shown_cards,
            "history": self.history.len(),
            "welcome": welcome.map(|s| s.name()),
            "inputShown": welcome.is_none(),
            "meter": self.meter.map(|(u, s, p)| json!({"used": u, "size": s, "percent": p})),
            "forge": self.forge_dump(welcome.is_none(), wb.commands.test_mode),
            "textColors": wb.commands.test_mode.then(|| self.text_colors(wb)),
        });
    }

    /// dump-state `/agent/view/textColors`: the colour each laid-out transcript item of the
    /// shown chat starts with, beside the theme's text colours.
    fn text_colors(&self, wb: &Workbench) -> Value {
        let hex = |c: Color| {
            let [r, g, b, a] = c.to_u8();
            format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
        };
        let sid = self.session_seen.as_deref().unwrap_or("");
        let mut items: Vec<(usize, String)> = self
            .cache
            .iter()
            .filter(|((s, _), _)| s == sid)
            .filter_map(|((_, i), l)| l.blocks().next().and_then(|(b, _)| b.lines.first()).map(|ln| (*i, hex(ln.shaped.style_at(0).color))))
            .collect();
        items.sort();
        json!({"fg": hex(wb.theme.fg), "editorFg": hex(wb.theme.editor_fg), "items": items})
    }

    /// dump-state `/chat`: what the Forge chat painted.
    fn forge_dump(&self, composer: bool, test: bool) -> Value {
        let p = &self.painted;
        let rj = |r: Rect| json!([r.x, r.y, r.w, r.h]);
        let k = |n: u64| if n >= 1000 { format!("{}k", n / 1000) } else { n.to_string() };
        json!({
            "header": {
                "rect": rj(p.header),
                "tabs": p.tabs.iter().map(|(l, r, on)| json!({"label": l, "rect": rj(*r), "active": on})).collect::<Vec<_>>(),
                "ring": p.tab_ring,
                "reviewCount": p.review_count,
                "more": rj(p.more),
                "newChat": rj(p.new_chat),
                "follow": p.follow,
            },
            "gauge": p.gauge.map(|(used, size, pct, warn, r)| json!({"pct": pct, "used": used, "size": size, "warning": warn, "rect": rj(r), "tooltip": format!("Context used: {} of {} tokens", k(used), k(size))})),
            "gaugePopover": p.gauge_pop.map(rj),
            "composer": composer.then(|| json!({
                "rect": rj(p.composer),
                "placeholder": p.placeholder,
                "suggestion": p.suggestion,
                "inputFocused": self.input.is_focused(),
                "textRect": rj(self.input.rect()),
                "lineHeight": self.input.line_h(),
                "rows": self.input.rows().iter().map(|r| json!([r.start, r.end])).collect::<Vec<_>>(),
                "selection": self.input_selection(),
                "chips": p.chips.iter().map(|(a, r)| json!({"act": a, "rect": rj(*r)})).collect::<Vec<_>>(),
                "send": p.send.map(|(r, en)| json!({"rect": rj(r), "enabled": en})),
                "stop": p.stop.map(|r| json!({"rect": rj(r)})),
                "slash": self.slash.dump(),
            })),
            "pending": p.pending,
            "transcript": test.then(|| self.sel_dump()),
            "choice": p.choice,
            "notices": p.notices,
            "proposals": p.proposals,
            "tools": p.tools,
            "subagents": p.subagents,
            "subagentLine": p.subagent_line,
            "activity": p.activity,
            "catchupBanner": p.catchup_banner.map(rj),
            "catchup": p.catchup,
            "queued": p.queued,
            "tables": p.tables,
            "cards": self.shown_cards,
            "agentHeader": p.agent_header,
            "empty": p.empty,
            "changes": p.changes,
            "warnings": p.warnings,
            "activityHeader": p.activity_header,
        })
    }

    /// The action Enter starts with on a welcome page: focused when the page appears or
    /// what it shows changes (detection finished), and whenever nothing is focused (there
    /// is no input box to fall back to).
    fn welcome_focus(&mut self, wb: &Workbench, screen: &super::welcome::Screen) {
        use super::welcome::Screen;
        let key = format!("{}:{}:{}:{}", screen.name(), screen.agent().unwrap_or(""), wb.agent.detect_rx.is_some(), wb.agent.welcome.sign_ins);
        let gone = self.focus.is_none() || self.focus_index().is_none();
        if self.welcome_key.as_deref() == Some(key.as_str()) && !gone {
            return;
        }
        self.welcome_key = Some(key);
        let want = match screen {
            Screen::List => super::welcome::preselected(&super::welcome::rows(wb)).map(|r| Act::Agent(r.id.clone())),
            Screen::SignIn(a) if wb.agent.welcome.sign_ins > 0 => Some(Act::SignedIn(a.clone())),
            Screen::SignIn(a) => Some(Act::SignIn(a.clone())),
            Screen::Install(a) | Screen::Unusable(a) => Some(Act::CheckAgain(a.clone())),
            Screen::Blocked(super::Unavailable::Restricted) => Some(Act::Trust),
            Screen::Blocked(_) => None,
        };
        let header = |a: &Act| matches!(a, Act::NewChat | Act::More | Act::History | Act::Follow | Act::ReviewTab | Act::TitleRename | Act::ProjectChip | Act::Changes);
        let at = want.and_then(|w| self.acts.iter().position(|(_, a)| *a == w)).or_else(|| self.acts.iter().position(|(_, a)| a.focusable() && !header(a)));
        self.focus_at(at);
        // placed by the page, not by a key: no ring until a key moves the focus
        self.mouse_focus = true;
    }

    /// A button of the welcome (no composer there, so its one primary action may be Rust);
    /// the focus ring is the 2 px one outside the button, as on every button.
    #[allow(clippy::too_many_arguments)]
    fn welcome_button(&mut self, scene: &mut Scene, cx: &mut Cx, wb: &Workbench, r: Rect, label: &str, act: Act, primary: bool) {
        self.button(scene, cx, wb, r, label, act, if primary { Btn::Primary } else { Btn::Secondary }, true);
    }

    /// A link-styled action (underlined when hot). Returns its width.
    fn link(&mut self, scene: &mut Scene, cx: &mut Cx, wb: &Workbench, at: Point, label: &str, act: Act) -> f32 {
        let th = &wb.theme;
        let m = wb.m;
        let col = th.link_fg;
        let l = shape(cx, label, m.ui, col);
        let r = Rect::new(at.x, at.y, l.width(), m.px(20.0));
        let i = self.push(r, act);
        scene.draw_text_line(&l, Point::new(r.x, r.y), r.h);
        if self.is_hot(i) {
            scene.fill_rect(Rect::new(r.x, r.bottom() - m.px(3.0), r.w, 1.0), col);
        }
        if self.is_focus(i) {
            scene.border(r.inset(-m.px(2.0)), 1.0, m.px(4.0), th.focus_border);
        }
        l.width()
    }

    /// An agent card (the first-run list and the "Start a chat with..." choice
    /// 3.11): radius 12, `ferrum.surface.card`, 1 px panel border; the focused or selected
    /// card a 1 px focus outline; the agent's square, its name and state, a status pill.
    /// Returns the square the agent's mark was painted in.
    #[allow(clippy::too_many_arguments)]
    fn agent_card(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, rr: Rect, row: &super::welcome::Row, act: Act, selected: bool) -> Rect {
        use super::welcome::RowState;
        let th = &wb.theme;
        let m = wb.m;
        let rh = rr.h;
        let rad = m.px(12.0);
        let i = self.push(rr, act);
        let hot = self.is_hot(i);
        scene.fill_rounded(rr, rad, if hot { th.tab_hover_bg } else { th.surface_card });
        scene.border(rr, 1.0, rad, if self.is_focus(i) || selected { th.focus_border } else if hot { th.popup_border } else { th.panel_outline });
        let (col, bg) = match row.state {
            RowState::Ready => (th.state_success, th.tag_success_bg),
            RowState::SignInNeeded | RowState::NotUsable(_) => (th.state_warning, th.tag_warning_bg),
            RowState::NotInstalled | RowState::Checking => (th.desc_fg, th.surface_chip),
        };
        // the agent's mark, in the 18 px slot the card always had (the mark is 14 px, centred in it)
        let av = m.px(18.0);
        let ms = m.px(crate::mark::SIZE);
        let mark_r = Rect::new(rr.x + m.px(14.0) + ((av - ms) * 0.5).round(), (rr.y + (rh - ms) * 0.5).round(), ms, ms);
        let mark = self.agent_mark(wb, &row.id);
        crate::mark::paint_on(scene, cx, th, &m, mark_r, &mark, &row.id, &crate::mark::card_backgrounds(th, panel_bg(wb)));

        let pl = cx.text().shape(&row.shown, crate::workbench::UI_MEDIUM, m.px(11.0), col);
        let ph = m.px(20.0);
        let pr = Rect::new(rr.right() - pl.width() - m.px(30.0), rr.y + (rh - ph) * 0.5, pl.width() + m.px(16.0), ph);
        scene.fill_rounded(pr, ph * 0.5, bg);
        scene.draw_text_line(&pl, Point::new(pr.x + m.px(8.0), pr.y), pr.h);
        let tx = rr.x + m.px(14.0) + av + m.px(10.0);
        let tw = pr.x - tx - m.px(10.0);
        let nl = view_kit::ellipsize(cx, &row.name, crate::workbench::UI_SEMIBOLD, m.ui, tw, th.text_strong);
        let two = rh >= m.px(56.0);
        scene.draw_text_line(&nl, Point::new(tx, if two { rr.y + m.px(11.0) } else { rr.y }), if two { m.px(20.0) } else { rh });
        if two {
            let dl = fit(cx, &row.state.detail(), m.px(12.0), th.desc_fg, tw);
            scene.draw_text_line(&dl, Point::new(tx, rr.y + m.px(31.0)), m.px(18.0));
        }
        mark_r
    }

    /// The inline agent choice: "Start a chat with..." (a new chat; the composer stays and
    /// sends to the selected card) or "Continue the handoff with..." (the document goes to
    /// the one picked). Only the agents that can start now. Returns the height used.
    #[allow(clippy::too_many_arguments)]
    fn paint_choice(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, at: Point, w: f32, purpose: &super::ChoicePurpose) -> f32 {
        let th = &wb.theme;
        let m = wb.m;
        let handoff = *purpose == super::ChoicePurpose::Handoff;
        let mut y = at.y;
        let head = if handoff { "Continue the handoff with\u{2026}" } else { "Start a chat with\u{2026}" };
        let l = cx.text().shape(head, if handoff { crate::workbench::UI_SEMIBOLD } else { FontId::UI }, if handoff { m.px(16.0) } else { m.px(12.0) }, if handoff { th.text_strong } else { th.desc_fg });
        scene.draw_text_line(&l, Point::new(at.x, y), m.px(22.0));
        y += m.px(28.0);
        let pre = if handoff { wb.agent.last_choice.clone() } else { Some(wb.agent.selected.clone()) };
        let avail = super::available_agents(wb);
        let mut cards = Vec::new();
        for row in super::welcome::rows(wb).into_iter().filter(|r| avail.contains(&r.id)) {
            let rr = Rect::new(at.x, y, w, m.px(44.0));
            let sel = pre.as_deref() == Some(row.id.as_str());
            let mark_r = self.agent_card(wb, scene, cx, rr, &row, Act::ChooseAgent(row.id.clone()), sel);
            let mark = self.agent_mark(wb, &row.id);
            cards.push(json!({"id": row.id, "rect": [rr.x, rr.y, rr.w, rr.h], "selected": sel, "mark": crate::mark::json(&mark, Some(mark_r), th)}));
            y += rr.h + m.px(8.0);
        }
        if !super::added::not_added(wb).is_empty() {
            y += m.px(2.0);
            let _ = self.link(scene, cx, wb, Point::new(at.x, y), "+ Add another agent", Act::AddAgent);
            y += m.px(24.0);
        }
        // never while the feature is off; a handoff is not offered to a terminal agent
        // (and only where the old definitions exist)
        if !handoff && crate::features::terminal_agents_on(wb) && super::termchat::old_definitions_on(wb) {
            let _ = self.link(scene, cx, wb, Point::new(at.x, y), ADD_TERMINAL_AGENT_LABEL, Act::AddTerminalAgent);
            y += m.px(24.0);
        }
        if handoff {
            y += m.px(4.0);
            let w2 = self.link(scene, cx, wb, Point::new(at.x, y), "Not Now", Act::CancelChoice);
            let _ = w2;
            y += m.px(24.0);
        }
        self.painted.choice = Some(json!({"purpose": if handoff { "handoff" } else { "newChat" }, "cards": cards}));
        y - at.y + m.px(8.0)
    }

    /// The first-run flow (`welcome.rs`): a short title, one sentence, and the agents with
    /// their state; or the step of one agent (its own sign-in, how to install it, why it
    /// cannot be used here); or why agents cannot run in this window.
    fn paint_welcome(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, r: Rect, screen: &super::welcome::Screen) {
        use super::welcome::{RowState, Screen};
        let th = &wb.theme;
        let m = wb.m;
        let pad = m.px(16.0);
        let x = r.x + pad;
        let w = (r.w - pad * 2.0).max(m.px(120.0));
        let mut y = r.y + m.px(22.0);
        // `ui.heading`: 16 / 22, 600, `ferrum.text.strong`
        let title = |cx: &mut Cx, scene: &mut Scene, y: &mut f32, text: &str| {
            let hs = m.px(16.0);
            let semi = crate::workbench::UI_SEMIBOLD;
            for line in crate::modal::wrap_detail(text, w, |t| cx.text().shape(t, semi, hs, th.text_strong).width()) {
                let l = cx.text().shape(&line, semi, hs, th.text_strong);
                scene.draw_text_line(&l, Point::new(x, *y), m.px(22.0));
                *y += m.px(22.0);
            }
            *y += m.px(8.0);
        };
        let para = |cx: &mut Cx, scene: &mut Scene, y: &mut f32, text: &str, fg: Color| {
            let st = markdown::Style { th, m: &m, fg, default_lang: None };
            let l = markdown::layout(cx, &markdown::parse(text), &st, w);
            markdown::paint(scene, &l, Point::new(x, *y), 0.0, r);
            *y += l.height + m.px(10.0);
        };
        let bw = |cx: &mut Cx, t: &str| shape(cx, t, m.ui, th.fg).width() + m.px(26.0);
        let bh = m.px(28.0);
        match screen {
            Screen::Blocked(u) => {
                let (head, text) = u.text();
                // with the host's name and, when its agent service failed, the reason
                let text = super::unavailable_reason(wb).unwrap_or_else(|| text.to_string());
                title(cx, scene, &mut y, head);
                para(cx, scene, &mut y, &text, th.desc_fg);
                if *u == super::Unavailable::Restricted {
                    y += m.px(4.0);
                    let b = bw(cx, "Manage Workspace Trust");
                    self.welcome_button(scene, cx, wb, Rect::new(x, y, b, bh), "Manage Workspace Trust", Act::Trust, true);
                    y += bh + m.px(16.0);
                    // no probe runs in Restricted Mode: the agents are not even looked for
                    para(cx, scene, &mut y, "Trust this folder to check agents. Until then Ferrum does not look for them or run anything of theirs.", th.desc_fg);
                }
            }
            Screen::List => {
                title(cx, scene, &mut y, "Choose an agent");
                para(cx, scene, &mut y, "Ferrum works with the coding agent you already use. Pick one to start chatting.", th.desc_fg);
                y += m.px(2.0);
                for row in super::welcome::rows(wb) {
                    let rr = Rect::new(x, y, w, m.px(60.0));
                    let _ = self.agent_card(wb, scene, cx, rr, &row, Act::Agent(row.id.clone()), false);
                    y += rr.h + m.px(8.0);
                }
                y += m.px(6.0);
                para(cx, scene, &mut y, "Each chat keeps its agent: New Chat (+) lets you pick another.", th.desc_fg);
            }
            Screen::SignIn(id) => {
                let name = wb.agent.display_name(id);
                title(cx, scene, &mut y, &format!("Sign in to {name}"));
                para(cx, scene, &mut y, &format!("{name} signs you in itself. Ferrum runs its sign-in in the terminal: follow the steps there."), th.desc_fg);
                y += m.px(2.0);
                let label = format!("Sign In to {name}");
                let started = wb.agent.welcome.sign_ins > 0;
                let b1 = bw(cx, &label);
                self.welcome_button(scene, cx, wb, Rect::new(x, y, b1, bh), &label, Act::SignIn(id.clone()), !started);
                let b2 = bw(cx, "I've Signed In");
                let (bx2, by2) = if x + b1 + m.px(8.0) + b2 <= r.right() - pad { (x + b1 + m.px(8.0), y) } else { (x, y + bh + m.px(8.0)) };
                self.welcome_button(scene, cx, wb, Rect::new(bx2, by2, b2, bh), "I've Signed In", Act::SignedIn(id.clone()), started);
                y = by2 + bh + m.px(14.0);
                if let Some(cmd) = super::welcome::agent_setup(wb, id).map(|s| s.sign_in_command) {
                    para(cx, scene, &mut y, &format!("The command is `{cmd}`. Ferrum never sees, stores or forwards your credentials."), th.desc_fg);
                } else {
                    para(cx, scene, &mut y, "Ferrum never sees, stores or forwards your credentials.", th.desc_fg);
                }
                if let Some(n) = &wb.agent.welcome.note {
                    para(cx, scene, &mut y, n, th.fg);
                }
                self.link(scene, cx, wb, Point::new(x, y), "Choose Another Agent", Act::Back);
            }
            Screen::Install(id) => {
                let name = wb.agent.display_name(id);
                title(cx, scene, &mut y, &format!("Install {name}"));
                match super::welcome::agent_setup(wb, id) {
                    Some(setup) => {
                        let place = if super::hostfs::folder_is_remote(wb) { format!("in {} (where this window's agents run): run this in a terminal there", wb.host.label()) } else { "on this computer. Install it with its own installer".to_string() };
                        para(cx, scene, &mut y, &format!("{name} is not installed {place}, then check again:"), th.desc_fg);
                        let code = (m.editor_font - 1.0).max(9.0);
                        let lines = crate::modal::wrap_detail(setup.install_command, w - m.px(20.0), |t| cx.text().shape(t, FontId::MONO, code, th.fg).width());
                        let lh = m.px(20.0);
                        let box_r = Rect::new(x, y, w, lh * lines.len().max(1) as f32 + m.px(14.0));
                        scene.fill_rounded(box_r, m.px(8.0), th.editor_bg);
                        scene.border(box_r, 1.0, m.px(8.0), th.panel_divider);
                        for (k, l) in lines.iter().enumerate() {
                            let sl = cx.text().shape(l, FontId::MONO, code, th.fg);
                            scene.draw_text_line(&sl, Point::new(box_r.x + m.px(10.0), box_r.y + m.px(7.0) + lh * k as f32), lh);
                        }
                        y = box_r.bottom() + m.px(12.0);
                        let mut bx = x;
                        for (label, act, primary) in [
                            ("Copy Command", Act::Copy(setup.install_command.to_string()), false),
                            ("Open Install Page", Act::InstallPage(id.clone()), false),
                            ("Check Again", Act::CheckAgain(id.clone()), true),
                        ] {
                            let b = bw(cx, label);
                            if bx + b > r.right() - pad && bx > x {
                                bx = x;
                                y += bh + m.px(8.0);
                            }
                            self.welcome_button(scene, cx, wb, Rect::new(bx, y, b, bh), label, act, primary);
                            bx += b + m.px(8.0);
                        }
                        y += bh + m.px(14.0);
                        para(cx, scene, &mut y, "Ferrum does not download or run installers.", th.desc_fg);
                    }
                    None => {
                        let hint = wb.agent.entry(id).map(|e| e.install_hint.clone()).unwrap_or_default();
                        para(cx, scene, &mut y, &format!("{name} was not found on this computer. {hint}"), th.desc_fg);
                        let b = bw(cx, "Check Again");
                        self.welcome_button(scene, cx, wb, Rect::new(x, y, b, bh), "Check Again", Act::CheckAgain(id.clone()), true);
                        y += bh + m.px(14.0);
                    }
                }
                if let Some(n) = &wb.agent.welcome.note {
                    para(cx, scene, &mut y, n, th.fg);
                }
                self.link(scene, cx, wb, Point::new(x, y), "Choose Another Agent", Act::Back);
            }
            Screen::Unusable(id) => {
                let name = wb.agent.display_name(id);
                title(cx, scene, &mut y, &format!("{name} cannot be used here"));
                let why = match super::welcome::row_state(wb, id) {
                    RowState::NotUsable(w) => ferrum_agent::policy::reveal_text(&w),
                    _ => String::new(),
                };
                para(cx, scene, &mut y, &why, th.desc_fg);
                let b = bw(cx, "Check Again");
                self.welcome_button(scene, cx, wb, Rect::new(x, y, b, bh), "Check Again", Act::CheckAgain(id.clone()), true);
                y += bh + m.px(14.0);
                if let Some(n) = &wb.agent.welcome.note {
                    para(cx, scene, &mut y, n, th.fg);
                }
                self.link(scene, cx, wb, Point::new(x, y), "Choose Another Agent", Act::Back);
            }
        }
    }

    /// The top of a chat: the agent and its mode in one plain line, what Ferrum adds in a
    /// second, and "Learn more" (the full statement). Returns the height used.
    #[allow(clippy::too_many_arguments)]
    fn paint_intro(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, at: Point, w: f32, clip: Rect, paint: bool) -> f32 {
        let th = &wb.theme;
        let m = wb.m;
        let sel = wb.agent.selected.clone();
        let text = format!("{}\n{}", super::intro(wb, &sel), super::intro_second(wb));
        let st = markdown::Style { th, m: &m, fg: th.desc_fg, default_lang: None };
        let lay = markdown::layout(cx, &markdown::plain(&text), &st, w);
        if paint {
            markdown::paint(scene, &lay, Point::new(at.x, at.y + m.px(6.0)), 0.0, clip);
            self.link(scene, cx, wb, Point::new(at.x, at.y + m.px(8.0) + lay.height), "Learn more", Act::LearnMore);
        }
        m.px(8.0) + lay.height + m.px(20.0) + m.px(10.0)
    }

    /// The message that is on its way (not with the agent yet): the user's bubble, faded,
    /// and what it waits for. Returns the height used.
    #[allow(clippy::too_many_arguments)]
    fn paint_pending(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, at: Point, w: f32, clip: Rect, paint: bool) -> f32 {
        let th = &wb.theme;
        let m = wb.m;
        let sel = wb.agent.selected.clone();
        let Some((text, phase)) = wb.agent.send.pending_for(&sel).map(|(t, p)| (t.to_string(), p)) else { return 0.0 };
        let max = (w * 0.8).round();
        let st = markdown::Style { th, m: &m, fg: th.fg.fade(0.75), default_lang: None };
        let lay = markdown::layout(cx, &markdown::plain(&text), &st, max - m.px(28.0));
        let bh = lay.height + m.px(20.0);
        let h = bh + m.px(6.0) + m.px(20.0) + m.px(16.0);
        if paint {
            let bw = (lay.width + m.px(28.0)).ceil().clamp(m.px(40.0), max);
            let bubble = Rect::new(at.x + w - bw, at.y, bw, bh);
            let r14 = m.px(14.0);
            let fill = th.surface_chip.lerp(th.sidebar_bg, 0.4);
            scene.fill_rounded(bubble, r14, fill);
            scene.fill_rounded(Rect::new(bubble.right() - r14, bubble.bottom() - r14, r14, r14), m.px(4.0), fill);
            markdown::paint(scene, &lay, Point::new(bubble.x + m.px(14.0), bubble.y + m.px(10.0)), 0.0, clip);
            let _ = phase;
            let what = pending_status(wb).unwrap_or_default();
            self.painted.pending = Some(what.clone());
            let l = fit(cx, &what, m.px(12.0), th.desc_fg, w - m.px(20.0));
            let lx = at.x + w - l.width();
            status_glyph(scene, Rect::new(lx - m.px(18.0), bubble.bottom() + m.px(9.0), m.px(14.0), m.px(14.0)), Status::Running, th);
            scene.draw_text_line(&l, Point::new(lx, bubble.bottom() + m.px(6.0)), m.px(20.0));
        }
        h
    }

    /// A queued message: radius 10, a 1 px solid border, padding 10
    /// 12: the "Queued" tag, the text on one line (all of it in the tooltip), and Edit /
    /// Send Now (Send when it waits for the user) / Remove as icons. Why it waits, when it
    /// does, on a second line. Several stack 6 px apart. Returns the height.
    #[allow(clippy::too_many_arguments)]
    fn paint_queued(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, at: Point, w: f32, clip: Rect, paint: bool, key: u64) -> f32 {
        let th = &wb.theme;
        let m = wb.m;
        let Some(q) = wb.agent.send.queued.iter().find(|q| q.key == key).cloned() else { return 0.0 };
        let name = wb.agent.display_name(&q.agent);
        let note = if q.steering {
            Some(format!("Sending into {name}'s running turn\u{2026}"))
        } else if q.after_stop {
            Some("Sends right after the stop".to_string())
        } else {
            q.paused.clone()
        };
        let row_h = m.px(40.0);
        let h = row_h + if note.is_some() { m.px(18.0) } else { 0.0 };
        if !paint {
            return h + m.px(6.0);
        }
        let tag = if q.steering {
            "Sending"
        } else if q.after_stop {
            "After stop"
        } else if q.paused.is_some() {
            "Waiting"
        } else {
            "Queued"
        };
        let r = Rect::new(at.x, at.y, w, h);
        let rad = m.px(10.0);
        scene.border(r, 1.0, rad, th.get("ferrum.queued.border", th.sash_hover));
        // the tag
        let tl = cx.text().shape(tag, crate::workbench::UI_MEDIUM, m.px(11.0), th.desc_fg);
        let tr = Rect::new(r.x + m.px(12.0), r.y + (row_h - m.px(16.0)) * 0.5, tl.width() + m.px(12.0), m.px(16.0));
        scene.fill_rounded(tr, m.px(4.0), th.surface_chip);
        scene.draw_text_line(&tl, Point::new(tr.x + m.px(6.0), tr.y), tr.h);
        // the actions, right to left: Remove, Send Now (Send), Edit
        use super::send::QueueAction as Q;
        let b = m.px(22.0);
        let by = r.y + (row_h - b) * 0.5;
        let rm = Rect::new(r.right() - m.px(8.0) - b, by, b, b);
        let sn = Rect::new(rm.x - m.px(2.0) - b, by, b, b);
        let ed = Rect::new(sn.x - m.px(2.0) - b, by, b, b);
        // the text: one line, ellipsis
        let n = q.attachments.len();
        let first = q.text.lines().next().unwrap_or("").to_string();
        let shown = if n == 0 { first } else { format!("{first} + {n} attachment{}", if n == 1 { "" } else { "s" }) };
        let tx = tr.right() + m.px(10.0);
        let l = fit(cx, &shown, m.ui, th.sidebar_fg, (ed.x - m.px(8.0) - tx).max(m.px(20.0)));
        let text_r = Rect::new(tx, r.y, l.width(), row_h);
        scene.draw_text_line(&l, Point::new(tx, r.y), row_h);
        self.queued_tips.push((text_r, q.text.clone()));
        let send = if q.paused.is_some() && !q.after_stop { Q::Send } else { Q::SendNow };
        let dim = q.steering;
        self.icon_act(scene, wb, ed, Act::Queue(key, Q::Edit), false, |s, r, c| super::follow::draw_pencil(s, r, if dim { c.fade(0.5) } else { c }));
        self.icon_act(scene, wb, sn, Act::Queue(key, send), false, |s, r, c| {
            // An arrow up to a bar, not the composer's plain arrow
            crate::icons::ink::send_now(s, r, if dim { c.fade(0.5) } else { c });
        });
        self.icon_act(scene, wb, rm, Act::Queue(key, Q::Remove), false, |s, r, c| icons::draw(s, Icon::Close, r, if dim { c.fade(0.5) } else { c }));
        if let Some(n) = &note {
            let l = fit(cx, n, m.px(12.0), if q.paused.is_some() { th.fg } else { th.desc_fg }, r.w - m.px(24.0));
            scene.draw_text_line(&l, Point::new(r.x + m.px(12.0), r.y + row_h - m.px(8.0)), m.px(18.0));
        }
        // (the rects as they are hit: the part inside the conversation, which a held card can leave
        // only partly in view; a click at the middle of what is shown presses the button)
        let rj = |r: Rect| {
            let r = r.intersect(&clip);
            json!([r.x, r.y, r.w, r.h])
        };
        self.painted.queued.push(json!({"key": key, "tag": tag, "text": q.text, "note": note, "rect": rj(r), "edit": rj(ed), "send": rj(sn), "remove": rj(rm)}));
        h + m.px(6.0)
    }
    #[allow(clippy::too_many_arguments)]
    fn paint_activity(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, bottom: f32, turn: TurnId, _now: Duration) -> f32 {
        let th = &wb.theme;
        let m = wb.m;
        let sel = wb.agent.selected.clone();
        let Some(rt) = wb.agent.rt(&sel) else { return bottom };
        // References only (no text is built for rows that are not on screen: a flood of
        // thousands of entries costs a pointer scan per frame).
        let entries: Vec<&Entry> = rt.activity().turn_entries(turn).filter(|e| !matches!(e.kind, Kind::Plan { .. } | Kind::Message { .. } | Kind::TurnStart { .. } | Kind::TurnEnd { .. })).collect();
        let externals: Vec<String> = wb.agent.attribution.external_for(&sel, turn).map(|r| match &r.verdict {
            super::attribution::Verdict::External { why } => format!("External change during agent turn: {} ({why})", rel(wb, &r.path)),
            _ => format!("Conflict: {} changed on disk under your unsaved changes", rel(wb, &r.path)),
        }).collect();
        let audit = wb.agent.audits.get(&(sel.clone(), turn)).cloned().unwrap_or_default();
        let row_h = m.px(22.0);
        let head_h = m.px(24.0);
        // a Vault call with no tool row (a row of its own in the chat): its record's line too
        let session = rt.turn(turn).map(|t| t.session.clone()).unwrap_or_default();
        let vault_only: Vec<Arc<crate::vault::hub::Record>> = wb
            .agent
            .extras
            .get(&super::extras_key(&sel, &session))
            .into_iter()
            .flatten()
            .filter_map(|(_, x)| match x {
                Extra::VaultCall(r) if r.turn == turn.0 => Some(r.clone()),
                _ => None,
            })
            .collect();
        let entries_n = entries.len() + vault_only.len();
        let n = entries_n + externals.len() + audit.notes.len();
        let max_h = (rect.h * 0.3).max(row_h * 3.0);
        let body_h = if self.activity_open { (n as f32 * row_h).min(max_h) } else { 0.0 };
        let top = bottom - head_h - body_h;
        let head = Rect::new(rect.x, top, rect.w, head_h);
        scene.fill_rect(Rect::new(rect.x, top, rect.w, 1.0), th.sidebar_border.lerp(th.widget_border, 0.5));
        let k = self.push(head, Act::ToggleActivity);
        if self.is_hot(k) {
            scene.fill_rect(head, th.list_hover_bg);
        }
        if self.is_focus(k) {
            scene.border(head, 1.0, 0.0, th.focus_border);
        }
        icons::draw(scene, if self.activity_open { Icon::ChevronDown } else { Icon::ChevronRight }, Rect::new(head.x + m.px(4.0), head.y + m.px(4.0), m.px(16.0), m.px(16.0)), th.icon_fg);
        // (a Vault call with Ferrum's record is Ferrum's account, not the agent's claim)
        let ferrums = |e: &Entry| matches!(e.kind, Kind::Tool { .. }) && matches!(entry_account(wb, &sel, e), Some(crate::vault::hub::Account::Ferrum(_)));
        let observed = entries.iter().filter(|e| e.provenance != Provenance::Claimed || ferrums(e)).count() + vault_only.len();
        let flags = audit.flags.len() + audit.notes.len();
        let label = format!("Activity  {} steps \u{00b7} {observed} observed{}", entries_n, if flags > 0 { format!(" \u{00b7} {flags} flag{}", if flags == 1 { "" } else { "s" }) } else { String::new() });
        let l = fit(cx, &label, m.ui_small, th.sidebar_title_fg, head.w - m.px(30.0));
        scene.draw_text_line(&l, Point::new(head.x + m.px(22.0), head.y), head.h);
        self.painted.activity_header = Some(json!({"text": label, "rect": [head.x, head.y, head.w, head.h]}));
        if !self.activity_open {
            return top - m.px(2.0);
        }
        let body = Rect::new(rect.x, top + head_h, rect.w, body_h);
        let total = n as f32 * row_h;
        // newest visible: stick to the end
        let scroll = (total - body_h).max(0.0);
        self.activity_scroll = scroll;
        scene.push_clip(body);
        let t0 = rt.turn(turn).map(|t| t.started_ms).unwrap_or(0);
        // Only the rows on screen get their text built (the list is pinned to its end).
        let first = (scroll / row_h).floor() as usize;
        let mut y = body.y - scroll + first as f32 * row_h;
        let mut rows: Vec<ActRow> = Vec::new();
        let visible_rows = (body_h / row_h).ceil() as usize + 1;
        let visible: Vec<&Entry> = entries.iter().skip(first).take(visible_rows).copied().collect();
        for e in visible {
            let text = entry_text(wb, &sel, e).unwrap_or_default();
            let flag = audit.flags.iter().find(|f| f.evidence.contains(&e.id)).map(|f| flag_text(wb, &f.flag));
            let time = format!("+{:.1}s", e.at_ms.saturating_sub(t0) as f64 / 1000.0);
            match entry_account(wb, &sel, e) {
                // Ferrum's record: its facts and outcome, its end; nothing of the agent's (no
                // status, location or timing)
                Some(crate::vault::hub::Account::Ferrum(r)) => rows.push((text, ActMark::Vault(r.end), "Ferrum's record", None, flag, th.fg)),
                // the agent's claim of a Vault call: the hollow mark, never a check or cross
                Some(crate::vault::hub::Account::Claim) => rows.push((format!("{text}  {time}"), ActMark::Hollow, "claimed", None, flag, th.desc_fg)),
                None => {
                    let loc = e.location.as_ref().filter(|l| self.link_allowed(wb, &l.path)).map(|l| (l.path.clone(), l.lines.as_ref().map_or(1, |r| r.start + 1)));
                    rows.push((format!("{text}  {time}"), ActMark::Status(e.status), provenance_label(e), loc, flag, th.fg));
                }
            }
        }
        let skip_v = first.saturating_sub(entries.len());
        let room = visible_rows.saturating_sub(rows.len());
        for r in vault_only.iter().skip(skip_v).take(room) {
            rows.push((format!("{} {}", r.facts, r.outcome), ActMark::Vault(r.end), "Ferrum's record", None, None, th.fg));
        }
        let skip_extra = first.saturating_sub(entries_n);
        let room = visible_rows.saturating_sub(rows.len());
        let notes: Vec<String> = audit.notes.iter().map(|x| format!("\u{2691} {x}")).collect();
        for x in externals.iter().chain(notes.iter()).skip(skip_extra).take(room) {
            rows.push((x.clone(), ActMark::None, "observed", None, None, th.warning_icon));
        }
        let dump = wb.commands.test_mode;
        for (text, mark, prov, loc, flag, color) in rows {
            if y + row_h >= body.y && y <= body.bottom() {
                let rr = Rect::new(body.x, y, body.w, row_h);
                let k = match &loc {
                    Some((p, l)) => self.push(rr, Act::Open(p.clone(), *l)),
                    None => usize::MAX,
                };
                if k != usize::MAX && self.is_hot(k) {
                    scene.fill_rect(rr, th.list_hover_bg);
                }
                if k != usize::MAX && self.is_focus(k) {
                    scene.border(rr, 1.0, 0.0, th.focus_border);
                }
                let glyph = Rect::new(rr.x + m.px(8.0), rr.y + m.px(4.0), m.px(14.0), m.px(14.0));
                match mark {
                    ActMark::Status(s) => status_glyph(scene, glyph, s, th),
                    ActMark::Vault(_) => vault_mark(scene, glyph, false, th),
                    ActMark::Hollow => vault_mark(scene, glyph, true, th),
                    ActMark::None => {}
                }
                let pl = shape(cx, prov, m.ui_small - 1.0, if prov.starts_with("claimed") { th.desc_fg.fade(0.8) } else { th.state_success.fade(0.9) });
                let px = rr.right() - pl.width() - m.px(8.0);
                let tail = flag.map(|f| format!("  \u{2691} {f}")).unwrap_or_default();
                // a record's end is drawn after its text (room kept for it)
                let end_w = if matches!(mark, ActMark::Vault(_)) { m.px(20.0) } else { 0.0 };
                let tl = fit(cx, &format!("{text}{tail}"), m.ui_small, if tail.is_empty() { color } else { th.warning_icon }, px - rr.x - m.px(30.0) - end_w);
                let tx = rr.x + m.px(28.0);
                scene.push_clip(Rect::new(tx, rr.y, (px - tx).max(0.0), rr.h));
                scene.draw_text_line(&tl, Point::new(tx, rr.y), rr.h);
                scene.pop_clip();
                if let ActMark::Vault(end) = mark {
                    record_end(scene, Rect::new(tx + tl.width() + m.px(4.0), rr.y + m.px(4.0), m.px(14.0), m.px(14.0)), end, th);
                }
                scene.draw_text_line(&pl, Point::new(px, rr.y), rr.h);
                if dump {
                    let (mk, end) = match mark {
                        ActMark::Status(_) => ("status", None),
                        ActMark::Vault(e) => ("vault", Some(match e {
                            crate::vault::hub::End::Check => "check",
                            crate::vault::hub::End::Pending => "pending",
                            crate::vault::hub::End::Cross => "cross",
                            crate::vault::hub::End::Unsure => "unsure",
                        })),
                        ActMark::Hollow => ("hollow", None),
                        ActMark::None => ("none", None),
                    };
                    let rj = |r: Rect| json!([r.x, r.y, r.w, r.h]);
                    self.painted.activity.push(json!({"text": text, "label": prov, "mark": mk, "end": end, "row": rj(rr), "column": rj(Rect::new(rr.x, rr.y, m.px(26.0), rr.h))}));
                }
            }
            y += row_h;
        }
        scene.pop_clip();
        top - m.px(2.0)
    }

    /// The gauge's context popover: what is used of the context
    /// window, what a handoff is, and the one button that starts it. Above the gauge, inside
    /// the chat; Escape, the close button, the gauge again or a click elsewhere close it.
    fn paint_gauge_popover(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, area: Rect) {
        let Some((used, size, pct, warn, g)) = self.painted.gauge.filter(|_| self.gauge_pop && self.meter.is_some()) else {
            self.gauge_pop = false;
            return;
        };
        let th = &wb.theme;
        let m = wb.m;
        let pad = m.px(12.0);
        let w = m.px(300.0).min(area.w - m.px(16.0)).max(m.px(160.0));
        let tw = w - 2.0 * pad;
        let thousands = |n: u64| {
            let s = n.to_string();
            let mut out = String::new();
            for (i, ch) in s.chars().enumerate() {
                if i > 0 && (s.len() - i).is_multiple_of(3) {
                    out.push(',');
                }
                out.push(ch);
            }
            out
        };
        let title = shape(cx, "Context window", m.ui, th.text_strong);
        let usage = fit(cx, &format!("{} of {} tokens used ({pct}%)", thousands(used), thousands(size)), m.ui, if warn { th.state_warning } else { th.fg }, tw);
        let explain = [
            "Start fresh with handoff: Ferrum writes a handoff document",
            "(your messages, the files changed, the plan) and starts a new",
            "chat that continues from it, instead of compacting this one.",
        ];
        let line_h = m.px(18.0);
        let btn_h = m.px(26.0);
        let h = pad + m.px(20.0) + m.px(20.0) + m.px(10.0) + line_h * explain.len() as f32 + m.px(10.0) + btn_h + pad;
        let x = g.x.max(area.x + m.px(8.0)).min(area.right() - w - m.px(8.0));
        let y = (g.y - h - m.px(6.0)).max(area.y + m.px(4.0));
        let r = Rect::new(x, y, w, h);
        self.covers.push((self.acts.len(), r));
        crate::view_kit::popup_box(scene, th, &m, r, m.px(10.0), th.surface_raised, th.popup_border, 1);
        let mut cy = r.y + pad;
        scene.draw_text_line(&title, Point::new(r.x + pad, cy), m.px(20.0));
        let close = Rect::new(r.right() - pad - m.px(20.0), cy, m.px(20.0), m.px(20.0));
        self.icon_act(scene, wb, close, Act::GaugeClose, false, |s, r, c| {
            let lw = (r.w / 10.0).clamp(1.0, 1.6);
            s.line(Point::new(r.x + r.w * 0.2, r.y + r.h * 0.2), Point::new(r.right() - r.w * 0.2, r.bottom() - r.h * 0.2), lw, c);
            s.line(Point::new(r.right() - r.w * 0.2, r.y + r.h * 0.2), Point::new(r.x + r.w * 0.2, r.bottom() - r.h * 0.2), lw, c);
        });
        cy += m.px(20.0);
        scene.draw_text_line(&usage, Point::new(r.x + pad, cy), m.px(20.0));
        cy += m.px(22.0);
        let bar = Rect::new(r.x + pad, cy, tw, m.px(4.0));
        scene.fill_rounded(bar, m.px(2.0), th.get("ferrum.gauge.track", th.sash_hover));
        scene.fill_rounded(Rect::new(bar.x, bar.y, (bar.w * pct.min(100) as f32 / 100.0).max(m.px(2.0)), bar.h), m.px(2.0), if warn { th.state_warning } else { th.desc_fg });
        cy += m.px(8.0);
        for l in explain {
            let sl = fit(cx, l, m.px(12.0), th.desc_fg, tw);
            scene.draw_text_line(&sl, Point::new(r.x + pad, cy), line_h);
            cy += line_h;
        }
        cy += m.px(10.0);
        let label = "Start Fresh with Handoff";
        let bw = (shape(cx, label, m.ui, th.button_fg).width() + m.px(24.0)).min(tw);
        let enabled = wb.agent.current().is_some();
        self.button(scene, cx, wb, Rect::new(r.x + pad, cy, bw, btn_h), label, Act::GaugeHandoff, Btn::Secondary, enabled);
        if !enabled {
            let l = fit(cx, "after the first message", m.px(12.0), th.desc_fg, tw - bw - m.px(8.0));
            scene.draw_text_line(&l, Point::new(r.x + pad + bw + m.px(8.0), cy), btn_h);
        }
        self.painted.gauge_pop = Some(r);
    }

    fn paint_transcript(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, tr: Rect, now: Duration) {
        let th = wb.theme.clone();
        let m = wb.m;
        // Padding 18 16, 16 px between messages (Agent Mode: the
        // column itself is the inset)
        let agent_mode = centre::is_agent(wb);
        let pad = if agent_mode { 0.0 } else { m.px(16.0) };
        let gap = m.px(6.0);
        let item_gap = m.px(16.0);
        let cw = tr.w - pad * 2.0;
        // the user's bubble: at most 75 % of the transcript's width
        let bubble_max = (tr.w * 0.75).round().min(cw);
        let sel = wb.agent.selected.clone();
        let name = wb.agent.display_name(&chat_agent(wb));
        // the live chat, else a past chat opened from the history (not running yet: it
        // resumes with the next message)
        let shown = wb.agent.current().map(|(_, rt, sid)| (Some(rt), sid.to_string())).or_else(|| super::history::restored_for(wb, &sel).map(|r| (None, r.id.clone())));
        let Some((rto, sid)) = shown else {
            super::history::maybe_reopen(wb);
            // no chat yet (the agent starts with the first message): the introduction, the
            // message on its way, and what happened to earlier attempts
            let mut y = tr.y + m.px(18.0);
            // the empty chat: the agent's square and an invitation above the introduction
            {
                let av = m.px(18.0);
                let (ms, agent) = (m.px(crate::mark::SIZE), chat_agent(wb));
                let mark = self.agent_mark(wb, &agent);
                let mr = Rect::new(tr.x + pad + ((av - ms) * 0.5).round(), y + m.px(2.0) + ((av - ms) * 0.5).round(), ms, ms);
                crate::mark::paint_on(scene, cx, &th, &m, mr, &mark, &agent, &crate::mark::plain_backgrounds(panel_bg(wb)));
                let l = fit(cx, &format!("Ask {name} anything"), m.px(16.0), th.text_strong, cw - av - m.px(10.0));
                let l = if l.width() < cw - av - m.px(10.0) { cx.text().shape(&format!("Ask {name} anything"), crate::workbench::UI_SEMIBOLD, m.px(16.0), th.text_strong) } else { l };
                scene.draw_text_line(&l, Point::new(tr.x + pad + av + m.px(10.0), y), m.px(22.0));
                y += m.px(26.0);
            }
            if let Some(purpose) = wb.agent.choice.clone().filter(|p| *p == super::ChoicePurpose::NewChat)
                && super::available_agents(wb).len() > 1
            {
                y += self.paint_choice(wb, scene, cx, Point::new(tr.x + pad, y), cw, &purpose);
            }
            y += self.paint_intro(wb, scene, cx, Point::new(tr.x + pad, y), cw, tr, true);
            let extras = wb.agent.extras.get(&super::extras_key(&sel, &format!("~{sel}"))).cloned().unwrap_or_default();
            // the newest few (older attempts scroll out of this short list)
            let skip = extras.len().saturating_sub(4);
            for (_, e) in extras.into_iter().skip(skip) {
                let (t, c) = match e {
                    Extra::Error(t) => (t, th.error_icon),
                    Extra::Notice(t) => (t, th.info_icon),
                    _ => continue,
                };
                let st = markdown::Style { th: &th, m: &m, fg: th.fg, default_lang: None };
                let lay = markdown::layout(cx, &markdown::plain(&t), &st, cw - m.px(24.0));
                let rr = Rect::new(tr.x + pad, y + m.px(2.0), cw, lay.height + m.px(8.0));
                scene.fill_rounded(rr, m.px(4.0), c.fade(0.12));
                scene.fill_rect(Rect::new(rr.x, rr.y, 2.0, rr.h), c);
                markdown::paint(scene, &lay, Point::new(rr.x + m.px(12.0), rr.y + m.px(4.0)), 0.0, tr);
                y += rr.h + gap;
            }
            y += self.paint_pending(wb, scene, cx, Point::new(tr.x + pad, y), cw, tr, true);
            let keys: Vec<u64> = super::send::queued_for(wb, &sel).map(|q| q.key).collect();
            for k in keys {
                y += self.paint_queued(wb, scene, cx, Point::new(tr.x + pad, y), cw, tr, true, k);
            }
            self.content_h = 0.0;
            return;
        };
        let sid = sid.to_string();
        if self.session_seen.as_deref() != Some(&sid) {
            self.session_seen = Some(sid.clone());
            self.link_ok.clear();
            self.cache.clear();
            self.clear_sel();
            self.text_focus = false;
            self.scroll = 0.0;
            self.stick_bottom = true;
        }
        let sess = match rto {
            Some(rt) => rt.session(&sid),
            None => super::history::restored_for(wb, &sel).map(|r| &r.state),
        };
        let Some(sess) = sess else { return };
        let ekey = if rto.is_some() { sid.clone() } else { format!("~{sel}") };
        let extras = wb.agent.extras.get(&super::extras_key(&sel, &ekey)).cloned().unwrap_or_default();
        let running = rto.and_then(|rt| rt.running_turn()).is_some_and(|t| t.session == sid);
        let has_pending = wb.agent.send.pending_for(&sel).is_some();
        // Rows: (kind, height) computed first (heights cached), then painted when visible.
        enum Row {
            Banner,
            Caps,
            Item(usize),
            Extra(Extra),
            Plan,
            Working,
            /// The message on its way (not with the agent yet).
            Pending,
            /// A queued message (by key).
            Queued(u64),
        }
        // Input wins: a frame that carries a key (the editor's or the chat input's) shows the
        // chat's last layout; streamed text is laid out in the chat's own frames (throttled,
        // after typing pauses: `super::chat_frame_due`). A permission card that is not on
        // screen yet is never held back: its frame lays out what precedes it.
        let key_frame = wb.key_probe.is_some();
        let now_ms = ferrum_agent::util::now_ms();
        if key_frame {
            self.key_seen_ms = now_ms;
        }
        let new_card = wb.agent.cards.values().any(|c| c.conn == sel && c.session == sid && c.answer.is_none() && c.shown_at.is_none());
        let first = self.shown_items.as_ref().is_none_or(|(s, _)| *s != sid);
        let due = self.layout_due;
        self.layout_now = std::mem::take(&mut self.force_layout) || new_card || first || (due && !key_frame);
        self.skipped_for_key = due && key_frame && !self.layout_now;
        if self.layout_now {
            self.layout_due = false;
            self.shown_items = Some((sid.clone(), sess.transcript.len()));
        }
        // (a test hook makes the budget tiny, so a run can watch the layout catch up frame by frame)
        let budget = if wb.commands.test_mode { std::env::var("FERRUM_TEST_CHAT_LAYOUT_BUDGET_NS").ok().and_then(|v| v.parse().ok()).unwrap_or(CHAT_LAYOUT_BUDGET_NS) } else { CHAT_LAYOUT_BUDGET_NS };
        self.deadline = ferrum_platform::process::thread_cpu_ns().map(|t| t + budget);
        let n_items = self.shown_items.as_ref().map_or(sess.transcript.len(), |(_, n)| (*n).min(sess.transcript.len()));
        let mut rows: Vec<Row> = Vec::new();
        if wb.agent.catchup.is_some() {
            rows.push(Row::Banner);
        }
        rows.push(Row::Caps);
        let caps_at = rows.len();
        let mut ei = 0usize;
        // tool rows that hold a record of this chat (a record whose row is not in the transcript
        // any more gets a row of its own below)
        let mut holding = 0usize;
        for i in 0..=n_items {
            while ei < extras.len() && extras[ei].0 <= i {
                rows.push(Row::Extra(extras[ei].1.clone()));
                ei += 1;
            }
            if i < n_items {
                if rto.is_some()
                    && let Some(TranscriptItem::Tool(id)) = sess.transcript.get(i)
                    && crate::vault::hub::claim(wb, &sel, &sid, id, i).is_some()
                {
                    holding += 1;
                }
                rows.push(Row::Item(i));
            }
        }
        if rto.is_some() && holding < crate::vault::hub::held_count(wb, &sel, &sid) {
            // the calls whose rows the transcript dropped (or not yet ever showed): at its top,
            // where the earlier part of the chat begins, never hidden
            let missing = crate::vault::hub::unshown(wb, &sel, sess);
            for (k, rec) in missing.into_iter().enumerate() {
                rows.insert(caps_at + k, Row::Extra(Extra::VaultCall(rec)));
            }
        }
        // extras after items not shown yet (cards, stop rows, notices): shown at once
        for e in &extras[ei..] {
            rows.push(Row::Extra(e.1.clone()));
        }
        if !sess.plan.is_empty() {
            rows.push(Row::Plan);
        }
        if running {
            rows.push(Row::Working);
        }
        if has_pending {
            rows.push(Row::Pending);
        }
        for q in super::send::queued_for(wb, &sel) {
            rows.push(Row::Queued(q.key));
        }
        // Heights
        let mut heights = Vec::with_capacity(rows.len());
        let mut laid: HashMap<usize, MdLayout> = HashMap::new();
        // the key proposal rows laid out (their paint uses the same layout)
        let mut props: HashMap<usize, PropRow> = HashMap::new();
        // the subagent rows' layouts
        let mut plans: HashMap<usize, subagent::Plan> = HashMap::new();
        let code_pad = m.px(8.0);
        let mut prev_agent = false;
        let mut header_for: HashSet<usize> = HashSet::new();
        // the selection's rows: each row's key (the rows that hold text) and, while a selection
        // exists, their sources; the lines are recorded as the rows are painted
        self.sel_lines.clear();
        self.links.clear();
        self.sel_keys.clear();
        self.row_keys.clear();
        self.sel_rows.clear();
        self.code_blocks.clear();
        // a button that was not on screen in the last frame starts its guard again
        let last = wb.frame_count.saturating_sub(1);
        self.run_armed.retain(|_, (_, f)| *f >= last);
        let may_run = run_code::allowed(wb) && !super::send::busy(wb, &sel);
        let want_rows = self.sel.is_some();
        for (ri, r) in rows.iter().enumerate() {
            let h = match r {
                Row::Banner => m.px(30.0) + if self.catchup_open { m.px(22.0) * 6.0 } else { 0.0 },
                Row::Caps => self.paint_intro(wb, scene, cx, Point::new(0.0, 0.0), cw, tr, false),
                Row::Pending => self.paint_pending(wb, scene, cx, Point::new(0.0, 0.0), cw, tr, false),
                Row::Queued(k) => self.paint_queued(wb, scene, cx, Point::new(0.0, 0.0), cw, tr, false, *k),
                Row::Item(i) => match &sess.transcript[*i] {
                    TranscriptItem::User(t) => {
                        prev_agent = false;
                        let l = self.md(cx, wb, (sid.clone(), *i), t, bubble_max - m.px(28.0), th.fg, true);
                        laid.insert(ri, l.clone());
                        Self::md_height(&l, gap, code_pad) + m.px(20.0) + item_gap
                    }
                    TranscriptItem::Agent { text, .. } => {
                        let l = self.md(cx, wb, (sid.clone(), *i), text, cw, th.editor_fg, false);
                        laid.insert(ri, l.clone());
                        let head = if prev_agent { 0.0 } else { header_for.insert(ri); m.px(28.0) };
                        prev_agent = true;
                        Self::md_height(&l, gap, code_pad) + head + m.px(10.0)
                    }
                    TranscriptItem::Thought { text, .. } => {
                        if self.expanded_thoughts.contains(i) {
                            let l = self.md(cx, wb, (sid.clone(), *i), text, cw - m.px(12.0), th.desc_fg, true);
                            laid.insert(ri, l.clone());
                            m.px(24.0) + Self::md_height(&l, gap, code_pad) + gap
                        } else {
                            m.px(24.0)
                        }
                    }
                    TranscriptItem::Tool(id) if sess.subagents.contains_key(id) => {
                        let whr = subagent::Where { conn: &sel, session: &sid, live: rto.is_some(), at: *i };
                        match self.subagent_plan(cx, wb, sess, &whr, id, cw) {
                            Some(plan) => {
                                if let Some(l) = plan.answer() {
                                    laid.insert(ri, l.clone());
                                }
                                let h = plan.h;
                                plans.insert(ri, plan);
                                h
                            }
                            None => m.px(24.0),
                        }
                    }
                    TranscriptItem::Tool(id) => {
                        let mut h = m.px(24.0);
                        if self.expanded_tools.contains(id) {
                            // the record of a live chat's call (a chat from History has none)
                            let rec = rto.and_then(|_| crate::vault::hub::claim(wb, &sel, &sid, id, *i));
                            h += expanded_count(rec.as_deref(), sess.tool_calls.get(id), &[]) as f32 * m.px(18.0) + m.px(20.0);
                        }
                        h
                    }
                },
                Row::Extra(Extra::VaultCall(rec)) => {
                    let mut h = m.px(24.0);
                    if self.expanded_tools.contains(&rec.key) {
                        h += expanded_count(Some(rec), None, &[]) as f32 * m.px(18.0) + m.px(20.0);
                    }
                    h
                }
                Row::Extra(Extra::Card(pid)) => match wb.agent.cards.get(pid) {
                    Some(c) => card_height(cx, wb, c, cw),
                    None => 0.0,
                },
                // a key proposal's row (none for an id `vault::propose` does not hold)
                Row::Extra(Extra::KeyProposal(id)) => match proposal_row(cx, wb, *id, cw) {
                    Some(p) => {
                        let h = p.h;
                        props.insert(ri, p);
                        h
                    }
                    None => 0.0,
                },
                Row::Extra(Extra::Stop { turn, ok, .. }) => {
                    let warnings = self.turn_warnings(wb, rto.is_some(), &sel, *turn).len();
                    let card = rto.map(|_| self.turn_card(wb, &sel, *turn)).unwrap_or_default();
                    if card.rows.is_empty() {
                        m.px(26.0) + warnings as f32 * m.px(19.0)
                    } else {
                        Self::turn_card_height(wb, &card, *ok, warnings) + item_gap - m.px(8.0)
                    }
                }
                Row::Extra(Extra::Command(c)) => command_card_height(wb, c),
                Row::Extra(Extra::Error(t)) | Row::Extra(Extra::Notice(t)) => {
                    let l = self.md(cx, wb, (format!("x:{t}"), 0), t, cw - m.px(24.0), th.fg, true);
                    laid.insert(ri, l.clone());
                    Self::md_height(&l, gap, code_pad) + m.px(14.0)
                }
                // the text, then its link on a line of its own
                Row::Extra(Extra::Link { text, .. }) => {
                    let t = ferrum_agent::policy::reveal_text(text);
                    let l = self.md(cx, wb, (format!("x:{t}"), 0), &t, cw - m.px(24.0), th.fg, true);
                    laid.insert(ri, l.clone());
                    Self::md_height(&l, gap, code_pad) + m.px(14.0) + m.px(22.0)
                }
                Row::Plan => m.px(26.0) + sess.plan.len() as f32 * m.px(20.0) + m.px(6.0),
                Row::Working => m.px(26.0),
            };
            heights.push(h);
            let key = match r {
                Row::Item(i) => match &sess.transcript[*i] {
                    TranscriptItem::User(_) | TranscriptItem::Agent { .. } => Some(RowKey::Item(*i)),
                    TranscriptItem::Thought { .. } if self.expanded_thoughts.contains(i) => Some(RowKey::Item(*i)),
                    _ => None,
                },
                Row::Extra(Extra::Error(t)) => Some(RowKey::note(b'e', t)),
                Row::Extra(Extra::Notice(t)) => Some(RowKey::note(b'n', t)),
                Row::Extra(Extra::Link { text, .. }) => Some(RowKey::note(b'l', text)),
                _ => None,
            };
            match (key, laid.get(&ri)) {
                (Some(k), Some(l)) => {
                    self.sel_keys.push(Some((self.row_keys.len(), k)));
                    self.row_keys.push(k);
                    if want_rows {
                        self.sel_rows.push(SelRow { key: k, src: Src::Md(l.clone()) });
                    }
                }
                _ => self.sel_keys.push(None),
            }
        }
        // a selection whose row is gone (the chat was cleared) goes; else the span of the rows
        self.span = self.sel.as_ref().and_then(|s| select::span_of(s, &self.row_keys));
        if self.sel.is_some() && self.span.is_none() {
            self.sel = None;
        }
        self.rows_valid = self.sel.is_some();
        let total: f32 = heights.iter().sum::<f32>() + m.px(36.0);
        self.content_h = total;
        // How much of the session's text is not laid out yet (measurements, dump-state).
        let behind: usize = sess
            .transcript
            .iter()
            .enumerate()
            .map(|(i, t)| match t {
                TranscriptItem::Agent { text, .. } if i < n_items => text.len().saturating_sub(self.cache.get(&(sid.clone(), i)).map_or(0, |c| c.covered)),
                TranscriptItem::Agent { text, .. } => text.len(),
                _ => 0,
            })
            .sum();

        let max = (total - tr.h).max(0.0);
        // A pending request already on screen holds the scroll: new output below it never
        // moves it (a move would re-arm its guard, see below).
        let hold = wb.agent.cards.values().any(|c| c.conn == sel && c.session == sid && c.answer.is_none() && c.shown_at.is_some());
        // the "N subagents running" line asked for a row: its top at the top of the view
        if let Some(id) = self.reveal.take()
            && let Some(at) = rows.iter().position(|r| matches!(r, Row::Item(i) if matches!(&sess.transcript[*i], TranscriptItem::Tool(t) if *t == id)))
        {
            self.stick_bottom = false;
            self.scroll = heights[..at].iter().sum::<f32>();
        }
        if self.stick_bottom && !hold {
            self.scroll = max;
        }
        // The hold keeps the card where it is ON SCREEN, not at an absolute scroll: the text above
        // it is laid out in budgeted frames and grows as they catch up, which would push a card
        // that is held at one absolute position down under the message box.
        let card_top: Option<f32> = rows.iter().position(|r| matches!(r, Row::Extra(Extra::Card(pid)) if wb.agent.cards.get(pid).is_some_and(|c| c.answer.is_none()))).map(|pi| heights[..pi].iter().sum());
        let top = m.px(18.0);
        if let (true, Some(above), Some((was, shown_at))) = (hold, card_top, self.hold_anchor)
            && was == self.scroll
        {
            // (a scroll the user made since is not undone)
            self.scroll = top + above - shown_at;
        }
        self.scroll = self.scroll.clamp(0.0, max);
        // (recorded while a card is not held yet too: the frame that holds it starts from there)
        self.hold_anchor = card_top.map(|above| (self.scroll, top + above - self.scroll));
        let mut y = tr.y + m.px(18.0) - self.scroll;
        let x = tr.x + pad;
        self.shown_cards.clear();
        // what is kept per card is kept only while it waits (B)
        prune_card_maps(&mut self.card_layout, &mut self.card_frame, |id| wb.agent.cards.get(id).is_some_and(|c| c.answer.is_none()));
        self.card_seen.retain(|id, _| wb.agent.cards.get(id).is_some_and(|c| c.answer.is_none()));
        // a proposal row's guard is kept while its row exists
        self.proposal_armed.retain(|id, _| crate::vault::propose::row(wb, *id).is_some());
        let mut newly_shown: Vec<CardId> = Vec::new();
        let mut rearm: Vec<CardId> = Vec::new();
        let acts_from = self.acts.len();
        for (ri, r) in rows.iter().enumerate() {
            let h = heights[ri];
            let visible = y + h >= tr.y && y <= tr.bottom();
            // cards register their buttons even when off screen? no: only visible ones are focusable.
            if visible {
                match r {
                    Row::Banner => {
                        if let Some((_, c)) = wb.agent.catchup.clone() {
                            let br = Rect::new(x, y + m.px(2.0), cw, m.px(26.0));
                            let k = self.push(br, Act::CatchupToggle);
                            self.painted.catchup_banner = Some(br);
                            scene.fill_rounded(br, m.px(6.0), th.get("editorInfo.background", th.info_icon.fade(0.15)));
                            if self.is_hot(k) || self.is_focus(k) {
                                scene.border(br, 1.0, m.px(6.0), th.focus_border);
                            }
                            let l = fit(cx, &catchup_text(&c), m.ui_small + 1.0, th.fg, cw - m.px(34.0));
                            scene.draw_text_line(&l, Point::new(br.x + m.px(8.0), br.y), br.h);
                            let xr = Rect::new(br.right() - m.px(22.0), br.y + m.px(4.0), m.px(18.0), m.px(18.0));
                            self.icon_act(scene, wb, xr, Act::CatchupDismiss, false, |s, r, c| icons::draw(s, Icon::Close, r, c));
                            if self.catchup_open {
                                let since = wb.agent.catchup.as_ref().map(|c| c.0).unwrap_or(0);
                                let mut yy = br.bottom() + m.px(2.0);
                                for e in rto.into_iter().flat_map(|rt| rt.activity().entries().iter()).filter(|e| e.at_ms >= since).filter(|e| entry_text(wb, &sel, e).is_some()).rev().take(6) {
                                    // a Vault call's line from its account
                                    let line = format!("{} \u{2014} {}", entry_text(wb, &sel, e).unwrap_or_default(), entry_label(wb, &sel, e));
                                    if wb.commands.test_mode {
                                        self.painted.catchup.push(json!(line));
                                    }
                                    let t = fit(cx, &line, m.ui_small, th.desc_fg, cw - m.px(20.0));
                                    scene.draw_text_line(&t, Point::new(x + m.px(12.0), yy), m.px(22.0));
                                    yy += m.px(22.0);
                                }
                            }
                        }
                    }
                    Row::Caps => {
                        self.paint_intro(wb, scene, cx, Point::new(x, y), cw, tr, true);
                    }
                    Row::Pending => {
                        self.paint_pending(wb, scene, cx, Point::new(x, y), cw, tr, true);
                    }
                    Row::Queued(k) => {
                        self.paint_queued(wb, scene, cx, Point::new(x, y), cw, tr, true, *k);
                    }
                    Row::Item(i) => match &sess.transcript[*i] {
                        TranscriptItem::User(_) => {
                            // right-aligned, radius 14 14 4 14, `ferrum.surface.chip`
                            if let Some(l) = laid.get(&ri) {
                                let tw = l.blocks().map(|(b, _)| b.width).fold(0.0f32, f32::max);
                                let bw = (tw + m.px(28.0)).ceil().clamp(m.px(40.0), bubble_max);
                                let bubble = Rect::new(x + cw - bw, y, bw, h - item_gap);
                                let r14 = m.px(14.0);
                                scene.fill_rounded(bubble, r14, th.surface_chip);
                                scene.fill_rounded(Rect::new(bubble.right() - r14, bubble.bottom() - r14, r14, r14), m.px(4.0), th.surface_chip);
                                self.md_row(scene, wb, ri, l, bubble.x + m.px(14.0), bubble.y + m.px(10.0), bw - m.px(28.0), gap, code_pad, tr, bubble.right());
                            }
                        }
                        TranscriptItem::Agent { text, .. } => {
                            let mut yy = y;
                            if header_for.contains(&ri) {
                                // an 18 px square in the agent's colour (Brass), its name
                                let av = m.px(18.0);
                                let ms = m.px(crate::mark::SIZE);
                                let mr = Rect::new(x + ((av - ms) * 0.5).round(), yy + ((av - ms) * 0.5).round(), ms, ms);
                                let agent = chat_agent(wb);
                                let mark = self.agent_mark(wb, &agent);
                                crate::mark::paint_on(scene, cx, &th, &m, mr, &mark, &agent, &crate::mark::plain_backgrounds(panel_bg(wb)));
                                let hl = shape(cx, &name, m.px(12.0), th.desc_fg);
                                scene.draw_text_line(&hl, Point::new(x + av + m.px(8.0), yy), av);
                                let cr = Rect::new(tr.right() - pad - m.px(22.0), yy - m.px(2.0), m.px(22.0), m.px(22.0));
                                self.icon_act(scene, wb, cr, Act::Copy(text.clone()), false, |s, r, c| view_kit::draw_glyph(s, view_kit::Glyph::Copy, r.inset(-(wb.m.px(16.0) - r.w.min(r.h)) * 0.5), c)); // (icon redraw: the 16 px box in the same slot) changed (icon tooltips): was OpenFile
                                yy += m.px(28.0);
                            }
                            if let Some(l) = laid.get(&ri) {
                                self.offer_run = may_run;
                                self.md_row(scene, wb, ri, l, x, yy, cw, gap, code_pad, tr, x + cw);
                                self.offer_run = false;
                            }
                        }
                        TranscriptItem::Thought { text, .. } => {
                            let rr = Rect::new(x, y, cw, m.px(22.0));
                            let k = self.push(rr, Act::ToggleThought(*i));
                            if self.is_hot(k) {
                                scene.fill_rounded(rr, m.px(6.0), th.list_hover_bg);
                            }
                            if self.is_focus(k) {
                                scene.border(rr, 1.0, m.px(6.0), th.focus_border);
                            }
                            let open = self.expanded_thoughts.contains(i);
                            icons::draw(scene, if open { Icon::ChevronDown } else { Icon::ChevronRight }, Rect::new(rr.x, rr.y + m.px(3.0), m.px(16.0), m.px(16.0)), th.desc_fg);
                            let label = format!("Thinking ({} words)", text.split_whitespace().count());
                            let l = shape(cx, &label, m.ui_small + 1.0, th.desc_fg);
                            scene.draw_text_line(&l, Point::new(rr.x + m.px(18.0), rr.y), rr.h);
                            if open && let Some(l) = laid.get(&ri) {
                                scene.fill_rect(Rect::new(x + m.px(4.0), y + m.px(24.0), 2.0, h - m.px(28.0)), th.widget_border);
                                self.md_row(scene, wb, ri, l, x + m.px(12.0), y + m.px(24.0), cw - m.px(12.0), gap, code_pad, tr, x + cw);
                            }
                        }
                        TranscriptItem::Tool(id) if plans.contains_key(&ri) => {
                            let whr = subagent::Where { conn: &sel, session: &sid, live: rto.is_some(), at: *i };
                            if let Some(plan) = plans.get(&ri) {
                                self.paint_subagent_row(wb, scene, cx, Rect::new(x, y, cw, h), tr, sess, &whr, id, ri, plan);
                            }
                        }
                        TranscriptItem::Tool(id) => {
                            let tc = sess.tool_calls.get(id).cloned().unwrap_or_default();
                            // the first row of the id takes the chat's record of the call; a live
                            // chat only (a chat from History has none)
                            let rec = rto.and_then(|_| crate::vault::hub::claim(wb, &sel, &sid, id, *i));
                            self.paint_tool_row(wb, scene, cx, Rect::new(x, y, cw, h), id, Some(&tc), rec.as_deref(), &[]);
                        }
                    },
                    Row::Extra(Extra::VaultCall(rec)) => {
                        let rec = rec.clone();
                        self.paint_tool_row(wb, scene, cx, Rect::new(x, y, cw, h), &rec.key, None, Some(&rec), &[]);
                    }
                    Row::Extra(Extra::KeyProposal(_)) => {
                        if let Some(p) = props.get(&ri) {
                            self.paint_proposal(wb, scene, cx, Rect::new(x, y, cw, h), p, now, tr);
                        }
                    }
                    Row::Extra(Extra::Card(pid)) => {
                        if let Some(c) = wb.agent.cards.get(pid).cloned() {
                            if c.shown_at.is_none() && c.answer.is_none() {
                                // The guard starts when the card is first on screen.
                                newly_shown.push(*pid);
                            }
                            // Any change of what the card shows or where it is re-arms its
                            // guard and forgets a deliberate focus move made on it.
                            // (a question card's own height follows the user's selections, e.g. the
                            // "Other" field opening: that is not a move under the pointer)
                            let hh = if c.prompt.questions.is_empty() { h.round() as i32 } else { 0 };
                            // (a request card's typed name too: typing into its field re-arms it)
                            let key = (c.prompt.sig, typed_hash(&c.typed), [x.round() as i32, y.round() as i32, cw.round() as i32, hh]);
                            let old = self.card_layout.insert(*pid, key);
                            if c.answer.is_none() && old.is_some_and(|old| old != key) {
                                rearm.push(*pid);
                            }
                            // (back on screen after frames without it: armed again)
                            let frame = wb.frame_count;
                            let gone = self.card_frame.insert(*pid, frame).is_some_and(|f| f.saturating_add(1) < frame);
                            if c.answer.is_none() && gone && !rearm.contains(pid) {
                                rearm.push(*pid);
                            }
                            // What was seen of a request card counts until it is armed
                            // anew: it appeared, its content changed, or it came back (typing
                            // its name re-arms the guard but keeps what was seen: the marks are
                            // about the request, which typing does not change)
                            if old.is_none_or(|o| o.0 != key.0) || gone {
                                self.card_seen.remove(pid);
                            }
                            self.card_view = tr;
                            let mut c = c;
                            c.shown_at = c.shown_at.or(Some(now));
                            if rearm.contains(pid) {
                                c.shown_at = Some(now);
                            }
                            self.paint_card(wb, scene, cx, Rect::new(x, y, cw, h), &c, now);
                        }
                    }
                    Row::Extra(Extra::Stop { turn, reason, ok }) => {
                        let warnings = self.turn_warnings(wb, rto.is_some(), &sel, *turn);
                        let card = rto.map(|_| self.turn_card(wb, &sel, *turn)).unwrap_or_default();
                        if card.rows.is_empty() {
                            let col = if *ok { th.desc_fg } else { th.warning_icon };
                            let files = rto.and_then(|rt| rt.turn(*turn)).map(|t| t.files.len()).unwrap_or(0);
                            let extra = if files > 0 { format!(" \u{00b7} {files} file{} changed", if files == 1 { "" } else { "s" }) } else { String::new() };
                            let l = fit(cx, &format!("{reason}{extra}"), m.ui_small + 1.0, col, cw);
                            scene.draw_text_line(&l, Point::new(x, y + m.px(2.0)), m.px(22.0));
                            let mut yy = y + m.px(24.0);
                            for w in &warnings {
                                let painted = self.paint_warning(wb, scene, cx, Rect::new(x + m.px(4.0), yy, cw - m.px(4.0), m.px(19.0)), w);
                                self.painted.warnings.push(painted);
                                yy += m.px(19.0);
                            }
                        } else {
                            self.paint_turn_card(wb, scene, cx, Rect::new(x, y, cw, h), *turn, &card, reason, *ok, &warnings);
                        }
                    }
                    Row::Extra(Extra::Command(c)) => paint_command_card(wb, scene, cx, Rect::new(x, y, cw, h), c),
                    Row::Extra(Extra::Link { text, label, command }) => {
                        // the notice's own neutral rule and tint (no accent fill), the text,
                        // then the link in the link colour, painted and hit-tested at the
                        // same rect (`m.px`)
                        let rr = Rect::new(x, y + m.px(2.0), cw, h - m.px(6.0));
                        scene.fill_rounded(rr, m.px(4.0), th.desc_fg.fade(0.08));
                        scene.fill_rect(Rect::new(rr.x, rr.y, 2.0, rr.h), th.widget_border);
                        if let Some(l) = laid.get(&ri) {
                            self.md_row(scene, wb, ri, l, x + m.px(12.0), rr.y + m.px(4.0), cw - m.px(24.0), gap, code_pad, tr, x + cw);
                        }
                        let ll = shape(cx, label, m.ui_small + 1.0, th.link_fg);
                        let lr = Rect::new(x + m.px(12.0), rr.bottom() - m.px(24.0), (ll.width() + m.px(4.0)).min(cw - m.px(24.0)), m.px(20.0));
                        let k = self.push(lr, Act::Command(command));
                        if self.is_hot(k) || self.is_focus(k) {
                            scene.fill_rect(Rect::new(lr.x, lr.bottom() - m.px(3.0), ll.width(), 1.0), th.link_fg);
                        }
                        if self.is_focus(k) {
                            scene.border(lr, 1.0, m.px(3.0), th.focus_border);
                        }
                        scene.draw_text_line(&ll, Point::new(lr.x, lr.y), lr.h);
                        let rj = |r: Rect| json!([r.x, r.y, r.w, r.h]);
                        self.painted.notices.push(json!({"text": ferrum_agent::policy::reveal_text(text), "label": label, "command": command, "link": rj(lr)}));
                    }
                    Row::Extra(Extra::Error(_)) | Row::Extra(Extra::Notice(_)) => {
                        let err = matches!(r, Row::Extra(Extra::Error(_)));
                        let c = if err { th.error_icon } else { th.info_icon };
                        let rr = Rect::new(x, y + m.px(2.0), cw, h - m.px(6.0));
                        scene.fill_rounded(rr, m.px(4.0), c.fade(0.12));
                        scene.fill_rect(Rect::new(rr.x, rr.y, 2.0, rr.h), c);
                        if let Some(l) = laid.get(&ri) {
                            self.md_row(scene, wb, ri, l, x + m.px(12.0), rr.y + m.px(4.0), cw - m.px(24.0), gap, code_pad, tr, x + cw);
                        }
                    }
                    Row::Plan => {
                        let hl = shape_bold(cx, "Plan", m.ui_small + 1.0, th.fg);
                        scene.draw_text_line(&hl, Point::new(x, y + m.px(2.0)), m.px(22.0));
                        let mut yy = y + m.px(26.0);
                        for p in &sess.plan {
                            let s = match p.status.as_str() {
                                "completed" => Status::Done,
                                "in_progress" => Status::Running,
                                _ => Status::Pending,
                            };
                            let br = Rect::new(x + m.px(2.0), yy + m.px(3.0), m.px(14.0), m.px(14.0));
                            scene.border(br, 1.0, m.px(4.0), th.desc_fg);
                            if s != Status::Pending {
                                status_glyph(scene, br, s, &th);
                            }
                            let l = fit(cx, &ferrum_agent::policy::reveal(&p.content), m.ui_small + 1.0, if s == Status::Done { th.desc_fg } else { th.fg }, cw - m.px(24.0));
                            scene.draw_text_line(&l, Point::new(x + m.px(22.0), yy), m.px(20.0));
                            yy += m.px(20.0);
                        }
                    }
                    Row::Working => {
                        let paused = rto.is_some_and(|rt| rt.run_state() != ferrum_agent::runtime::RunState::Running);
                        let dot = Rect::new(x, y + m.px(5.0), m.px(14.0), m.px(14.0));
                        let moves = !paused && !dot.intersect(&tr).is_empty();
                        self.working_seen |= moves;
                        if moves {
                            running_dot(scene, dot, th.state_warning.fade(super::subagents::pulse_strength(wb, cx)));
                        } else {
                            status_glyph(scene, dot, Status::Running, &th);
                        }
                        let l = shape(cx, if paused { "Paused before the next action" } else { "Working\u{2026}" }, m.ui_small + 1.0, th.desc_fg);
                        scene.draw_text_line(&l, Point::new(x + m.px(20.0), y + m.px(2.0)), m.px(22.0));
                    }
                }
            }
            y += h;
        }
        // what the conversation registers is hit only inside the conversation's rectangle: a row
        // that is partly or (by a card's position) wholly below it never presses what lies there
        // (the message box)
        let mut kept = Vec::new();
        for (r, _) in &mut self.acts[acts_from..] {
            let c = r.intersect(&tr);
            kept.push(!c.is_empty());
            if !c.is_empty() {
                *r = c;
            }
        }
        if kept.iter().any(|k| !k) {
            for (at, _) in &mut self.covers {
                *at = remap_index(*at, acts_from, &kept).unwrap_or(acts_from);
            }
            // the hover is an index into the acts too: it stays on the same button (or on none)
            self.hover = self.hover.and_then(|h| remap_index(h, acts_from, &kept));
            let tail: Vec<_> = self.acts.drain(acts_from..).zip(kept).filter(|(_, k)| *k).map(|(a, _)| a).collect();
            self.acts.extend(tail);
        }
        wb.agent.chat_behind = behind;
        if behind == 0
            && let Some(t) = wb.agent.turn_ended_ms.take()
        {
            wb.agent.chat_catch_up_ms = Some(ferrum_agent::util::now_ms().saturating_sub(t));
        }
        for pid in newly_shown.into_iter().chain(rearm.iter().copied()) {
            if let Some(c) = wb.agent.cards.get_mut(&pid) {
                c.shown_at = Some(now);
            }
        }
        if let Some(Act::Card(pid, _) | Act::CardMode(pid, _)) = &self.card_moved
            && rearm.contains(pid)
        {
            self.card_moved = None;
        }
        if let Some(s) = self.sel
            && self.rows_valid
        {
            if wb.commands.test_mode {
                self.painted.sel_text = select::selected_text(&s, &self.sel_rows);
            }
            if std::mem::take(&mut self.copy_pending) {
                self.copy_sel(cx);
            }
        } else {
            self.copy_pending = false;
        }
    }

    /// A tool row: `ui.label` muted text: the status glyph (✓ Moss, ✕
    /// Clay, a static Brass dot while running), the title, its location as a link, then the
    /// diff totals `+2` Moss `−3` Clay. Enter / click expands the details.
    ///
    /// The status column is Ferrum's: a row with the
    /// service's record of a Vault call (`rec`) has the Vault mark there, then the record's facts
    /// and outcome with Ferrum's drawn check or cross after them, and nothing of the agent's
    /// report (no title, status, location or diff totals); expanded, the record's fields, then
    /// the agent's report under "Reported by the agent". A row of its own (`tc` None) has no
    /// agent report. A row named like a Ferrum tool without a record is the agent's claim: a
    /// hollow mark, "Reported by the agent", then its title. Every other row: its status glyph.
    #[allow(clippy::too_many_arguments)]
    /// `sub`: extra lines shown first in the agent's block (none for the rows of today's callers).
    fn paint_tool_row(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, r: Rect, id: &str, tc: Option<&ferrum_agent::protocol::ToolCallFields>, rec: Option<&crate::vault::hub::Record>, sub: &[(String, char)]) {
        let th = &wb.theme;
        let m = wb.m;
        let fs = m.px(12.0);
        let row = Rect::new(r.x, r.y, r.w, m.px(24.0));
        let k = self.push(row, Act::ToggleTool(id.to_string()));
        if self.is_hot(k) {
            scene.fill_rounded(row, m.px(6.0), th.list_hover_bg);
        }
        if self.is_focus(k) {
            scene.border(row, 1.0, m.px(6.0), th.focus_border);
        }
        let column = Rect::new(row.x, row.y, m.px(20.0), row.h);
        let glyph = Rect::new(row.x + m.px(2.0), row.y + m.px(5.0), m.px(14.0), m.px(14.0));
        let tx = row.x + m.px(22.0);
        let claim = rec.is_none() && tc.is_some_and(ferrum_named);
        // every text of the row is clipped to start after the status column
        let text_clip = Rect::new(tx, row.y, (row.right() - tx).max(0.0), row.h);
        let rj = |r: Rect| json!([r.x, r.y, r.w, r.h]);
        // what was painted, for dump-state only (a scripted test run): nothing is kept otherwise
        let dump = wb.commands.test_mode;
        let mut texts: Vec<Value> = Vec::new();
        let mut said = |t: &str| {
            if dump {
                texts.push(json!(t));
            }
        };
        if let Some(rec) = rec {
            // Ferrum's account only: the mark, the facts, the outcome and the drawn end
            vault_mark(scene, glyph, false, th);
            // the outcome and the drawn end always on the row: the outcome takes at most 60 % of
            // the room (cut with "..." beyond), the facts the rest
            let end_w = m.px(14.0) + m.px(6.0);
            let room = (row.right() - tx - end_w - m.px(10.0)).max(m.px(40.0));
            let ol = fit(cx, &rec.outcome, fs, th.desc_fg, room * 0.6);
            let fl = fit(cx, &rec.facts, fs, th.desc_fg, (room - ol.width()).max(m.px(20.0)));
            scene.push_clip(text_clip);
            scene.draw_text_line(&fl, Point::new(tx, row.y), row.h);
            scene.pop_clip();
            let ox = tx + fl.width() + m.px(6.0);
            scene.draw_text_line(&ol, Point::new(ox, row.y), row.h);
            record_end(scene, Rect::new(ox + ol.width() + m.px(6.0), row.y + m.px(5.0), m.px(14.0), m.px(14.0)), rec.end, th);
            said(&rec.facts);
            said(&rec.outcome);
        } else if let Some(tc) = tc.filter(|_| claim) {
            // the agent's claim of a Vault call: a hollow mark, the label, its title revealed
            vault_mark(scene, glyph, true, th);
            let ll = shape(cx, REPORTED, m.ui_small, th.desc_fg.fade(0.8));
            scene.push_clip(text_clip);
            scene.draw_text_line(&ll, Point::new(tx, row.y), row.h);
            scene.pop_clip();
            let title = crate::vault::cards::one_line(tc.title.as_deref().unwrap_or("Tool"));
            let ttx = tx + ll.width() + m.px(8.0);
            let tl = fit(cx, &title, fs, th.desc_fg, (row.right() - ttx - m.px(4.0)).max(m.px(20.0)));
            scene.draw_text_line(&tl, Point::new(ttx, row.y), row.h);
            said(REPORTED);
            said(&title);
        } else if let Some(tc) = tc {
            let s = tc.status.as_ref().map(Status::from_tool).unwrap_or(Status::Pending);
            status_glyph(scene, glyph, s, th);
            // the agent's title, revealed on one line (`reveal_text`, line breaks shown), as the
            // agent wrote it: a "✓ " it starts with is its own text, after the status column
            let title = crate::vault::cards::one_line(tc.title.as_deref().unwrap_or("Tool"));
            let loc = tc.locations.as_ref().and_then(|l| l.first()).cloned();
            let loc_text = loc.as_ref().map(|l| format!("{}{}", rel(wb, &l.path), l.line.map(|n| format!(":{n}")).unwrap_or_default()));
            // the diff totals of the call's own diff content
            let (mut add, mut del) = (0usize, 0usize);
            for c in tc.content.iter().flatten() {
                if let ToolContent::Diff { old_text, new_text, .. } = c {
                    for (_, k) in diff_lines(old_text.as_deref().unwrap_or(""), new_text, 2000) {
                        match k {
                            '+' => add += 1,
                            '-' => del += 1,
                            _ => {}
                        }
                    }
                }
            }
            let totals: Vec<Arc<ShapedLine>> = if add + del > 0 { vec![shape(cx, &format!("+{add}"), fs, th.state_success), shape(cx, &format!("\u{2212}{del}"), fs, th.state_danger)] } else { Vec::new() };
            let totals_w: f32 = totals.iter().map(|l| l.width() + m.px(6.0)).sum();
            let avail = (row.right() - tx - totals_w - m.px(4.0)).max(m.px(20.0));
            let lw = loc_text.as_ref().map(|t| shape(cx, t, fs, th.link_fg).width().min(avail * 0.45)).unwrap_or(0.0);
            let tl = fit(cx, &title, fs, th.desc_fg, avail - lw - m.px(6.0));
            scene.push_clip(text_clip);
            scene.draw_text_line(&tl, Point::new(tx, row.y), row.h);
            scene.pop_clip();
            said(&title);
            let mut ex = tx + tl.width() + m.px(6.0);
            let loc = loc.filter(|l| self.link_allowed(wb, &l.path));
            if let (Some(t), Some(l)) = (loc_text, loc) {
                let link_c = th.link_fg;
                let ll = fit(cx, &t, fs, link_c, lw);
                let lr = Rect::new(ex, row.y, ll.width(), row.h);
                let kk = self.push(lr, Act::Open(l.path.clone(), l.line.unwrap_or(1)));
                if self.is_hot(kk) || self.is_focus(kk) {
                    scene.fill_rect(Rect::new(lr.x, lr.bottom() - m.px(5.0), lr.w, 1.0), link_c);
                }
                scene.draw_text_line(&ll, Point::new(lr.x, lr.y), lr.h);
                ex = lr.right() + m.px(6.0);
                said(&t);
            }
            for l in &totals {
                scene.draw_text_line(l, Point::new(ex, row.y), row.h);
                ex += l.width() + m.px(6.0);
            }
            if add + del > 0 && dump {
                said(&format!("+{add} \u{2212}{del}"));
            }
        }
        let expanded = self.expanded_tools.contains(id);
        let mut shown: Vec<Value> = Vec::new();
        let mut theirs: Vec<Value> = Vec::new();
        let mut agent_col: Option<Rect> = None;
        if expanded {
            let code = m.px(12.0);
            let lh = m.px(18.0);
            let box_r = Rect::new(r.x + m.px(20.0), row.bottom() + m.px(4.0), r.w - m.px(20.0), r.h - row.h - m.px(8.0));
            scene.fill_rounded(box_r, m.px(8.0), th.editor_bg);
            scene.push_clip(box_r);
            let y0 = box_r.y + m.px(6.0);
            let mut y = y0;
            // Ferrum's lines start at `own_x`; on a Vault row the agent's report is a block of its
            // own: indented past a gutter rule Ferrum draws, muted,
            // its bar and block characters written as codes, so it never looks like Ferrum's fields
            let own_x = box_r.x + m.px(10.0);
            let vault_row = rec.is_some() || claim;
            let their_x = if vault_row { box_r.x + m.px(26.0) } else { own_x };
            let mut line = |scene: &mut Scene, cx: &mut Cx, t: &str, kind: char, agent: bool| {
                let (bg, fg) = match kind {
                    '+' => (th.git_added.fade(0.18), th.editor_fg),
                    '-' => (th.git_deleted.fade(0.18), th.editor_fg),
                    'h' => (Color::TRANSPARENT, th.desc_fg),
                    _ if agent && vault_row => (Color::TRANSPARENT, th.desc_fg),
                    _ => (Color::TRANSPARENT, th.editor_fg),
                };
                let x = if agent { their_x } else { own_x };
                if bg.a > 0.0 {
                    scene.fill_rect(Rect::new(x, y, box_r.right() - x, lh), bg);
                }
                let shown_t = if agent && vault_row { escape_bars(t) } else { t.to_string() };
                // a line wider than the box ends with "…" (never a hard cut)
                let l = fit_mono(cx, &shown_t, code, fg, box_r.right() - x - m.px(8.0));
                scene.push_clip(Rect::new(x, y, (box_r.right() - x).max(0.0), lh));
                scene.draw_text_line(&l, Point::new(x, y), lh);
                scene.pop_clip();
                if dump {
                    if agent { theirs.push(json!(shown_t)) } else { shown.push(json!(shown_t)) }
                }
                y += lh;
            };
            // the record's own fields first (built when it arrived)
            for f in rec.iter().flat_map(|r| r.fields.iter()) {
                line(scene, cx, f, ' ', false);
            }
            // then what the agent reported, under its label (a row of its own has none)
            if tc.is_some() {
                if vault_row {
                    line(scene, cx, REPORTED, 'h', false);
                }
                let mut lines = sub.to_vec();
                lines.extend(tool_detail_lines(tc));
                let n = lines.len().min(24);
                for (t, kind) in lines.iter().take(24) {
                    line(scene, cx, t, *kind, true);
                }
                if vault_row {
                    let top = y0 + (rec.map_or(0, |r| r.fields.len()) + 1) as f32 * lh;
                    let y = top + n as f32 * lh;
                    // the gutter rule: Ferrum's, beside the agent's block, where no agent text is
                    let g = Rect::new(box_r.x + m.px(14.0), top + m.px(2.0), m.px(3.0), (y - top - m.px(4.0)).max(0.0));
                    scene.fill_rounded(g, m.px(1.5), th.desc_fg.fade(0.6));
                    agent_col = Some(Rect::new(their_x, top, box_r.right() - their_x, y - top));
                }
            }
            scene.pop_clip();
        }
        if !dump {
            return;
        }
        let mark = if rec.is_some() { "vault" } else if claim { "hollow" } else { "status" };
        self.painted.tools.push(json!({
            "id": id,
            "kind": if tc.is_some() { "tool" } else { "vaultCall" },
            "source": if rec.is_some() { "ferrum" } else { "agent" },
            "mark": mark,
            "end": rec.map(|r| r.end_name()),
            "texts": texts,
            "row": rj(row),
            "column": rj(column),
            "expanded": expanded,
            "lines": shown,
            "agentLines": theirs,
            "agentColumn": agent_col.map(rj),
        }));
    }

    /// A key proposal's row in the card design of 11: radius 12,
    /// `ferrum.surface.card`, a neutral 1 px border (no accent fill), padding 14; Ferrum's title,
    /// labels and sentences, the members after their labels (the host whole, monospace, cut by
    /// character), and "Review in Add key…" / "Dismiss", both secondary, neither the default.
    /// After a click it is one line. Its buttons take a press or Enter only after the input guard
    /// of the cards, counted from when the row was last armed: it appeared, it changed (its state,
    /// its place), or it came back after frames without it.
    /// `view`: the transcript's visible rect. A button or link not wholly inside it is painted (as
    /// far as the clip shows it) but takes no click: a row partly in view never has a hidden
    /// button over the chat's input, Send or Stop.
    #[allow(clippy::too_many_arguments)]
    fn paint_proposal(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, r: Rect, p: &PropRow, now: Duration, view: Rect) {
        let th = &wb.theme;
        let m = wb.m;
        let size = prop_size(&m);
        let card = Rect::new(r.x, r.y + m.px(4.0), r.w, r.h - m.px(8.0));
        let rad = m.px(12.0);
        scene.fill_rounded(card, rad, th.surface_card);
        scene.border(card, 1.0, rad, th.panel_outline);
        // the input guard: armed again on any change of what or where the row is
        let key = (p.state_code(), [card.x.round() as i32, card.y.round() as i32, card.w.round() as i32, card.h.round() as i32]);
        let frame = wb.frame_count;
        let armed = match self.proposal_armed.get(&p.id) {
            Some((at, k, f)) if *k == key && f.saturating_add(1) >= frame => *at,
            _ => now,
        };
        self.proposal_armed.insert(p.id, (armed, key, frame));
        let ready = now >= armed + crate::modal::INPUT_GUARD;
        let short = matches!(p.lines.first(), Some(PLine::Short { .. }));
        let pad = if short { m.px(8.0) } else { m.px(14.0) };
        let x = card.x + pad;
        let inner = card.w - pad * 2.0;
        let lw = prop_label_w(&m);
        let row_h = m.px(18.0);
        let mut y = card.y + pad;
        let mut texts: Vec<String> = Vec::new();
        let mut host_rows: Vec<String> = Vec::new();
        let mut fields: Vec<Value> = Vec::new();
        let (mut review, mut dismiss, mut again) = (None, None, None);
        let rj = |r: Rect| json!([r.x, r.y, r.w, r.h]);
        for l in &p.lines {
            let lh = prop_line_h(&m, l);
            match l {
                PLine::Title(t) => {
                    let tl = view_kit::ellipsize(cx, t, crate::workbench::UI_SEMIBOLD, m.ui, inner, th.text_strong);
                    scene.draw_text_line(&tl, Point::new(x, y), m.px(20.0));
                    texts.push(t.clone());
                }
                PLine::Field { label, rows, mono, warn } => {
                    if !label.is_empty() {
                        let ll = shape(cx, label, size, th.desc_fg);
                        scene.draw_text_line(&ll, Point::new(x, y), row_h);
                        texts.push(label.to_string());
                    }
                    let col = if *warn { th.state_warning } else { th.fg };
                    for (i, t) in rows.iter().enumerate() {
                        // whole: the rows were cut to the room, nothing is elided
                        let vl = cx.text().shape(t, if *mono { FontId::MONO } else { FontId::UI }, size, col);
                        scene.draw_text_line(&vl, Point::new(x + lw, y + i as f32 * row_h), row_h);
                        texts.push(t.clone());
                    }
                    if *mono {
                        host_rows.extend(rows.iter().cloned());
                    }
                    fields.push(json!({"label": label, "rows": rows, "mono": mono, "warning": warn}));
                }
                PLine::Text { rows, warn } => {
                    let col = if *warn { th.state_warning } else { th.desc_fg };
                    for (i, t) in rows.iter().enumerate() {
                        let tl = shape(cx, t, size, col);
                        scene.draw_text_line(&tl, Point::new(x, y + i as f32 * row_h), row_h);
                        texts.push(t.clone());
                    }
                }
                PLine::Buttons => {
                    let bh = m.px(28.0);
                    let by = y + m.px(8.0);
                    let w1 = (shape(cx, crate::vault::propose::REVIEW, m.ui, th.fg).width() + m.px(28.0)).min(inner);
                    let r1 = Rect::new(x, by, w1, bh);
                    if whole_in(r1, view) {
                        self.button(scene, cx, wb, r1, crate::vault::propose::REVIEW, Act::ProposalReview(p.id), Btn::Secondary, ready);
                        review = Some(r1);
                    } else {
                        clipped_button(scene, cx, wb, r1, crate::vault::propose::REVIEW);
                    }
                    let w2 = (shape(cx, crate::vault::propose::DISMISS, m.ui, th.fg).width() + m.px(28.0)).min(inner);
                    let (bx, by2) = if x + w1 + m.px(8.0) + w2 <= x + inner { (x + w1 + m.px(8.0), by) } else { (x, by + bh + m.px(8.0)) };
                    let r2 = Rect::new(bx, by2, w2, bh);
                    if whole_in(r2, view) {
                        self.button(scene, cx, wb, r2, crate::vault::propose::DISMISS, Act::ProposalDismiss(p.id), Btn::Secondary, ready);
                        dismiss = Some(r2);
                    } else {
                        clipped_button(scene, cx, wb, r2, crate::vault::propose::DISMISS);
                    }
                    texts.push(crate::vault::propose::REVIEW.to_string());
                    texts.push(crate::vault::propose::DISMISS.to_string());
                }
                PLine::Short { text, again: link } => {
                    let tl = shape(cx, text, size, th.desc_fg);
                    scene.draw_text_line(&tl, Point::new(x, y), m.px(22.0));
                    texts.push(text.to_string());
                    if *link {
                        // the link in the link colour, painted and hit at the same rect
                        let label = crate::vault::propose::OPEN_AGAIN;
                        let ll = shape(cx, label, size, th.link_fg);
                        let lr = Rect::new(x + tl.width() + m.px(12.0), y + m.px(1.0), (ll.width() + m.px(4.0)).min((inner - tl.width() - m.px(12.0)).max(m.px(20.0))), m.px(20.0));
                        if whole_in(lr, view) {
                            let k = self.push(lr, Act::ProposalOpenAgain(p.id));
                            if (self.is_hot(k) || self.is_focus(k)) && ready {
                                scene.fill_rect(Rect::new(lr.x, lr.bottom() - m.px(3.0), ll.width(), 1.0), th.link_fg);
                            }
                            if self.is_focus(k) {
                                scene.border(lr, 1.0, m.px(3.0), th.focus_border);
                            }
                            again = Some(lr);
                        }
                        scene.draw_text_line(&ll, Point::new(lr.x, lr.y), lr.h);
                        texts.push(label.to_string());
                    }
                }
            }
            y += lh;
        }
        let state = match p.state_code() {
            0 => "waiting",
            1 => "opened",
            _ => "dismissed",
        };
        self.painted.proposals.insert(
            p.id.to_string(),
            json!({"id": p.id, "state": state, "texts": texts, "fields": fields, "hostRows": host_rows, "rect": rj(card), "review": review.map(rj), "dismiss": dismiss.map(rj), "openAgain": again.map(rj), "ready": ready}),
        );
    }

    /// The permission card: radius 12, `ferrum.surface.card`, 1 px
    /// `ferrum.attention.border` while it waits, padding 14, 12 px between rows: a Brass dot
    /// and the question; what Ferrum checked and what the agent reports; the options in
    /// `card_options()` order, every allow option secondary and Deny a ghost button (no
    /// primary colour: nothing nudges towards allowing); the notes. The input guard and the
    /// deliberate-move rule are unchanged. [`card_height`] mirrors this layout.
    fn paint_card(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, r: Rect, c: &super::Card, now: Duration) {
        if !c.prompt.questions.is_empty() {
            return self.paint_question_card(wb, scene, cx, r, c, now);
        }
        if let Some(k) = c.prompt.connection.as_deref() {
            return self.paint_connection_card(wb, scene, cx, r, c, k, now);
        }
        let th = &wb.theme;
        let m = wb.m;
        let card = Rect::new(r.x, r.y + m.px(4.0), r.w, r.h - m.px(8.0));
        let rad = m.px(12.0);
        // answered: the box is gone, one line says what became of the request
        if let Some(a) = &c.answer {
            let line = c.said.as_deref().unwrap_or(a);
            let l = fit(cx, line, m.px(12.0), th.desc_fg, r.w);
            scene.draw_text_line(&l, Point::new(r.x, r.y + m.px(2.0)), m.px(22.0));
            self.result_tips.push((Rect::new(r.x, r.y, r.w, r.h), line.to_string()));
            self.shown_cards.push(json!({"id": c.prompt.id.0, "answer": a, "line": line, "rect": [r.x, r.y, r.w, r.h]}));
            return;
        }
        scene.fill_rounded(card, rad, th.surface_card);
        scene.border(card, 1.0, rad, if c.prompt.dangerous { th.state_danger.fade(0.7) } else { th.attention_border });
        let p = m.px(14.0);
        let inner = card.w - p * 2.0;
        let x = card.x + p;
        let mut y = card.y + p;
        let dot = m.px(8.0);
        let dot_c = if c.prompt.dangerous { th.state_danger } else { th.state_warning };
        scene.fill_rounded(Rect::new(x, y + m.px(6.0), dot, dot), dot * 0.5, dot_c);
        let t = view_kit::ellipsize(cx, &ferrum_agent::policy::reveal(&c.prompt.title), crate::workbench::UI_SEMIBOLD, m.ui, inner - dot - m.px(8.0), th.text_strong);
        scene.draw_text_line(&t, Point::new(x + dot + m.px(8.0), y), m.px(20.0));
        y += m.px(20.0);
        y += m.px(12.0);
        let name = wb.agent.display_name(&c.conn);
        let items = card_items(wb, c, &name);
        for item in items.iter() {
            match item {
                CardItem::Text(text, kind) => {
                    let (col, bold) = card_text_style(th, text, *kind);
                    let l = card_text_laid(cx, wb, text, col, bold, inner);
                    markdown::paint(scene, &l, Point::new(x, y), 0.0, card);
                    y += l.height + m.px(2.0);
                }
                CardItem::Diff(lines) => {
                    // card_items bounded the lines (and said what it left out)
                    let lh = m.px(18.0);
                    let dh = lines.len() as f32 * lh + m.px(16.0);
                    let dr = Rect::new(x, y + m.px(2.0), inner, dh);
                    scene.fill_rounded(dr, m.px(8.0), th.editor_bg);
                    let mut yy = dr.y + m.px(8.0);
                    scene.push_clip(dr);
                    for (t, k) in lines.iter() {
                        let bg = match k {
                            '+' => th.git_added.fade(0.2),
                            '-' => th.git_deleted.fade(0.2),
                            _ => Color::TRANSPARENT,
                        };
                        if bg.a > 0.0 {
                            scene.fill_rect(Rect::new(dr.x, yy, dr.w, lh), bg);
                        }
                        let l = cx.text().shape_line(t, FontId::MONO, m.px(12.0), &[(0..t.len(), TextStyle::color(th.fg))]);
                        scene.draw_text_line(&l, Point::new(dr.x + m.px(10.0), yy), lh);
                        yy += lh;
                    }
                    scene.pop_clip();
                    y += dh + m.px(8.0);
                }
                CardItem::More(text, expanded) => {
                    let l = card_text_laid(cx, wb, text, if *expanded { th.fg } else { th.error_fg }, false, inner);
                    markdown::paint(scene, &l, Point::new(x, y), 0.0, card);
                    y += l.height + m.px(4.0);
                    let label = if *expanded { "Show Less" } else { "Show All" };
                    let w = shape(cx, label, m.ui, th.fg).width() + m.px(28.0);
                    let cid = super::card_id(wb, &c.conn, c.prompt.id);
                    self.button(scene, cx, wb, Rect::new(x, y, w.min(inner), m.px(28.0)), label, Act::ExpandCard(cid), Btn::Secondary, true);
                    y += m.px(28.0) + m.px(8.0);
                }
            }
        }
        y += m.px(10.0);
        let guarded = c.shown_at.is_none_or(|s| now < s + crate::modal::INPUT_GUARD);
        let opts = card_options(&c.prompt, &name);
        let (bh, bgap) = (m.px(32.0), m.px(8.0));
        let mut bx = x;
        let mut by = y;
        let cid = super::card_id(wb, &c.conn, c.prompt.id);
        let mut shown: Vec<Value> = Vec::new();
        for (label, choice, _) in opts {
            let w = shape(cx, &label, m.ui, th.fg).width() + m.px(28.0);
            if bx + w > x + inner && bx > x {
                bx = x;
                by += bh + bgap;
            }
            let br = Rect::new(bx, by, w.min(inner), bh);
            let deny = matches!(choice, Choice::Deny | Choice::Agent { kind: PermissionKind::RejectOnce | PermissionKind::RejectAlways, .. });
            self.button(scene, cx, wb, br, &label, Act::Card(cid, choice), if deny { Btn::Ghost } else { Btn::Secondary }, !guarded);
            shown.push(json!({"label": label, "primary": false, "ghost": deny, "rect": [br.x, br.y, br.w, br.h]}));
            bx += w + bgap;
        }
        let cmodes = super::modes::card_modes(wb, c);
        for cm in &cmodes {
            let label = cm.label();
            let w = shape(cx, label, m.ui, th.fg).width() + m.px(28.0);
            if bx + w > x + inner && bx > x {
                bx = x;
                by += bh + bgap;
            }
            let br = Rect::new(bx, by, w.min(inner), bh);
            self.button(scene, cx, wb, br, label, Act::CardMode(cid, *cm), Btn::Secondary, !guarded);
            shown.push(json!({"label": label, "primary": false, "ghost": false, "rect": [br.x, br.y, br.w, br.h]}));
            bx += w + bgap;
        }
        let mut ny = by + bh + m.px(12.0);
        if shown.iter().any(|o| o["label"].as_str().is_some_and(|l| l.starts_with("Always"))) {
            let l = fit(cx, &format!("\u{201c}Always\u{201d} is kept by {name}, not by Ferrum."), m.px(12.0), th.desc_fg, inner);
            scene.draw_text_line(&l, Point::new(x, ny), m.px(16.0));
            ny += m.px(20.0);
        }
        if let Some(note) = super::modes::card_note(&cmodes) {
            let l = card_text_laid(cx, wb, &note, th.desc_fg, false, inner);
            markdown::paint(scene, &l, Point::new(x, ny), 0.0, card);
        }
        self.shown_cards.push(json!({"id": c.prompt.id.0, "options": shown, "guarded": guarded, "rect": [card.x, card.y, card.w, card.h]}));
    }

    /// A Vault request card (`vault::cards::paint` draws its content, the
    /// same walk as its height): the card's fill and border, then the content, then Show All,
    /// Open Request, the field and the answer buttons as this view's focus stops, at exactly
    /// the rects the content was painted for. Deny a ghost button, every allow secondary (no
    /// primary), Allow Once painted disabled until the field holds the environment's name;
    /// never a mode button nor the note about what the agent remembers (Ferrum keeps the
    /// reads grant). An ended card is one row saying what happened.
    #[allow(clippy::too_many_arguments)]
    fn paint_connection_card(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, r: Rect, c: &super::Card, k: &ferrum_agent::runtime::ConnectionCard, now: Duration) {
        let th = &wb.theme;
        let m = wb.m;
        let rj = |r: Rect| json!([r.x, r.y, r.w, r.h]);
        if let Some(a) = &c.answer {
            let end = c.answer_end.unwrap_or(crate::vault::hub::End::Cross);
            crate::vault::cards::paint_ended(scene, cx, th, &m, r, k, a, end);
            self.shown_cards.push(json!({"id": c.prompt.id.0, "answer": a, "collapsed": true, "rect": rj(r), "mark": crate::vault::hub::Record::end_label(end)}));
            return;
        }
        let card = Rect::new(r.x, r.y + m.px(4.0), r.w, r.h - m.px(8.0));
        let rad = m.px(12.0);
        scene.fill_rounded(card, rad, th.surface_card);
        scene.border(card, 1.0, rad, th.attention_border);
        let cid = super::card_id(wb, &c.conn, c.prompt.id);
        let focused_field = self.focused && self.focus == Some(Act::CardField(cid));
        let hits = crate::vault::cards::paint(scene, cx, th, &m, card, k, &c.typed, focused_field, c.expanded);
        let mut v = json!({"id": c.prompt.id.0, "connection": true, "limit": k.limit, "rect": rj(card), "block": rj(hits.block), "quote": hits.quote.map(rj), "facts": hits.facts, "bodyFacts": hits.body_facts, "modeButtons": [], "notes": []});
        if let Some(sr) = hits.show_all {
            let label = if c.expanded { "Show Less" } else { "Show All" };
            self.button(scene, cx, wb, sr, label, Act::ExpandCard(cid), Btn::Secondary, true);
            v["showAll"] = json!({"label": label, "rect": rj(sr)});
        }
        if let Some(or) = hits.open_request {
            self.button(scene, cx, wb, or, "Open Request", Act::OpenRequest(cid), Btn::Secondary, true);
            v["openRequest"] = rj(or);
        }
        if let Some(fr) = hits.field {
            // the field is a focus stop; its border shows the focus (painted by the content)
            self.push(fr, Act::CardField(cid));
            v["field"] = json!({"rect": rj(fr), "focused": focused_field, "text": crate::vault::cards::one_line(&c.typed), "placeholder": k.typed_env.as_ref().map(|e| format!("Type {e} to allow"))});
        }
        let guarded = c.shown_at.is_none_or(|s| now < s + crate::modal::INPUT_GUARD);
        let named = k.typed_env.as_ref().is_none_or(|e| *e == c.typed);
        // The header row and the whole request line, each fully in view at some paint
        // since the card was armed
        let view = self.card_view;
        let in_view = |r: Rect| r.h > 0.0 && r.y >= view.y && r.bottom() <= view.bottom();
        let head = Rect::new(card.x, card.y + m.px(14.0), card.w, m.px(20.0));
        let head_in_view = in_view(head);
        let seen = self.card_seen.entry(cid).or_default();
        // the turn's limit card holds no request: nothing to see first
        seen.0 |= head_in_view || k.limit;
        seen.1 |= in_view(hits.request_line) || k.limit;
        let ready = seen.0 && seen.1;
        let name = wb.agent.display_name(&c.conn);
        let (bh, bgap) = (m.px(32.0), m.px(8.0));
        let x = card.x + m.px(14.0);
        let inner = card.w - m.px(28.0);
        // One line above the buttons, reserved on every waiting request card, says why the
        // allows wait (Ferrum's own text, never the agent's)
        let note_y = hits.buttons_y;
        if !k.limit && !ready {
            let l = shape(cx, SCROLL_UP, m.ui_small + 1.0, th.desc_fg);
            scene.draw_text_line(&l, Point::new(x, note_y), m.px(18.0));
        }
        let note_h = if k.limit { 0.0 } else { CARD_NOTE_H };
        let (mut bx, mut by) = (x, hits.buttons_y + m.px(note_h));
        let mut shown: Vec<Value> = Vec::new();
        for (label, choice, _) in card_options(&c.prompt, &name) {
            let w = shape(cx, &label, m.ui, th.fg).width() + m.px(28.0);
            if bx + w > x + inner && bx > x {
                bx = x;
                by += bh + bgap;
            }
            let br = Rect::new(bx, by, w.min(inner), bh);
            let deny = choice == Choice::Deny;
            // an allow waits for the exact name of a protected environment, and for the card's
            // header row and request line to have been seen
            let enabled = !guarded && (deny || (named && ready));
            self.button(scene, cx, wb, br, &label, Act::Card(cid, choice), if deny { Btn::Ghost } else { Btn::Secondary }, enabled);
            let kind = if deny { "ghost" } else { "secondary" };
            shown.push(json!({"label": label, "kind": kind, "role": if enabled { kind } else { "disabled" }, "enabled": enabled, "primary": false, "ghost": deny, "rect": rj(br)}));
            bx += w + bgap;
        }
        v["options"] = json!(shown);
        v["guarded"] = json!(guarded);
        v["headInView"] = json!(head_in_view);
        v["requestSeen"] = json!(ready);
        v["waitLine"] = json!((!ready).then_some(SCROLL_UP));
        self.shown_cards.push(v);
    }
}

/// The height of a Vault request card ([`ChatView::paint_connection_card`]): its content
/// (`vault::cards::height`), the answer buttons wrapped as painted, the padding.
fn connection_card_height(cx: &mut Cx, wb: &Workbench, c: &super::Card, k: &ferrum_agent::runtime::ConnectionCard, cw: f32) -> f32 {
    let m = wb.m;
    if c.answer.is_some() {
        return crate::vault::cards::ended_height(&m);
    }
    let content = crate::vault::cards::height(cx, k, c.expanded, &m, cw);
    let inner = cw - m.px(28.0);
    let name = wb.agent.display_name(&c.conn);
    let (mut rows, mut bx) = (1.0, 0.0);
    for (label, _, _) in card_options(&c.prompt, &name) {
        let w = cx.text().shape(&label, FontId::UI, m.ui, wb.theme.fg).width() + m.px(28.0);
        if bx + w > inner && bx > 0.0 {
            rows += 1.0;
            bx = 0.0;
        }
        bx += w + m.px(8.0);
    }
    let note = if k.limit { 0.0 } else { m.px(CARD_NOTE_H) };
    m.px(4.0) + content + note + rows * m.px(32.0) + (rows - 1.0) * m.px(8.0) + m.px(14.0) + m.px(4.0)
}

/// The line a waiting request card shows above its buttons until its header row and request
/// line were seen.
pub const SCROLL_UP: &str = "Scroll up to see the whole request before allowing.";
/// The height (before scaling) reserved for that line on every waiting request card.
const CARD_NOTE_H: f32 = 22.0;

/// A card text's colour and weight.
fn card_text_style(th: &crate::theme::UiTheme, text: &str, kind: TextKind) -> (Color, bool) {
    match kind {
        TextKind::Head => (th.text_strong, true),
        TextKind::Fact => (if text.contains("Dangerous") || text.contains("OUTSIDE") { th.error_fg } else { th.fg }, false),
        TextKind::Claim | TextKind::Note => (th.desc_fg, false),
    }
}
/// What a card shows, in order (also its height).
#[derive(Clone)]
enum CardItem {
    Text(String, TextKind),
    Diff(Vec<(String, char)>),
    /// The Ferrum-checked fact of what the card does not show (with Show All / Show Less);
    /// `true`: expanded.
    More(String, bool),
}

/// Display bounds of a card while not expanded. EVERYTHING is checked by Ferrum; what a
/// bound leaves out is counted in a Ferrum-checked fact with a way to show it.
const CARD_PATHS: usize = 12;
pub const CARD_DIFF_LINES: usize = 12;
const CARD_TEXT_CHARS: usize = 600;

/// `t` cut to `CARD_TEXT_CHARS` (unless expanded); the characters left out are counted.
fn cap_text(t: &str, expanded: bool, hidden: &mut usize) -> String {
    let n = t.chars().count();
    if expanded || n <= CARD_TEXT_CHARS {
        return t.to_string();
    }
    *hidden += n - CARD_TEXT_CHARS;
    t.chars().take(CARD_TEXT_CHARS).collect::<String>() + "\u{2026}"
}

/// Strip the folder `root` (+ separator) from paths in `t` where a path starts (start of
/// the text or after a space, quote, bracket or backquote): a prefix strip of each path,
/// never a substring replace inside another path.
pub fn shorten_paths(t: &str, root: &str) -> String {
    let pre = format!("{root}{}", std::path::MAIN_SEPARATOR);
    if root.is_empty() || !t.contains(&pre) {
        return t.to_string();
    }
    let mut out = String::with_capacity(t.len());
    let mut i = 0;
    while i < t.len() {
        if t[i..].starts_with(&pre) {
            let prev = t[..i].chars().next_back();
            if prev.is_none_or(|c| c.is_whitespace() || matches!(c, '`' | '\'' | '"' | '(' | '[' | '{' | '\u{201c}')) {
                i += pre.len();
                continue;
            }
        }
        let c = t[i..].chars().next().expect("char");
        out.push(c);
        i += c.len_utf8();
    }
    out
}

#[derive(Clone, Copy)]
enum TextKind {
    Head,
    Fact,
    Claim,
    Note,
}

/// The card's content: "Ferrum checked" (computed by Ferrum from ground truth, with the
/// diff Ferrum recomputed when it could), "The agent reports" (its title, command text and
/// diff, unchecked), and why it asks. The diff is the card's OWN tool call's, or none.
/// [`card_items_uncached`], cached by what decides it (the card's identity and content
/// signature, expanded or not, the folder, the agent's name): a paint and the height pass
/// do not rebuild it.
fn card_items(wb: &Workbench, c: &super::Card, name: &str) -> std::rc::Rc<Vec<CardItem>> {
    type Key = (u64, u64, bool, u64);
    thread_local! {
        static CACHE: std::cell::RefCell<Vec<(Key, std::rc::Rc<Vec<CardItem>>)>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let root = super::hostfs::root_display(wb).map(|r| r.display().to_string()).unwrap_or_default();
    let key: Key = (c.prompt.id.0, c.prompt.sig, c.expanded, ferrum_agent::util::fnv64(&[root.as_bytes(), name.as_bytes()]));
    if let Some(v) = CACHE.with(|ch| ch.borrow().iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone())) {
        return v;
    }
    let v = std::rc::Rc::new(card_items_uncached(wb, c, name));
    CACHE.with(|ch| {
        let mut ch = ch.borrow_mut();
        if ch.len() >= 16 {
            ch.remove(0);
        }
        ch.push((key, v.clone()));
    });
    v
}

/// A card text laid out (cached by text, width and style: facts do not change while a card
/// is on screen).
fn card_text_laid(cx: &mut Cx, wb: &Workbench, text: &str, fg: Color, bold: bool, w: f32) -> std::rc::Rc<markdown::Laid> {
    type Key = (u64, u32, u32, bool);
    type Cache = HashMap<Key, std::rc::Rc<markdown::Laid>>;
    thread_local! {
        static CACHE: std::cell::RefCell<Cache> = std::cell::RefCell::new(HashMap::new());
    }
    let key: Key = (ferrum_agent::util::fnv64(&[text.as_bytes()]), w.to_bits(), fg.r.to_bits() ^ fg.g.to_bits().rotate_left(8) ^ fg.b.to_bits().rotate_left(16) ^ fg.a.to_bits().rotate_left(24), bold);
    if let Some(l) = CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return l;
    }
    let st = markdown::Style { th: &wb.theme, m: &wb.m, fg, default_lang: None };
    let mut blocks = markdown::plain(text);
    if bold && let Some(markdown::Block::Para(sp)) = blocks.first_mut() {
        for s in sp.iter_mut() {
            s.bold = true;
        }
    }
    let l = std::rc::Rc::new(markdown::layout(cx, &blocks, &st, w));
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() > 4096 {
            c.clear();
        }
        c.insert(key, l.clone());
    });
    l
}

fn card_items_uncached(wb: &Workbench, c: &super::Card, name: &str) -> Vec<CardItem> {
    use ferrum_agent::runtime::DiffSource;
    let p = &c.prompt;
    // Paths inside the folder are shown relative to it (as VS Code does); the check was made
    // on the real path and says "inside the workspace" / "OUTSIDE the workspace" itself.
    let root = super::hostfs::root(wb);
    let rs = root.as_ref().map(|r| r.display().to_string()).unwrap_or_default();
    let short = |t: &str| shorten_paths(t, &rs);
    let ex = c.expanded;
    let (mut hid_paths, mut hid_outside, mut hid_lines, mut hid_files, mut hid_chars) = (0usize, 0usize, 0usize, 0usize, 0usize);
    let mut out = vec![CardItem::Text("Ferrum checked".into(), TextKind::Head)];
    // path facts: the ones outside the workspace first, at most CARD_PATHS unless expanded
    let is_path = |f: &str| f.starts_with("Writes: ") || f.starts_with("Uses: ");
    let mut paths: Vec<&String> = p.facts.iter().filter(|f| is_path(f)).collect();
    paths.sort_by_key(|f| !f.contains("OUTSIDE"));
    let shown_paths = if ex { paths.len() } else { paths.len().min(CARD_PATHS) };
    for f in &paths[shown_paths..] {
        hid_paths += 1;
        if f.contains("OUTSIDE") {
            hid_outside += 1;
        }
    }
    for f in paths.iter().take(shown_paths) {
        out.push(CardItem::Text(format!("\u{2022} {}", cap_text(&short(f), ex, &mut hid_chars)), TextKind::Fact));
    }
    // the other facts (per-file diff facts, policy verdicts, the command's class):
    // dangerous ones first, at most CARD_PATHS unless expanded; the rest counted
    let mut others: Vec<&String> = p.facts.iter().filter(|f| !is_path(f)).collect();
    others.sort_by_key(|f| !(f.contains("Dangerous") || f.contains("OUTSIDE") || f.contains("Unknown")));
    let shown_others = if ex { others.len() } else { others.len().min(CARD_PATHS) };
    let mut hid_facts = 0usize;
    let mut hid_dangerous = 0usize;
    for f in &others[shown_others..] {
        hid_facts += 1;
        if f.contains("Dangerous") || f.contains("OUTSIDE") || f.contains("Unknown") {
            hid_dangerous += 1;
        }
    }
    for f in others.iter().take(shown_others) {
        out.push(CardItem::Text(format!("\u{2022} {}", cap_text(&short(f), ex, &mut hid_chars)), TextKind::Fact));
    }
    let diff_shown = |d: &[(String, char)], hid_lines: &mut usize, hid_files: &mut usize| -> Vec<(String, char)> {
        // file headers relative to the folder, like the facts
        let d: Vec<(String, char)> = d.iter().map(|(t, k)| if *k == 'f' { (shorten_paths(t, &rs), *k) } else { (t.clone(), *k) }).collect();
        if ex || d.len() <= CARD_DIFF_LINES {
            return d;
        }
        *hid_lines += d[CARD_DIFF_LINES..].iter().filter(|l| l.1 != 'f').count();
        *hid_files += d[CARD_DIFF_LINES..].iter().filter(|l| l.1 == 'f').count();
        d[..CARD_DIFF_LINES].to_vec()
    };
    if p.diff_source == DiffSource::Ferrum && !p.diff.is_empty() {
        out.push(CardItem::Diff(diff_shown(&p.diff, &mut hid_lines, &mut hid_files)));
    }
    // the "not shown" fact goes at the end of the Ferrum-checked section
    let checked_end = out.len();
    if p.agent_side {
        out.push(CardItem::Text(format!("{name} reports (not checked by Ferrum)"), TextKind::Head));
        if p.claims.is_empty() {
            out.push(CardItem::Text("\u{2022} nothing beyond the tool kind".into(), TextKind::Claim));
        }
        for cl in &p.claims {
            out.push(CardItem::Text(format!("\u{2022} {}", cap_text(&short(cl), ex, &mut hid_chars)), TextKind::Claim));
        }
        if p.diff_source == DiffSource::Agent && !p.diff.is_empty() {
            out.push(CardItem::Diff(diff_shown(&p.diff, &mut hid_lines, &mut hid_files)));
        }
        out.push(CardItem::Text(
            format!("Why you are asked: {name} asks before this kind of action in its current mode. If you allow it, {name} performs the action itself; if you deny it, Ferrum relies on {name} honouring the answer."),
            TextKind::Note,
        ));
        // what "Always Allow" would keep, in the agent's (bridge's) own words: what it
        // covers, what still asks (control files), whether it opens network access
        if !p.dangerous {
            for o in p.options.iter().filter(|o| matches!(o.choice, Choice::Agent { kind: PermissionKind::AllowAlways, .. })) {
                out.push(CardItem::Text(format!("\u{201c}Always Allow\u{201d}: {}", cap_text(&short(&o.label), ex, &mut hid_chars)), TextKind::Note));
            }
        }
    } else {
        for cl in &p.claims {
            out.push(CardItem::Text(format!("\u{2022} {}", cap_text(cl, ex, &mut hid_chars)), TextKind::Claim));
        }
        out.push(CardItem::Text("Why you are asked: Ferrum's policy for this action (see the checks above). Ferrum performs it only if you allow it.".into(), TextKind::Note));
    }
    // What the bounds left out: a Ferrum-checked fact (dangerous: Allow still needs the
    // deliberate move), placed before the buttons, with a way to see it all.
    let mut parts = Vec::new();
    if hid_paths > 0 {
        parts.push(format!("{hid_paths} more path{}{}", if hid_paths == 1 { "" } else { "s" }, if hid_outside > 0 { format!(" ({hid_outside} OUTSIDE the workspace)") } else { String::new() }));
    }
    if hid_facts > 0 {
        parts.push(format!("{hid_facts} more fact{}{}", if hid_facts == 1 { "" } else { "s" }, if hid_dangerous > 0 { format!(" ({hid_dangerous} dangerous)") } else { String::new() }));
    }
    if hid_lines > 0 || hid_files > 0 {
        parts.push(format!("{hid_lines} more diff line{}{}", if hid_lines == 1 { "" } else { "s" }, if hid_files > 0 { format!(" in {hid_files} more file{}", if hid_files == 1 { "" } else { "s" }) } else { String::new() }));
    }
    if hid_chars > 0 {
        parts.push(format!("{hid_chars} more characters of text (command, paths, reports)"));
    }
    if !parts.is_empty() {
        out.insert(checked_end, CardItem::More(format!("Dangerous: not shown here: {}. Ferrum checked all of it (the policy ran over every path and diff; the command was classified in full).", parts.join(", ")), false));
    } else if ex {
        out.insert(checked_end, CardItem::More("Showing everything Ferrum checked.".into(), true));
    }
    out
}

/// The diff a card shows: its own tool call's (captured when the request arrived), or none.
/// The card's "not shown here" fact and the diff lines it shows (dump-state).
pub fn card_shown(wb: &Workbench, c: &super::Card) -> (Option<String>, usize) {
    let name = wb.agent.display_name(&c.conn);
    let items = card_items(wb, c, &name);
    let more = items.iter().find_map(|i| if let CardItem::More(t, _) = i { Some(t.clone()) } else { None });
    let lines = items.iter().map(|i| if let CardItem::Diff(l) = i { l.len() } else { 0 }).sum();
    (more, lines)
}

pub fn card_diff(c: &super::Card) -> Vec<(String, char)> {
    c.prompt.diff.clone()
}

// ------------------------------------------------------------ a key proposal's row

/// A line of a key proposal's row. Only Ferrum's texts and labels, and
/// the proposal's bounded members after their label: no title, reason or sentence of the
/// agent's, and nothing of the vault (no host fact).
enum PLine {
    /// "<agent> proposes a key" (the agent's kind from the connection).
    Title(String),
    /// A label of Ferrum's and a member's rows: cut by character to the room, never elided (the
    /// host in the monospace font); `warn`: the warning colour (a port other than 443).
    Field { label: &'static str, rows: Vec<String>, mono: bool, warn: bool },
    /// A sentence of Ferrum's, wrapped by words; `warn`: the warning colour.
    Text { rows: Vec<String>, warn: bool },
    /// "Review in Add key…" and "Dismiss", both secondary.
    Buttons,
    /// A row after its click, one line: "Opened in Add key" with "Open again", or "Dismissed".
    Short { text: &'static str, again: bool },
}

/// A key proposal's row laid out: its lines and height (the same layout paints it).
/// `r` lies wholly inside `view`.
fn whole_in(r: Rect, view: Rect) -> bool {
    r.x >= view.x && r.y >= view.y && r.x + r.w <= view.x + view.w && r.y + r.h <= view.y + view.h
}

/// A row's button outside the transcript's view: painted as a disabled secondary button (the
/// clip shows what is in view), never an action.
fn clipped_button(scene: &mut Scene, cx: &mut Cx, wb: &Workbench, r: Rect, label: &str) {
    let th = &wb.theme;
    let m = wb.m;
    scene.fill_rounded(r, m.px(8.0).min(r.h * 0.5), th.button_secondary_bg.fade(0.45));
    let l = shape(cx, label, m.ui, th.button_secondary_fg.fade(0.5));
    scene.draw_text_line(&l, Point::new((r.x + (r.w - l.width()) * 0.5).round(), r.y), r.h);
}

/// What a proposal row looked like when its guard was armed: its state and its rounded rect.
type PropKey = (u8, [i32; 4]);

struct PropRow {
    id: u64,
    state: crate::vault::propose::RowState,
    lines: Vec<PLine>,
    h: f32,
}

impl PropRow {
    fn state_code(&self) -> u8 {
        use crate::vault::propose::RowState;
        match self.state {
            RowState::Waiting => 0,
            RowState::Opened => 1,
            RowState::Dismissed => 2,
        }
    }
}

/// The size of a proposal row's texts.
fn prop_size(m: &crate::workbench::Metrics) -> f32 {
    m.ui_small + 1.0
}

/// `text` cut into rows by the measured width of `font`, so no row is wider than `room` (a
/// row holds at least one character): every character painted, none elided.
fn char_rows(cx: &mut Cx, text: &str, font: FontId, size: f32, room: f32) -> Vec<String> {
    let mut rows = Vec::new();
    let mut row = String::new();
    for c in text.chars() {
        let mut next = row.clone();
        next.push(c);
        if !row.is_empty() && cx.text().shape(&next, font, size, Color::WHITE).width() > room {
            rows.push(std::mem::take(&mut row));
            row.push(c);
        } else {
            row = next;
        }
    }
    if !row.is_empty() || rows.is_empty() {
        rows.push(row);
    }
    rows
}

/// A sentence of Ferrum's wrapped by words to `room`.
fn word_rows(cx: &mut Cx, text: &str, size: f32, room: f32) -> Vec<String> {
    let mut rows = Vec::new();
    let mut row = String::new();
    for w in text.split(' ') {
        let next = if row.is_empty() { w.to_string() } else { format!("{row} {w}") };
        if !row.is_empty() && cx.text().shape(&next, FontId::UI, size, Color::WHITE).width() > room {
            rows.push(std::mem::replace(&mut row, w.to_string()));
        } else {
            row = next;
        }
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
}

/// "Sent as" in Ferrum's words, with the member's name in it.
fn proposal_sent_as(c: &ferrum_vault::propose::Checked) -> String {
    use ferrum_vault::model::Auth;
    match c.auth() {
        Auth::Basic { username_is_secret: true, .. } => "Basic (key as the user name)".to_string(),
        Auth::Basic { .. } => format!("Basic (user name {} and key)", c.user_name().unwrap_or("")),
        Auth::Header { header, prefix: Some(p), .. } if !p.trim().is_empty() => format!("A header: {header}, after the word {}", p.trim()),
        Auth::Header { header, .. } => format!("A header: {header}"),
        Auth::Query { param, .. } => format!("A query parameter: {param}"),
        Auth::Bearer { .. } | Auth::None => "Bearer token".to_string(),
    }
}

/// The line under the host: "over https", and the port when it is not 443 (then in the
/// warning colour), and the path prefix.
fn proposal_over(c: &ferrum_vault::propose::Checked) -> (String, bool) {
    let mut over = String::from("over https");
    if let Some(p) = c.port() {
        over.push_str(&format!(", port {p}"));
    }
    if !c.prefix().is_empty() {
        over.push_str(&format!(", under {}", c.prefix()));
    }
    (over, c.port().is_some())
}

/// The label column of a proposal's row.
fn prop_label_w(m: &crate::workbench::Metrics) -> f32 {
    m.px(76.0)
}

/// Row `id` of `vault::propose` laid out `cw` wide; None for an id it does not hold (a chat
/// whose rows went: nothing is painted for it). Every value passes `reveal_text`.
fn proposal_row(cx: &mut Cx, wb: &Workbench, id: u64, cw: f32) -> Option<PropRow> {
    use crate::vault::propose::{self as pp, RowState};
    let r = pp::row(wb, id)?;
    let m = wb.m;
    let size = prop_size(&m);
    let pad = m.px(14.0);
    let inner = (cw - pad * 2.0).max(m.px(60.0));
    let room = (inner - prop_label_w(&m)).max(m.px(40.0));
    let rv = |t: &str| ferrum_agent::policy::reveal_text(t);
    let mut lines = Vec::new();
    let mut h = m.px(8.0);
    match (r.state, r.checked.as_ref()) {
        (RowState::Waiting, Some(c)) => {
            lines.push(PLine::Title(pp::with_agent(pp::ROW_TITLE, r.agent)));
            let name = char_rows(cx, &rv(c.name()), FontId::UI, size, room);
            lines.push(PLine::Field { label: "Name", rows: name, mono: false, warn: false });
            let mut host = rv(c.host());
            if let Some(p) = c.port() {
                host.push_str(&format!(":{p}"));
            }
            lines.push(PLine::Field { label: "Sent to", rows: char_rows(cx, &host, FontId::MONO, size, room), mono: true, warn: false });
            let (over, port) = proposal_over(c);
            lines.push(PLine::Field { label: "", rows: char_rows(cx, &rv(&over), FontId::UI, size, room), mono: false, warn: port });
            lines.push(PLine::Field { label: "Sent as", rows: char_rows(cx, &rv(&proposal_sent_as(c)), FontId::UI, size, room), mono: false, warn: false });
            for (i, (k, v)) in c.fixed_headers().iter().enumerate() {
                let t = rv(&format!("{k}: {v}"));
                lines.push(PLine::Field { label: if i == 0 { "Also sent" } else { "" }, rows: char_rows(cx, &t, FontId::UI, size, room), mono: false, warn: false });
            }
            lines.push(PLine::Text { rows: word_rows(cx, pp::ROW_WARNING, size, inner), warn: true });
            if let Some(t) = pp::more_text(r.more) {
                lines.push(PLine::Text { rows: word_rows(cx, &t, size, inner), warn: false });
            }
            if r.no_door {
                lines.push(PLine::Text { rows: word_rows(cx, pp::NO_DOOR, size, inner), warn: true });
            }
            lines.push(PLine::Buttons);
            h += pad * 2.0;
        }
        (RowState::Opened, _) => {
            lines.push(PLine::Short { text: pp::OPENED, again: true });
            if r.no_door {
                lines.push(PLine::Text { rows: word_rows(cx, pp::NO_DOOR, size, inner), warn: true });
            }
            h += m.px(8.0) * 2.0;
        }
        // Dismissed, or (never) a waiting row without its facts: one line, no button
        _ => {
            lines.push(PLine::Short { text: pp::DISMISSED, again: false });
            h += m.px(8.0) * 2.0;
        }
    }
    for l in &lines {
        h += prop_line_h(&m, l);
    }
    Some(PropRow { id, state: r.state, lines, h })
}

/// The height of one line of a proposal's row.
fn prop_line_h(m: &crate::workbench::Metrics, l: &PLine) -> f32 {
    let row = m.px(18.0);
    match l {
        PLine::Title(_) => m.px(24.0),
        PLine::Field { rows, .. } => rows.len() as f32 * row + m.px(2.0),
        PLine::Text { rows, .. } => rows.len() as f32 * row + m.px(4.0),
        PLine::Buttons => m.px(8.0) + m.px(28.0),
        PLine::Short { .. } => m.px(22.0),
    }
}

/// The height [`ChatView::paint_card`] uses (the same layout, row by row).
fn card_height(cx: &mut Cx, wb: &Workbench, c: &super::Card, cw: f32) -> f32 {
    if !c.prompt.questions.is_empty() {
        return ask::height(cx, wb, c, cw);
    }
    if let Some(k) = c.prompt.connection.as_deref() {
        return connection_card_height(cx, wb, c, k, cw);
    }
    let m = wb.m;
    let th = &wb.theme;
    if c.answer.is_some() {
        return m.px(26.0);
    }
    // outer 4 + padding 14 + the question row 20
    let top = m.px(4.0) + m.px(14.0) + m.px(20.0);
    let inner = cw - m.px(28.0);
    let mut h = top + m.px(12.0);
    let name = wb.agent.display_name(&c.conn);
    for item in card_items(wb, c, &name).iter() {
        match item {
            CardItem::Text(t, kind) => {
                let (col, bold) = card_text_style(th, t, *kind);
                h += card_text_laid(cx, wb, t, col, bold, inner).height + m.px(2.0);
            }
            CardItem::Diff(lines) => h += lines.len() as f32 * m.px(18.0) + m.px(16.0) + m.px(8.0),
            CardItem::More(t, expanded) => h += card_text_laid(cx, wb, t, if *expanded { th.fg } else { th.error_fg }, false, inner).height + m.px(4.0) + m.px(28.0) + m.px(8.0),
        }
    }
    h += m.px(10.0);
    // the option rows, wrapped like the paint does
    let mut rows = 1.0;
    let mut bx = 0.0;
    let cmodes = super::modes::card_modes(wb, c);
    let labels: Vec<String> = card_options(&c.prompt, &name).into_iter().map(|o| o.0).chain(cmodes.iter().map(|m| m.label().to_string())).collect();
    for label in &labels {
        let w = cx.text().shape(label, FontId::UI, m.ui, th.fg).width() + m.px(28.0);
        if bx + w > inner && bx > 0.0 {
            rows += 1.0;
            bx = 0.0;
        }
        bx += w + m.px(8.0);
    }
    h += rows * m.px(32.0) + (rows - 1.0) * m.px(8.0) + m.px(12.0);
    if labels.iter().any(|l| l.starts_with("Always")) {
        h += m.px(20.0);
    }
    if let Some(n) = super::modes::card_note(&cmodes) {
        h += card_text_laid(cx, wb, &n, th.desc_fg, false, inner).height;
    }
    h + m.px(14.0) + m.px(4.0)
}
/// Expanded tool row content: diff lines ('+', '-', ' '), command, output, text.
fn tool_detail_lines(tc: Option<&ferrum_agent::protocol::ToolCallFields>) -> Vec<(String, char)> {
    let Some(tc) = tc else { return vec![] };
    let mut out = Vec::new();
    if let Some(cmd) = tc.raw_input.as_ref().and_then(|r| r.get("command")) {
        let c = match cmd {
            Value::String(s) => s.clone(),
            Value::Array(a) => a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" "),
            _ => String::new(),
        };
        if !c.is_empty() {
            out.push((format!("$ {}", ferrum_agent::policy::reveal(&c)), 'h'));
        }
    }
    for c in tc.content.iter().flatten() {
        match c {
            ToolContent::Diff { path, old_text, new_text, .. } => {
                out.push((format!("{} (the agent's diff)", path.display()), 'h'));
                out.extend(diff_lines(old_text.as_deref().unwrap_or(""), new_text, 6));
            }
            ToolContent::Content(b) => {
                let t = b.text();
                let lines: Vec<&str> = t.lines().collect();
                let tail = lines.len().saturating_sub(12);
                if tail > 0 {
                    out.push((format!("\u{2026} {tail} earlier lines"), 'h'));
                }
                for l in &lines[tail..] {
                    out.push((ferrum_agent::policy::reveal(l).chars().take(200).collect(), ' '));
                }
            }
            ToolContent::Terminal { terminal_id } => out.push((format!("terminal {terminal_id} (output in the activity)"), 'h')),
            ToolContent::Other(_) => {}
        }
    }
    if let Some(o) = tc.raw_output.as_ref() {
        let s = match o {
            Value::String(s) => s.clone(),
            v => v.get("output").and_then(Value::as_str).map(str::to_string).unwrap_or_default(),
        };
        let lines: Vec<&str> = s.lines().collect();
        for l in &lines[lines.len().saturating_sub(10)..] {
            out.push((ferrum_agent::policy::reveal(l).chars().take(200).collect(), ' '));
        }
    }
    if out.is_empty() {
        out.push((format!("{} (no details reported)", tc.kind.as_ref().map_or("tool", ToolKind::as_str)), 'h'));
    }
    let _ = ToolStatus::Completed;
    out
}

// ---------------------------------------------------------------- actions used by commands

fn submit_from_view_inner(v: &mut ChatView, wb: &mut Workbench, cx: &mut Cx, text: Option<String>, now: bool) {
    let text = text.unwrap_or_else(|| v.input.text().to_string());
    if text.trim().is_empty() {
        return;
    }
    // a chat without a project: its scratch folder is made (and opened) now, before the
    // message goes the normal way
    match crate::agent_mode::scratch::before_send(wb, cx, &text) {
        Ok(true) => {}
        // held while its scratch folder is made on a remote host (sent from there)
        Ok(false) => {
            v.input.set_text("");
            cx.request_redraw();
            return;
        }
        Err(e) => {
            let sel = wb.agent.selected.clone();
            super::push_extra(wb, &sel, Extra::Error(e));
            cx.request_redraw();
            return;
        }
    }
    // the user's own message shows in the frame of the Enter that sent it
    v.force_layout = true;
    let embedded = wb.agent.rt(&wb.agent.selected.clone()).and_then(|rt| rt.init()).is_some_and(|i| i.prompt_embedded_context);
    let mut blocks = Vec::new();
    // images: what the agent said in `initialize`; before it started, the built-in bridges
    // (both take images) yes, other agents no
    let sel = wb.agent.selected.clone();
    let images_ok = match wb.agent.rt(&sel).and_then(|rt| rt.init()) {
        Some(i) => i.prompt_image,
        None => wb.agent.entry(&sel).is_some_and(|e| matches!(e.kind, ferrum_agent::registry::AgentKind::Native { .. })),
    };
    for a in &v.attachments {
        // a WSL window: judged again by the server's facts of the path
        if let Some(why) = super::attach::recheck(wb, a) {
            super::push_extra(wb, &sel, Extra::Notice(why));
            continue;
        }
        if let Some(img) = &a.image {
            if images_ok {
                blocks.push(json!({"type": "image", "mimeType": img.mime, "data": super::attach::base64(&img.bytes)}));
            } else {
                let name = wb.agent.display_name(&wb.agent.selected.clone());
                blocks.push(json!({"type": "text", "text": format!("[an image ({}) was attached but {name} does not accept images]", a.label)}));
            }
            continue;
        }
        if a.dir {
            blocks.push(json!({"type": "resource_link", "uri": format!("file://{}", a.path.display()), "name": a.label}));
            continue;
        }
        let uri = format!("file://{}", a.path.display());
        let uri = match &a.lines {
            Some(l) => format!("{uri}#L{}-L{}", l.start + 1, l.end),
            None => uri,
        };
        let text = a.text.clone().or_else(|| {
            super::hostfs::doc_of(wb, &a.path).and_then(|i| wb.docs.get(i)).filter(|d| d.is_ready() && d.buffer.len_bytes() <= 256 * 1024).map(|d| d.buffer.text())
        });
        match (embedded, text) {
            (true, Some(t)) => blocks.push(json!({"type": "resource", "resource": {"uri": uri, "mimeType": "text/plain", "text": t}})),
            _ => blocks.push(json!({"type": "resource_link", "uri": uri, "name": a.label})),
        }
    }
    match super::submit_how(wb, &text, blocks, v.attachments.clone(), now) {
        Ok(()) => {
            v.history.retain(|h| *h != text);
            v.history.push(text);
            v.hist_pos = None;
            v.input.set_text("");
            v.attachments.clear();
            v.stick_bottom = true;
        }
        Err(e) => {
            // The text is still in the input box. "Wait a moment" is said once, quietly;
            // everything else is an error.
            let sel = wb.agent.selected.clone();
            let wait = e == super::send::BUSY;
            let key = super::extras_key(&sel, &wb.agent.conns.get(&sel).and_then(|c| c.session.clone()).unwrap_or_else(|| format!("~{sel}")));
            let said = wb.agent.extras.get(&key).and_then(|x| x.last()).is_some_and(|(_, x)| matches!(x, Extra::Notice(t) | Extra::Error(t) if *t == e));
            if !said {
                super::push_extra(wb, &sel, if wait { Extra::Notice(e) } else { Extra::Error(e) });
            }
        }
    }
    cx.request_redraw();
}

/// Is a drop now aimed at the chat? The pointer is over the chat view (VS Code: drop on
/// the chat to attach). An unknown pointer position (no pointer event yet) is not.
pub fn is_drop_target(wb: &Workbench) -> bool {
    // (a terminal chat takes no attachments)
    if !super::chat_visible(wb) || super::unavailable(wb).is_some() || super::termchat::shown(wb).is_some() {
        return false;
    }
    match wb.pointer {
        Some(p) => wb.layout.aux.contains(p),
        None => false,
    }
}

/// Files / folders dropped on the chat (the system's file manager, Ferrum's Explorer).
pub fn attach_dropped(wb: &mut Workbench, paths: Vec<PathBuf>) {
    crate::workbench::views::with_aux_of::<ChatView, _>(wb, VIEW_ID, |v, wb| v.attach_paths(wb, &paths));
    wb.agent.focus_input = true;
}

pub fn submit_from_view(wb: &mut Workbench, cx: &mut Cx, text: Option<String>) {
    crate::workbench::views::with_aux_of::<ChatView, _>(wb, VIEW_ID, |v, wb| submit_from_view_inner(v, wb, cx, text, false));
}

/// "Send Now" (Ctrl+Enter, `workbench.action.chat.sendNow`).
pub fn submit_now_from_view(wb: &mut Workbench, cx: &mut Cx, text: Option<String>) {
    crate::workbench::views::with_aux_of::<ChatView, _>(wb, VIEW_ID, |v, wb| submit_from_view_inner(v, wb, cx, text, true));
}

/// "Show Chats..." (the History action): every past chat of this folder (`history.rs`).
pub fn show_history(wb: &mut Workbench, cx: &mut Cx) {
    super::history::show(wb, cx);
}

/// The header's History tab: the chat list in the panel (the command still opens the pick).
pub fn show_history_tab(wb: &mut Workbench, cx: &mut Cx) {
    super::history_tab::open(wb, cx);
}

/// The pickers' last item: the add form. The id is longer than any agent id (a custom
/// agent's is at most 64 bytes, a terminal agent's 37), so it is never one.
pub(crate) const ADD_TERMINAL_AGENT_ITEM: &str = "\u{0}add-terminal-agent: the form in the chat's body, never an agent id of any kind";

/// Its label.
pub(crate) const ADD_TERMINAL_AGENT_LABEL: &str = "Add a terminal agent...";

/// The agent's suggestion for the next message of the chat on screen (the setting on).
fn suggested_next(wb: &Workbench) -> Option<String> {
    if !wb.agent.settings.claude_prompt_suggestions {
        return None;
    }
    let (c, rt, s) = wb.agent.current()?;
    // only the built-in Claude Code connection makes suggestions; no other agent can send one
    use ferrum_agent::{bridge::BridgeKind, registry::AgentKind};
    if !matches!(wb.agent.entry(&c.id).map(|e| &e.kind), Some(AgentKind::Native { bridge: BridgeKind::Claude, .. })) {
        return None;
    }
    rt.session(&s)?.suggestion.clone()
}

/// The agent of the chat on screen: the live chat's connection, a chat restored from the
/// history (it carries its agent), else the agent the next message starts. Every status
/// line, placeholder and header of the chat names this one.
pub fn chat_agent(wb: &Workbench) -> String {
    if let Some((c, _, _)) = wb.agent.current() {
        return c.id.clone();
    }
    if let Some(r) = wb.agent.history.restored.as_ref() {
        return r.agent.clone();
    }
    wb.agent.selected.clone()
}

/// The status line of the message on its way, naming the agent that message goes to (the
/// chat's own agent), never the one another chat uses.
pub fn pending_status(wb: &Workbench) -> Option<String> {
    let sel = wb.agent.selected.clone();
    let (_, phase) = wb.agent.send.pending_for(&sel)?;
    let agent = wb.agent.send.message.as_ref().map(|m| m.agent.clone()).unwrap_or_else(|| chat_agent(wb));
    let name = wb.agent.display_name(&agent);
    Some(match phase {
        super::send::Phase::Gating => "Checking this folder's configuration\u{2026}".to_string(),
        super::send::Phase::Starting => format!("Starting {name}\u{2026}"),
        _ => "Sending\u{2026}".to_string(),
    })
}

/// What a composer control offers: the pick's title, its items (the one in use has the
/// detail "current") and what a choice does. The command palette opens it as a Quick Pick;
/// a click on the control opens it as a dropdown anchored to the control (`dropdown.rs`).
type Choice3 = (String, Vec<QuickItem>, crate::quick_input::PickCallback);

/// A select config option of the chat's session other than mode and model (effort and the
/// like): pick a value; the bridge sets it (`session/set_config_option`).
fn option_choice(wb: &Workbench, oid: &str) -> Option<Choice3> {
    let (_, rt, sid) = wb.agent.current()?;
    let o = rt.session(sid).and_then(|s| s.config_options.iter().find(|o| o.id == oid).cloned())?;
    let items: Vec<QuickItem> = o.values.iter().map(|(v, n)| QuickItem { label: ferrum_agent::policy::reveal(n), description: ferrum_agent::policy::reveal(v), id: v.clone(), detail: if o.current.as_ref() == Some(v) { "current".into() } else { String::new() }, ..Default::default() }).collect();
    let sid = sid.to_string();
    let agent = wb.agent.selected.clone();
    let title = format!("Select {}", ferrum_agent::policy::reveal(&o.name));
    Some((
        title,
        items,
        Box::new(move |wb, _cx, it| {
            let v = it.id.clone();
            set_option_of(wb, &agent, &sid, &o.id, &v);
        }),
    ))
}

/// The chip text of a select option other than mode and model: "<name>: <value>". The agent's
/// name is cut to 12 characters (with an ellipsis) BEFORE the value, so the value stays readable
/// in a chip of at most 150 px.
fn option_chip_label(name: &str, value: &str) -> String {
    let name: String = if name.chars().count() > 12 { name.chars().take(11).chain(std::iter::once('\u{2026}')).collect() } else { name.to_string() };
    format!("{name}: {value}")
}

pub fn pick_option(wb: &mut Workbench, _cx: &mut Cx, oid: &str) {
    if let Some((title, items, cb)) = option_choice(wb, oid) {
        crate::quick_input::open_pick(wb, &title, items, cb);
    }
}

/// The session `sid` of `agent` still exists (a pick made for it may be applied).
fn session_alive(wb: &Workbench, agent: &str, sid: &str) -> bool {
    wb.agent.rt(agent).is_some_and(|rt| rt.session(sid).is_some())
}

/// Set a select option of the session the control belonged to; dropped when that chat is gone.
fn set_option_of(wb: &mut Workbench, agent: &str, sid: &str, oid: &str, v: &str) {
    if !session_alive(wb, agent, sid) {
        return;
    }
    super::with_rt(wb, agent, |rt, _| rt.set_config_option(sid, oid, v));
}

fn mode_choice(wb: &Workbench) -> Option<Choice3> {
    let sel = wb.agent.selected.clone();
    let (_, rt, sid) = wb.agent.current()?;
    let s = rt.session(sid)?;
    let unattended = wb.agent.entry(&sel).map(|e| e.quirks.unattended_modes.clone()).unwrap_or_default();
    let items: Vec<QuickItem> = s
        .mode_names
        .iter()
        .map(|(id, n)| QuickItem {
            label: ferrum_agent::policy::reveal(n),
            // VS Code Quick Pick: the name, a one-line plain description
            description: match super::modes::description_for(wb, &sel, id) {
                Some(d) => d,
                None if unattended.contains(id) => format!("{} \u{2014} acts WITHOUT asking you", ferrum_agent::policy::reveal(id)),
                None => ferrum_agent::policy::reveal(id),
            },
            detail: if Some(id) == s.mode.as_ref() { "current".into() } else { String::new() },
            id: id.clone(),
            ..Default::default()
        })
        .collect();
    let sid = sid.to_string();
    let agent = sel.clone();
    let title = if super::modes::description(&sel, "default").is_some() || super::modes::description(&sel, "ask").is_some() { "Select a mode" } else { "Select the agent's mode (the agent's own modes)" };
    Some((
        title.to_string(),
        items,
        Box::new(move |wb, cx, it| {
            // the chat the control belonged to when it was opened, never another one
            if !session_alive(wb, &agent, &sid) {
                return;
            }
            // a held prompt is released once the agent confirms; Auto asks once first
            super::modes::choose(wb, cx, &agent, &sid, &it.id);
        }),
    ))
}

pub fn pick_mode(wb: &mut Workbench, _cx: &mut Cx) {
    if let Some((title, items, cb)) = mode_choice(wb) {
        crate::quick_input::open_pick(wb, &title, items, cb);
    }
}

pub fn pick_model(wb: &mut Workbench, _cx: &mut Cx) {
    open_model_pick(wb);
}

fn model_choice(wb: &Workbench) -> Option<Choice3> {
    let (_, rt, sid) = wb.agent.current()?;
    let o = rt.session(sid).and_then(|s| s.config_options.iter().find(|o| o.id == "model" || o.category.as_deref() == Some("model")).cloned())?;
    let mut items: Vec<QuickItem> = o.values.iter().map(|(v, n)| QuickItem { label: ferrum_agent::policy::reveal(n), description: ferrum_agent::policy::reveal(v), id: v.clone(), detail: if o.current.as_ref() == Some(v) { "current".into() } else { String::new() }, ..Default::default() }).collect();
    let sid = sid.to_string();
    let oid = o.id.clone();
    let agent = wb.agent.selected.clone();
    items.extend(super::update::row(wb, &agent, o.program_version.as_deref()));
    Some((
        "Select a model".to_string(),
        items,
        Box::new(move |wb, cx, it| {
            if super::update::is_row(&it.id) {
                return super::update::run(wb, cx, &agent);
            }
            let v = it.id.clone();
            set_option_of(wb, &agent, &sid, &oid, &v);
        }),
    ))
}

/// The chat's model picker (also `/model`).
pub fn open_model_pick(wb: &mut Workbench) {
    if let Some((title, items, cb)) = model_choice(wb) {
        crate::quick_input::open_pick(wb, &title, items, cb);
    }
}

/// A click on the model, mode or option control: the same choice as a dropdown directly
/// above the control (`anchor`), with a filter field.
fn open_dropdown(wb: &mut Workbench, act: &Act, anchor: Rect) {
    let choice = match act {
        Act::PickMode => mode_choice(wb),
        Act::PickModel => model_choice(wb),
        Act::PickOption(id) => option_choice(wb, id),
        _ => None,
    };
    if let Some((_, items, cb)) = choice {
        let owner = wb.agent.current().map(|(c, _, s)| crate::dropdown::Owner { agent: c.id.clone(), sid: s.to_string(), act: act.label() });
        crate::dropdown::open(wb, anchor, owner, items, cb);
    }
}

/// `@` / Attach: pick a workspace file (open documents, recent files, the Explorer's
/// listed files) with the quick-open matcher.
pub fn attach_file(wb: &mut Workbench, _cx: &mut Cx) {
    wb.agent.at.typed = false;
    // Agent Mode has no finder: one `@` flow, by host. A remote project: the server lists
    // the folder (`AgentPaths`); a local one: the files of the Review snapshot
    if crate::agent_mode::attach::remote_pick(wb) || at_files::open(wb) {
        return;
    }
    let root = super::hostfs::root_display(wb);
    let remote = super::hostfs::folder_is_remote(wb);
    let mut paths: Vec<PathBuf> = wb.docs.iter().filter_map(super::hostfs::doc_path).collect();
    if !remote {
        paths.extend(wb.recent_files.iter().cloned());
    }
    if let Some(ws) = wb.workspace.as_ref() {
        for m in ws.finder.results(400) {
            paths.push(super::hostfs::agent_path(&m.path));
        }
    }
    let mut seen = HashSet::new();
    paths.retain(|p| root.as_ref().is_none_or(|r| super::hostfs::within(wb, p, r)) && seen.insert(p.clone()));
    // the folders of those files too (a folder is attached as a reference)
    let dirs: Vec<PathBuf> = match root.as_ref() {
        Some(r) => crate::agent_mode::attach::parent_dirs(super::hostfs::rules(wb), r, &paths),
        None => Vec::new(),
    };
    let items: Vec<QuickItem> = paths
        .iter()
        .map(|p| QuickItem {
            label: super::hostfs::rules(wb).file_name(p).unwrap_or_default(),
            description: rel(wb, &super::hostfs::parent(wb, p).unwrap_or_else(|| p.clone())),
            id: p.display().to_string(),
            ..Default::default()
        })
        .chain(dirs.iter().map(|d| QuickItem {
            label: format!("{}/", super::hostfs::rules(wb).file_name(d).unwrap_or_default()),
            description: rel(wb, &super::hostfs::parent(wb, d).unwrap_or_else(|| d.clone())),
            id: d.display().to_string(),
            ..Default::default()
        }))
        .collect();
    crate::quick_input::open_pick(wb, "Attach a file or folder to the chat", items, |wb, cx, it| {
        let p = PathBuf::from(&it.id);
        let label = it.label.clone();
        let typed = std::mem::take(&mut wb.agent.at.typed);
        crate::workbench::views::with_aux_of::<ChatView, _>(wb, VIEW_ID, |v, _| {
            if typed {
                v.take_typed_at();
            }
            if !v.attachments.iter().any(|a| a.path == p && a.lines.is_none()) {
                v.attachments.push(Attachment { dir: label.ends_with('/'), label, path: p, ..Default::default() });
            }
        });
        super::open_chat(wb, cx);
    });
    // an empty list says why, never an empty box
    let indexing = wb.workspace.as_ref().is_some_and(|w| w.finder.is_indexing());
    if let Some(q) = wb.quick.as_mut().filter(|q| q.items.is_empty()) {
        q.message = if indexing { at_files::LISTING } else { at_files::NO_FILES }.into();
    }
}

/// dump-state `/agent/attach`: Agent Mode's `@` search.
pub fn attach_dump(wb: &Workbench) -> Value {
    at_files::dump(wb)
}

/// Attach the active editor's selection (`#selection`).
pub fn attach_selection(wb: &mut Workbench, cx: &mut Cx) {
    let Some((d, v)) = wb.active_doc_view() else { return };
    let Some(path) = super::hostfs::doc_path(d) else { return };
    let s = v.sels.primary();
    let r = s.range();
    let b = &d.buffer;
    let (a, z) = (b.row_of(r.start), b.row_of(r.end.max(r.start)));
    let text = if r.is_empty() { None } else { Some(b.slice(r.clone()).into_owned()) };
    let label = format!("{}:{}-{}", path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), a + 1, z + 1);
    let att = Attachment { label, path, lines: Some(a..z + 1), text, ..Default::default() };
    crate::workbench::views::with_aux_of::<ChatView, _>(wb, VIEW_ID, |v, _| v.attachments.push(att));
    super::open_chat(wb, cx);
}

/// Copy the conversation's selection as plain text (Chat: Copy).
pub fn copy_selection(wb: &mut Workbench, cx: &mut Cx) {
    crate::workbench::views::with_aux_of::<ChatView, _>(wb, VIEW_ID, |v, _| v.copy_sel(cx));
}

/// Copy a message: the text given (the message under the pointer of a right click), else the
/// last reply as its Markdown source.
pub fn copy_message(wb: &mut Workbench, cx: &mut Cx, text: Option<String>) {
    if let Some(t) = text.or_else(|| ChatView::last_reply(wb)).filter(|t| !t.is_empty()) {
        cx.clipboard_set(t);
    }
}

/// Select the whole conversation's text (Chat: Select All).
pub fn select_all(wb: &mut Workbench, cx: &mut Cx) {
    crate::workbench::views::with_aux_of::<ChatView, _>(wb, VIEW_ID, |v, cx2| {
        let _ = cx2;
        v.select_all(cx)
    });
}

/// "Learn more": the full statement of what Ferrum does and does not control, what the
/// chosen agent does in its current mode, and where the settings are, as a read-only page
/// in the editor (nothing of it is shortened).
pub fn learn_more(wb: &mut Workbench, cx: &mut Cx) {
    let sel = wb.agent.selected.clone();
    let name = wb.agent.display_name(&sel);
    let caps = super::caps(wb, &sel);
    let notes: Vec<String> = wb.agent.entry(&sel).map(|e| e.quirks.notes.iter().map(|n| format!("- {n}")).collect()).unwrap_or_default();
    let mut text = String::new();
    text.push_str("About agents in Ferrum\n======================\n\n");
    text.push_str("What Ferrum does and does not control\n-------------------------------------\n\n");
    text.push_str(&PLAIN_STATEMENT.replace(". ", ".\n"));
    text.push_str(&format!("\n\n{name} in this chat\n{}\n\n", "-".repeat(name.chars().count() + 13)));
    text.push_str(&format!("{}\n{}\n\n", super::intro(wb, &sel), super::INTRO_FERRUM));
    text.push_str(&caps.summary.replace(". ", ".\n"));
    if !notes.is_empty() {
        text.push_str("\n\n");
        text.push_str(&notes.join("\n"));
    }
    text.push_str("\n\nThis folder's own agent configuration\n-------------------------------------\n\n");
    text.push_str("A folder can ship configuration for agents (CLAUDE.md, .claude/, .mcp.json, AGENTS.md, .codex/).\nBefore every start of an agent Ferrum checks it and, when there is any, shows what it found and asks.\nClaude Code through Ferrum starts without the folder's settings, MCP servers and hooks; the user setting\n`ferrum.agent.claude.projectSettings: true` loads them (and hooks).\nInstruction files may still be read by the agent.\n");
    // Terminal in chat: what it is, or one sentence while the feature is off; the old definitions'
    // statement only while they are read (a debug test run); the custom agents skipped for their name
    text.push_str(&format!("\n{}\n{}\n\n", super::termchat::ABOUT_TITLE, "-".repeat(super::termchat::ABOUT_TITLE.chars().count())));
    if crate::features::terminal_agents_on(wb) {
        text.push_str(super::termchat::ABOUT_TEXT);
        text.push('\n');
        if super::termchat::old_definitions_on(wb) {
            text.push_str("\nTerminal agents\n---------------\n\n");
            text.push_str(super::termchat::form::STATEMENT);
            text.push('\n');
        }
    } else {
        text.push_str(&format!("{} is turned off.\n", super::termchat::ABOUT_TITLE));
    }
    for line in &wb.agent.skipped_lines {
        text.push_str(&format!("\n{line}\n"));
    }
    text.push_str("\nSettings (user settings only; a folder cannot set them)\n-------------------------------------------------------\n\n");
    text.push_str("ferrum.agent.enabled            turn agents off\nferrum.agent.defaultAgent       the agent you chose (Chat: Choose Agent... changes it)\nferrum.agent.agents.<id>.mode   the mode an agent starts in\nferrum.agent.claude.projectSettings   load this folder's Claude Code settings, MCP servers and hooks\nferrum.agent.customAgents       your own ACP agents\n");
    let id = wb.docs.open_virtual("agent-about", "About Agents in Ferrum", "Read-only");
    let _ = wb.replace_text(id, &ferrum_text::Rope::from(text.as_str()), crate::docs::bus::EditOrigin::Virtual);
    wb.docs.mark_clean(id);
    wb.open_doc(cx, id, OpenOptions { preview: false, focus: true, ..Default::default() });
    wb.agent.learn_more_opened += 1;
    cx.request_redraw();
}

/// dump-state `/chat`: the chat as last painted (header, gauge, composer, queued messages,
/// cards) and the container's active view.
pub fn dump_chat(wb: &Workbench) -> Value {
    let mut v = wb.agent.view_state.get("forge").cloned().unwrap_or_else(|| json!({}));
    if let Some(o) = v.as_object_mut() {
        o.insert("view".into(), json!(if wb.aux.visible { wb.aux.active_id() } else { None }));
        // a terminal chat's agent (`term:<id>`), not the ACP agent behind it
        o.insert("agent".into(), json!(super::termchat::shown(wb).map_or_else(|| chat_agent(wb), |c| c.agent.clone())));
        o.insert("pendingStatus".into(), json!(pending_status(wb)));
        o.insert("pendingStatusSeen".into(), json!(wb.agent.send.seen.join(" | ")));
        o.insert("available".into(), json!(super::available_agents(wb)));
        o.insert("notAdded".into(), json!(super::added::not_added(wb)));
        o.insert("lastChoice".into(), json!(wb.agent.last_choice));
        o.insert("choosing".into(), json!(wb.agent.choice.as_ref().map(|c| format!("{c:?}"))));
        o.insert("placement".into(), crate::agent_mode::layout::placement(wb));
        o.insert("historyTab".into(), super::history_tab::dump(wb));
        o.insert("addTerminalAgent".into(), super::termchat::form::dump(wb));
    }
    v
}

pub fn dump_view(wb: &Workbench) -> Value {
    wb.agent.view_state.clone()
}

/// Removed / added lines of the first `max` hunks of `old` -> `new`.
pub fn diff_lines(old: &str, new: &str, max: usize) -> Vec<(String, char)> {
    let o: Vec<&str> = old.split('\n').collect();
    let n: Vec<&str> = new.split('\n').collect();
    let mut out = Vec::new();
    for h in ferrum_agent::diff::line_hunks(old, new).into_iter().take(max) {
        for l in o.get(h.old.clone()).unwrap_or(&[]) {
            out.push((format!("- {l}"), '-'));
        }
        for l in n.get(h.new.clone()).unwrap_or(&[]) {
            out.push((format!("+ {l}"), '+'));
        }
    }
    out
}

// ---------------------------------------------------------------- Ferrum command cards

/// Rows of a command card: a title row, per section a heading and its rows (a row with a
/// share has a bar under it), the note.
fn command_card_height(wb: &Workbench, c: &ferrum_agent::slash::Card) -> f32 {
    let m = wb.m;
    let mut h = m.px(30.0);
    for s in &c.sections {
        h += m.px(22.0);
        for r in &s.rows {
            h += if r.pct.is_some() { m.px(30.0) } else { m.px(20.0) };
        }
    }
    if !c.note.is_empty() {
        h += m.px(22.0);
    }
    h + m.px(10.0)
}

/// A Ferrum command's card (`/usage`, `/status`): every text in it was sanitised when the
/// card was read (`Card::from_json`); it is drawn as plain text.
fn paint_command_card(wb: &Workbench, scene: &mut Scene, cx: &mut Cx, r: Rect, c: &ferrum_agent::slash::Card) {
    let m = wb.m;
    let th = &wb.theme;
    let rr = Rect::new(r.x, r.y + m.px(2.0), r.w, r.h - m.px(6.0));
    scene.fill_rounded(rr, 4.0, th.input_bg);
    scene.border(rr, 1.0, 4.0, th.widget_border);
    let pad = m.px(12.0);
    let w = rr.w - 2.0 * pad;
    let x = rr.x + pad;
    let mut y = rr.y + m.px(6.0);
    let t = fit(cx, &c.title, m.ui + 1.0, th.text_strong, w);
    scene.draw_text_line(&t, Point::new(x, y), m.px(22.0));
    y += m.px(24.0);
    let label_w = (w * 0.45).min(m.px(220.0));
    for s in &c.sections {
        let l = fit(cx, &s.title, m.ui_small, th.desc_fg, w);
        scene.draw_text_line(&l, Point::new(x, y + m.px(2.0)), m.px(20.0));
        y += m.px(22.0);
        for row in &s.rows {
            let l = fit(cx, &row.label, m.ui_small + 1.0, th.desc_fg, label_w - m.px(8.0));
            scene.draw_text_line(&l, Point::new(x, y), m.px(20.0));
            let v = fit(cx, &row.value, m.ui_small + 1.0, th.fg, w - label_w);
            scene.draw_text_line(&v, Point::new(x + label_w, y), m.px(20.0));
            y += m.px(20.0);
            if let Some(p) = row.pct {
                let bar = Rect::new(x + label_w, y + m.px(2.0), w - label_w, m.px(4.0));
                scene.fill_rounded(bar, 2.0, th.widget_border);
                let col = if p >= 90 { th.error_icon } else if p >= 75 { th.warning_icon } else { th.link_fg };
                scene.fill_rounded(Rect::new(bar.x, bar.y, bar.w * f32::from(p) / 100.0, bar.h), 2.0, col);
                y += m.px(10.0);
            }
        }
    }
    if !c.note.is_empty() {
        let n = fit(cx, &c.note, m.ui_small, th.desc_fg, w);
        scene.draw_text_line(&n, Point::new(x, y + m.px(2.0)), m.px(20.0));
    }
}

/// One edit of a request card's typed field (`text`: typed or pasted; None: Backspace), and
/// the card's input guard armed again at `now` in the handler itself: a keystroke and a press
/// handled in one batch before any paint never count.
/// False: nothing changed (a paste that does not fit types nothing, never a cut that could
/// match).
fn type_into(typed: &mut String, shown_at: &mut Option<Duration>, text: Option<&str>, now: Duration) -> bool {
    match text {
        Some(t) if typed.chars().count() + t.chars().count() > crate::vault::cards::FIELD_CHARS => return false,
        Some(t) => typed.push_str(t),
        None => {
            typed.pop();
        }
    }
    if shown_at.is_some() {
        *shown_at = Some(now);
    }
    true
}

#[cfg(test)]
mod chip_label_tests {
    use super::option_chip_label;

    #[test]
    fn a_long_option_name_is_cut_before_the_value() {
        assert_eq!(option_chip_label("Effort", "High"), "Effort: High");
        let l = option_chip_label("A very long option name from an agent", "High");
        assert_eq!(l, "A very long\u{2026}: High");
        assert!(l.ends_with(": High"));
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    /// Every edit of the typed field arms the guard at once, in
    /// the handler (no paint between the keystroke and a press); a paste that does not fit
    /// types nothing and arms nothing.
    #[test]
    fn an_edit_of_the_typed_field_arms_the_guard_at_once() {
        let (mut typed, mut shown) = (String::new(), Some(Duration::from_secs(1)));
        assert!(super::type_into(&mut typed, &mut shown, Some("pro"), Duration::from_secs(9)));
        assert_eq!((typed.as_str(), shown), ("pro", Some(Duration::from_secs(9))));
        assert!(super::type_into(&mut typed, &mut shown, None, Duration::from_secs(12)));
        assert_eq!((typed.as_str(), shown), ("pr", Some(Duration::from_secs(12))));
        let long = "x".repeat(crate::vault::cards::FIELD_CHARS);
        assert!(!super::type_into(&mut typed, &mut shown, Some(&long), Duration::from_secs(20)));
        assert_eq!((typed.as_str(), shown), ("pr", Some(Duration::from_secs(12))));
        // a card never on screen has no guard to arm yet (its first paint starts it)
        let mut never = None;
        assert!(super::type_into(&mut typed, &mut never, Some("o"), Duration::from_secs(30)));
        assert_eq!(never, None);
    }

    /// The per-card maps keep only the cards still waiting.
    #[test]
    fn the_card_maps_keep_only_waiting_cards() {
        use super::{CardId, HashMap};
        use ferrum_agent::runtime::PromptId;
        let id = |p: u64| CardId { conn: 1, prompt: PromptId(p) };
        let mut layout: HashMap<CardId, (u64, [i32; 4])> = (1..=4).map(|p| (id(p), (p, [0; 4]))).collect();
        let mut frame: HashMap<CardId, u64> = (1..=4).map(|p| (id(p), p)).collect();
        // 2 answered, 4 gone: 1 and 3 still wait
        super::prune_card_maps(&mut layout, &mut frame, |k| k.prompt.0 == 1 || k.prompt.0 == 3);
        let mut l: Vec<u64> = layout.keys().map(|k| k.prompt.0).collect();
        let mut f: Vec<u64> = frame.keys().map(|k| k.prompt.0).collect();
        l.sort();
        f.sort();
        assert_eq!((l, f), (vec![1, 3], vec![1, 3]));
        assert_eq!(layout[&id(3)], (3, [0; 4]), "a waiting card's entry is kept as it was");
        super::prune_card_maps(&mut layout, &mut frame, |_| false);
        assert!(layout.is_empty() && frame.is_empty());
    }

    /// The folder is stripped only where a path starts, never inside another path.
    #[test]
    fn shorten_paths_is_a_prefix_strip() {
        let sep = std::path::MAIN_SEPARATOR;
        let root = format!("{sep}home{sep}u{sep}ws");
        let t = format!("Writes: {root}{sep}a.rs and {sep}tmp{sep}x{root}{sep}b.rs (`{root}{sep}c.rs`)");
        let s = super::shorten_paths(&t, &root);
        assert_eq!(s, format!("Writes: a.rs and {sep}tmp{sep}x{root}{sep}b.rs (`c.rs`)"));
    }
}

#[cfg(test)]
mod at_query_tests {
    use super::at_query;

    /// The `@query` span is judged again at accept time: text restored or inserted in front, a
    /// moved caret or a selection make it something else, and then nothing is deleted.
    #[test]
    fn the_at_span_is_checked_again_before_anything_is_deleted() {
        assert_eq!(at_query("@a.t", 0, 4, true), Some("a.t"));
        assert_eq!(at_query("hi @a.t", 3, 7, true), Some("a.t"));
        // restored text put in front (`take_back`): the `@` is not at `start` any more
        assert_eq!(at_query("old message\n@a.t", 0, 16, true), None);
        // the caret is before or at the `@`
        assert_eq!(at_query("hi @a.t", 3, 3, true), None);
        assert_eq!(at_query("hi @a.t", 3, 1, true), None);
        // a selection
        assert_eq!(at_query("@a.t", 0, 4, false), None);
        // the text was cleared (a send), or shortened below the span
        assert_eq!(at_query("", 3, 0, true), None);
        assert_eq!(at_query("hi", 3, 2, true), None);
        // a multi-byte char at `start` is not a boundary panic
        assert_eq!(at_query("h\u{e9}llo", 2, 4, true), None);
    }

    /// After the conversation's acts are clipped (some dropped), the hover index and the covers follow
    /// their buttons: the highlight is on the button a click would hit.
    #[test]
    fn indexes_follow_their_acts_when_some_are_dropped() {
        use super::remap_index;
        // acts 0..2 before, 2..7 from the conversation: kept = [true, false, true, false, true]
        let kept = [true, false, true, false, true];
        assert_eq!(remap_index(1, 2, &kept), Some(1), "before the clipped range: unchanged");
        assert_eq!(remap_index(2, 2, &kept), Some(2));
        assert_eq!(remap_index(3, 2, &kept), None, "a dropped act has no index");
        assert_eq!(remap_index(4, 2, &kept), Some(3), "one dropped before it");
        assert_eq!(remap_index(6, 2, &kept), Some(4), "two dropped before it");
        assert_eq!(remap_index(7, 2, &kept), Some(5), "after the range (a later act): shifted by what was dropped");
    }

    /// The mark cache: a mark is kept for one signature only, and not at all
    /// while the history index is not loaded (a removed agent's stored name is not known yet, so
    /// its id would be cached as its name).
    #[test]
    fn the_mark_cache_keeps_nothing_while_the_index_is_unloaded() {
        let build = |name: &str| std::sync::Arc::new(crate::mark::mark_for("evil", Some(name), None));
        let mut c = super::MarkCache::default();
        // index not loaded: built again every time, and no later call sees it
        assert_eq!(c.get((1, 0), false, "evil", || build("evil")).name, "evil");
        assert_eq!(c.get((1, 0), true, "evil", || build("Old Tool")).name, "Old Tool");
        // loaded: kept, built once
        assert_eq!(c.get((1, 0), true, "evil", || build("never built")).name, "Old Tool");
        // the signature or the index's version changed: built again
        assert_eq!(c.get((2, 0), true, "evil", || build("Renamed")).name, "Renamed");
        assert_eq!(c.get((2, 1), true, "evil", || build("Reloaded")).name, "Reloaded");
    }
}

/// Icon-only buttons name themselves (icon tooltips): the guard.
#[cfg(test)]
mod icon_tip_tests {
    /// Every action painted through `icon_act` (in this file and in `chat/`) has an arm in
    /// `act_tip`. A new icon button without a tooltip fails here (and in a debug build the
    /// `icon_act` call itself asserts when it is painted).
    #[test]
    fn every_icon_act_has_a_tooltip() {
        let chat = include_str!("chat.rs");
        let tip = {
            let from = chat.find("fn act_tip(").expect("act_tip");
            let body = &chat[from..];
            &body[..body.find("\n    }\n").expect("end of act_tip")]
        };
        let mut seen = Vec::new();
        for (file, src) in [("chat.rs", chat), ("chat/select.rs", include_str!("chat/select.rs")), ("chat/centre.rs", include_str!("chat/centre.rs")), ("chat/subagent.rs", include_str!("chat/subagent.rs"))] {
            let src = src.split("#[cfg(test)]").next().unwrap();
            for line in src.lines().filter(|l| l.contains("icon_act(")) {
                let rest = &line[line.find("icon_act(").unwrap()..];
                // the act is the first `Act::Name` of the call
                let Some(i) = rest.find("Act::") else { continue };
                let name: String = rest[i + 5..].chars().take_while(|c| c.is_alphanumeric()).collect();
                assert!(tip.contains(&format!("Act::{name}")), "{file}: the icon button Act::{name} has no arm in act_tip: {}", line.trim());
                seen.push(name);
            }
        }
        // the scan found the buttons it should (a renamed helper would make it vacuous)
        for n in ["Follow", "NewChat", "More", "Attach", "Queue", "GaugeClose", "CatchupDismiss", "Copy"] {
            assert!(seen.iter().any(|s| s == n), "the scan did not see {n}: {seen:?}");
        }
    }
}

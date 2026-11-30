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

use super::{CardId, Extra, VIEW_ID};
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
    /// The title row's close button: hide the Secondary Side Bar.
    Hide,
    /// "Start Fresh with Handoff" (title action).
    Handoff,
    /// A handed-off chat's banner: open its document.
    OpenHandoff(PathBuf),
    History,
    Follow,
    Review,
    ReviewTab,
    Input,
    Send,
    Stop,
    Pause,
    Step,
    Resume,
    PickAgent,
    PickMode,
    PickModel,
    Attach,
    RemoveAttachment(usize),
    ToggleTool(String),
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
    /// A question card: option `.2` of question `.1` (a radio button / checkbox), the
    /// "Other" choice of question `.1`, and Submit.
    QOption(CardId, usize, usize),
    QOther(CardId, usize),
    QSubmit(CardId),
    Copy(String),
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

/// Thread CPU one chat frame may spend laying out new text (more follows in the next chat
/// frames; the chat shows what is laid out so far).
const CHAT_LAYOUT_BUDGET_NS: u64 = 4_000_000;

/// An activity row: text, status, provenance, location, flag, color.
type ActRow = (String, Option<Status>, &'static str, Option<(PathBuf, u32)>, Option<String>, Color);

pub struct ChatView {
    /// The context meter as painted: (used, window, %).
    meter: Option<(u64, u64, u64)>,
    input: TextArea,
    /// `/` suggestions (slash commands and skills).
    slash: super::customize::slash::Slash,
    scroll: f32,
    stick_bottom: bool,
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
    pressed: Option<(usize, Duration)>,
    expanded_tools: HashSet<String>,
    expanded_thoughts: HashSet<usize>,
    activity_open: bool,
    activity_scroll: f32,
    cache: HashMap<(String, usize), MdLayout>,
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
    /// What each card looked like when last painted (content signature, place on screen):
    /// any change re-arms its input guard.
    card_layout: HashMap<CardId, (u64, [i32; 4])>,
    catchup_open: bool,
    last_width: f32,
    session_seen: Option<String>,
    /// Card option labels as shown (dump-state).
    shown_cards: Vec<Value>,
    /// Agent-supplied paths checked for links (policy + regular file), per session.
    link_ok: HashMap<PathBuf, bool>,
    /// The welcome is shown instead of the chat (no input box): what it showed last, so
    /// the row Enter starts with is focused when the page or the detection state changes.
    welcome_showing: bool,
    welcome_key: Option<String>,
}

impl ChatView {
    pub fn new() -> ChatView {
        let mut input = TextArea::new();
        input.max_lines = 10;
        ChatView {
            meter: None,
            input,
            scroll: 0.0,
            stick_bottom: true,
            content_h: 0.0,
            transcript_rect: Rect::ZERO,
            acts: Vec::new(),
            hover: None,
            focus: None,
            focus_slot: 0,
            focused: false,
            pressed: None,
            expanded_tools: HashSet::new(),
            expanded_thoughts: HashSet::new(),
            activity_open: true,
            activity_scroll: 0.0,
            cache: HashMap::new(),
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
            attachments: Vec::new(),
            card_moved: None,
            drop_hover: false,
            card_layout: HashMap::new(),
            catchup_open: false,
            last_width: 0.0,
            session_seen: None,
            shown_cards: Vec::new(),
            link_ok: HashMap::new(),
            welcome_showing: false,
            welcome_key: None,
        }
    }
}

impl ChatView {
    /// Put `t` into the input (Inline Chat: Open in Chat).
    pub fn set_input(&mut self, t: &str) {
        self.input.set_text(t);
        self.focus = None;
    }

    /// A message that could not be sent comes back into the input box (before anything
    /// typed since), with its attachments.
    fn take_back(&mut self, wb: &mut Workbench) {
        let Some((text, attachments)) = wb.agent.send.restore.take() else { return };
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

fn status_glyph(scene: &mut Scene, r: Rect, s: Status, th: &crate::theme::UiTheme) {
    let (cx, cy, z) = (r.x + r.w * 0.5, r.y + r.h * 0.5, r.w.min(r.h));
    let p = |x: f32, y: f32| Point::new(cx + x * z, cy + y * z);
    let lw = (z / 10.0).max(1.2);
    match s {
        Status::Done => {
            let c = th.get("testing.iconPassed", Color::rgb(0x73c991));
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
            // A static "in progress" ring (no animation: no timer while waiting).
            let c = th.progress;
            let rr = 0.28 * z;
            scene.border(Rect::new(cx - rr, cy - rr, rr * 2.0, rr * 2.0), lw, rr, c.fade(0.35));
            scene.line(p(0.0, -0.28), p(0.2, -0.2), lw, c);
            scene.line(p(0.2, -0.2), p(0.28, 0.0), lw, c);
        }
    }
}

fn kind_glyph(scene: &mut Scene, r: Rect, k: Option<&ToolKind>, c: Color) {
    let (cx, cy, z) = (r.x + r.w * 0.5, r.y + r.h * 0.5, r.w.min(r.h));
    let p = |x: f32, y: f32| Point::new(cx + x * z, cy + y * z);
    let lw = (z / 11.0).max(1.0);
    match k {
        Some(ToolKind::Read) => super::follow::draw_eye(scene, r, c),
        Some(ToolKind::Edit) | Some(ToolKind::Move) => super::follow::draw_pencil(scene, r, c),
        Some(ToolKind::Search) => {
            let rr = 0.2 * z;
            scene.border(Rect::new(cx - rr - 0.05 * z, cy - rr - 0.05 * z, rr * 2.0, rr * 2.0), lw, rr, c);
            scene.line(p(0.12, 0.12), p(0.34, 0.34), lw * 1.3, c);
        }
        Some(ToolKind::Execute) => {
            scene.line(p(-0.32, -0.2), p(-0.1, 0.0), lw, c);
            scene.line(p(-0.1, 0.0), p(-0.32, 0.2), lw, c);
            scene.line(p(0.0, 0.24), p(0.32, 0.24), lw, c);
        }
        Some(ToolKind::Delete) => {
            scene.border(Rect::new(cx - 0.22 * z, cy - 0.18 * z, 0.44 * z, 0.5 * z), lw, 1.0, c);
            scene.line(p(-0.32, -0.24), p(0.32, -0.24), lw, c);
        }
        Some(ToolKind::Fetch) => {
            let rr = 0.3 * z;
            scene.border(Rect::new(cx - rr, cy - rr, rr * 2.0, rr * 2.0), lw, rr, c);
            scene.line(p(-0.3, 0.0), p(0.3, 0.0), lw, c);
        }
        _ => {
            let rr = 0.1 * z;
            scene.fill_rounded(Rect::new(cx - rr, cy - rr, rr * 2.0, rr * 2.0), rr, c);
        }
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

/// One activity row's text.
pub fn entry_text(wb: &Workbench, e: &Entry) -> Option<String> {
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
pub const PLAIN_STATEMENT: &str = "With Claude Code and Codex, Ferrum starts the agent you installed with your own login, in this folder, and relays its questions to you. The agent reads files, writes files and runs commands itself, with your user's permissions, anywhere your account can reach; Ferrum cannot confine it to this folder (Codex's own sandbox does limit it in its Read-only, Ask and Auto-edit modes). A permission card is the agent asking: allowing lets it act, denying relies on the agent honouring the answer. A project can ship its own agent configuration (CLAUDE.md, .claude/, .mcp.json, AGENTS.md, .codex/): Ferrum shows what it found before every start of the agent. Claude Code through Ferrum's bridge starts without the project's settings, MCP servers and hooks (where the installed claude supports those switches); its instruction files may still be read, and Codex still reads AGENTS.md and, once it trusts the project, parts of .codex/config.toml: open agents only in repositories whose configuration you have read. Ferrum observes the files the agent changes in this folder and lets you review and revert them in the editor; it cannot see changes outside the folder, cannot undo commands, and reverting changes the editor buffers until you save. Ferrum stores no key. What you type and attach, plus whatever the agent reads, goes to the agent's provider.";

/// Displayed permission options: (label, choice, needs a deliberate action), in the
/// prompt's order, which option KINDS decide (Deny first; never the agent's order or
/// labels). "Always Allow" is never offered for a dangerous action.
pub fn card_options(p: &ferrum_agent::runtime::PermissionPrompt, agent: &str) -> Vec<(String, Choice, bool)> {
    let mut out = Vec::new();
    for o in &p.options {
        let label = match &o.choice {
            Choice::Deny => "Deny".to_string(),
            Choice::AllowOnce => "Allow Once".to_string(),
            Choice::AllowSession => "Allow for This Chat Session (this exact target)".to_string(),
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
        self.focused && self.focus.is_some() && self.acts.get(i).map(|a| &a.1) == self.focus.as_ref()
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

    #[allow(clippy::too_many_arguments)]
    fn button(&mut self, scene: &mut Scene, cx: &mut Cx, wb: &Workbench, r: Rect, label: &str, act: Act, primary: bool, enabled: bool) {
        let th = &wb.theme;
        let m = wb.m;
        let i = self.push(r, act);
        let hot = self.is_hot(i) && enabled;
        let (bg, fg) = if primary { (if hot { th.button_hover_bg } else { th.button_bg }, th.button_fg) } else { (if hot { th.list_hover_bg.lerp(th.fg, 0.1) } else { th.button_secondary_bg }, th.button_secondary_fg) };
        scene.fill_rounded(r, 2.0, if enabled { bg } else { bg.fade(0.45) });
        if self.is_focus(i) {
            scene.border(r.inset(-1.0), 1.0, 3.0, th.focus_border);
        }
        let l = shape(cx, label, m.ui, if enabled { fg } else { fg.fade(0.5) });
        scene.draw_text_line(&l, Point::new(r.x + (r.w - l.width()) * 0.5, r.y), r.h);
    }

    fn icon_act(&mut self, scene: &mut Scene, wb: &Workbench, r: Rect, act: Act, active: bool, draw: impl FnOnce(&mut Scene, Rect, Color)) {
        let i = self.push(r, act);
        let th = &wb.theme;
        if self.is_hot(i) || active {
            scene.fill_rounded(r, 3.0, th.list_hover_bg.lerp(th.fg, if active { 0.16 } else { 0.08 }));
        }
        if self.is_focus(i) {
            scene.border(r, 1.0, 3.0, th.focus_border);
        }
        draw(scene, r.inset(r.w * 0.22), if active { th.fg } else { th.icon_fg });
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
    fn paint_md(scene: &mut Scene, wb: &Workbench, parts: &MdLayout, x: f32, mut y: f32, w: f32, gap: f32, pad: f32, clip: Rect) {
        let th = &wb.theme;
        for (l, code) in parts.blocks() {
            if *code {
                let r = Rect::new(x, y, w, l.height + pad * 2.0);
                if r.bottom() >= clip.y && r.y <= clip.bottom() {
                    scene.fill_rounded(r, 3.0, th.get("textCodeBlock.background", th.editor_bg.lerp(th.fg, 0.04)));
                    scene.border(r, 1.0, 3.0, th.widget_border.fade(0.6));
                    markdown::paint(scene, l, Point::new(x + pad, y + pad), 0.0, clip.intersect(&r));
                }
                y += l.height + pad * 2.0 + gap;
            } else {
                if y + l.height >= clip.y && y <= clip.bottom() {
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
        self.input.set_focused(focused && self.focus.is_none());
    }

    fn context_keys(&self, focused: bool, keys: &mut ContextKeys) {
        keys.set("chatFocus", focused);
        keys.set("chatInputFocus", focused && self.focus.is_none());
        keys.set("inChat", focused);
    }

    fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, focused: bool) {
        self.focused = focused;
        // on screen: what waited for the user while it was hidden is seen now
        super::clear_attention(wb);
        wb.agent.chat_paints += 1;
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
        self.input.set_focused(focused && self.focus.is_none());
        let th = wb.theme.clone();
        let m = wb.m;
        let pad = m.px(12.0);
        let now = wb.clock.now();
        self.acts.clear();
        let w = rect.w;
        if (w - self.last_width).abs() > 0.5 {
            self.cache.clear();
            self.last_width = w;
        }
        super::ensure_detect(wb, false);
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

        // ---- title row
        let title = Rect::new(rect.x, rect.y - m.px(35.0), rect.w, m.px(35.0));
        let (_, review_tab) = super::review::paint_container_tabs(wb, scene, cx, title, false);
        self.push(review_tab, Act::ReviewTab);
        let b = m.px(22.0);
        let mut x = title.right() - m.px(8.0) - b;
        let follow_on = wb.agent.follow.mode != super::follow::Mode::Off;
        let y0 = title.y + (title.h - b) * 0.5;
        // VS Code's "Hide Secondary Side Bar" (x) at the right end of the title row (its
        // action comes last in the keyboard order, after the other title actions)
        let hide_r = Rect::new(x, y0, b, b);
        x -= b + m.px(2.0);
        self.icon_act(scene, wb, Rect::new(x, y0, b, b), Act::Review, false, |s, r, c| view_kit::draw_glyph(s, view_kit::Glyph::Check, r, c));
        x -= b + m.px(2.0);
        self.icon_act(scene, wb, Rect::new(x, y0, b, b), Act::Follow, follow_on, super::follow::draw_eye);
        x -= b + m.px(2.0);
        self.icon_act(scene, wb, Rect::new(x, y0, b, b), Act::History, false, |s, r, c| icons::draw(s, Icon::History, r, c));
        x -= b + m.px(2.0);
        self.icon_act(scene, wb, Rect::new(x, y0, b, b), Act::NewChat, false, |s, r, c| view_kit::draw_glyph(s, view_kit::Glyph::Plus, r, c));
        // "Start Fresh with Handoff": a page with an arrow out of it
        let has_session = wb.agent.current().is_some();
        if has_session {
            x -= b + m.px(2.0);
            self.icon_act(scene, wb, Rect::new(x, y0, b, b), Act::Handoff, wb.agent.handoff.job.is_some(), |s, r, c| {
                let (l, t, w, h) = (r.x + r.w * 0.22, r.y + r.h * 0.2, r.w * 0.4, r.h * 0.6);
                s.line(Point::new(l, t), Point::new(l + w, t), 1.2, c);
                s.line(Point::new(l, t), Point::new(l, t + h), 1.2, c);
                s.line(Point::new(l, t + h), Point::new(l + w, t + h), 1.2, c);
                let (ax, ay) = (l + w * 0.45, t + h * 0.5);
                s.line(Point::new(ax, ay), Point::new(r.x + r.w * 0.82, ay), 1.2, c);
                s.line(Point::new(r.x + r.w * 0.68, ay - h * 0.18), Point::new(r.x + r.w * 0.82, ay), 1.2, c);
                s.line(Point::new(r.x + r.w * 0.68, ay + h * 0.18), Point::new(r.x + r.w * 0.82, ay), 1.2, c);
            });
        }
        self.icon_act(scene, wb, hide_r, Act::Hide, false, |s, r, c| icons::draw(s, Icon::Close, r, c));
        // the context meter: used / window as the agent last reported it (no polling)
        if let Some((used, size)) = wb.agent.current().and_then(|(_, rt, s)| rt.session(s)).and_then(|s| s.usage).filter(|u| u.1 > 0) {
            let pct = used * 100 / size;
            let k = |n: u64| if n >= 10_000 { format!("{}k", n / 1000) } else { n.to_string() };
            let label = format!("{pct}% \u{00b7} {}/{}", k(used), k(size));
            let warn = wb.agent.settings.handoff_auto.is_some_and(|t| pct >= t) || pct >= 90;
            let col = if warn { th.warning_icon } else { th.desc_fg };
            let right = x - m.px(6.0);
            let left = review_tab.right() + m.px(8.0);
            let mut bar_w = m.px(36.0);
            let mut l = shape(cx, &label, m.ui_small, col);
            // a narrow view: the percentage alone (the full numbers are in the toolbar line)
            if right - left <= l.width() + bar_w + m.px(6.0) {
                l = shape(cx, &format!("{pct}%"), m.ui_small, col);
                bar_w = m.px(24.0);
            }
            if right - left > l.width() + bar_w + m.px(6.0) {
                let lx = right - l.width();
                scene.draw_text_line(&l, Point::new(lx, title.y), title.h);
                let br = Rect::new(lx - bar_w - m.px(6.0), title.y + title.h * 0.5 - m.px(2.0), bar_w, m.px(4.0));
                scene.fill_rounded(br, 2.0, th.desc_fg.fade(0.25));
                scene.fill_rounded(Rect::new(br.x, br.y, br.w * (pct.min(100) as f32 / 100.0), br.h), 2.0, if warn { th.warning_icon } else { th.focus_border });
            }
            self.meter = Some((used, size, pct));
        } else {
            self.meter = None;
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

        // ---- bottom: input
        let sel = wb.agent.selected.clone();
        let pending = wb.agent.send.pending_for(&sel).is_some();
        let running = wb.agent.current().is_some_and(|(_, rt, s)| rt.running_turn().is_some_and(|t| t.session == s));
        let lh = (m.ui * 1.45).round();
        // attachment chips, wrapped onto rows: (x offset, row, width)
        let chip_h = if self.attachments.iter().any(|a| a.image.is_some()) { m.px(40.0) } else { m.px(20.0) };
        let chips_w = (rect.w - pad * 1.33 - m.px(12.0)).max(m.px(60.0));
        let mut chip_pos: Vec<(f32, f32, f32)> = Vec::new();
        {
            let (mut x, mut row) = (0.0f32, 0.0f32);
            for a in &self.attachments {
                let label = if a.outside { format!("{} \u{2014} outside the folder", a.label) } else { a.label.clone() };
                let thumb_w = if a.image.is_some() { chip_h - m.px(4.0) + m.px(4.0) } else { 0.0 };
                let w = (shape(cx, &label, m.ui_small, th.fg).width() + m.px(26.0) + thumb_w).min(chips_w).max(m.px(40.0));
                if x > 0.0 && x + w > chips_w {
                    x = 0.0;
                    row += 1.0;
                }
                chip_pos.push((x, row, w));
                x += w + m.px(4.0);
            }
        }
        let rows = chip_pos.last().map(|c| c.1 + 1.0).unwrap_or(0.0);
        let att_h = if self.attachments.is_empty() { 0.0 } else { rows * (chip_h + m.px(4.0)) + m.px(2.0) };
        let ta_h = self.input.height(lh, 0.0) + m.px(10.0);
        let tool_h = m.px(28.0);
        let box_h = att_h + ta_h + tool_h + m.px(4.0);
        let input_box = Rect::new(rect.x + pad * 0.66, rect.bottom() - box_h - pad * 0.66, rect.w - pad * 1.33, box_h);
        scene.fill_rounded(input_box, 4.0, th.input_bg);
        scene.border(input_box, 1.0, 4.0, if focused && self.focus.is_none() { th.focus_border } else { th.input_border });
        let mut iy = input_box.y + m.px(4.0);
        if !self.attachments.is_empty() {
            for (i, a) in self.attachments.clone().iter().enumerate() {
                let (ox, row, w) = chip_pos[i];
                let label = if a.outside { format!("{} \u{2014} outside the folder", a.label) } else { a.label.clone() };
                let l = shape(cx, &label, m.ui_small, if a.outside { th.warning_icon } else { th.fg });
                // an image: its thumbnail (PNG) or a placeholder square, then the name
                let thumb_w = if a.image.is_some() { chip_h - m.px(4.0) } else { 0.0 };
                let r = Rect::new(input_box.x + m.px(6.0) + ox, iy + row * (chip_h + m.px(4.0)), w, chip_h);
                let k = self.push(r, Act::RemoveAttachment(i));
                scene.fill_rounded(r, 3.0, th.badge_bg.fade(if self.is_hot(k) { 0.5 } else { 0.3 }));
                let mut tx = r.x + m.px(6.0);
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
                    tx = tr.right() + m.px(4.0);
                }
                scene.push_clip(Rect::new(tx, r.y, r.right() - m.px(18.0) - tx, r.h));
                scene.draw_text_line(&l, Point::new(tx, r.y), r.h);
                scene.pop_clip();
                icons::draw(scene, Icon::Close, Rect::new(r.right() - m.px(16.0), r.y + (r.h - m.px(12.0)) * 0.5, m.px(12.0), m.px(12.0)), th.icon_fg);
            }
            iy += att_h;
        }
        let ta = Rect::new(input_box.x + m.px(2.0), iy, input_box.w - m.px(4.0), ta_h - m.px(4.0));
        self.push(ta, Act::Input);
        let name = wb.agent.display_name(&sel);
        self.input.placeholder = if running || pending { format!("Queue a message for {name} (Enter) \u{00b7} Send now: Ctrl+Enter") } else { format!("Ask {name} (@ attaches a file)") };
        let mut style = view_kit::input_style(&th, &m);
        style.background = Color::TRANSPARENT;
        style.border = Color::TRANSPARENT;
        style.focus_border = Color::TRANSPARENT;
        self.input.style = style;
        self.input.paint(scene, cx, ta, lh);
        if self.focus.is_none() {
            let txt = self.input.text().to_string();
            self.slash.paint(wb, scene, cx, input_box, &txt);
        } else {
            self.slash.shown.clear();
            self.slash.hits.clear();
        }
        // toolbar: agent / mode / model pickers, usage, attach, send/stop
        let ty = input_box.bottom() - tool_h;
        let mut tx = input_box.x + m.px(4.0);
        let picker = |s: &mut Self, scene: &mut Scene, cx: &mut Cx, tx: &mut f32, label: String, act: Act| {
            let l = fit(cx, &format!("{label} \u{25be}"), m.ui_small, th.desc_fg, m.px(130.0));
            let r = Rect::new(*tx, ty + m.px(4.0), l.width() + m.px(10.0), tool_h - m.px(8.0));
            let i = s.push(r, act);
            if s.is_hot(i) {
                scene.fill_rounded(r, 3.0, th.list_hover_bg.lerp(th.fg, 0.08));
            }
            if s.is_focus(i) {
                scene.border(r, 1.0, 3.0, th.focus_border);
            }
            scene.draw_text_line(&l, Point::new(r.x + m.px(5.0), r.y), r.h);
            *tx = r.right() + m.px(2.0);
        };
        picker(self, scene, cx, &mut tx, name.clone(), Act::PickAgent);
        struct Bar {
            mode: Option<String>,
            mode_names: Vec<(String, String)>,
            model: Option<ferrum_agent::protocol::ConfigOption>,
            usage: Option<(u64, u64)>,
        }
        let sess = wb.agent.current().and_then(|(_, rt, s)| rt.session(s)).map(|s| Bar {
            mode: s.mode.clone(),
            mode_names: s.mode_names.clone(),
            model: s.config_options.iter().find(|o| o.id == "model" || o.category.as_deref() == Some("model")).cloned(),
            usage: s.usage,
        });
        if let Some(s) = &sess {
            if let Some(mode) = &s.mode {
                let mname = ferrum_agent::policy::reveal(&s.mode_names.iter().find(|(i, _)| i == mode).map(|(_, n)| n.clone()).unwrap_or_else(|| mode.clone()));
                picker(self, scene, cx, &mut tx, mname, Act::PickMode);
            }
            if let Some(o) = &s.model {
                let cur = o.current.clone().unwrap_or_default();
                let n = ferrum_agent::policy::reveal(&o.values.iter().find(|v| v.0 == cur).map(|v| v.1.clone()).unwrap_or(cur));
                picker(self, scene, cx, &mut tx, n, Act::PickModel);
            }
        }
        let sb = m.px(24.0);
        let send = Rect::new(input_box.right() - sb - m.px(4.0), ty + (tool_h - sb) * 0.5, sb, sb);
        if running || pending {
            self.icon_act(scene, wb, send, Act::Stop, false, |s, r, c| s.fill_rect(r.inset(r.w * 0.15), c));
        } else {
            self.icon_act(scene, wb, send, Act::Send, false, |s, r, c| {
                let (cx2, cy2) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
                s.line(Point::new(r.x, r.y), Point::new(r.right(), cy2), 1.5, c);
                s.line(Point::new(r.x, r.bottom()), Point::new(r.right(), cy2), 1.5, c);
                s.line(Point::new(r.x, r.y), Point::new(cx2 - r.w * 0.2, cy2), 1.5, c);
                s.line(Point::new(r.x, r.bottom()), Point::new(cx2 - r.w * 0.2, cy2), 1.5, c);
            });
        }
        let at = Rect::new(send.x - sb - m.px(2.0), send.y, sb, sb);
        self.icon_act(scene, wb, at, Act::Attach, false, |s, r, c| view_kit::draw_glyph(s, view_kit::Glyph::OpenFile, r, c));
        if let Some((used, size)) = sess.as_ref().and_then(|s| s.usage)
            && size > 0
        {
            let l = shape(cx, &format!("{}% context", used * 100 / size), m.ui_small, th.desc_fg);
            if at.x - l.width() - m.px(6.0) > tx {
                scene.draw_text_line(&l, Point::new(at.x - l.width() - m.px(6.0), ty), tool_h);
            }
        }
        let mut bottom = input_box.y - m.px(6.0);

        // ---- a handed-off chat: read-only, with its document
        if let Some(h) = wb.agent.current().and_then(|(c, _, s)| super::handoff::handed_off(wb, &c.id, s)) {
            let h_ = m.px(24.0);
            let row = Rect::new(rect.x + pad * 0.66, bottom - h_, rect.w - pad * 1.33, h_);
            let k = self.push(row, Act::OpenHandoff(h.doc.clone()));
            scene.fill_rounded(row, 3.0, th.badge_bg.fade(if self.is_hot(k) { 0.45 } else { 0.25 }));
            let l = shape(cx, &format!("Handed off at {} \u{2014} open the handoff document (this chat is read-only)", h.at), m.ui_small, th.fg);
            scene.push_clip(row);
            scene.draw_text_line(&l, Point::new(row.x + m.px(8.0), row.y), row.h);
            scene.pop_clip();
            bottom = row.y - m.px(4.0);
        }

        // ---- run control (while a turn runs)
        if running {
            let caps = super::caps(wb, &sel);
            let h = m.px(24.0);
            let row = Rect::new(rect.x + pad * 0.66, bottom - h, rect.w - pad * 1.33, h);
            let mut bx = row.x;
            let paused = wb.agent.rt(&sel).is_some_and(|rt| rt.run_state() != ferrum_agent::runtime::RunState::Running);
            let bw = |cx: &mut Cx, t: &str| shape(cx, t, m.ui, th.fg).width() + m.px(16.0);
            let w1 = bw(cx, "Stop");
            self.button(scene, cx, wb, Rect::new(bx, row.y, w1, h), "Stop", Act::Stop, false, true);
            bx += w1 + m.px(4.0);
            if caps.gated {
                if paused {
                    let w2 = bw(cx, "Resume");
                    self.button(scene, cx, wb, Rect::new(bx, row.y, w2, h), "Resume", Act::Resume, false, true);
                    bx += w2 + m.px(4.0);
                    let w3 = bw(cx, "Step");
                    self.button(scene, cx, wb, Rect::new(bx, row.y, w3, h), "Step", Act::Step, false, true);
                } else {
                    let w2 = bw(cx, "Pause");
                    self.button(scene, cx, wb, Rect::new(bx, row.y, w2, h), "Pause", Act::Pause, false, true);
                }
            } else {
                let l = fit(cx, &format!("{name} does not ask before each action in this mode: only Stop can interrupt it"), m.ui_small, th.desc_fg, row.right() - bx - m.px(4.0));
                scene.draw_text_line(&l, Point::new(bx + m.px(4.0), row.y), h);
            }
            bottom = row.y - m.px(4.0);
        }

        // ---- Peek
        if wb.agent.follow.mode == super::follow::Mode::Peek
            && let Some(p) = wb.agent.follow.peek.clone()
        {
            let code = (m.editor_font - 1.0).max(8.0);
            let clh = (code * 1.45).round();
            let rows = p.lines.len().max(1) as f32;
            let h = m.px(22.0) + rows * clh + m.px(8.0);
            let r = Rect::new(rect.x + pad * 0.66, bottom - h, rect.w - pad * 1.33, h);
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
        wb.agent.last_key_ms = wb.agent.last_key_ms.max(self.key_seen_ms);
        if self.skipped_for_key {
            // the key won this frame: the chat frame follows once typing pauses
            super::arm_chat_frame(wb, cx, super::TYPING_QUIET_MS);
        } else if self.layout_now && wb.agent.chat_behind > 0 {
            // the frame's budget ran out: the rest in the next chat frame
            super::arm_chat_frame(wb, cx, super::REPAINT_MS);
        }
        scene.pop_clip();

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
        match ev {
            Event::MouseMove { pos, .. } => {
                let h = self.acts.iter().rposition(|(r, _)| r.contains(*pos));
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
                if let Some(k) = self.slash.hits.iter().find(|(r, _)| r.contains(*pos)).map(|(_, k)| *k) {
                    self.slash.selected = k;
                    if let Some(t) = self.slash.accept() {
                        self.input.set_text(&t);
                    }
                    self.slash.shown.clear();
                    self.slash.hits.clear();
                    self.input.set_focused(true);
                    cx.request_redraw();
                    return true;
                }
                let hit = self.acts.iter().rposition(|(r, _)| r.contains(*pos));
                match hit {
                    Some(i) if self.acts[i].1 == Act::Input => {
                        self.focus = None;
                        self.input.set_focused(true);
                        self.input.event(ev, cx);
                    }
                    Some(i) => {
                        self.pressed = Some((i, now));
                        self.focus_at(Some(i));
                        self.input.set_focused(false);
                    }
                    None => {}
                }
                cx.request_redraw();
                true
            }
            Event::MouseUp { button: MouseButton::Left, pos, .. } => {
                if let Some((i, at)) = self.pressed.take()
                    && self.acts.get(i).is_some_and(|(r, _)| r.contains(*pos))
                {
                    let act = self.acts[i].1.clone();
                    if let Act::Card(pid, _) | Act::CardMode(pid, _) = &act
                        && !card_press_ok(wb, *pid, at)
                    {
                        return true;
                    }
                    if let Act::QOption(pid, ..) | Act::QOther(pid, _) | Act::QSubmit(pid) = &act
                        && !ask::guard_ok(wb, *pid, at)
                    {
                        return true;
                    }
                    self.activate(wb, cx, act, true);
                }
                true
            }
            Event::Scroll { delta, pos, .. } => {
                if self.transcript_rect.contains(*pos) {
                    let max = (self.content_h - self.transcript_rect.h).max(0.0);
                    self.scroll = (self.scroll + delta.y).clamp(0.0, max);
                    self.stick_bottom = self.scroll >= max - 1.0;
                    cx.request_redraw();
                }
                true
            }
            Event::KeyDown { key, mods, text, .. } => {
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
                                    && !card_key_ok(wb, *pid, choice, self.card_moved.as_ref() == Some(&act), now)
                                {
                                    return true;
                                }
                                if let Act::CardMode(pid, _) = &act
                                    && !card_key_ok(wb, *pid, &Choice::AllowOnce, self.card_moved.as_ref() == Some(&act), now)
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
                        cx.request_redraw();
                        true
                    }
                    Key::Enter if mods.shift => {
                        let r = self.input.event(&Event::TextInput("\n".into()), cx);
                        let _ = r;
                        true
                    }
                    Key::Up if !self.input.text()[..self.input.cursor()].contains('\n') && !self.history.is_empty() => {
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
                    Key::Down if self.hist_pos.is_some() && !self.input.text()[self.input.cursor()..].contains('\n') => {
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
                        self.input.event(ev, cx);
                        true
                    }
                }
            }
            Event::TextInput(t) => {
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
                self.input.set_focused(true);
                let before = self.input.text()[..self.input.cursor()].to_string();
                self.input.event(ev, cx);
                // the folder snapshot the next message needs walks now if it must walk
                super::guard::warm(wb);
                if t == "/" && before.is_empty() && wb.agent.custom.inv.is_none() {
                    // the command and skill files join the agent's own list
                    super::customize::rescan(wb);
                }
                if t == "@" && (before.is_empty() || before.ends_with(char::is_whitespace)) {
                    // `@` opens the file picker; the chosen file becomes an attachment.
                    let mut s = self.input.text().to_string();
                    let c = self.input.cursor();
                    if c > 0 && s.get(c - 1..c) == Some("@") {
                        s.replace_range(c - 1..c, "");
                        self.input.set_text(&s);
                    }
                    wb.agent.open_attach = true;
                }
                true
            }
            _ => false,
        }
    }

    fn on_wake(&mut self, wb: &mut Workbench, cx: &mut Cx) -> bool {
        if std::mem::take(&mut wb.agent.open_attach) {
            attach_file(wb, cx);
        }
        false
    }

    fn tooltip_at(&mut self, wb: &Workbench, pos: Point) -> Option<crate::tooltip::Target> {
        let (r, a) = self.acts.iter().find(|(r, _)| r.contains(pos))?;
        let t = match a {
            Act::Hide => wb.tip_with_key("Hide Secondary Side Bar", "workbench.action.toggleAuxiliaryBar"),
            Act::NewChat => wb.tip_with_key("New Chat", "workbench.action.chat.newChat"),
            Act::History => wb.tip_with_key("Show Chats...", "workbench.action.chat.history"),
            Act::Handoff => "Start Fresh with Handoff".to_string(),
            Act::Follow => "Follow the Agent".to_string(),
            Act::Review => "Review Changes".to_string(),
            _ => return None,
        };
        Some(crate::tooltip::Target::new(*r, t, crate::tooltip::Place::Below))
    }

    fn dump_state(&self) -> Value {
        json!({ "input": self.input.text(), "focus": self.focus.as_ref().map(Act::label), "slash": self.slash.dump() })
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

/// A click on a card option counts only when its press came after the guard.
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

    fn activate(&mut self, wb: &mut Workbench, cx: &mut Cx, act: Act, clicked: bool) {
        match act {
            Act::NewChat => super::new_chat(wb, cx),
            Act::Hide => super::hide_chat(wb, cx),
            Act::Handoff => {
                wb.run_command(cx, "workbench.action.chat.handoff", &serde_json::json!({}));
            }
            Act::OpenHandoff(p) => {
                wb.open_file(cx, &p, OpenOptions::default());
            }
            Act::History => show_history(wb, cx),
            Act::Follow => super::follow::toggle(wb, cx),
            Act::Review | Act::ReviewTab => super::review::open_last(wb, cx),
            Act::Input => {}
            Act::Send => submit_from_view_inner(self, wb, cx, None, false),
            Act::Queue(k, a) => super::send::act(wb, k, a),
            Act::Stop => {
                super::cancel(wb);
            }
            Act::Pause => super::run_control(wb, "pause"),
            Act::Step => super::run_control(wb, "step"),
            Act::Resume => super::run_control(wb, "resume"),
            Act::PickAgent => pick_agent(wb, cx),
            Act::PickMode => pick_mode(wb, cx),
            Act::PickModel => pick_model(wb, cx),
            Act::Attach => attach_file(wb, cx),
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
            Act::ToggleThought(i) => {
                if !self.expanded_thoughts.remove(&i) {
                    self.expanded_thoughts.insert(i);
                }
            }
            Act::Open(p, _) if !link_allowed(wb, &p) => {}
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
            Act::Copy(t) => cx.clipboard_set(t),
            Act::Agent(id) => super::welcome::pick(wb, &id),
            Act::SignIn(id) => super::welcome::sign_in(wb, cx, &id),
            Act::SignedIn(id) | Act::CheckAgain(id) => super::welcome::check_again(wb, &id),
            Act::InstallPage(id) => super::welcome::open_install_page(wb, &id),
            Act::Back => super::welcome::back(wb),
            Act::Trust => wb.manage_trust(),
            Act::LearnMore => learn_more(wb, cx),
            Act::ToggleActivity => self.activity_open = !self.activity_open,
            Act::CatchupToggle => self.catchup_open = !self.catchup_open,
            Act::CatchupDismiss => wb.agent.catchup = None,
        }
        wb.agent.chat_dirty = true;
        cx.request_redraw();
    }

    /// Mirror of the view for dump-state.
    fn mirror(&mut self, wb: &mut Workbench, welcome: Option<&super::welcome::Screen>) {
        wb.agent.view_state = json!({
            "acts": self.acts.iter().map(|(r, a)| json!({"act": a.label(), "rect": [r.x, r.y, r.w, r.h]})).collect::<Vec<_>>(),
            "focus": self.focus.as_ref().map(Act::label),
            "input": self.input.text(),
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
        });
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
        let at = want.and_then(|w| self.acts.iter().position(|(_, a)| *a == w)).or_else(|| self.acts.iter().position(|(_, a)| a.focusable() && !matches!(a, Act::NewChat | Act::Hide | Act::History | Act::Follow | Act::Review | Act::ReviewTab)));
        self.focus_at(at);
    }

    /// A button of the welcome: like every button, with the dialogs' focus ring (2 px,
    /// outside the button) so the focused primary button is told apart from its fill.
    #[allow(clippy::too_many_arguments)]
    fn welcome_button(&mut self, scene: &mut Scene, cx: &mut Cx, wb: &Workbench, r: Rect, label: &str, act: Act, primary: bool) {
        let m = wb.m;
        self.button(scene, cx, wb, r, label, act, primary, true);
        if self.is_focus(self.acts.len() - 1) {
            scene.border(Rect::new(r.x - m.px(3.0), r.y - m.px(3.0), r.w + m.px(6.0), r.h + m.px(6.0)), m.px(2.0), 5.0, wb.theme.focus_border);
        }
    }

    /// A link-styled action (underlined when hot). Returns its width.
    fn link(&mut self, scene: &mut Scene, cx: &mut Cx, wb: &Workbench, at: Point, label: &str, act: Act) -> f32 {
        let th = &wb.theme;
        let m = wb.m;
        let col = th.get("textLink.foreground", Color::rgb(0x3794ff));
        let l = shape(cx, label, m.ui, col);
        let r = Rect::new(at.x, at.y, l.width(), m.px(20.0));
        let i = self.push(r, act);
        scene.draw_text_line(&l, Point::new(r.x, r.y), r.h);
        if self.is_hot(i) {
            scene.fill_rect(Rect::new(r.x, r.bottom() - m.px(3.0), r.w, 1.0), col);
        }
        if self.is_focus(i) {
            scene.border(r.inset(-m.px(2.0)), 1.0, 2.0, th.focus_border);
        }
        l.width()
    }

    /// The first-run flow (`welcome.rs`): a short title, one sentence, and the agents with
    /// their state; or the step of one agent (its own sign-in, how to install it, why it
    /// cannot be used here); or why agents cannot run in this window.
    fn paint_welcome(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, r: Rect, screen: &super::welcome::Screen) {
        use super::welcome::{RowState, Screen};
        let th = &wb.theme;
        let m = wb.m;
        let pad = m.px(20.0);
        let x = r.x + pad;
        let w = (r.w - pad * 2.0).max(m.px(120.0));
        let mut y = r.y + m.px(22.0);
        let green = th.get("testing.iconPassed", Color::rgb(0x73c991));
        let title = |cx: &mut Cx, scene: &mut Scene, y: &mut f32, text: &str| {
            for line in crate::modal::wrap_detail(text, w, |t| shape_bold(cx, t, m.ui + 3.0, th.fg).width()) {
                let l = shape_bold(cx, &line, m.ui + 3.0, th.fg);
                scene.draw_text_line(&l, Point::new(x, *y), m.px(26.0));
                *y += m.px(26.0);
            }
            *y += m.px(6.0);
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
                let rh = m.px(52.0);
                for row in super::welcome::rows(wb) {
                    let rr = Rect::new(x, y, w, rh);
                    let i = self.push(rr, Act::Agent(row.id.clone()));
                    let hot = self.is_hot(i);
                    scene.fill_rounded(rr, 4.0, if hot { th.list_hover_bg.lerp(th.fg, 0.04) } else { th.input_bg.lerp(th.sidebar_bg, 0.5) });
                    scene.border(rr, 1.0, 4.0, if self.is_focus(i) { th.focus_border } else { th.widget_border });
                    let (col, strong) = match row.state {
                        RowState::Ready => (green, true),
                        RowState::SignInNeeded | RowState::NotUsable(_) => (th.warning_icon, true),
                        RowState::NotInstalled | RowState::Checking => (th.desc_fg, false),
                    };
                    let pl = shape(cx, &row.shown, m.ui_small, col);
                    let pr = Rect::new(rr.right() - pl.width() - m.px(26.0), rr.y + (rh - m.px(20.0)) * 0.5, pl.width() + m.px(14.0), m.px(20.0));
                    scene.fill_rounded(pr, 10.0, col.fade(if strong { 0.16 } else { 0.10 }));
                    scene.draw_text_line(&pl, Point::new(pr.x + m.px(7.0), pr.y), pr.h);
                    let tw = pr.x - rr.x - m.px(24.0);
                    let nl = fit(cx, &row.name, m.ui, th.fg, tw);
                    let nl = if nl.width() <= tw { shape_bold(cx, &row.name, m.ui, th.fg) } else { nl };
                    scene.draw_text_line(&nl, Point::new(rr.x + m.px(12.0), rr.y + m.px(7.0)), m.px(20.0));
                    let dl = fit(cx, &row.state.detail(), m.ui_small, th.desc_fg, tw);
                    scene.draw_text_line(&dl, Point::new(rr.x + m.px(12.0), rr.y + m.px(27.0)), m.px(18.0));
                    y += rh + m.px(8.0);
                }
                y += m.px(6.0);
                para(cx, scene, &mut y, "You can switch agents later with the agent picker under the message box.", th.desc_fg);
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
                        scene.fill_rounded(box_r, 3.0, th.get("textCodeBlock.background", th.editor_bg.lerp(th.fg, 0.05)));
                        scene.border(box_r, 1.0, 3.0, th.widget_border.fade(0.6));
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
        let text = format!("{}\n{}", super::intro(wb, &sel), super::INTRO_FERRUM);
        let st = markdown::Style { th, m: &m, fg: th.desc_fg, default_lang: None };
        let lay = markdown::layout(cx, &markdown::plain(&text), &st, w);
        if paint {
            markdown::paint(scene, &lay, Point::new(at.x, at.y + m.px(6.0)), 0.0, clip);
            self.link(scene, cx, wb, Point::new(at.x, at.y + m.px(8.0) + lay.height), "Learn more", Act::LearnMore);
        }
        m.px(8.0) + lay.height + m.px(20.0) + m.px(10.0)
    }

    /// The message that is on its way (not with the agent yet), with what it waits for.
    /// Returns the height used.
    #[allow(clippy::too_many_arguments)]
    fn paint_pending(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, at: Point, w: f32, clip: Rect, paint: bool) -> f32 {
        let th = &wb.theme;
        let m = wb.m;
        let sel = wb.agent.selected.clone();
        let Some((text, phase)) = wb.agent.send.pending_for(&sel).map(|(t, p)| (t.to_string(), p)) else { return 0.0 };
        let st = markdown::Style { th, m: &m, fg: th.fg.fade(0.75), default_lang: None };
        let lay = markdown::layout(cx, &markdown::plain(&text), &st, w - m.px(16.0));
        let h = m.px(32.0) + lay.height + m.px(12.0) + m.px(24.0);
        if paint {
            let hl = shape_bold(cx, "You", m.ui, th.fg.fade(0.75));
            scene.draw_text_line(&hl, Point::new(at.x, at.y + m.px(8.0)), m.px(22.0));
            let bubble = Rect::new(at.x, at.y + m.px(32.0), w, lay.height + m.px(12.0));
            scene.fill_rounded(bubble, 4.0, th.input_bg.lerp(th.sidebar_bg, 0.5));
            scene.border(bubble, 1.0, 4.0, th.widget_border.fade(0.7));
            markdown::paint(scene, &lay, Point::new(bubble.x + m.px(8.0), bubble.y + m.px(6.0)), 0.0, clip);
            let name = wb.agent.display_name(&sel);
            let what = match phase {
                super::send::Phase::Gating => "Checking this folder's configuration\u{2026}".to_string(),
                super::send::Phase::Starting => format!("Starting {name}\u{2026}"),
                _ => "Sending\u{2026}".to_string(),
            };
            status_glyph(scene, Rect::new(at.x, bubble.bottom() + m.px(6.0), m.px(14.0), m.px(14.0)), Status::Running, th);
            let l = fit(cx, &what, m.ui_small + 1.0, th.desc_fg, w - m.px(20.0));
            scene.draw_text_line(&l, Point::new(at.x + m.px(20.0), bubble.bottom() + m.px(2.0)), m.px(22.0));
        }
        h
    }

    /// A queued message: "Queued — sends when <agent> finishes" (or why it waits), its text,
    /// and Edit / Remove / Send Now (Send when it waits for the user). Returns the height.
    #[allow(clippy::too_many_arguments)]
    fn paint_queued(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, at: Point, w: f32, clip: Rect, paint: bool, key: u64) -> f32 {
        let th = &wb.theme;
        let m = wb.m;
        let Some(q) = wb.agent.send.queued.iter().find(|q| q.key == key).cloned() else { return 0.0 };
        let name = wb.agent.display_name(&q.agent);
        let n = q.attachments.len();
        let text = if n == 0 { q.text.clone() } else { format!("{}\n\n+ {n} attachment{}", q.text, if n == 1 { "" } else { "s" }) };
        let st = markdown::Style { th, m: &m, fg: th.fg.fade(0.7), default_lang: None };
        let lay = markdown::layout(cx, &markdown::plain(&text), &st, w - m.px(16.0));
        let bh = m.px(26.0);
        let h = m.px(28.0) + lay.height + m.px(12.0) + m.px(6.0) + bh + m.px(10.0);
        if !paint {
            return h;
        }
        let head = if q.steering {
            format!("Sending into {name}'s running turn\u{2026}")
        } else if q.after_stop {
            "Sends right after the stop".to_string()
        } else if let Some(p) = &q.paused {
            p.clone()
        } else {
            format!("Queued \u{2014} sends when {name} finishes")
        };
        let gl = if q.paused.is_some() && !q.after_stop { Status::Cancelled } else { Status::Pending };
        status_glyph(scene, Rect::new(at.x, at.y + m.px(8.0), m.px(14.0), m.px(14.0)), gl, th);
        let l = fit(cx, &head, m.ui_small + 1.0, if q.paused.is_some() { th.fg } else { th.desc_fg }, w - m.px(20.0));
        scene.draw_text_line(&l, Point::new(at.x + m.px(20.0), at.y + m.px(4.0)), m.px(22.0));
        let bubble = Rect::new(at.x, at.y + m.px(28.0), w, lay.height + m.px(12.0));
        scene.fill_rounded(bubble, 4.0, th.input_bg.lerp(th.sidebar_bg, 0.5));
        scene.border(bubble, 1.0, 4.0, th.widget_border.fade(0.5));
        markdown::paint(scene, &lay, Point::new(bubble.x + m.px(8.0), bubble.y + m.px(6.0)), 0.0, clip);
        let mut bx = at.x;
        let by = bubble.bottom() + m.px(6.0);
        use super::send::QueueAction as Q;
        let send = if q.paused.is_some() && !q.after_stop { ("Send", Q::Send) } else { ("Send Now", Q::SendNow) };
        for (label, a) in [("Edit", Q::Edit), ("Remove", Q::Remove), send] {
            let bw = shape(cx, label, m.ui, th.fg).width() + m.px(18.0);
            self.button(scene, cx, wb, Rect::new(bx, by, bw, bh), label, Act::Queue(key, a), false, !q.steering);
            bx += bw + m.px(6.0);
        }
        h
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
        let n = entries.len() + externals.len() + audit.notes.len();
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
        let observed = entries.iter().filter(|e| e.provenance != Provenance::Claimed).count();
        let flags = audit.flags.len() + audit.notes.len();
        let label = format!("ACTIVITY  {} steps \u{00b7} {observed} observed{}", entries.len(), if flags > 0 { format!(" \u{00b7} {flags} flag{}", if flags == 1 { "" } else { "s" }) } else { String::new() });
        let l = fit(cx, &label, m.ui_small, th.sidebar_title_fg, head.w - m.px(30.0));
        scene.draw_text_line(&l, Point::new(head.x + m.px(22.0), head.y), head.h);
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
            let text = entry_text(wb, e).unwrap_or_default();
            let loc = e.location.as_ref().filter(|l| self.link_allowed(wb, &l.path)).map(|l| (l.path.clone(), l.lines.as_ref().map_or(1, |r| r.start + 1)));
            let flag = audit.flags.iter().find(|f| f.evidence.contains(&e.id)).map(|f| flag_text(wb, &f.flag));
            let time = format!("+{:.1}s", e.at_ms.saturating_sub(t0) as f64 / 1000.0);
            rows.push((format!("{text}  {time}"), Some(e.status), provenance_label(e), loc, flag, th.fg));
        }
        let skip_extra = first.saturating_sub(entries.len());
        let room = visible_rows.saturating_sub(rows.len());
        let notes: Vec<String> = audit.notes.iter().map(|x| format!("\u{2691} {x}")).collect();
        for x in externals.iter().chain(notes.iter()).skip(skip_extra).take(room) {
            rows.push((x.clone(), None, "observed", None, None, th.warning_icon));
        }
        for (text, status, prov, loc, flag, color) in rows {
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
                if let Some(s) = status {
                    status_glyph(scene, Rect::new(rr.x + m.px(8.0), rr.y + m.px(4.0), m.px(14.0), m.px(14.0)), s, th);
                }
                let pl = shape(cx, prov, m.ui_small - 1.0, if prov.starts_with("claimed") { th.desc_fg.fade(0.8) } else { th.get("testing.iconPassed", Color::rgb(0x73c991)).fade(0.9) });
                let px = rr.right() - pl.width() - m.px(8.0);
                let tail = flag.map(|f| format!("  \u{2691} {f}")).unwrap_or_default();
                let tl = fit(cx, &format!("{text}{tail}"), m.ui_small, if tail.is_empty() { color } else { th.warning_icon }, px - rr.x - m.px(30.0));
                scene.draw_text_line(&tl, Point::new(rr.x + m.px(28.0), rr.y), rr.h);
                scene.draw_text_line(&pl, Point::new(px, rr.y), rr.h);
            }
            y += row_h;
        }
        scene.pop_clip();
        top - m.px(2.0)
    }

    fn paint_transcript(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, tr: Rect, now: Duration) {
        let th = wb.theme.clone();
        let m = wb.m;
        let pad = m.px(14.0);
        let gap = m.px(6.0);
        let cw = tr.w - pad * 2.0;
        let sel = wb.agent.selected.clone();
        let name = wb.agent.display_name(&sel);
        // the live chat, else a past chat opened from the history (not running yet: it
        // resumes with the next message)
        let shown = wb.agent.current().map(|(_, rt, sid)| (Some(rt), sid.to_string())).or_else(|| super::history::restored_for(wb, &sel).map(|r| (None, r.id.clone())));
        let Some((rto, sid)) = shown else {
            super::history::maybe_reopen(wb);
            // no chat yet (the agent starts with the first message): the introduction, the
            // message on its way, and what happened to earlier attempts
            let mut y = tr.y + m.px(4.0);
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
                scene.fill_rounded(rr, 3.0, c.fade(0.12));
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
        self.deadline = ferrum_platform::process::thread_cpu_ns().map(|t| t + CHAT_LAYOUT_BUDGET_NS);
        let n_items = self.shown_items.as_ref().map_or(sess.transcript.len(), |(_, n)| (*n).min(sess.transcript.len()));
        let mut rows: Vec<Row> = Vec::new();
        if wb.agent.catchup.is_some() {
            rows.push(Row::Banner);
        }
        rows.push(Row::Caps);
        let mut ei = 0usize;
        for i in 0..=n_items {
            while ei < extras.len() && extras[ei].0 <= i {
                rows.push(Row::Extra(extras[ei].1.clone()));
                ei += 1;
            }
            if i < n_items {
                rows.push(Row::Item(i));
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
        let code_pad = m.px(8.0);
        let mut prev_agent = false;
        let mut header_for: HashSet<usize> = HashSet::new();
        for (ri, r) in rows.iter().enumerate() {
            let h = match r {
                Row::Banner => m.px(30.0) + if self.catchup_open { m.px(22.0) * 6.0 } else { 0.0 },
                Row::Caps => self.paint_intro(wb, scene, cx, Point::new(0.0, 0.0), cw, tr, false),
                Row::Pending => self.paint_pending(wb, scene, cx, Point::new(0.0, 0.0), cw, tr, false),
                Row::Queued(k) => self.paint_queued(wb, scene, cx, Point::new(0.0, 0.0), cw, tr, false, *k),
                Row::Item(i) => match &sess.transcript[*i] {
                    TranscriptItem::User(t) => {
                        prev_agent = false;
                        let l = self.md(cx, wb, (sid.clone(), *i), t, cw - m.px(16.0), th.fg, true);
                        laid.insert(ri, l.clone());
                        Self::md_height(&l, gap, code_pad) + m.px(46.0)
                    }
                    TranscriptItem::Agent { text, .. } => {
                        let l = self.md(cx, wb, (sid.clone(), *i), text, cw, th.fg, false);
                        laid.insert(ri, l.clone());
                        let head = if prev_agent { 0.0 } else { header_for.insert(ri); m.px(26.0) };
                        prev_agent = true;
                        Self::md_height(&l, gap, code_pad) + head + gap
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
                    TranscriptItem::Tool(id) => {
                        let mut h = m.px(24.0);
                        if self.expanded_tools.contains(id) {
                            h += tool_detail_lines(sess.tool_calls.get(id)).len().min(24) as f32 * m.px(17.0) + m.px(8.0);
                        }
                        h
                    }
                },
                Row::Extra(Extra::Card(pid)) => match wb.agent.cards.get(pid) {
                    Some(c) => card_height(cx, wb, c, cw),
                    None => 0.0,
                },
                Row::Extra(Extra::Stop { turn, .. }) => {
                    let flags = wb.agent.audits.get(&(sel.clone(), *turn)).map(|a| a.flags.len() + a.notes.len()).unwrap_or(0);
                    m.px(26.0) + flags.min(6) as f32 * m.px(19.0)
                }
                Row::Extra(Extra::Error(t)) | Row::Extra(Extra::Notice(t)) => {
                    let l = self.md(cx, wb, (format!("x:{t}"), 0), t, cw - m.px(24.0), th.fg, true);
                    laid.insert(ri, l.clone());
                    Self::md_height(&l, gap, code_pad) + m.px(14.0)
                }
                Row::Plan => m.px(26.0) + sess.plan.len() as f32 * m.px(20.0) + m.px(6.0),
                Row::Working => m.px(26.0),
            };
            heights.push(h);
        }
        let total: f32 = heights.iter().sum::<f32>() + m.px(12.0);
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
        if self.stick_bottom && !hold {
            self.scroll = max;
        }
        self.scroll = self.scroll.clamp(0.0, max);
        let mut y = tr.y + m.px(4.0) - self.scroll;
        let x = tr.x + pad;
        self.shown_cards.clear();
        let mut newly_shown: Vec<CardId> = Vec::new();
        let mut rearm: Vec<CardId> = Vec::new();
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
                            scene.fill_rounded(br, 3.0, th.get("editorInfo.background", th.info_icon.fade(0.15)));
                            if self.is_hot(k) || self.is_focus(k) {
                                scene.border(br, 1.0, 3.0, th.focus_border);
                            }
                            let l = fit(cx, &catchup_text(&c), m.ui_small + 1.0, th.fg, cw - m.px(34.0));
                            scene.draw_text_line(&l, Point::new(br.x + m.px(8.0), br.y), br.h);
                            let xr = Rect::new(br.right() - m.px(22.0), br.y + m.px(4.0), m.px(18.0), m.px(18.0));
                            self.icon_act(scene, wb, xr, Act::CatchupDismiss, false, |s, r, c| icons::draw(s, Icon::Close, r, c));
                            if self.catchup_open {
                                let since = wb.agent.catchup.as_ref().map(|c| c.0).unwrap_or(0);
                                let mut yy = br.bottom() + m.px(2.0);
                                for e in rto.into_iter().flat_map(|rt| rt.activity().entries().iter()).filter(|e| e.at_ms >= since).filter(|e| entry_text(wb, e).is_some()).rev().take(6) {
                                    let t = fit(cx, &format!("{} \u{2014} {}", entry_text(wb, e).unwrap_or_default(), provenance_label(e)), m.ui_small, th.desc_fg, cw - m.px(20.0));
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
                            let hl = shape_bold(cx, "You", m.ui, th.fg);
                            scene.draw_text_line(&hl, Point::new(x, y + m.px(8.0)), m.px(22.0));
                            let bubble = Rect::new(x, y + m.px(32.0), cw, h - m.px(38.0));
                            scene.fill_rounded(bubble, 4.0, th.input_bg.lerp(th.sidebar_bg, 0.3));
                            if let Some(l) = laid.get(&ri) {
                                Self::paint_md(scene, wb, l, x + m.px(8.0), bubble.y + m.px(6.0), cw - m.px(16.0), gap, code_pad, tr);
                            }
                        }
                        TranscriptItem::Agent { text, .. } => {
                            let mut yy = y;
                            if header_for.contains(&ri) {
                                let hl = shape_bold(cx, &name, m.ui, th.fg);
                                scene.draw_text_line(&hl, Point::new(x, yy + m.px(2.0)), m.px(22.0));
                                let cr = Rect::new(tr.right() - pad - m.px(20.0), yy + m.px(3.0), m.px(18.0), m.px(18.0));
                                self.icon_act(scene, wb, cr, Act::Copy(text.clone()), false, |s, r, c| view_kit::draw_glyph(s, view_kit::Glyph::OpenFile, r, c));
                                yy += m.px(26.0);
                            }
                            if let Some(l) = laid.get(&ri) {
                                Self::paint_md(scene, wb, l, x, yy, cw, gap, code_pad, tr);
                            }
                        }
                        TranscriptItem::Thought { text, .. } => {
                            let rr = Rect::new(x, y, cw, m.px(22.0));
                            let k = self.push(rr, Act::ToggleThought(*i));
                            if self.is_hot(k) {
                                scene.fill_rounded(rr, 3.0, th.list_hover_bg);
                            }
                            if self.is_focus(k) {
                                scene.border(rr, 1.0, 3.0, th.focus_border);
                            }
                            let open = self.expanded_thoughts.contains(i);
                            icons::draw(scene, if open { Icon::ChevronDown } else { Icon::ChevronRight }, Rect::new(rr.x, rr.y + m.px(3.0), m.px(16.0), m.px(16.0)), th.desc_fg);
                            let label = format!("Thinking ({} words)", text.split_whitespace().count());
                            let l = shape(cx, &label, m.ui_small + 1.0, th.desc_fg);
                            scene.draw_text_line(&l, Point::new(rr.x + m.px(18.0), rr.y), rr.h);
                            if open && let Some(l) = laid.get(&ri) {
                                scene.fill_rect(Rect::new(x + m.px(4.0), y + m.px(24.0), 2.0, h - m.px(28.0)), th.widget_border);
                                Self::paint_md(scene, wb, l, x + m.px(12.0), y + m.px(24.0), cw - m.px(12.0), gap, code_pad, tr);
                            }
                        }
                        TranscriptItem::Tool(id) => {
                            let tc = sess.tool_calls.get(id).cloned().unwrap_or_default();
                            self.paint_tool_row(wb, scene, cx, Rect::new(x, y, cw, h), id, &tc);
                        }
                    },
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
                            let key = (c.prompt.sig, [x.round() as i32, y.round() as i32, cw.round() as i32, hh]);
                            if c.answer.is_none() && self.card_layout.insert(*pid, key).is_some_and(|old| old != key) {
                                rearm.push(*pid);
                            }
                            let mut c = c;
                            c.shown_at = c.shown_at.or(Some(now));
                            if rearm.contains(pid) {
                                c.shown_at = Some(now);
                            }
                            self.paint_card(wb, scene, cx, Rect::new(x, y, cw, h), &c, now);
                        }
                    }
                    Row::Extra(Extra::Stop { turn, reason, ok }) => {
                        let col = if *ok { th.desc_fg } else { th.warning_icon };
                        let files = rto.and_then(|rt| rt.turn(*turn)).map(|t| t.files.len()).unwrap_or(0);
                        let extra = if files > 0 { format!(" \u{00b7} {files} file{} changed", if files == 1 { "" } else { "s" }) } else { String::new() };
                        let l = fit(cx, &format!("{reason}{extra}"), m.ui_small + 1.0, col, cw);
                        scene.draw_text_line(&l, Point::new(x, y + m.px(2.0)), m.px(22.0));
                        let mut yy = y + m.px(24.0);
                        if let Some(a) = wb.agent.audits.get(&(sel.clone(), *turn)).cloned() {
                            for f in a.flags.iter().take(6) {
                                let t = format!("\u{2691} {}{}", flag_text(wb, &f.flag), if f.claimed { " (from the agent's reports)" } else { "" });
                                let l = fit(cx, &t, m.ui_small, th.warning_icon, cw - m.px(8.0));
                                let loc = f.evidence.first().and_then(|e| rto.and_then(|rt| rt.activity().get(*e))).and_then(|e| e.location.clone());
                                let rr = Rect::new(x + m.px(4.0), yy, cw - m.px(4.0), m.px(19.0));
                                if let Some(lc) = loc.filter(|l| self.link_allowed(wb, &l.path)) {
                                    let k = self.push(rr, Act::Open(lc.path.clone(), lc.lines.map_or(1, |r| r.start + 1)));
                                    if self.is_hot(k) || self.is_focus(k) {
                                        scene.fill_rect(rr, th.list_hover_bg);
                                    }
                                }
                                scene.draw_text_line(&l, Point::new(rr.x, rr.y), rr.h);
                                yy += m.px(19.0);
                            }
                            for n in a.notes.iter().take(6usize.saturating_sub(a.flags.len())) {
                                let l = fit(cx, &format!("\u{2691} {n}"), m.ui_small, th.warning_icon, cw - m.px(8.0));
                                scene.draw_text_line(&l, Point::new(x + m.px(4.0), yy), m.px(19.0));
                                yy += m.px(19.0);
                            }
                        }
                    }
                    Row::Extra(Extra::Error(_)) | Row::Extra(Extra::Notice(_)) => {
                        let err = matches!(r, Row::Extra(Extra::Error(_)));
                        let c = if err { th.error_icon } else { th.info_icon };
                        let rr = Rect::new(x, y + m.px(2.0), cw, h - m.px(6.0));
                        scene.fill_rounded(rr, 3.0, c.fade(0.12));
                        scene.fill_rect(Rect::new(rr.x, rr.y, 2.0, rr.h), c);
                        if let Some(l) = laid.get(&ri) {
                            Self::paint_md(scene, wb, l, x + m.px(12.0), rr.y + m.px(4.0), cw - m.px(24.0), gap, code_pad, tr);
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
                            scene.border(br, 1.0, 2.0, th.desc_fg);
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
                        status_glyph(scene, Rect::new(x, y + m.px(5.0), m.px(14.0), m.px(14.0)), Status::Running, &th);
                        let l = shape(cx, if paused { "Paused before the next action" } else { "Working\u{2026}" }, m.ui_small + 1.0, th.desc_fg);
                        scene.draw_text_line(&l, Point::new(x + m.px(20.0), y + m.px(2.0)), m.px(22.0));
                    }
                }
            }
            y += h;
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
    }

    fn paint_tool_row(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, r: Rect, id: &str, tc: &ferrum_agent::protocol::ToolCallFields) {
        let th = &wb.theme;
        let m = wb.m;
        let row = Rect::new(r.x, r.y, r.w, m.px(22.0));
        let k = self.push(row, Act::ToggleTool(id.to_string()));
        if self.is_hot(k) {
            scene.fill_rounded(row, 3.0, th.list_hover_bg);
        }
        if self.is_focus(k) {
            scene.border(row, 1.0, 3.0, th.focus_border);
        }
        let s = tc.status.as_ref().map(Status::from_tool).unwrap_or(Status::Pending);
        kind_glyph(scene, Rect::new(row.x + m.px(2.0), row.y + m.px(4.0), m.px(14.0), m.px(14.0)), tc.kind.as_ref(), th.icon_fg);
        let title = ferrum_agent::policy::reveal(tc.title.as_deref().unwrap_or("Tool"));
        let loc = tc.locations.as_ref().and_then(|l| l.first()).cloned();
        let loc_text = loc.as_ref().map(|l| format!("{}{}", rel(wb, &l.path), l.line.map(|n| format!(":{n}")).unwrap_or_default()));
        let status_w = m.px(18.0);
        let avail = row.w - m.px(22.0) - status_w;
        let lw = loc_text.as_ref().map(|t| shape(cx, t, m.ui_small, th.desc_fg).width().min(avail * 0.45)).unwrap_or(0.0);
        let tl = fit(cx, &title, m.ui_small + 1.0, th.fg, avail - lw - m.px(8.0));
        scene.draw_text_line(&tl, Point::new(row.x + m.px(22.0), row.y), row.h);
        let loc = loc.filter(|l| self.link_allowed(wb, &l.path));
        if let (Some(t), Some(l)) = (loc_text, loc) {
            let link_c = th.get("textLink.foreground", if th.dark { Color::rgb(0x3794ff) } else { Color::rgb(0x006ab1) });
            let ll = fit(cx, &t, m.ui_small, link_c, lw);
            let lr = Rect::new(row.x + m.px(26.0) + tl.width(), row.y, ll.width(), row.h);
            let kk = self.push(lr, Act::Open(l.path.clone(), l.line.unwrap_or(1)));
            if self.is_hot(kk) || self.is_focus(kk) {
                scene.fill_rect(Rect::new(lr.x, lr.bottom() - m.px(5.0), lr.w, 1.0), link_c);
            }
            scene.draw_text_line(&ll, Point::new(lr.x, lr.y), lr.h);
        }
        status_glyph(scene, Rect::new(row.right() - status_w, row.y + m.px(4.0), m.px(14.0), m.px(14.0)), s, th);
        if self.expanded_tools.contains(id) {
            let lines = tool_detail_lines(Some(tc));
            let code = (m.editor_font - 1.5).max(8.0);
            let mut y = row.bottom() + m.px(4.0);
            let box_r = Rect::new(r.x + m.px(20.0), row.bottom() + m.px(2.0), r.w - m.px(20.0), r.h - row.h - m.px(4.0));
            scene.fill_rounded(box_r, 3.0, th.get("textCodeBlock.background", th.editor_bg.lerp(th.fg, 0.04)));
            for (t, kind) in lines.iter().take(24) {
                let (bg, fg) = match kind {
                    '+' => (th.git_added.fade(0.18), th.editor_fg),
                    '-' => (th.git_deleted.fade(0.18), th.editor_fg),
                    'h' => (Color::TRANSPARENT, th.desc_fg),
                    _ => (Color::TRANSPARENT, th.editor_fg),
                };
                if bg.a > 0.0 {
                    scene.fill_rect(Rect::new(box_r.x, y, box_r.w, m.px(17.0)), bg);
                }
                let l = cx.text().shape_line(t, FontId::MONO, code, &[(0..t.len(), TextStyle::color(fg))]);
                scene.push_clip(box_r);
                scene.draw_text_line(&l, Point::new(box_r.x + m.px(6.0), y), m.px(17.0));
                scene.pop_clip();
                y += m.px(17.0);
            }
        }
    }

    fn paint_card(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, r: Rect, c: &super::Card, now: Duration) {
        if !c.prompt.questions.is_empty() {
            return self.paint_question_card(wb, scene, cx, r, c, now);
        }
        let th = &wb.theme;
        let m = wb.m;
        let card = Rect::new(r.x, r.y + m.px(4.0), r.w, r.h - m.px(8.0));
        let accent = if c.prompt.dangerous { th.error_icon } else { th.warning_icon };
        scene.fill_rounded(card, 4.0, th.widget_bg);
        scene.border(card, 1.0, 4.0, if c.answer.is_none() { accent } else { th.widget_border });
        let inner = card.w - m.px(20.0);
        let mut y = card.y + m.px(8.0);
        let x = card.x + m.px(10.0);
        let t = shape_bold(cx, &ferrum_agent::policy::reveal(&c.prompt.title), m.ui, th.fg);
        scene.draw_text_line(&t, Point::new(x, y), m.px(22.0));
        y += m.px(26.0);
        if let Some(a) = &c.answer {
            let l = fit(cx, &format!("Answered: {a}"), m.ui_small + 1.0, th.desc_fg, inner);
            scene.draw_text_line(&l, Point::new(x, y), m.px(22.0));
            self.shown_cards.push(json!({"id": c.prompt.id.0, "answer": a}));
            return;
        }
        let name = wb.agent.display_name(&c.conn);
        let items = card_items(wb, c, &name);
        for item in items.iter() {
            match item {
                CardItem::Text(text, kind) => {
                    let (col, bold) = match kind {
                        TextKind::Head => (th.fg, true),
                        TextKind::Fact => (if text.contains("Dangerous") || text.contains("OUTSIDE") { th.error_fg } else { th.fg }, false),
                        TextKind::Claim => (th.desc_fg, false),
                        TextKind::Note => (th.desc_fg, false),
                    };
                    let l = card_text_laid(cx, wb, text, col, bold, inner);
                    markdown::paint(scene, &l, Point::new(x, y), 0.0, card);
                    y += l.height + m.px(2.0);
                }
                CardItem::Diff(lines) => {
                    let code = (m.editor_font - 1.5).max(8.0);
                    // card_items bounded the lines (and said what it left out)
                    let dh = lines.len() as f32 * m.px(17.0) + m.px(6.0);
                    let dr = Rect::new(x, y + m.px(2.0), inner, dh);
                    scene.fill_rounded(dr, 3.0, th.editor_bg);
                    let mut yy = dr.y + m.px(3.0);
                    scene.push_clip(dr);
                    for (t, k) in lines.iter() {
                        let bg = match k {
                            '+' => th.git_added.fade(0.2),
                            '-' => th.git_deleted.fade(0.2),
                            _ => Color::TRANSPARENT,
                        };
                        if bg.a > 0.0 {
                            scene.fill_rect(Rect::new(dr.x, yy, dr.w, m.px(17.0)), bg);
                        }
                        let l = cx.text().shape_line(t, FontId::MONO, code, &[(0..t.len(), TextStyle::color(th.editor_fg))]);
                        scene.draw_text_line(&l, Point::new(dr.x + m.px(6.0), yy), m.px(17.0));
                        yy += m.px(17.0);
                    }
                    scene.pop_clip();
                    y += dh + m.px(6.0);
                }
                CardItem::More(text, expanded) => {
                    let st = markdown::Style { th, m: &m, fg: if *expanded { th.fg } else { th.error_fg }, default_lang: None };
                    let l = markdown::layout(cx, &markdown::plain(text), &st, inner);
                    markdown::paint(scene, &l, Point::new(x, y), 0.0, card);
                    y += l.height + m.px(2.0);
                    let label = if *expanded { "Show Less" } else { "Show All" };
                    let w = shape(cx, label, m.ui, th.fg).width() + m.px(18.0);
                    let cid = super::card_id(wb, &c.conn, c.prompt.id);
                    self.button(scene, cx, wb, Rect::new(x, y, w.min(inner), m.px(24.0)), label, Act::ExpandCard(cid), false, true);
                    y += m.px(28.0);
                }
            }
        }
        y += m.px(4.0);
        let guarded = c.shown_at.is_none_or(|s| now < s + crate::modal::INPUT_GUARD);
        let opts = card_options(&c.prompt, &name);
        let mut bx = x;
        let bh = m.px(26.0);
        let mut by = y;
        let labels: Vec<String> = opts.iter().map(|o| o.0.clone()).collect();
        for (label, choice, _) in opts {
            let w = shape(cx, &label, m.ui, th.fg).width() + m.px(18.0);
            if bx + w > x + inner && bx > x {
                bx = x;
                by += bh + m.px(4.0);
            }
            let br = Rect::new(bx, by, w.min(inner), bh);
            let primary = choice == Choice::Deny;
            self.button(scene, cx, wb, br, &label, Act::Card(super::card_id(wb, &c.conn, c.prompt.id), choice), primary, !guarded);
            bx += w + m.px(6.0);
        }
        let mut labels = labels;
        let cmodes = super::modes::card_modes(wb, c);
        for cm in &cmodes {
            let label = cm.label();
            let w = shape(cx, label, m.ui, th.fg).width() + m.px(18.0);
            if bx + w > x + inner && bx > x {
                bx = x;
                by += bh + m.px(4.0);
            }
            let br = Rect::new(bx, by, w.min(inner), bh);
            self.button(scene, cx, wb, br, label, Act::CardMode(super::card_id(wb, &c.conn, c.prompt.id), *cm), false, !guarded);
            bx += w + m.px(6.0);
            labels.push(label.to_string());
        }
        let mut ny = by + bh + m.px(4.0);
        if labels.iter().any(|l| l.starts_with("Always")) {
            let l = fit(cx, &format!("\u{201c}Always\u{201d} is remembered and scoped by {name} itself, not by Ferrum."), m.ui_small, th.desc_fg, inner);
            scene.draw_text_line(&l, Point::new(x, ny), m.px(18.0));
            ny += m.px(18.0);
        }
        if let Some(note) = super::modes::card_note(&cmodes) {
            let st = markdown::Style { th, m: &m, fg: th.desc_fg, default_lang: None };
            let l = markdown::layout(cx, &markdown::plain(&note), &st, inner);
            markdown::paint(scene, &l, Point::new(x, ny), 0.0, card);
        }
        self.shown_cards.push(json!({"id": c.prompt.id.0, "options": labels, "guarded": guarded}));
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
const CARD_DIFF_LINES: usize = 12;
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

fn card_height(cx: &mut Cx, wb: &Workbench, c: &super::Card, cw: f32) -> f32 {
    if !c.prompt.questions.is_empty() {
        return ask::height(cx, wb, c, cw);
    }
    let m = wb.m;
    if c.answer.is_some() {
        return m.px(68.0);
    }
    let inner = cw - m.px(20.0);
    let mut h = m.px(8.0) + m.px(26.0);
    let ui_h = (m.ui * 1.5).round();
    let st = markdown::Style { th: &wb.theme, m: &m, fg: wb.theme.fg, default_lang: None };
    let name = wb.agent.display_name(&c.conn);
    let _ = &st;
    for item in card_items(wb, c, &name).iter() {
        match item {
            CardItem::Text(t, _) => h += card_text_laid(cx, wb, t, wb.theme.fg, false, inner).height.max(ui_h) + m.px(2.0),
            CardItem::Diff(lines) => h += lines.len() as f32 * m.px(17.0) + m.px(14.0),
            CardItem::More(t, _) => h += card_text_laid(cx, wb, t, wb.theme.fg, false, inner).height.max(ui_h) + m.px(2.0) + m.px(28.0),
        }
    }
    // the option rows, wrapped like the paint does
    let mut rows = 1.0;
    let mut bx = 0.0;
    let cmodes = super::modes::card_modes(wb, c);
    let labels = card_options(&c.prompt, &name).into_iter().map(|o| o.0).chain(cmodes.iter().map(|m| m.label().to_string()));
    for label in labels {
        let w = cx.text().shape(&label, FontId::UI, m.ui, wb.theme.fg).width() + m.px(18.0);
        if bx + w > inner && bx > 0.0 {
            rows += 1.0;
            bx = 0.0;
        }
        bx += w + m.px(6.0);
    }
    let always = card_options(&c.prompt, &name).iter().any(|o| o.0.starts_with("Always"));
    let note = super::modes::card_note(&cmodes).map(|n| markdown::layout(cx, &markdown::plain(&n), &st, inner).height + m.px(4.0)).unwrap_or(0.0);
    h + m.px(4.0) + rows * m.px(30.0) + m.px(12.0) + if always { m.px(22.0) } else { 0.0 } + note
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
    if !super::chat_visible(wb) || super::unavailable(wb).is_some() {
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

pub fn pick_agent(wb: &mut Workbench, _cx: &mut Cx) {
    super::ensure_detect(wb, false);
    let items: Vec<QuickItem> = wb
        .agent
        .entries
        .iter()
        .map(|e| {
            // the same words as the welcome's rows
            let st = super::welcome::row_state(wb, &e.id).label();
            QuickItem { label: e.display_name.clone(), description: st.into(), detail: e.quirks.notes.first().cloned().unwrap_or_default(), id: e.id.clone(), ..Default::default() }
        })
        .collect();
    crate::quick_input::open_pick(wb, "Select an agent", items, |wb, _cx, it| {
        wb.agent.selected = it.id.clone();
        wb.agent.chat_dirty = true;
    });
}

pub fn pick_mode(wb: &mut Workbench, _cx: &mut Cx) {
    let sel = wb.agent.selected.clone();
    let Some((_, rt, sid)) = wb.agent.current() else { return };
    let Some(s) = rt.session(sid) else { return };
    let unattended = wb.agent.entry(&sel).map(|e| e.quirks.unattended_modes.clone()).unwrap_or_default();
    let items: Vec<QuickItem> = s
        .mode_names
        .iter()
        .map(|(id, n)| QuickItem {
            label: ferrum_agent::policy::reveal(n),
            // VS Code Quick Pick: the name, a one-line plain description
            description: match super::modes::description(&sel, id) {
                Some(d) => d.to_string(),
                None if unattended.contains(id) => format!("{} \u{2014} acts WITHOUT asking you", ferrum_agent::policy::reveal(id)),
                None => ferrum_agent::policy::reveal(id),
            },
            detail: if Some(id) == s.mode.as_ref() { "current".into() } else { String::new() },
            id: id.clone(),
            ..Default::default()
        })
        .collect();
    let sid = sid.to_string();
    let title = if super::modes::description(&sel, "default").is_some() || super::modes::description(&sel, "ask").is_some() { "Select a mode" } else { "Select the agent's mode (the agent's own modes)" };
    crate::quick_input::open_pick(wb, title, items, move |wb, cx, it| {
        let id = wb.agent.selected.clone();
        // a held prompt is released once the agent confirms; Auto asks once first
        super::modes::choose(wb, cx, &id, &sid, &it.id);
    });
}

pub fn pick_model(wb: &mut Workbench, _cx: &mut Cx) {
    let Some((_, rt, sid)) = wb.agent.current() else { return };
    let Some(o) = rt.session(sid).and_then(|s| s.config_options.iter().find(|o| o.id == "model" || o.category.as_deref() == Some("model")).cloned()) else { return };
    let items: Vec<QuickItem> = o.values.iter().map(|(v, n)| QuickItem { label: ferrum_agent::policy::reveal(n), description: ferrum_agent::policy::reveal(v), id: v.clone(), detail: if o.current.as_ref() == Some(v) { "current".into() } else { String::new() }, ..Default::default() }).collect();
    let sid = sid.to_string();
    let oid = o.id.clone();
    crate::quick_input::open_pick(wb, "Select a model", items, move |wb, _cx, it| {
        let id = wb.agent.selected.clone();
        let v = it.id.clone();
        super::with_rt(wb, &id, |rt, _| rt.set_config_option(&sid, &oid, &v));
    });
}

/// `@` / Attach: pick a workspace file (open documents, recent files, the Explorer's
/// listed files) with the quick-open matcher.
pub fn attach_file(wb: &mut Workbench, _cx: &mut Cx) {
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
    let items: Vec<QuickItem> = paths
        .iter()
        .map(|p| QuickItem {
            label: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            description: rel(wb, &super::hostfs::parent(wb, p).unwrap_or_else(|| p.clone())),
            id: p.display().to_string(),
            ..Default::default()
        })
        .collect();
    crate::quick_input::open_pick(wb, "Attach a file to the chat", items, |wb, cx, it| {
        let p = PathBuf::from(&it.id);
        let label = it.label.clone();
        crate::workbench::views::with_aux_of::<ChatView, _>(wb, VIEW_ID, |v, _| {
            if !v.attachments.iter().any(|a| a.path == p && a.lines.is_none()) {
                v.attachments.push(Attachment { label, path: p, ..Default::default() });
            }
        });
        super::open_chat(wb, cx);
    });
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
    text.push_str("\nSettings (user settings only; a folder cannot set them)\n-------------------------------------------------------\n\n");
    text.push_str("ferrum.agent.enabled            turn agents off\nferrum.agent.defaultAgent       the agent you chose (Chat: Choose Agent... changes it)\nferrum.agent.agents.<id>.mode   the mode an agent starts in\nferrum.agent.claude.projectSettings   load this folder's Claude Code settings, MCP servers and hooks\nferrum.agent.customAgents       your own ACP agents\n");
    let id = wb.docs.open_virtual("agent-about", "About Agents in Ferrum", "Read-only");
    let _ = wb.replace_text(id, &ferrum_text::Rope::from(text.as_str()), crate::docs::bus::EditOrigin::Virtual);
    wb.docs.mark_clean(id);
    wb.open_doc(cx, id, OpenOptions { preview: false, focus: true, ..Default::default() });
    wb.agent.learn_more_opened += 1;
    cx.request_redraw();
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

#[cfg(test)]
mod tests {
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

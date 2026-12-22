//! `RemoteTerminal`: a terminal running in the distro, mirrored into a local `RenderBuf`.
//!
//! Same calls as `ferrum_term::Terminal` for input, resize, scrolling, selection,
//! visibility and `snapshot(&mut RenderBuf)`. Differences: queries the local terminal
//! answers synchronously (`selection_text`, `link_at`, `link_info_at`, `search`) are
//! requests here, answered by [`RemoteTermEvent::Reply`]; `key_input` encodes the key
//! locally from the mirrored modes (application cursor / keypad) and sends bytes, so a
//! keystroke costs one message and its echo one frame; `mouse_event` predicts "consumed"
//! from the mirrored mouse mode.

use crate::conn::{Chan, Connection};
use crate::Waker;
use ferrum_remote_proto::msg::{self, Msg, TERM_TEXT_MAX};
use ferrum_remote_proto::term::{ColorW, decode_row};
use crate::vault_relay::{RemoteTermVault, VaultTermCloser};
use ferrum_remote_proto::wire::{Bytes, Opaque};
use ferrum_remote_proto::RemotePath;
use ferrum_term::{
    Cell, CellFlags, CursorShape, KeyModes, MouseButton, MouseEvent, MouseKind, Osc52Policy, Palette, Progress, RenderBuf, SearchDirection,
    SelectionKind, TermColor, TermKey, TermMods, Visibility, encode_key,
};

/// Input queued beyond this is refused by `try_write` (the local terminal's cap).
pub const INPUT_CAP: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct RemoteTerminalConfig {
    pub shell: Option<String>,
    pub args: Vec<String>,
    pub cwd: Option<RemotePath>,
    pub env: Vec<(String, String)>,
    /// Ask the server for notifications and progress ([`RemoteTermEvent::Notify`],
    /// [`RemoteTermEvent::Progress`]; capability `terminal-agents`). Only a terminal that asked
    /// reports them.
    pub notify: bool,
    /// A terminal in a chat (`OpenTerminal.chat`; capability `terminal-chat`): the host user's shell with the server's clean environment (no `FERRUM_` name,
    /// no client variable). Never sent to a server without the capability.
    pub chat: bool,
    /// Start a terminal agent under the server's agent rules (capability `terminal-agents`).
    pub agent: Option<RemoteTermAgent>,
    /// Give the terminal an address of the editor's Vault (`OpenTerminal.vault`; capability
    /// `vault-terminals`). Never sent to a server without the capability.
    pub vault: Option<RemoteTermVault>,
    pub cols: u16,
    pub rows: u16,
    pub scrollback_lines: usize,
    pub osc52: Osc52Policy,
}

/// What makes a remote terminal a terminal agent (`OpenTerminal.agent_host`, `expect`,
/// `gate`).
#[derive(Clone, Debug)]
pub struct RemoteTermAgent {
    /// The agent host channel whose folder and trust the program gets.
    pub host: u32,
    /// The real program the user was shown.
    pub expect: Option<RemotePath>,
    /// The whole launch prefix the user was shown (`AgentResolved.launch` of the approved
    /// resolution, `exec` first): the server refuses any difference.
    pub expect_launch: Vec<Bytes>,
    pub gate: msg::AgentGateW,
}

/// Why a terminal agent or a terminal with `notify` does not start on a server without the
/// capability `terminal-agents` (nothing is sent to it).
pub const NO_CAPABILITY: &str = "Reconnect to update the Ferrum server to use terminal agents here.";

/// Why a terminal in a chat ([`RemoteTerminalConfig::chat`]) does not start on a server without
/// the capability `terminal-chat` (nothing is sent to it: such a server would not read the field
/// and would start a plain terminal).
pub const NO_CHAT_CAPABILITY: &str = "Reconnect to update the Ferrum server to use Terminal here.";

/// Why a Vault terminal ([`RemoteTerminalConfig::vault`]) does not start on a server without the
/// capability `vault-terminals` (nothing is sent to it: such a server would not read the field and
/// would start a plain terminal).
pub const NO_VAULT_CAPABILITY: &str = "Reconnect to update the Ferrum server to use Vault terminals here.";

impl Default for RemoteTerminalConfig {
    /// As `TerminalConfig::default()`: the server's default shell, 80x24, 10 000 lines of
    /// scrollback, OSC 52 denied.
    fn default() -> Self {
        RemoteTerminalConfig {
            shell: None,
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            notify: false,
            chat: false,
            agent: None,
            vault: None,
            cols: 80,
            rows: 24,
            scrollback_lines: 10_000,
            osc52: Osc52Policy::Deny,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteTermEvent {
    /// The shell is running (`pid` inside the distro).
    Started { pid: u32 },
    Title(String),
    Bell,
    /// Only for a terminal started with `notify`: the program's notification (at most
    /// [`TERM_TEXT_MAX`] bytes together; a longer one is dropped). At most one per poll, the
    /// newest.
    Notify { title: String, body: String },
    /// Only for a terminal started with `notify`: a progress state, when it changed.
    Progress(Progress),
    Exit(Option<i32>),
    ClipboardStore(String),
    ClipboardStoreBlocked { bytes: usize },
    CwdChanged(RemotePath),
    /// Answer to a query (`text` per query kind; `span` for search: start line / col, end
    /// line / col).
    Reply { id: u64, text: Option<String>, text2: Option<String>, flag: bool, span: Option<(i32, u32, i32, u32)> },
    /// The shell could not start, or the channel / connection failed.
    Failed(String),
}

pub struct RemoteTerminal {
    chan: Chan,
    mirror: RenderBuf,
    pid: u32,
    exited: bool,
    /// [`RemoteTerminal::end`] closed the channel: the mirror stays, nothing is sent any more.
    ended: bool,
    /// The selection on the kept screen after [`RemoteTerminal::end`]: the server's grid
    /// went with the channel, so it is made and read here, on the mirror's rows.
    kept: std::sync::Mutex<Option<Box<KeptSel>>>,
    frame_gen: u64,
    osc52: Osc52Policy,
    visibility: Visibility,
    failed: bool,
    events: EventMap,
    /// Hidden with title wakes (`set_title_wakes`; only for a terminal with `notify`).
    title_wakes: bool,
    /// Not opened (a server without the capability): why, until reported once by `poll`.
    refused: Option<String>,
    /// `Opened.info`: for a terminal agent the real program the server started (`exec`, then
    /// the leading arguments, one per line); empty otherwise.
    info: String,
}

/// A selection on the kept screen (viewport rows and columns of the mirror).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct KeptSel {
    anchor: (usize, usize),
    point: (usize, usize),
    all: bool,
}

impl KeptSel {
    /// The inclusive column range selected in `row` of a grid `cols` wide, if any.
    fn cols_in(&self, row: usize, cols: usize) -> Option<(usize, usize)> {
        let last = cols.saturating_sub(1);
        if self.all {
            return Some((0, last));
        }
        let (s, e) = if self.anchor <= self.point { (self.anchor, self.point) } else { (self.point, self.anchor) };
        if row < s.0 || row > e.0 {
            return None;
        }
        let c0 = if row == s.0 { s.1.min(last) } else { 0 };
        let c1 = if row == e.0 { e.1.min(last) } else { last };
        Some((c0, c1))
    }
}

/// How the events of `TermEvents` become [`RemoteTermEvent`]s: bounded, and kinds 6 and 7
/// only for a terminal that asked for them.
#[derive(Debug, Default)]
struct EventMap {
    notify: bool,
    last_progress: Option<Progress>,
    /// Where this poll's notification is in its output (a newer one replaces it).
    note_at: Option<usize>,
}

impl EventMap {
    fn begin(&mut self) {
        self.note_at = None;
    }

    /// Appends one `TermEvents`' events to `out`; true when one of them was the exit.
    fn take(&mut self, events: Vec<msg::TermEventW>, out: &mut Vec<RemoteTermEvent>) -> bool {
        let mut exited = false;
        for e in events {
            out.push(match e.kind {
                0 => RemoteTermEvent::Title(cut(e.text, TERM_TEXT_MAX)),
                1 => RemoteTermEvent::Bell,
                6 if self.notify => {
                    if e.title.len() + e.text.len() > TERM_TEXT_MAX {
                        continue;
                    }
                    let n = RemoteTermEvent::Notify { title: e.title, body: e.text };
                    match self.note_at {
                        Some(i) => out[i] = n,
                        None => {
                            self.note_at = Some(out.len());
                            out.push(n);
                        }
                    }
                    continue;
                }
                7 if self.notify => {
                    let p = match e.bytes {
                        0 => Progress::Clear,
                        1 => Progress::Working,
                        2 => Progress::Error,
                        4 => Progress::Paused,
                        _ => continue,
                    };
                    if self.last_progress == Some(p) {
                        continue;
                    }
                    self.last_progress = Some(p);
                    RemoteTermEvent::Progress(p)
                }
                2 => {
                    exited = true;
                    RemoteTermEvent::Exit(e.code)
                }
                3 => RemoteTermEvent::ClipboardStore(e.text),
                4 => RemoteTermEvent::ClipboardStoreBlocked { bytes: e.bytes.min(usize::MAX as u64) as usize },
                5 => match e.path {
                    Some(p) => RemoteTermEvent::CwdChanged(p),
                    None => continue,
                },
                _ => continue,
            });
        }
        exited
    }
}

/// `s` cut to at most `max` bytes at a character boundary.
fn cut(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut at = max;
        while !s.is_char_boundary(at) {
            at -= 1;
        }
        s.truncate(at);
    }
    s
}

fn color(c: ColorW) -> TermColor {
    match c {
        ColorW::Fg => TermColor::Foreground,
        ColorW::Bg => TermColor::Background,
        ColorW::Ansi(i) => TermColor::Ansi(i),
        ColorW::Indexed(i) => TermColor::Indexed(i),
        ColorW::Rgb(r, g, b) => TermColor::Rgb(r, g, b),
    }
}

fn mods_out(m: TermMods) -> u8 {
    m.shift as u8 | (m.ctrl as u8) << 1 | (m.alt as u8) << 2
}

fn button_out(b: MouseButton) -> u8 {
    match b {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
    }
}

impl RemoteTerminal {
    /// A terminal agent or a terminal with `notify` opens only on a server that lists
    /// `terminal-agents`; on any other (also one not connected yet) nothing is sent and the
    /// first `poll` reports [`RemoteTermEvent::Failed`] with [`NO_CAPABILITY`].
    pub fn spawn(conn: &Connection, cfg: RemoteTerminalConfig, waker: Waker) -> RemoteTerminal {
        let (agent_host, expect, gate, expect_launch) = match cfg.agent {
            Some(a) => (a.host, a.expect, Some(a.gate), msg::LaunchW(a.expect_launch)),
            None => (0, None, None, msg::LaunchW::default()),
        };
        let open = msg::OpenTerminal {
            shell: cfg.shell,
            args: cfg.args,
            cwd: cfg.cwd,
            env: cfg.env,
            cols: cfg.cols.max(2),
            rows: cfg.rows.max(1),
            scrollback: cfg.scrollback_lines.min(u32::MAX as usize) as u32,
            osc52: cfg.osc52 as u8,
            visibility: 0,
            agent_host,
            expect,
            gate,
            notify: cfg.notify,
            expect_launch,
            chat: cfg.chat,
            vault: cfg.vault.as_ref().map(|v| msg::VaultTermW { token: Opaque(v.token.clone().into_bytes()), names: v.names.clone() }),
        };
        RemoteTerminal::open_with(conn, open, cfg.vault.map(|v| v.streams), waker)
    }

    /// The terminal of an `OpenTerminal` message exactly as given ([`RemoteTerminal::spawn`]
    /// builds it from a config; the server's own checks are tested with messages a confused
    /// client could send). The capability rule of [`RemoteTerminal::spawn`] holds: a message
    /// with any terminal-agent field or `notify` is not sent to a server without
    /// `terminal-agents`. A message with `chat` is not sent to a server without
    /// `terminal-chat` (on its own; with `notify` both are needed): [`NO_CHAT_CAPABILITY`].
    /// Asked on every open: a channel is never replayed on another connection.
    /// The same for `vault` and `vault-terminals` ([`NO_VAULT_CAPABILITY`]); connections of such
    /// a terminal opened here are closed at once (only [`RemoteTerminal::spawn`] takes them).
    pub fn open(conn: &Connection, open: msg::OpenTerminal, waker: Waker) -> RemoteTerminal {
        RemoteTerminal::open_with(conn, open, None, waker)
    }

    fn open_with(conn: &Connection, open: msg::OpenTerminal, streams: Option<crate::vault_relay::TermAcceptor>, waker: Waker) -> RemoteTerminal {
        let wants = open.notify || open.agent_host != 0 || open.expect.is_some() || open.gate.is_some() || !open.expect_launch.0.is_empty();
        let no_agents = wants && !conn.server_has(ferrum_remote_proto::version::CAP_TERMINAL_AGENTS);
        let no_chat = open.chat && !conn.server_has(ferrum_remote_proto::version::CAP_TERMINAL_CHAT);
        let no_vault = open.vault.is_some() && !conn.server_has(ferrum_remote_proto::version::CAP_VAULT_TERMINALS);
        let refused = if no_vault {
            Some(NO_VAULT_CAPABILITY.to_string())
        } else {
            (no_agents || no_chat).then(|| if open.chat { NO_CHAT_CAPABILITY } else { NO_CAPABILITY }.to_string())
        };
        let (cols, rows, notify) = (open.cols.max(2), open.rows.max(1), open.notify);
        let osc52 = if open.osc52 == Osc52Policy::Allow as u8 { Osc52Policy::Allow } else { Osc52Policy::Deny };
        let chan = match streams {
            _ if refused.is_some() => Chan::detached(conn, waker),
            Some(s) => Chan::open_vault_terminal(conn, Msg::OpenTerminal(open), waker, s),
            None => Chan::open(conn, Msg::OpenTerminal(open), waker, None),
        };
        let mut mirror = RenderBuf::new();
        resize_buf(&mut mirror, cols as usize, rows as usize);
        RemoteTerminal {
            chan,
            mirror,
            pid: 0,
            exited: false,
            ended: false,
            kept: std::sync::Mutex::new(None),
            frame_gen: 0,
            osc52,
            visibility: Visibility::Visible,
            failed: false,
            events: EventMap { notify, ..EventMap::default() },
            title_wakes: false,
            refused,
            info: String::new(),
        }
    }

    /// Ends this terminal's Vault address while the terminal runs on (`None`: it was not opened).
    pub fn vault_closer(&self) -> Option<VaultTermCloser> {
        (!self.chan.is_detached()).then(|| VaultTermCloser { conn: std::sync::Arc::downgrade(&self.chan.conn.inner), chan: self.chan.id })
    }

    /// Shell pid inside the distro (0 until [`RemoteTermEvent::Started`]).
    pub fn pid(&self) -> u32 {
        self.pid
    }
    /// What the server reported it started (`Opened.info`, from [`RemoteTermEvent::Started`]
    /// on): for a terminal agent the real program, `exec` then the leading arguments, one per
    /// line; empty for an ordinary terminal.
    pub fn info(&self) -> &str {
        &self.info
    }
    pub fn is_exited(&self) -> bool {
        self.exited
    }
    /// Ends the session as a drop does (the channel closes and the server hangs the program up)
    /// but keeps the mirror: the screen stays readable, and nothing is sent any more. Never blocks; a second call does nothing.
    pub fn end(&mut self) {
        if !std::mem::replace(&mut self.ended, true) {
            self.chan.close();
        }
    }
    /// Has [`RemoteTerminal::end`] run?
    pub fn is_ended(&self) -> bool {
        self.ended
    }
    /// A message on the channel, unless the session was ended.
    fn send(&self, m: impl Into<Msg>) -> bool {
        !self.ended && self.chan.send(m)
    }
    /// Frames applied to the mirror so far (the remote counterpart of `Terminal::wake_count`).
    pub fn frames(&self) -> u64 {
        self.frame_gen
    }
    pub fn set_visibility(&mut self, v: Visibility) {
        if v != self.visibility {
            self.visibility = v;
            self.send(msg::TermVisibility { v: self.visibility_value() });
        }
    }

    /// `TermVisibility`'s value: 0 to 2 as [`Visibility`]; for a terminal with `notify`
    /// (opened only on a server with `terminal-agents`), hidden is 3 with title wakes and 4
    /// without.
    fn visibility_value(&self) -> u8 {
        match self.visibility {
            Visibility::Hidden if self.events.notify => {
                if self.title_wakes {
                    3
                } else {
                    4
                }
            }
            v => v as u8,
        }
    }

    /// Whether a hidden terminal wakes the window for a title (`Terminal::set_title_wakes`):
    /// for a terminal with `notify` only (an ordinary terminal sends nothing); sent while
    /// hidden, otherwise kept for the next hide.
    pub fn set_title_wakes(&mut self, on: bool) {
        if !self.events.notify || on == self.title_wakes {
            return;
        }
        self.title_wakes = on;
        if self.visibility == Visibility::Hidden {
            self.send(msg::TermVisibility { v: self.visibility_value() });
        }
    }
    pub fn visibility(&self) -> Visibility {
        self.visibility
    }
    pub fn set_palette(&self, p: Palette) {
        let c = |x: [u8; 4]| u32::from_le_bytes(x);
        let mut colors: Vec<u32> = p.ansi.iter().map(|x| c(*x)).collect();
        colors.push(c(p.fg));
        colors.push(c(p.bg));
        self.send(msg::TermPalette { colors });
    }
    pub fn osc52_policy(&self) -> Osc52Policy {
        self.osc52
    }
    pub fn set_osc52_policy(&mut self, p: Osc52Policy) {
        self.osc52 = p;
        self.send(msg::TermOsc52 { policy: p as u8 });
    }

    /// Apply received frames to the mirror; return the events. Acknowledges each frame.
    pub fn poll(&mut self) -> Vec<RemoteTermEvent> {
        let mut out = Vec::new();
        if let Some(why) = self.refused.take() {
            self.failed = true;
            self.exited = true;
            out.push(RemoteTermEvent::Failed(why));
        }
        let mut last_seq = None;
        self.events.begin();
        for m in self.chan.drain() {
            match m {
                Msg::Opened(o) => {
                    self.pid = o.pid;
                    self.info = o.info;
                    out.push(RemoteTermEvent::Started { pid: o.pid });
                }
                Msg::TermFrame(f) => {
                    last_seq = Some(f.seq);
                    self.apply(f);
                }
                Msg::TermEvents(e) => {
                    if self.events.take(e.events, &mut out) {
                        self.exited = true;
                    }
                }
                Msg::TermQueryReply(r) => {
                    self.chan.done(r.id);
                    out.push(RemoteTermEvent::Reply { id: r.id, text: r.text, text2: r.text2, flag: r.flag, span: r.span });
                }
                Msg::Error(e) => {
                    self.chan.done(e.id);
                    out.push(RemoteTermEvent::Reply { id: e.id, text: None, text2: None, flag: false, span: None });
                }
                Msg::ChannelError(e) => {
                    self.failed = true;
                    self.exited = true;
                    out.push(RemoteTermEvent::Failed(e.message));
                }
                _ => {}
            }
        }
        if let Some(seq) = last_seq {
            self.send(msg::TermAck { seq });
        }
        if !self.failed
            && let Some(r) = self.chan.dead()
        {
            self.failed = true;
            self.exited = true;
            out.push(RemoteTermEvent::Failed(r));
        }
        out
    }

    fn apply(&mut self, f: msg::TermFrame) {
        let (cols, rows) = ((f.cols as usize).clamp(1, 4096), (f.rows as usize).clamp(1, 4096));
        let m = &mut self.mirror;
        self.frame_gen += 1;
        if m.cols != cols || m.rows != rows {
            resize_buf(m, cols, rows);
        }
        for r in f.changed {
            let ri = r.index as usize;
            if ri >= rows {
                continue;
            }
            let row = &mut m.cells[ri * cols..(ri + 1) * cols];
            let res = decode_row(&r.cells.0, cols, |i, c| {
                row[i] = Cell {
                    ch: c.ch,
                    zerowidth: (!c.zerowidth.is_empty()).then(|| c.zerowidth.into_boxed_slice()),
                    fg: color(c.fg),
                    bg: color(c.bg),
                    flags: CellFlags::from_bits_truncate(c.flags),
                };
            });
            if res.is_err() {
                log::debug!("bad terminal row {ri}");
            }
            m.selection[ri] = r.selection.map(|(a, b)| (a as usize, b as usize));
            m.line_gen[ri] = self.frame_gen;
        }
        m.cursor.row = (f.cursor.0 as usize).min(rows - 1);
        m.cursor.col = (f.cursor.1 as usize).min(cols - 1);
        m.cursor.shape = match f.cursor.2 {
            1 => CursorShape::Underline,
            2 => CursorShape::Beam,
            3 => CursorShape::HollowBlock,
            _ => CursorShape::Block,
        };
        m.cursor.visible = f.cursor_visible;
        m.cursor.blinking = f.cursor_blinking;
        m.flags.alt_screen = f.flags & 1 != 0;
        m.flags.mouse_mode = f.flags & 2 != 0;
        m.flags.bracketed_paste = f.flags & 4 != 0;
        m.flags.app_cursor = f.flags & 8 != 0;
        m.flags.app_keypad = f.flags & 16 != 0;
        m.flags.focus_reporting = f.flags & 32 != 0;
        m.scroll_offset = f.scroll_offset as usize;
        m.total_lines = f.total_lines as usize;
        m.generation = self.frame_gen;
    }

    /// Copy the mirrored viewport into `buf` (rows whose generation differs). Same contract
    /// as `Terminal::snapshot`: returns true if anything changed since the previous
    /// snapshot into `buf`.
    pub fn snapshot(&self, buf: &mut RenderBuf) -> bool {
        let m = &self.mirror;
        let mut changed = false;
        if buf.cols != m.cols || buf.rows != m.rows {
            resize_buf(buf, m.cols, m.rows);
            buf.line_gen.iter_mut().for_each(|g| *g = u64::MAX);
            changed = true;
            buf.all_dirty = true;
        } else {
            buf.all_dirty = false;
        }
        for r in 0..m.rows {
            let d = buf.line_gen[r] != m.line_gen[r];
            buf.dirty[r] = d;
            if d {
                buf.cells[r * m.cols..(r + 1) * m.cols].clone_from_slice(&m.cells[r * m.cols..(r + 1) * m.cols]);
                buf.selection[r] = m.selection[r];
                buf.line_gen[r] = m.line_gen[r];
                changed = true;
            }
        }
        if buf.cursor != m.cursor || buf.flags != m.flags || buf.scroll_offset != m.scroll_offset || buf.total_lines != m.total_lines {
            changed = true;
        }
        buf.cursor = m.cursor;
        buf.flags = m.flags;
        buf.scroll_offset = m.scroll_offset;
        buf.total_lines = m.total_lines;
        if changed {
            buf.generation = m.generation;
        }
        // the kept screen's own selection, after the end
        if self.ended {
            let kept = self.kept.lock().unwrap_or_else(|e| e.into_inner()).as_deref().copied();
            for r in 0..m.rows {
                let want = kept.and_then(|k| k.cols_in(r, m.cols));
                if buf.selection[r] != want {
                    buf.selection[r] = want;
                    buf.dirty[r] = true;
                    changed = true;
                }
            }
            if changed {
                buf.generation = buf.generation.wrapping_add(1);
            }
        }
        changed
    }

    /// The text selected on the kept screen after [`RemoteTerminal::end`] (`None`:
    /// nothing is selected): the mirror's rows, each line without its trailing blanks.
    pub fn kept_selection_text(&self) -> Option<String> {
        let kept = self.kept.lock().unwrap_or_else(|e| e.into_inner()).as_deref().copied()?;
        let m = &self.mirror;
        let mut lines: Vec<String> = Vec::new();
        for r in 0..m.rows {
            let Some((c0, c1)) = kept.cols_in(r, m.cols) else { continue };
            let mut line = String::new();
            for c in &m.cells[r * m.cols + c0..=r * m.cols + c1] {
                if c.flags.contains(CellFlags::WIDE_SPACER) {
                    continue;
                }
                line.push(c.ch);
                if let Some(z) = &c.zerowidth {
                    line.extend(z.iter());
                }
            }
            lines.push(line.trim_end().to_string());
        }
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        Some(lines.join("\n"))
    }

    fn set_kept(&self, f: impl FnOnce(&mut Option<Box<KeptSel>>)) {
        f(&mut self.kept.lock().unwrap_or_else(|e| e.into_inner()));
    }

    pub fn write(&self, bytes: &[u8]) {
        self.send(msg::TermInput { bytes: Bytes(bytes.to_vec()), scroll_to_bottom: false });
    }
    pub fn try_write(&self, bytes: &[u8]) -> bool {
        // after `end` nothing is written: as `Terminal::try_write`
        if self.ended || self.chan.queued() > INPUT_CAP {
            return false;
        }
        self.write(bytes);
        true
    }
    pub fn input_backlog(&self) -> usize {
        self.chan.queued()
    }
    pub fn paste(&self, text: &str) {
        self.send(msg::TermPaste { text: text.to_string() });
    }
    pub fn key_input(&self, key: TermKey, mods: TermMods) -> bool {
        // (after `end`: nothing is sent, and the key is not consumed: as `Terminal::key_input`)
        if self.ended {
            return false;
        }
        let f = self.mirror.flags;
        let bytes = encode_key(key, mods, KeyModes { app_cursor: f.app_cursor, app_keypad: f.app_keypad });
        if bytes.is_empty() {
            return false;
        }
        self.send(msg::TermInput { bytes: Bytes(bytes), scroll_to_bottom: true });
        true
    }
    pub fn mouse_event(&self, ev: MouseEvent) -> bool {
        let (kind, button) = match ev.kind {
            MouseKind::Press(b) => (0, button_out(b)),
            MouseKind::Release(b) => (1, button_out(b)),
            MouseKind::Move(None) => (2, 0),
            MouseKind::Move(Some(b)) => (3, button_out(b)),
            MouseKind::ScrollUp => (4, 0),
            MouseKind::ScrollDown => (5, 0),
            MouseKind::ScrollLeft => (6, 0),
            MouseKind::ScrollRight => (7, 0),
        };
        let f = self.mirror.flags;
        // (after `end`: not consumed, so the app selects and scrolls its kept screen)
        let consumed = !self.ended && (f.mouse_mode || (f.alt_screen && matches!(ev.kind, MouseKind::ScrollUp | MouseKind::ScrollDown)));
        if consumed {
            self.send(msg::TermMouse { kind, button, row: ev.row as u32, col: ev.col as u32, mods: mods_out(ev.mods) });
        }
        consumed
    }
    pub fn focus(&self, focused: bool) {
        self.send(msg::TermFocus { focused });
    }
    pub fn resize(&self, cols: u16, rows: u16) {
        self.resize_px(cols, rows, 0, 0)
    }
    pub fn resize_px(&self, cols: u16, rows: u16, cell_w: u16, cell_h: u16) {
        self.send(msg::TermResize { cols, rows, cell_w, cell_h });
    }
    /// Size of the mirrored grid (follows a resize once the server's next frame arrives).
    pub fn size(&self) -> (usize, usize) {
        (self.mirror.cols, self.mirror.rows)
    }
    pub fn scroll(&self, delta_lines: i32) {
        self.send(msg::TermScroll { mode: 0, delta: delta_lines });
    }
    pub fn scroll_to_bottom(&self) {
        self.send(msg::TermScroll { mode: 1, delta: 0 });
    }
    pub fn scroll_to_top(&self) {
        self.send(msg::TermScroll { mode: 2, delta: 0 });
    }
    pub fn scroll_offset(&self) -> usize {
        self.mirror.scroll_offset
    }
    pub fn total_lines(&self) -> usize {
        self.mirror.total_lines
    }

    fn select(&self, op: u8, kind: SelectionKind, row: usize, col: usize, right_half: bool) {
        let kind = match kind {
            SelectionKind::Simple => 0,
            SelectionKind::Word => 1,
            SelectionKind::Line => 2,
            SelectionKind::Block => 3,
        };
        self.send(msg::TermSelect { op, kind, row: row as u32, col: col as u32, right_half });
    }
    // after `end` the selection is the kept screen's own ([`Self::kept_selection_text`])
    pub fn selection_start(&self, kind: SelectionKind, row: usize, col: usize, right_half: bool) {
        if self.ended {
            return self.set_kept(|k| *k = Some(Box::new(KeptSel { anchor: (row, col), point: (row, col), all: false })));
        }
        self.select(0, kind, row, col, right_half)
    }
    pub fn selection_update(&self, row: usize, col: usize, right_half: bool) {
        if self.ended {
            return self.set_kept(|k| {
                if let Some(k) = k {
                    k.point = (row, col);
                    k.all = false;
                }
            });
        }
        self.select(1, SelectionKind::Simple, row, col, right_half)
    }
    pub fn selection_end(&self) {
        self.select(2, SelectionKind::Simple, 0, 0, false)
    }
    pub fn selection_clear(&self) {
        if self.ended {
            return self.set_kept(|k| *k = None);
        }
        self.select(3, SelectionKind::Simple, 0, 0, false)
    }
    pub fn select_all(&self) {
        if self.ended {
            return self.set_kept(|k| *k = Some(Box::new(KeptSel { anchor: (0, 0), point: (0, 0), all: true })));
        }
        self.select(4, SelectionKind::Simple, 0, 0, false)
    }
    /// From the mirror: some visible row has a selection (after `end`: the kept screen's).
    pub fn has_selection(&self) -> bool {
        if self.ended {
            return self.kept.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        }
        self.mirror.selection.iter().any(|s| s.is_some())
    }

    fn query(&self, kind: u8, row: usize, col: usize, text: &str, backward: bool) -> u64 {
        let id = self.chan.conn.next_id();
        if self.chan.is_detached() || self.ended {
            // never opened (or ended): no deadline armed on a channel that does not exist (no answer)
            return id;
        }
        self.chan.request(id, msg::TermQuery { id, kind, row: row as u32, col: col as u32, text: text.to_string(), backward });
        id
    }
    /// Answer: `Reply { text: selected text, flag: has selection }`.
    pub fn request_selection_text(&self) -> u64 {
        self.query(0, 0, 0, "", false)
    }
    /// Answer: `Reply { text: uri }`.
    pub fn request_link_at(&self, row: usize, col: usize) -> u64 {
        self.query(1, row, col, "", false)
    }
    /// Answer: `Reply { text: uri, text2: visible text, flag: is OSC 8 }`.
    pub fn request_link_info_at(&self, row: usize, col: usize) -> u64 {
        self.query(2, row, col, "", false)
    }
    /// Answer: `Reply { span: Some((start line, start col, end line, end col)) }` or none.
    pub fn request_search(&self, query: &str, direction: SearchDirection) -> u64 {
        self.query(3, 0, 0, query, direction == SearchDirection::Backward)
    }
    pub fn search_clear(&self) {
        self.query(4, 0, 0, "", false);
    }
}

fn resize_buf(b: &mut RenderBuf, cols: usize, rows: usize) {
    b.cols = cols;
    b.rows = rows;
    b.cells.clear();
    b.cells.resize(cols * rows, Cell::default());
    b.line_gen = vec![0; rows];
    b.dirty = vec![true; rows];
    b.selection = vec![None; rows];
    b.all_dirty = true;
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_remote_proto::frame::CONTROL;
    use ferrum_remote_proto::msg::TermEventW;
    use ferrum_remote_proto::version::{CAP_TERMINAL_AGENTS, CAP_TERMINAL_CHAT, MIN_COMPATIBLE, PROTOCOL_VERSION};
    use ferrum_remote_proto::{Handler, Link, LinkOptions};
    use ferrum_term::Progress;
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    fn ev(kind: u8, text: &str, bytes: u64, title: &str) -> TermEventW {
        TermEventW { kind, text: text.into(), code: None, bytes, path: None, title: title.into() }
    }

    fn map(notify: bool, events: Vec<TermEventW>) -> Vec<RemoteTermEvent> {
        let mut m = EventMap { notify, ..EventMap::default() };
        let mut out = Vec::new();
        m.begin();
        m.take(events, &mut out);
        out
    }

    #[test]
    fn an_unknown_event_kind_is_skipped() {
        let out = map(true, vec![ev(0, "t", 0, ""), ev(9, "zq7canary-screen", 0, "x"), ev(8, "", 0, ""), ev(255, "", 0, ""), ev(1, "", 0, "")]);
        assert_eq!(out, vec![RemoteTermEvent::Title("t".into()), RemoteTermEvent::Bell]);
    }

    #[test]
    fn kind_6_becomes_notify() {
        let out = map(true, vec![ev(6, "build finished, waiting for input", 0, "Gemini")]);
        assert_eq!(out, vec![RemoteTermEvent::Notify { title: "Gemini".into(), body: "build finished, waiting for input".into() }]);
    }

    /// An ordinary terminal (it did not ask for `notify`) never reports a notification or a
    /// progress state, whatever the server sends.
    #[test]
    fn kinds_6_and_7_are_skipped_for_a_terminal_that_did_not_ask() {
        let out = map(false, vec![ev(6, "zq7canary-screen", 0, "t"), ev(7, "", 1, ""), ev(0, "title", 0, "")]);
        assert_eq!(out, vec![RemoteTermEvent::Title("title".into())]);
    }

    #[test]
    fn kind_7_becomes_progress_on_change_only() {
        let out = map(true, vec![ev(7, "", 1, ""), ev(7, "", 1, ""), ev(7, "", 2, ""), ev(7, "", 4, ""), ev(7, "", 4, ""), ev(7, "", 0, ""), ev(7, "", 3, ""), ev(7, "", 1 << 40, "")]);
        assert_eq!(
            out,
            vec![
                RemoteTermEvent::Progress(Progress::Working),
                RemoteTermEvent::Progress(Progress::Error),
                RemoteTermEvent::Progress(Progress::Paused),
                RemoteTermEvent::Progress(Progress::Clear),
            ]
        );
    }

    /// A flood of notifications in one poll is one event, the newest (as `ferrum-term` keeps one
    /// pending), also across several `TermEvents` messages.
    #[test]
    fn a_flood_of_notifications_is_one_notify() {
        let mut m = EventMap { notify: true, ..EventMap::default() };
        let mut out = Vec::new();
        m.begin();
        m.take((0..10_000).map(|i| ev(6, &format!("n{i}"), 0, "")).collect(), &mut out);
        m.take(vec![ev(1, "", 0, ""), ev(6, "last", 0, "T")], &mut out);
        assert_eq!(out, vec![RemoteTermEvent::Notify { title: "T".into(), body: "last".into() }, RemoteTermEvent::Bell]);
        // the next poll starts afresh
        let mut out = Vec::new();
        m.begin();
        m.take(vec![ev(6, "again", 0, "")], &mut out);
        assert_eq!(out, vec![RemoteTermEvent::Notify { title: String::new(), body: "again".into() }]);
    }

    /// The local path's bound (`ferrum-term`: at most 4096 bytes of title and body together)
    /// holds on the wire: a longer notification is dropped whole, never cut and shown.
    #[test]
    fn an_oversized_notification_is_dropped_whole() {
        let ok = "a".repeat(TERM_TEXT_MAX - 1);
        let out = map(true, vec![ev(6, &ok, 0, "t")]);
        assert_eq!(out, vec![RemoteTermEvent::Notify { title: "t".into(), body: ok.clone() }]);
        let out = map(true, vec![ev(6, &ok, 0, "tt"), ev(6, &"b".repeat(1 << 20), 0, ""), ev(6, "", 0, &"c".repeat(TERM_TEXT_MAX + 1))]);
        // 2 + 4095, a mebibyte of body, 4097 of title: each dropped
        assert_eq!(out, Vec::new());
    }

    /// A title longer than the local path keeps (4096 bytes) is cut there, at a character
    /// boundary.
    #[test]
    fn a_long_title_is_cut_at_the_local_bound() {
        let long = format!("{}é{}", "a".repeat(TERM_TEXT_MAX - 1), "z".repeat(1 << 16));
        let out = map(false, vec![ev(0, &long, 0, "")]);
        assert_eq!(out, vec![RemoteTermEvent::Title("a".repeat(TERM_TEXT_MAX - 1))]);
        let short = "é".repeat(10);
        assert_eq!(map(false, vec![ev(0, &short, 0, "")]), vec![RemoteTermEvent::Title(short)]);
    }

    // ---- against a minimal server: what each kind of server receives ----------------------

    /// Answers `Hello` with `Welcome` (announcing `caps`) and records every message of a
    /// service channel.
    struct MiniServer {
        caps: Vec<String>,
        got: Mutex<Vec<Msg>>,
    }

    impl Handler for MiniServer {
        fn message(&self, link: &Link, chan: u32, m: Msg, size: u32) {
            link.consumed(chan, size);
            match m {
                Msg::Hello(_) => {
                    link.send(
                        CONTROL,
                        &Msg::Welcome(msg::Welcome {
                            proto: PROTOCOL_VERSION,
                            min_compat: MIN_COMPATIBLE,
                            build_id: "mini".into(),
                            version: "0".into(),
                            caps: self.caps.clone(),
                            pid: 0,
                            arch: "x86_64".into(),
                            os: "test".into(),
                        }),
                    );
                }
                Msg::Ping(p) => {
                    link.send(chan, &Msg::Pong(msg::Pong { id: p.id, payload: p.payload }));
                }
                m if chan != CONTROL => self.got.lock().unwrap().push(m),
                _ => {}
            }
        }
        fn closed(&self, _reason: &str) {}
    }

    struct Pair {
        conn: Connection,
        server: Arc<MiniServer>,
        _link: Link,
    }

    fn connect(caps: &[&str]) -> Pair {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (s, _) = l.accept().unwrap();
        let server = Arc::new(MiniServer { caps: caps.iter().map(|c| c.to_string()).collect(), got: Mutex::new(Vec::new()) });
        let link = Link::start(s.try_clone().unwrap(), s, server.clone(), LinkOptions::default()).unwrap();
        let conn = Connection::over_stream(c.try_clone().unwrap(), c, Arc::new(|| {}), "mini").unwrap();
        let t = Instant::now();
        while !conn.is_connected() {
            conn.poll();
            assert!(t.elapsed() < Duration::from_secs(10), "no handshake");
            std::thread::sleep(Duration::from_millis(5));
        }
        Pair { conn, server, _link: link }
    }

    /// Waits until the server got `n` messages (and a little more, to see nothing else comes).
    fn got(p: &Pair, n: usize) -> Vec<Msg> {
        let t = Instant::now();
        while p.server.got.lock().unwrap().len() < n {
            assert!(t.elapsed() < Duration::from_secs(10), "server got {:?}", p.server.got.lock().unwrap());
            std::thread::sleep(Duration::from_millis(5));
        }
        // a ping round trip: everything sent before it has arrived
        assert!(p.conn.ping_blocking(1, Duration::from_secs(5)).is_some());
        p.server.got.lock().unwrap().clone()
    }

    fn agent_cfg() -> RemoteTerminalConfig {
        RemoteTerminalConfig {
            shell: Some("gemini".into()),
            cwd: Some(RemotePath::parse("/home/u/p").unwrap()),
            notify: true,
            agent: Some(RemoteTermAgent {
                host: 3,
                expect: Some(RemotePath::parse("/usr/bin/gemini").unwrap()),
                expect_launch: vec![Bytes(b"/usr/bin/node".to_vec()), Bytes(b"/usr/lib/gemini/index.js".to_vec())],
                gate: msg::AgentGateW { tag: "term:gemini terminal 00".into(), accepted: Some(Bytes(vec![1; 32])), once: false, decision: 0 },
            }),
            ..RemoteTerminalConfig::default()
        }
    }

    /// A server without the capability never receives a terminal agent: an older server would
    /// read the record without the trailing fields and start `shell` as a plain terminal, with
    /// none of the agent rules. Nothing is sent; the terminal fails with the reason.
    #[test]
    fn an_agent_terminal_is_never_sent_to_a_server_without_the_capability() {
        let p = connect(&["terminal"]);
        for cfg in [agent_cfg(), RemoteTerminalConfig { agent: None, ..agent_cfg() }] {
            let mut t = RemoteTerminal::spawn(&p.conn, cfg, Arc::new(|| {}));
            t.set_visibility(Visibility::Hidden);
            t.set_title_wakes(true);
            t.write(b"x");
            t.request_selection_text();
            let evs = t.poll();
            assert_eq!(evs, vec![RemoteTermEvent::Failed(NO_CAPABILITY.into())]);
            assert!(t.is_exited());
            assert!(t.poll().is_empty(), "reported once");
        }
        assert_eq!(got(&p, 0), Vec::<Msg>::new());
        assert_eq!(NO_CAPABILITY, "Reconnect to update the Ferrum server to use terminal agents here.");
    }

    /// A server without `vault-terminals` never hears of a Vault terminal (it would start a
    /// plain one and leave the user without the check); nothing is sent, the reason is said.
    #[test]
    fn a_vault_terminal_is_never_sent_to_a_server_without_the_capability() {
        let p = connect(&["terminal", CAP_TERMINAL_AGENTS, "vault-relay"]);
        let (tx, rx) = crossbeam_channel::unbounded();
        let cfg = RemoteTerminalConfig { vault: Some(RemoteTermVault { token: "zq7token".into(), names: vec![("FERRUM_VAULT_URL".into(), String::new())], streams: tx }), ..Default::default() };
        assert!(!format!("{cfg:?}").contains("zq7token"));
        let mut t = RemoteTerminal::spawn(&p.conn, cfg, Arc::new(|| {}));
        assert!(t.vault_closer().is_none());
        assert_eq!(t.poll(), vec![RemoteTermEvent::Failed(NO_VAULT_CAPABILITY.into())]);
        assert_eq!(got(&p, 0), Vec::<Msg>::new());
        assert!(rx.recv_timeout(Duration::from_secs(5)).is_err_and(|e| e.is_disconnected()), "no sender is kept");
    }

    #[test]
    fn a_server_with_the_capability_receives_the_agent_fields() {
        let p = connect(&["terminal", CAP_TERMINAL_AGENTS]);
        let t = RemoteTerminal::spawn(&p.conn, agent_cfg(), Arc::new(|| {}));
        let m = got(&p, 1);
        let Msg::OpenTerminal(o) = &m[0] else { panic!("{m:?}") };
        assert_eq!((o.agent_host, o.notify), (3, true));
        assert_eq!(o.expect, Some(RemotePath::parse("/usr/bin/gemini").unwrap()));
        assert_eq!(o.gate.as_ref().map(|g| g.tag.as_str()), Some("term:gemini terminal 00"));
        // the whole launch prefix the user was shown
        assert_eq!(o.expect_launch, msg::LaunchW(vec![Bytes(b"/usr/bin/node".to_vec()), Bytes(b"/usr/lib/gemini/index.js".to_vec())]));
        drop(t);
    }

    /// (Terminal in chat) The `OpenTerminal` of a terminal in a chat, as the client
    /// builds it (`notify` as given).
    fn chat_open(notify: bool) -> msg::OpenTerminal {
        msg::OpenTerminal {
            shell: None,
            args: Vec::new(),
            cwd: Some(RemotePath::parse("/home/u/p").unwrap()),
            env: Vec::new(),
            cols: 80,
            rows: 24,
            scrollback: 1000,
            osc52: Osc52Policy::Deny as u8,
            visibility: 0,
            agent_host: 0,
            expect: None,
            gate: None,
            notify,
            expect_launch: msg::LaunchW::default(),
            chat: true,
            vault: None,
        }
    }

    /// A terminal in a chat is never sent to a server without
    /// `terminal-chat`, whatever else it lists: such a server (protocol 19) would not read the
    /// trailing field and would start a plain terminal, with `FERRUM_REMOTE` and its own
    /// `FERRUM_` names. The check is `open`'s own (the message as given), not only `spawn`'s.
    #[test]
    fn a_chat_terminal_is_never_sent_to_a_server_without_terminal_chat() {
        let p = connect(&["terminal", CAP_TERMINAL_AGENTS]);
        for notify in [true, false] {
            let mut t = RemoteTerminal::open(&p.conn, chat_open(notify), Arc::new(|| {}));
            t.set_visibility(Visibility::Hidden);
            t.write(b"x");
            assert_eq!(t.poll(), vec![RemoteTermEvent::Failed("Reconnect to update the Ferrum server to use Terminal here.".into())], "notify {notify}");
            assert!(t.is_exited());
            assert!(t.poll().is_empty(), "reported once");
        }
        // and as `spawn` builds it from a config
        let cfg = RemoteTerminalConfig { notify: true, chat: true, ..RemoteTerminalConfig::default() };
        let mut t = RemoteTerminal::spawn(&p.conn, cfg, Arc::new(|| {}));
        assert_eq!(t.poll(), vec![RemoteTermEvent::Failed(NO_CHAT_CAPABILITY.into())]);
        assert_eq!(got(&p, 0), Vec::<Msg>::new());
    }

    /// `chat` is its own check, not folded into `terminal-agents`'s:
    /// with `notify` both capabilities are needed; without `notify`, `terminal-chat` alone.
    #[test]
    fn a_chat_terminal_with_notify_needs_both_capabilities() {
        let p = connect(&["terminal", CAP_TERMINAL_CHAT]);
        let mut t = RemoteTerminal::open(&p.conn, chat_open(true), Arc::new(|| {}));
        assert_eq!(t.poll(), vec![RemoteTermEvent::Failed("Reconnect to update the Ferrum server to use Terminal here.".into())]);
        assert_eq!(got(&p, 0), Vec::<Msg>::new());
        let t2 = RemoteTerminal::open(&p.conn, chat_open(false), Arc::new(|| {}));
        let m = got(&p, 1);
        let Msg::OpenTerminal(o) = &m[0] else { panic!("{m:?}") };
        assert!(o.chat && !o.notify);
        drop((t, t2));
    }

    /// A server with both capabilities receives the chat terminal as built.
    #[test]
    fn a_server_with_terminal_chat_receives_the_chat_terminal() {
        let p = connect(&["terminal", CAP_TERMINAL_AGENTS, CAP_TERMINAL_CHAT]);
        let t = RemoteTerminal::open(&p.conn, chat_open(true), Arc::new(|| {}));
        let m = got(&p, 1);
        let Msg::OpenTerminal(o) = &m[0] else { panic!("{m:?}") };
        assert_eq!(o, &chat_open(true));
        drop(t);
    }

    /// An ordinary terminal sends what it sent before, on any server: no agent fields, no
    /// `notify`, and only the visibility values 0 to 2 (`set_title_wakes` sends nothing).
    #[test]
    fn a_plain_terminal_sends_what_it_sent_before() {
        for caps in [&["terminal"][..], &["terminal", CAP_TERMINAL_AGENTS][..]] {
            let p = connect(caps);
            let mut t = RemoteTerminal::spawn(&p.conn, RemoteTerminalConfig::default(), Arc::new(|| {}));
            t.set_visibility(Visibility::Hidden);
            t.set_title_wakes(true);
            t.set_visibility(Visibility::Throttled);
            t.set_title_wakes(false);
            t.set_visibility(Visibility::Hidden);
            let m = got(&p, 4);
            let Msg::OpenTerminal(o) = &m[0] else { panic!("{m:?}") };
            assert_eq!((o.agent_host, &o.expect, &o.gate, o.notify), (0, &None, &None, false));
            // Nor a launch vector
            assert_eq!(o.expect_launch, msg::LaunchW::default());
            let vis: Vec<u8> = m[1..].iter().map(|m| if let Msg::TermVisibility(v) = m { v.v } else { panic!("{m:?}") }).collect();
            assert_eq!(vis, vec![2, 1, 2], "{caps:?}");
        }
    }

    /// A frame of a 10 x 3 screen whose row 1 reads `text` (the rest blank), with mouse reporting
    /// and focus events on.
    fn frame_with(text: &str) -> msg::TermFrame {
        use ferrum_remote_proto::term::{CellRef, encode_row};
        let row = |t: &str| {
            let cells: Vec<CellRef<'_>> = t.chars().map(|ch| CellRef { ch, zerowidth: &[], fg: ColorW::Fg, bg: ColorW::Bg, flags: 0 }).collect();
            let mut out = Vec::new();
            encode_row(&cells, &mut out);
            msg::TermRowW { index: 0, selection: None, cells: Bytes(out) }
        };
        let rows = vec![msg::TermRowW { index: 0, ..row("") }, msg::TermRowW { index: 1, ..row(text) }, msg::TermRowW { index: 2, ..row("") }];
        msg::TermFrame { seq: 1, cols: 10, rows: 3, all: true, cursor: (0, 0, 0), cursor_visible: true, cursor_blinking: false, flags: 2 | 32, scroll_offset: 0, total_lines: 3, changed: rows }
    }

    /// As `Terminal::end` (ferrum-term `nothing_reaches_the_process_after_end`): after
    /// `end` nothing more reaches the host (no input, paste, key, mouse, focus, size, scroll,
    /// selection or query), a key or a mouse report is not consumed, and the kept screen stays:
    /// it is selected and its text read here, from the mirror.
    #[test]
    fn after_the_end_nothing_is_sent_and_the_kept_screen_is_selected_here() {
        let p = connect(&["terminal", CAP_TERMINAL_AGENTS]);
        let mut t = RemoteTerminal::spawn(&p.conn, agent_cfg(), Arc::new(|| {}));
        t.apply(frame_with("kept zq"));
        assert_eq!(got(&p, 1).len(), 1, "the open only");
        t.end();
        t.end();
        assert!(t.is_ended());
        t.write(b"zq1");
        assert!(!t.try_write(b"zq2"), "try_write after end");
        t.paste("zq3");
        assert!(!t.key_input(TermKey::Up, TermMods::NONE), "a key after end");
        let ev = MouseEvent { kind: MouseKind::Press(MouseButton::Left), row: 1, col: 1, mods: TermMods::NONE };
        assert!(!t.mouse_event(ev), "a mouse report after end");
        t.focus(true);
        t.resize_px(40, 10, 8, 16);
        t.set_visibility(Visibility::Hidden);
        t.set_title_wakes(true);
        t.scroll(-3);
        t.scroll_to_top();
        t.request_search("zq", SearchDirection::Forward);
        // the kept screen's own selection
        assert!(!t.has_selection());
        t.select_all();
        assert!(t.has_selection());
        let mut buf = RenderBuf::new();
        assert!(t.snapshot(&mut buf));
        assert_eq!(buf.selection, vec![Some((0, 9)); 3], "the whole kept screen is painted as selected");
        assert!(!t.snapshot(&mut buf), "nothing changed since");
        assert_eq!(t.kept_selection_text().as_deref(), Some("\nkept zq"));
        t.selection_start(SelectionKind::Simple, 1, 2, false);
        t.selection_update(1, 5, false);
        t.selection_end();
        assert_eq!(t.kept_selection_text().as_deref(), Some("pt z"));
        assert!(t.snapshot(&mut buf));
        assert_eq!(buf.selection, vec![None, Some((2, 5)), None]);
        t.selection_clear();
        assert_eq!(t.kept_selection_text(), None);
        t.request_selection_text();
        // the server got the open and the end's close of the channel (it hangs the program up),
        // and nothing after it
        let m = got(&p, 2);
        assert_eq!(m.len(), 2, "{m:?}");
        assert!(matches!(m[0], Msg::OpenTerminal(_)) && matches!(m[1], Msg::Close(_)), "{m:?}");
    }

    /// A terminal agent's title wakes travel as `TermVisibility` 3 / 4 (hidden with / without
    /// title wakes), only while it is hidden; shown, the value is kept for the next hide.
    #[test]
    fn title_wakes_are_sent_as_hidden_with_or_without() {
        let p = connect(&["terminal", CAP_TERMINAL_AGENTS]);
        let mut t = RemoteTerminal::spawn(&p.conn, agent_cfg(), Arc::new(|| {}));
        t.set_visibility(Visibility::Hidden);
        t.set_title_wakes(true);
        t.set_title_wakes(true);
        t.set_title_wakes(false);
        t.set_visibility(Visibility::Visible);
        t.set_title_wakes(true);
        t.set_visibility(Visibility::Hidden);
        let m = got(&p, 6);
        let vis: Vec<u8> = m[1..].iter().map(|m| if let Msg::TermVisibility(v) = m { v.v } else { panic!("{m:?}") }).collect();
        assert_eq!(vis, vec![4, 3, 4, 0, 3]);
    }
}

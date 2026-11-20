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
use ferrum_remote_proto::msg::{self, Msg};
use ferrum_remote_proto::term::{ColorW, decode_row};
use ferrum_remote_proto::wire::Bytes;
use ferrum_remote_proto::RemotePath;
use ferrum_term::{
    Cell, CellFlags, CursorShape, KeyModes, MouseButton, MouseEvent, MouseKind, Osc52Policy, Palette, RenderBuf, SearchDirection, SelectionKind,
    TermColor, TermKey, TermMods, Visibility, encode_key,
};

/// Input queued beyond this is refused by `try_write` (the local terminal's cap).
pub const INPUT_CAP: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct RemoteTerminalConfig {
    pub shell: Option<String>,
    pub args: Vec<String>,
    pub cwd: Option<RemotePath>,
    pub env: Vec<(String, String)>,
    pub cols: u16,
    pub rows: u16,
    pub scrollback_lines: usize,
    pub osc52: Osc52Policy,
}

impl Default for RemoteTerminalConfig {
    /// As `TerminalConfig::default()`: the server's default shell, 80x24, 10 000 lines of
    /// scrollback, OSC 52 denied.
    fn default() -> Self {
        RemoteTerminalConfig { shell: None, args: Vec::new(), cwd: None, env: Vec::new(), cols: 80, rows: 24, scrollback_lines: 10_000, osc52: Osc52Policy::Deny }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteTermEvent {
    /// The shell is running (`pid` inside the distro).
    Started { pid: u32 },
    Title(String),
    Bell,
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
    frame_gen: u64,
    osc52: Osc52Policy,
    visibility: Visibility,
    failed: bool,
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
    pub fn spawn(conn: &Connection, cfg: RemoteTerminalConfig, waker: Waker) -> RemoteTerminal {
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
        };
        let chan = Chan::open(conn, Msg::OpenTerminal(open), waker, None);
        let mut mirror = RenderBuf::new();
        resize_buf(&mut mirror, cfg.cols.max(2) as usize, cfg.rows.max(1) as usize);
        RemoteTerminal { chan, mirror, pid: 0, exited: false, frame_gen: 0, osc52: cfg.osc52, visibility: Visibility::Visible, failed: false }
    }

    /// Shell pid inside the distro (0 until [`RemoteTermEvent::Started`]).
    pub fn pid(&self) -> u32 {
        self.pid
    }
    pub fn is_exited(&self) -> bool {
        self.exited
    }
    /// Frames applied to the mirror so far (the remote counterpart of `Terminal::wake_count`).
    pub fn frames(&self) -> u64 {
        self.frame_gen
    }
    pub fn set_visibility(&mut self, v: Visibility) {
        if v != self.visibility {
            self.visibility = v;
            self.chan.send(msg::TermVisibility { v: v as u8 });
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
        self.chan.send(msg::TermPalette { colors });
    }
    pub fn osc52_policy(&self) -> Osc52Policy {
        self.osc52
    }
    pub fn set_osc52_policy(&mut self, p: Osc52Policy) {
        self.osc52 = p;
        self.chan.send(msg::TermOsc52 { policy: p as u8 });
    }

    /// Apply received frames to the mirror; return the events. Acknowledges each frame.
    pub fn poll(&mut self) -> Vec<RemoteTermEvent> {
        let mut out = Vec::new();
        let mut last_seq = None;
        for m in self.chan.drain() {
            match m {
                Msg::Opened(o) => {
                    self.pid = o.pid;
                    out.push(RemoteTermEvent::Started { pid: o.pid });
                }
                Msg::TermFrame(f) => {
                    last_seq = Some(f.seq);
                    self.apply(f);
                }
                Msg::TermEvents(e) => {
                    for e in e.events {
                        out.push(match e.kind {
                            0 => RemoteTermEvent::Title(e.text),
                            1 => RemoteTermEvent::Bell,
                            2 => {
                                self.exited = true;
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
            self.chan.send(msg::TermAck { seq });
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
        changed
    }

    pub fn write(&self, bytes: &[u8]) {
        self.chan.send(msg::TermInput { bytes: Bytes(bytes.to_vec()), scroll_to_bottom: false });
    }
    pub fn try_write(&self, bytes: &[u8]) -> bool {
        if self.chan.queued() > INPUT_CAP {
            return false;
        }
        self.write(bytes);
        true
    }
    pub fn input_backlog(&self) -> usize {
        self.chan.queued()
    }
    pub fn paste(&self, text: &str) {
        self.chan.send(msg::TermPaste { text: text.to_string() });
    }
    pub fn key_input(&self, key: TermKey, mods: TermMods) -> bool {
        let f = self.mirror.flags;
        let bytes = encode_key(key, mods, KeyModes { app_cursor: f.app_cursor, app_keypad: f.app_keypad });
        if bytes.is_empty() {
            return false;
        }
        self.chan.send(msg::TermInput { bytes: Bytes(bytes), scroll_to_bottom: true });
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
        let consumed = f.mouse_mode || (f.alt_screen && matches!(ev.kind, MouseKind::ScrollUp | MouseKind::ScrollDown));
        if consumed {
            self.chan.send(msg::TermMouse { kind, button, row: ev.row as u32, col: ev.col as u32, mods: mods_out(ev.mods) });
        }
        consumed
    }
    pub fn focus(&self, focused: bool) {
        self.chan.send(msg::TermFocus { focused });
    }
    pub fn resize(&self, cols: u16, rows: u16) {
        self.resize_px(cols, rows, 0, 0)
    }
    pub fn resize_px(&self, cols: u16, rows: u16, cell_w: u16, cell_h: u16) {
        self.chan.send(msg::TermResize { cols, rows, cell_w, cell_h });
    }
    /// Size of the mirrored grid (follows a resize once the server's next frame arrives).
    pub fn size(&self) -> (usize, usize) {
        (self.mirror.cols, self.mirror.rows)
    }
    pub fn scroll(&self, delta_lines: i32) {
        self.chan.send(msg::TermScroll { mode: 0, delta: delta_lines });
    }
    pub fn scroll_to_bottom(&self) {
        self.chan.send(msg::TermScroll { mode: 1, delta: 0 });
    }
    pub fn scroll_to_top(&self) {
        self.chan.send(msg::TermScroll { mode: 2, delta: 0 });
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
        self.chan.send(msg::TermSelect { op, kind, row: row as u32, col: col as u32, right_half });
    }
    pub fn selection_start(&self, kind: SelectionKind, row: usize, col: usize, right_half: bool) {
        self.select(0, kind, row, col, right_half)
    }
    pub fn selection_update(&self, row: usize, col: usize, right_half: bool) {
        self.select(1, SelectionKind::Simple, row, col, right_half)
    }
    pub fn selection_end(&self) {
        self.select(2, SelectionKind::Simple, 0, 0, false)
    }
    pub fn selection_clear(&self) {
        self.select(3, SelectionKind::Simple, 0, 0, false)
    }
    pub fn select_all(&self) {
        self.select(4, SelectionKind::Simple, 0, 0, false)
    }
    /// From the mirror: some visible row has a selection.
    pub fn has_selection(&self) -> bool {
        self.mirror.selection.iter().any(|s| s.is_some())
    }

    fn query(&self, kind: u8, row: usize, col: usize, text: &str, backward: bool) -> u64 {
        let id = self.chan.conn.next_id();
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

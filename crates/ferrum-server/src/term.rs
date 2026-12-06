//! Terminals (the `OpenTerminal` channel).
//!
//! The hosted `Terminal` parses output into its grid at full speed. A frame (the rows whose
//! content changed since the previous frame, from `RenderBuf`'s dirty tracking, run-length
//! encoded) is taken only while fewer than two frames are unacknowledged by the client:
//! under a flood (`yes`) the grid absorbs everything in between, so nothing queues and
//! the client gets the newest screen as fast as it can paint, never a backlog.

use crate::host::{Cx, Service};
use ferrum_remote_proto::msg::{self, Msg, TermEventW, TermRowW, code};
use ferrum_remote_proto::term::{CellRef, ColorW, encode_row};
use ferrum_remote_proto::wire::Bytes;
use ferrum_term::{
    CursorShape, MouseButton, MouseEvent, MouseKind, Osc52Policy, Palette, RenderBuf, SearchDirection, SelectionKind, TermColor, TermEvent,
    TermMods, Terminal, TerminalConfig, Visibility,
};
use std::time::Duration;

const MAX_UNACKED: u64 = 2;

pub struct TermSvc {
    t: Option<Terminal>,
    buf: RenderBuf,
    seq: u64,
    acked: u64,
}

pub fn color(c: TermColor) -> ColorW {
    match c {
        TermColor::Foreground => ColorW::Fg,
        TermColor::Background => ColorW::Bg,
        TermColor::Ansi(i) => ColorW::Ansi(i),
        TermColor::Indexed(i) => ColorW::Indexed(i),
        TermColor::Rgb(r, g, b) => ColorW::Rgb(r, g, b),
    }
}

fn visibility(v: u8) -> Visibility {
    match v {
        1 => Visibility::Throttled,
        2 => Visibility::Hidden,
        _ => Visibility::Visible,
    }
}

fn mods(m: u8) -> TermMods {
    TermMods { shift: m & 1 != 0, ctrl: m & 2 != 0, alt: m & 4 != 0 }
}

fn button(b: u8) -> MouseButton {
    match b {
        1 => MouseButton::Middle,
        2 => MouseButton::Right,
        _ => MouseButton::Left,
    }
}

impl TermSvc {
    pub fn open(cx: &Cx, o: msg::OpenTerminal) -> Result<TermSvc, (u16, String)> {
        let cwd = o.cwd.as_ref().map(|c| c.to_native()).filter(|c| c.is_dir());
        // The login environment is the base (when already captured: a terminal runs the
        // user's shell, which reads the rc files itself); the client's variables win.
        let login = crate::loginenv::wait(std::time::Duration::ZERO).map_or(&[][..], |l| l.vars.as_slice());
        let mut env: Vec<(String, String)> = login.iter().filter(|(k, _)| !o.env.iter().any(|(c, _)| c == k)).cloned().collect();
        env.extend(o.env.iter().cloned());
        env.push(("FERRUM_REMOTE".into(), "1".into()));
        let cfg = TerminalConfig {
            shell: o.shell.clone(),
            args: o.args.clone(),
            cwd,
            env,
            notify: false,
            die_with_parent: false,
            cols: o.cols,
            rows: o.rows,
            scrollback_lines: (o.scrollback as usize).min(100_000),
            osc52: if o.osc52 == 1 { Osc52Policy::Allow } else { Osc52Policy::Deny },
        };
        let t = Terminal::spawn(cfg, cx.waker.clone()).map_err(|e| (code::IO, format!("cannot start the shell: {e:#}")))?;
        t.set_visibility(visibility(o.visibility));
        Ok(TermSvc { t: Some(t), buf: RenderBuf::new(), seq: 0, acked: 0 })
    }

    pub fn pid(&self) -> u32 {
        self.t.as_ref().map_or(0, |t| t.pid())
    }

    fn frame(&mut self, cx: &Cx) {
        let Some(t) = &self.t else { return };
        if self.seq - self.acked >= MAX_UNACKED {
            return;
        }
        if !t.snapshot(&mut self.buf) {
            return;
        }
        let b = &self.buf;
        let mut changed = Vec::new();
        let mut cells: Vec<CellRef> = Vec::with_capacity(b.cols);
        for r in 0..b.rows {
            if !b.all_dirty && !b.dirty.get(r).copied().unwrap_or(true) {
                continue;
            }
            cells.clear();
            cells.extend(b.row(r).iter().map(|c| CellRef {
                ch: c.ch,
                zerowidth: c.zerowidth.as_deref().unwrap_or(&[]),
                fg: color(c.fg),
                bg: color(c.bg),
                flags: c.flags.bits(),
            }));
            let mut enc = Vec::with_capacity(b.cols + 16);
            encode_row(&cells, &mut enc);
            let selection = b.selection.get(r).copied().flatten().map(|(a, z)| (a.min(u16::MAX as usize) as u16, z.min(u16::MAX as usize) as u16));
            changed.push(TermRowW { index: r as u16, selection, cells: Bytes(enc) });
        }
        let f = b.flags;
        let flags = f.alt_screen as u8
            | (f.mouse_mode as u8) << 1
            | (f.bracketed_paste as u8) << 2
            | (f.app_cursor as u8) << 3
            | (f.app_keypad as u8) << 4
            | (f.focus_reporting as u8) << 5;
        let shape = match b.cursor.shape {
            CursorShape::Block => 0,
            CursorShape::Underline => 1,
            CursorShape::Beam => 2,
            CursorShape::HollowBlock => 3,
        };
        self.seq += 1;
        cx.send(msg::TermFrame {
            seq: self.seq,
            cols: b.cols.min(u16::MAX as usize) as u16,
            rows: b.rows.min(u16::MAX as usize) as u16,
            all: b.all_dirty,
            cursor: (b.cursor.row.min(u16::MAX as usize) as u16, b.cursor.col.min(u16::MAX as usize) as u16, shape),
            cursor_visible: b.cursor.visible,
            cursor_blinking: b.cursor.blinking,
            flags,
            scroll_offset: b.scroll_offset.min(u32::MAX as usize) as u32,
            total_lines: b.total_lines.min(u32::MAX as usize) as u32,
            changed,
        });
    }

    fn events(&mut self, cx: &Cx) {
        let Some(t) = &self.t else { return };
        let evs: Vec<TermEventW> = t
            .poll()
            .into_iter()
            .filter_map(|e| {
                let mut w = TermEventW { kind: 0, text: String::new(), code: None, bytes: 0, path: None, title: String::new() };
                match e {
                    TermEvent::Title(s) => w.text = s,
                    TermEvent::Bell => w.kind = 1,
                    TermEvent::Exit(c) => {
                        w.kind = 2;
                        w.code = c;
                    }
                    TermEvent::ClipboardStore(s) => {
                        w.kind = 3;
                        w.text = s;
                    }
                    TermEvent::ClipboardStoreBlocked { bytes } => {
                        w.kind = 4;
                        w.bytes = bytes as u64;
                    }
                    TermEvent::CwdChanged(p) => {
                        w.kind = 5;
                        w.path = Some(crate::conv::rp(&p));
                    }
                    // Not sent yet (this terminal never sets `notify`); skipped, never
                    // sent as a record of another kind
                    TermEvent::Notify { .. } | TermEvent::Progress(_) => return None,
                }
                Some(w)
            })
            .collect();
        if !evs.is_empty() {
            cx.send(msg::TermEvents { events: evs });
        }
    }
}

impl Service for TermSvc {
    fn on_msg(&mut self, cx: &Cx, m: Msg) {
        let Some(t) = &self.t else { return };
        match m {
            Msg::TermInput(i) => {
                if i.scroll_to_bottom {
                    t.scroll_to_bottom();
                }
                t.write(&i.bytes.0);
            }
            Msg::TermPaste(p) => t.paste(&p.text),
            Msg::TermResize(r) => t.resize_px(r.cols, r.rows, r.cell_w, r.cell_h),
            Msg::TermVisibility(v) => t.set_visibility(visibility(v.v)),
            Msg::TermScroll(s) => match s.mode {
                1 => t.scroll_to_bottom(),
                2 => t.scroll_to_top(),
                _ => t.scroll(s.delta),
            },
            Msg::TermSelect(s) => {
                let kind = match s.kind {
                    1 => SelectionKind::Word,
                    2 => SelectionKind::Line,
                    3 => SelectionKind::Block,
                    _ => SelectionKind::Simple,
                };
                match s.op {
                    0 => t.selection_start(kind, s.row as usize, s.col as usize, s.right_half),
                    1 => t.selection_update(s.row as usize, s.col as usize, s.right_half),
                    2 => t.selection_end(),
                    3 => t.selection_clear(),
                    _ => t.select_all(),
                }
            }
            Msg::TermFocus(f) => t.focus(f.focused),
            Msg::TermPalette(p) => {
                let c = |v: u32| v.to_le_bytes();
                let mut pal = Palette::default();
                for (i, v) in p.colors.iter().enumerate() {
                    match i {
                        0..=15 => pal.ansi[i] = c(*v),
                        16 => pal.fg = c(*v),
                        17 => pal.bg = c(*v),
                        _ => {}
                    }
                }
                t.set_palette(pal);
            }
            Msg::TermOsc52(o) => t.set_osc52_policy(if o.policy == 1 { Osc52Policy::Allow } else { Osc52Policy::Deny }),
            Msg::TermMouse(me) => {
                let kind = match me.kind {
                    0 => MouseKind::Press(button(me.button)),
                    1 => MouseKind::Release(button(me.button)),
                    2 => MouseKind::Move(None),
                    3 => MouseKind::Move(Some(button(me.button))),
                    4 => MouseKind::ScrollUp,
                    5 => MouseKind::ScrollDown,
                    6 => MouseKind::ScrollLeft,
                    _ => MouseKind::ScrollRight,
                };
                t.mouse_event(MouseEvent { kind, row: me.row as usize, col: me.col as usize, mods: mods(me.mods) });
            }
            Msg::TermQuery(q) => {
                let mut r = msg::TermQueryReply { id: q.id, text: None, text2: None, flag: false, span: None };
                match q.kind {
                    0 => {
                        r.text = t.selection_text();
                        r.flag = t.has_selection();
                    }
                    1 => r.text = t.link_at(q.row as usize, q.col as usize),
                    2 => {
                        if let Some(l) = t.link_info_at(q.row as usize, q.col as usize) {
                            r.text = Some(l.uri);
                            r.text2 = Some(l.visible_text);
                            r.flag = l.is_osc8;
                        }
                    }
                    3 => {
                        let dir = if q.backward { SearchDirection::Backward } else { SearchDirection::Forward };
                        r.span = t.search(&q.text, dir).map(|m| (m.start.line, m.start.col as u32, m.end.line, m.end.col as u32));
                    }
                    _ => t.search_clear(),
                }
                cx.send(r);
            }
            Msg::TermAck(a) => {
                self.acked = self.acked.max(a.seq.min(self.seq));
            }
            _ => {}
        }
        self.frame(cx);
    }

    fn on_wake(&mut self, cx: &Cx) {
        self.events(cx);
        self.frame(cx);
    }

    fn shutdown(&mut self, _cx: &Cx) {
        if let Some(t) = self.t.take() {
            t.shutdown_blocking(Duration::from_secs(2));
        }
    }
}

//! Terminals (the `OpenTerminal` channel).
//!
//! The hosted `Terminal` parses output into its grid at full speed. A frame (the rows whose
//! content changed since the previous frame, from `RenderBuf`'s dirty tracking, run-length
//! encoded) is taken only while fewer than two frames are unacknowledged by the client:
//! under a flood (`yes`) the grid absorbs everything in between, so nothing queues and
//! the client gets the newest screen as fast as it can paint, never a backlog.
//!
//! A terminal agent (`OpenTerminal.agent_host`, capability `terminal-agents`)
//! starts only after the server's own checks
//! (`agent::check_terminal_agent`): its real program in the agent host channel's folder,
//! the client's arguments and environment as sent, the login `PATH` without empty, relative
//! and in-folder entries, OSC 52 denied whatever the client asks, `die_with_parent` (a
//! watcher kills it if the server dies). Notifications and progress (event kinds 6 and 7) and
//! the visibility values 3 / 4 only for a terminal opened with `notify`, agent or not.
//!
//! A terminal in a chat (`OpenTerminal.chat`, capability `terminal-chat`) is the host user's shell started by the server's own
//! rules ([`TermSvc::open_chat`]): no `FERRUM_` name and no `FERRUM_REMOTE` in its environment,
//! no client variable, OSC 52 denied, `die_with_parent` (on Linux its background jobs, in its
//! session, stop with it too), no frame while hidden.
//!
//! A Vault terminal (`OpenTerminal.vault`, capability `vault-terminals`) is a plain terminal
//! with an address of the editor's Vault on a port of its own ([`crate::term_relay`]).

use crate::host::{Cx, Service};
use crate::term_relay;
use ferrum_remote_proto::msg::{self, Msg, TermEventW, TermRowW, code};
use ferrum_remote_proto::term::{CellRef, ColorW, encode_row};
use ferrum_remote_proto::wire::Bytes;
use ferrum_term::{
    CursorShape, MouseButton, MouseEvent, MouseKind, Osc52Policy, Palette, Progress, RenderBuf, SearchDirection, SelectionKind, TermColor,
    TermEvent, TermMods, Terminal, TerminalConfig, Visibility,
};
use std::time::Duration;

const MAX_UNACKED: u64 = 2;

/// A terminal agent that cannot start because this system cannot make sure it stops with the
/// server (`die_with_parent`: Linux before 5.3, no `/proc`, a sandbox that refuses
/// `pidfd_open`): the sentence the client shows instead of the raw error.
pub const NO_WATCHER: &str = "This system cannot make sure a terminal agent stops when Ferrum stops (Linux 5.3 or later is needed), so terminal agents are not started.";

/// A terminal in a chat that cannot start because this system cannot make sure it stops with
/// the server: the sentence the client shows instead of the raw error.
pub const CHAT_NO_WATCHER: &str = "This system cannot make sure the shell stops when Ferrum stops (Linux 5.3 or later is needed), so it was not started. Use the terminal panel.";

/// Any other failure to start a terminal in a chat: fixed, no path, program or value in it.
pub const CHAT_NOT_STARTED: &str = "The shell could not be started.";

/// The refusal of `chat` beside a terminal-agent field (`agent_host`, `gate`, `expect`,
/// `expect_launch`): a chat terminal is never a terminal agent, nor the other way round.
pub const CHAT_NOT_AN_AGENT: &str = "refused: a terminal in a chat cannot carry the fields of a terminal agent; nothing was started";

/// The refusal of a chat terminal's `shell` that is not an absolute path (nothing is looked
/// up by name or relative to a folder). Fixed: the program is not named.
pub const CHAT_RELATIVE_SHELL: &str = "refused: the shell of a terminal in a chat must be an absolute path; nothing was started";

/// The refusal of a chat terminal that carries client variables (`OpenTerminal.env` not
/// empty): its environment is the server's alone (the client sends none). Fixed: no name.
pub const CHAT_NO_ENV: &str = "refused: a terminal in a chat cannot carry environment variables; nothing was started";

pub struct TermSvc {
    t: Option<Terminal>,
    buf: RenderBuf,
    seq: u64,
    acked: u64,
    /// `OpenTerminal.notify`: events of kinds 6 and 7, and the visibility values 3 / 4.
    notify: bool,
    /// A terminal agent or a terminal in a chat: OSC 52 stays denied whatever `TermOsc52`
    /// asks, and no frame is sent while it is hidden.
    guarded: bool,
    /// `Opened.info`: a terminal agent's real program, `exec` then `pre`, one per line.
    info: String,
    /// The Vault address of this terminal; dropped, it is over.
    vault: Option<VaultAddress>,
}

/// The port of one Vault terminal: closed when this is dropped.
struct VaultAddress {
    host: std::sync::Arc<crate::host::Host>,
    chan: u32,
}

impl Drop for VaultAddress {
    fn drop(&mut self) {
        self.host.term_relays.stop(self.chan, false);
    }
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

/// `TermVisibility` / `OpenTerminal.visibility`: 0 to 2 as before; for a terminal with
/// `notify`, 3 is hidden with title wakes and 4 hidden without (`Terminal::set_title_wakes`).
/// A terminal without `notify` takes 3 / 4 as it always did.
fn apply_visibility(t: &Terminal, v: u8, notify: bool) {
    match v {
        3 | 4 if notify => {
            t.set_title_wakes(v == 3);
            t.set_visibility(Visibility::Hidden);
        }
        _ => t.set_visibility(visibility(v)),
    }
}

/// The failure text of a terminal that did not start: a terminal agent without its watcher
/// gets [`NO_WATCHER`], never the raw error.
fn spawn_error(e: &anyhow::Error, agent: bool) -> String {
    let raw = format!("{e:#}");
    match agent {
        true if raw.contains("die_with_parent") => NO_WATCHER.to_string(),
        true => format!("cannot start the terminal agent: {raw}"),
        false => format!("cannot start the shell: {raw}"),
    }
}

/// The failure text of a terminal in a chat that did not start: a fixed sentence, never the
/// raw error (which may name the program or a path).
fn chat_spawn_error(e: &anyhow::Error) -> String {
    match format!("{e:#}").contains("die_with_parent") {
        true => CHAT_NO_WATCHER.to_string(),
        false => CHAT_NOT_STARTED.to_string(),
    }
}

/// Open the port of the Vault terminal whose shell `pid` just started, for that shell alone.
/// None: the shell could not be identified, or the link is gone.
fn vault_address(cx: &Cx, b: term_relay::Bound, pid: u32) -> Option<VaultAddress> {
    let shell = ferrum_platform::peer_process::identify(pid)?;
    cx.host.term_relays.start(&cx.host, &cx.link, cx.chan, b, shell).then(|| VaultAddress { host: cx.host.clone(), chan: cx.chan })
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
        // (a test switch hides `vault-terminals`: the field is then not read, as an older
        // server does not)
        let vault = o.vault.as_ref().filter(|_| !crate::switches::without_cap(ferrum_remote_proto::version::CAP_VAULT_TERMINALS));
        if vault.is_some() && (o.chat || o.agent_host != 0 || o.gate.is_some() || o.expect.is_some() || !o.expect_launch.0.is_empty()) {
            return Err((code::REFUSED, term_relay::NOT_PLAIN.into()));
        }
        // with `terminal-chat` hidden by the debug switch this server
        // answers like a protocol 19 one: `chat` is not read (a plain terminal)
        if o.chat && !crate::switches::without_cap(ferrum_remote_proto::version::CAP_TERMINAL_CHAT) {
            return TermSvc::open_chat(cx, o);
        }
        if o.agent_host != 0 {
            return TermSvc::open_agent(cx, o);
        }
        let cwd = o.cwd.as_ref().map(|c| c.to_native()).filter(|c| c.is_dir());
        // The login environment is the base (when already captured: a terminal runs the
        // user's shell, which reads the rc files itself); the client's variables win.
        let login = crate::loginenv::wait(std::time::Duration::ZERO).map_or(&[][..], |l| l.vars.as_slice());
        let mut env: Vec<(String, String)> = login.iter().filter(|(k, _)| !o.env.iter().any(|(c, _)| c == k)).cloned().collect();
        env.extend(o.env.iter().cloned());
        env.push(("FERRUM_REMOTE".into(), "1".into()));
        // The port first: the shell's environment names it. Its variables win over all others.
        let bound = match vault {
            Some(_) if !term_relay::available() => return Err((code::REFUSED, term_relay::NOT_HERE.into())),
            Some(v) => {
                let b = term_relay::bind().ok_or((code::IO, term_relay::NO_PORT.to_string()))?;
                let vars = b.env(v).ok_or((code::REFUSED, term_relay::BAD_VAULT.to_string()))?;
                env.retain(|(k, _)| !vars.iter().any(|(n, _)| n == k));
                env.extend(vars);
                Some(b)
            }
            None => None,
        };
        let cfg = TerminalConfig {
            shell: o.shell.clone(),
            args: o.args.clone(),
            cwd,
            env,
            env_remove: Vec::new(),
            argv0: None,
            notify: o.notify,
            die_with_parent: false,
            cols: o.cols,
            rows: o.rows,
            scrollback_lines: (o.scrollback as usize).min(100_000),
            osc52: if o.osc52 == 1 { Osc52Policy::Allow } else { Osc52Policy::Deny },
        };
        let t = Terminal::spawn(cfg, cx.waker.clone()).map_err(|e| (code::IO, spawn_error(&e, false)))?;
        let vault = match bound {
            Some(b) => match vault_address(cx, b, t.pid()) {
                Some(a) => Some(a),
                None => {
                    // no address without the check of its callers, and no shell without it
                    t.shutdown_blocking(Duration::from_secs(2));
                    return Err((code::IO, term_relay::NO_SHELL.into()));
                }
            },
            None => None,
        };
        apply_visibility(&t, o.visibility, o.notify);
        Ok(TermSvc { t: Some(t), buf: RenderBuf::new(), seq: 0, acked: 0, notify: o.notify, guarded: false, info: String::new(), vault })
    }

    /// A terminal in a chat (`OpenTerminal.chat`): the host user's shell, by these rules, each
    /// refusal a fixed sentence:
    ///
    /// 1. refused beside any terminal-agent field (`agent_host`, `gate`, `expect`, a
    ///    non-empty `expect_launch`): [`CHAT_NOT_AN_AGENT`]; refused with any client variable
    ///    (`env` not empty): [`CHAT_NO_ENV`];
    /// 2. the program is `shell` when it is an absolute path ([`CHAT_RELATIVE_SHELL`]
    ///    otherwise), else the login shell (`env::login_shell`: `$SHELL`, the `/etc/passwd`
    ///    shell, `/bin/sh`); the arguments as sent;
    /// 3. the working directory as a plain terminal's;
    /// 4. the environment: the captured login environment (waited for, as `open_agent` does)
    ///    without any `FERRUM_` name; no `FERRUM_REMOTE`; this server's own `FERRUM_` names
    ///    removed (`INHERITED_ENV_REMOVED`);
    /// 5. `die_with_parent`; OSC 52 denied whatever is asked; no frame while hidden.
    fn open_chat(cx: &Cx, o: msg::OpenTerminal) -> Result<TermSvc, (u16, String)> {
        use ferrum_agent::terminal_agent::{INHERITED_ENV_REMOVED, removed_from_inherited};
        let refuse = |m: &str| (code::REFUSED, m.to_string());
        if o.agent_host != 0 || o.gate.is_some() || o.expect.is_some() || !o.expect_launch.0.is_empty() {
            return Err(refuse(CHAT_NOT_AN_AGENT));
        }
        if !o.env.is_empty() {
            return Err(refuse(CHAT_NO_ENV));
        }
        let shell = match o.shell {
            Some(s) if std::path::Path::new(&s).is_absolute() => s,
            Some(_) => return Err(refuse(CHAT_RELATIVE_SHELL)),
            None => crate::env::login_shell(),
        };
        let cwd = o.cwd.as_ref().map(|c| c.to_native()).filter(|c| c.is_dir());
        let login = crate::loginenv::vars();
        let env: Vec<(String, String)> = login.iter().filter(|(k, _)| !removed_from_inherited(k)).cloned().collect();
        let cfg = TerminalConfig {
            shell: Some(shell),
            args: o.args,
            cwd,
            env,
            env_remove: INHERITED_ENV_REMOVED.iter().map(|n| n.to_string()).collect(),
            argv0: None,
            notify: o.notify,
            die_with_parent: true,
            cols: o.cols,
            rows: o.rows,
            scrollback_lines: (o.scrollback as usize).min(100_000),
            osc52: Osc52Policy::Deny,
        };
        let t = Terminal::spawn(cfg, cx.waker.clone()).map_err(|e| (code::IO, chat_spawn_error(&e)))?;
        apply_visibility(&t, o.visibility, o.notify);
        Ok(TermSvc { t: Some(t), buf: RenderBuf::new(), seq: 0, acked: 0, notify: o.notify, guarded: true, info: String::new(), vault: None })
    }

    /// A terminal agent: the server's checks (`agent::check_terminal_agent`), then the real
    /// program in the folder with the client's arguments after its leading ones, the login
    /// environment (waited for, as the resolution's `PATH` was) under the client's variables,
    /// the sanitized `PATH` last; OSC 52 denied; killed by a watcher if the server dies.
    fn open_agent(cx: &Cx, o: msg::OpenTerminal) -> Result<TermSvc, (u16, String)> {
        let start = crate::agent::check_terminal_agent(&cx.host.agent_hosts, &o)?;
        // UTF-8 checked by `check_terminal_agent`
        let text = |a: &std::ffi::OsStr| a.to_string_lossy().into_owned();
        let exec = text(start.program.exec.as_os_str());
        let pre: Vec<String> = start.program.pre.iter().map(|a| text(a)).collect();
        let info = std::iter::once(exec.clone()).chain(pre.iter().cloned()).collect::<Vec<_>>().join("\n");
        let mut args = pre;
        args.extend(o.args.iter().cloned());
        // No `FERRUM_` name of the login environment or of this server's own reaches the
        // program, in any case (the Vault address among them: no agent ever gets it).
        let login = crate::loginenv::vars();
        let mut env: Vec<(String, String)> = login.iter().filter(|(k, _)| k != "PATH" && !ferrum_agent::terminal_agent::removed_from_inherited(k) && !o.env.iter().any(|(c, _)| c == k)).cloned().collect();
        env.extend(o.env.iter().cloned());
        env.push(("PATH".into(), start.path));
        // The final list holds no `FERRUM_` name either (whatever it came from: `env_remove` keeps
        // every name this list sets, so this is what keeps the captured login environment's out).
        env.retain(|(k, _)| !ferrum_agent::terminal_agent::removed_from_inherited(k));
        let cfg = TerminalConfig {
            shell: Some(exec),
            args,
            cwd: Some(start.cwd),
            env,
            env_remove: start.env_remove,
            argv0: None,
            notify: o.notify,
            die_with_parent: true,
            cols: o.cols,
            rows: o.rows,
            scrollback_lines: (o.scrollback as usize).min(100_000),
            osc52: Osc52Policy::Deny,
        };
        let t = Terminal::spawn(cfg, cx.waker.clone()).map_err(|e| (code::IO, spawn_error(&e, true)))?;
        apply_visibility(&t, o.visibility, o.notify);
        Ok(TermSvc { t: Some(t), buf: RenderBuf::new(), seq: 0, acked: 0, notify: o.notify, guarded: true, info, vault: None })
    }

    pub fn pid(&self) -> u32 {
        self.t.as_ref().map_or(0, |t| t.pid())
    }

    /// `Opened.info`: a terminal agent's real program, `exec` then `pre`, one per line; empty
    /// for an ordinary terminal.
    pub fn info(&self) -> &str {
        &self.info
    }

    fn frame(&mut self, cx: &Cx) {
        let Some(t) = &self.t else { return };
        if self.seq - self.acked >= MAX_UNACKED {
            return;
        }
        // a hidden terminal agent's screen is not sent: its client shows nothing of it,
        // and each frame's ack would ask for the next one while the program writes (a flood
        // woke the window at the round trip's rate). The snapshot stays dirty: the frame goes
        // out when the client shows the chat again (its `TermVisibility` ends here).
        if self.guarded && t.visibility() == Visibility::Hidden {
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
        let notify = self.notify;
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
                    // only for a terminal that asked (`ferrum-term` reports them only then, and
                    // keeps one pending: no queue here), at most `TERM_TEXT_MAX` bytes
                    TermEvent::Notify { title, body } if notify && title.len() + body.len() <= msg::TERM_TEXT_MAX => {
                        w.kind = 6;
                        w.text = body;
                        w.title = title;
                    }
                    TermEvent::Progress(p) if notify => {
                        w.kind = 7;
                        w.bytes = match p {
                            Progress::Clear => 0,
                            Progress::Working => 1,
                            Progress::Error => 2,
                            Progress::Paused => 4,
                        };
                    }
                    // never sent as a record of another kind
                    TermEvent::Notify { .. } | TermEvent::Progress(_) => return None,
                }
                Some(w)
            })
            .collect();
        // the shell is gone, and its address with it
        if evs.iter().any(|e| e.kind == 2) {
            self.vault = None;
        }
        if !evs.is_empty() {
            cx.send(msg::TermEvents { events: evs });
        }
    }
}

impl Service for TermSvc {
    fn on_msg(&mut self, cx: &Cx, m: Msg) {
        if let Msg::TermVaultEnd(_) = m {
            cx.host.term_relays.over(cx.chan);
            return;
        }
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
            Msg::TermVisibility(v) => apply_visibility(t, v.v, self.notify),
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
            // a terminal agent's or a chat terminal's OSC 52 stays denied
            Msg::TermOsc52(o) if !self.guarded => t.set_osc52_policy(if o.policy == 1 { Osc52Policy::Allow } else { Osc52Policy::Deny }),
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
        self.vault = None;
        if let Some(t) = self.t.take() {
            t.shutdown_blocking(Duration::from_secs(2));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A terminal agent whose watcher cannot start (Linux before 5.3,
    /// no `/proc`, a sandbox that refuses `pidfd_open`) fails with a plain sentence, never the
    /// raw error; an ordinary terminal's failure text is as before.
    #[test]
    fn a_terminal_agent_without_its_watcher_fails_with_a_plain_sentence() {
        let e = anyhow::anyhow!("die_with_parent: pidfd_open: Function not implemented (os error 38)");
        assert_eq!(spawn_error(&e, true), NO_WATCHER);
        let e = anyhow::anyhow!("die_with_parent: cannot start the watcher: No such file or directory (os error 2)");
        assert_eq!(spawn_error(&e, true), NO_WATCHER);
        let e = anyhow::anyhow!("No such file or directory (os error 2)");
        assert_eq!(spawn_error(&e, true), "cannot start the terminal agent: No such file or directory (os error 2)");
        assert_eq!(spawn_error(&e, false), "cannot start the shell: No such file or directory (os error 2)");
    }

    /// A terminal in a chat that did not start fails with a fixed sentence: the watcher's own,
    /// else one that names no program, path or value.
    #[test]
    fn a_chat_terminal_that_does_not_start_fails_with_a_fixed_sentence() {
        let e = anyhow::anyhow!("die_with_parent: pidfd_open: Function not implemented (os error 38)");
        assert_eq!(chat_spawn_error(&e), CHAT_NO_WATCHER);
        let e = anyhow::anyhow!("cannot exec /home/zq7canary/shell: No such file or directory (os error 2)");
        assert_eq!(chat_spawn_error(&e), CHAT_NOT_STARTED);
    }
}

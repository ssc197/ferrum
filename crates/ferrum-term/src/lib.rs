//! Ferrum integrated terminal model: pty + VT emulation, headless.
//!
//! * [`Terminal::spawn`] starts a shell on a pty; a background thread feeds output
//!   into an `alacritty_terminal` emulator and calls the [`Waker`] (coalesced and
//!   rate limited) when there is something new to look at.
//! * The UI thread then calls [`Terminal::poll`] for events and
//!   [`Terminal::snapshot`] to copy the visible viewport into a reusable
//!   [`RenderBuf`] for painting.
//!
//! Only the pty backend (`alacritty_terminal::tty`: a Unix pty or a Windows ConPTY) is
//! platform specific; `sys/` holds everything that differs (hangup / kill, exit codes,
//! default shell, command-line construction).

mod input;
mod osc;
mod pty_loop;
mod render;
mod shared;
mod sys;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use alacritty_terminal::event::WindowSize;
use alacritty_terminal::event_loop::Msg;
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Boundary, Column, Direction, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::search::RegexSearch;
use alacritty_terminal::term::{Config as TermConfig, Term, TermMode};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::{Color, CursorShape as VteShape, NamedColor};

pub use anyhow::{Error, Result};
pub use input::{
    KeyModes, MouseButton, MouseEvent, MouseKind, MouseModes, TermKey, TermMods, encode_key,
    encode_mouse,
};
pub use render::{
    Cell, CellFlags, Cursor, CursorShape, Palette, RenderBuf, TermColor, TermFlags,
};

use pty_loop::PtyLoop;
use shared::{Listener, Shared};

pub type Waker = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Debug)]
pub struct TerminalConfig {
    /// Defaults to `$SHELL`, then `/bin/bash` (Windows: PowerShell 7, Windows PowerShell,
    /// `cmd.exe`; a configured program should be an absolute path there).
    pub shell: Option<String>,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// Extra environment; applied after the defaults (`TERM`, `COLORTERM`,
    /// `TERM_PROGRAM`), so it can override them.
    pub env: Vec<(String, String)>,
    /// Names removed from the environment the program inherits from this process (Unix). An
    /// entry ending in `*` is a prefix; ASCII case is ignored either way. A name that `env`
    /// (or the defaults) sets is kept. Non-empty, the program is started through this binary
    /// ([`ENV_EXEC_ARG`], entered by [`ptywatch_main_if_requested`]), which removes the names
    /// and then executes the program in its place (same pid, group and terminal; no shell).
    /// So every binary that sets it must call [`ptywatch_main_if_requested`] first thing in
    /// `main`, or [`Terminal::spawn`] fails. Windows: [`Terminal::spawn`] fails (not built
    /// there yet: nothing starts without the removal). Default empty: nothing changes.
    pub env_remove: Vec<String>,
    /// Unix: the `argv[0]` the program is executed with, when it differs from `shell` (a
    /// program started by its resolved path keeps the name it was chosen by: a multi-call
    /// binary such as busybox dispatches on it). Only with [`Self::env_remove`] (the program is
    /// executed by [`ENV_EXEC_ARGV0`]); without it [`Terminal::spawn`] fails. Windows:
    /// [`Terminal::spawn`] fails when set. Default `None`: `argv[0]` is `shell`.
    pub argv0: Option<String>,
    /// Report OSC 9 / 777 / 99 notifications ([`TermEvent::Notify`]) and OSC 9;4 progress
    /// ([`TermEvent::Progress`]), and coalesce titles (one pending, the newest, at most
    /// 4096 bytes; a [`Visibility::Hidden`] terminal wakes the UI for a title only while
    /// [`Terminal::set_title_wakes`] is on). Default false: the integrated terminal's
    /// behaviour is unchanged.
    pub notify: bool,
    /// Linux: when the process that spawned the terminal dies for any reason (also SIGKILL
    /// or a crash: no code of it runs), the terminal's child and every process still in its
    /// process group get SIGKILL, also ones that ignore hangup. A small watcher process
    /// (`ferrum-ptywatch`: this binary executed afresh with [`PTYWATCH_ARG`], so every
    /// binary that sets this flag must call [`ptywatch_main_if_requested`] first thing in
    /// `main`) blocks reading a pipe only the spawning process writes; at end of file it
    /// signals the group through a pidfd of the child (no pid reuse race), then exits. A
    /// normal close tells it to stand down first and closes as before (hangup, then kill),
    /// and then, on Linux 6.9 and later, kills what is left of the child's group 500 ms after
    /// the hangup through the child's own pidfd (also members that ignore hangup after the
    /// child itself exited on it; never by number, so a recycled id is never signalled).
    /// Before 6.9 such members stay after a normal close.
    ///
    /// The child's SESSION too: a job-control shell puts each `cmd &` in
    /// a process group of its own, in the shell's session, which no signal to the group
    /// reaches. The watcher sends SIGKILL to every process of this user whose session id
    /// (`/proc/<pid>/stat`) is the child's pid (never pid 1, never itself; each pinned by a
    /// pidfd and checked again before the signal) before the group's; a normal close sends
    /// them the hangup with the child's and, once the same 500 ms grace is over, SIGKILL to
    /// what is left. Only while the session id surely names the child's session: the watcher
    /// not once the pty thread reaps the child (it writes a byte on the pipe before each of
    /// its reaps: when it sees the child has exited, while the child is still a zombie, and
    /// before its closing code's reap, also on an error path), a close only
    /// when the child was running as it began. So a job left behind by a shell that exited
    /// on its own is not stopped by either. Remaining window: a child that exits between the
    /// pty thread's `waitid(WNOWAIT)` check and the reap right after it (two syscalls) is
    /// told just after the reap; a server killed in those microseconds leaves the watcher a
    /// session id freed for at most as long as it takes to notice (far too short for the pid
    /// numbers to go round). The scan uses `/proc` only when it is of this process's pid
    /// namespace (`/proc/self` reads as its own pid). Members that are set-uid or not
    /// dumpable (their `/proc` entry is not this user's) are skipped; a process that called
    /// `setsid` left the session and is not touched; a `disown`ed job still in the session is
    /// stopped. Reaps outside the pty thread are not told (`ferrum-server`'s graceful
    /// shutdown reaps any child it can as a last step, about a second before it exits).
    ///
    /// What it guarantees: a program that ignores hangup still dies with Ferrum. It is NOT a
    /// barrier against a program that wants to survive: running as the user, it can leave
    /// the group (`setsid`, `setpgid`, a double fork into a new session), kill or stop the
    /// watcher, or reopen the pipe through `/proc` and write the stand-down byte. Also not
    /// covered: descendants that left the session (daemons), the jobs a shell left after it
    /// exited on its own (above), or ones that became another user (set-uid). Before Linux
    /// 6.9 the group is only reached while the child itself is unreaped: when the child dies
    /// of the hangup and is reaped first, members that ignore hangup survive. Before Linux
    /// 5.3 (no pidfd), without `/proc`, or when the watcher cannot be started,
    /// [`Terminal::spawn`] fails.
    ///
    /// Other Unix systems (macOS): no effect (a warning is logged), only the kernel's hangup
    /// remains, so a program that ignores hangup survives a crash there. Windows: no effect
    /// needed (every terminal's tree is in a kill-on-close Job Object). Default false: the
    /// integrated terminal is unchanged.
    pub die_with_parent: bool,
    pub cols: u16,
    pub rows: u16,
    pub scrollback_lines: usize,
    /// Whether OSC 52 clipboard writes from the program are forwarded as
    /// [`TermEvent::ClipboardStore`]. Defaults to [`Osc52Policy::Deny`].
    pub osc52: Osc52Policy,
}

/// Policy for OSC 52 ("set clipboard") requests coming from the program running in
/// the terminal. Anything that `cat`s a file or prints remote output can emit them,
/// so the default is to deny.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Osc52Policy {
    /// Never forward clipboard writes; a [`TermEvent::ClipboardStoreBlocked`] is
    /// raised instead (coalesced to at most one pending).
    #[default]
    Deny = 0,
    /// Forward writes of up to 1 MiB (decoded) as [`TermEvent::ClipboardStore`].
    Allow = 1,
}

/// How much the UI cares about output right now; see [`Terminal::set_visibility`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Visibility {
    /// Painted and in front of the user: content wakes at up to ~120 Hz.
    #[default]
    Visible = 0,
    /// Painted but not in focus (window unfocused): content wakes at most ~4 Hz.
    Throttled = 1,
    /// Not painted (panel hidden, another tab or panel active, window occluded): output is
    /// still parsed into the grid but never wakes the UI. Title / bell / exit events still
    /// wake it, at most ~4 Hz.
    Hidden = 2,
}

impl Visibility {
    pub(crate) fn from_u8(v: u8) -> Self {
        match v {
            1 => Visibility::Throttled,
            2 => Visibility::Hidden,
            _ => Visibility::Visible,
        }
    }
}

/// What lies under a viewport cell, see [`Terminal::link_info_at`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkInfo {
    /// The target to open.
    pub uri: String,
    /// True for an OSC 8 hyperlink, whose target is chosen by the program and may
    /// differ from what is displayed; false for a URL detected in plain text.
    pub is_osc8: bool,
    /// The text shown on screen for this link (same row only).
    pub visible_text: String,
}

/// The argument that runs a binary as a `die_with_parent` watcher (see
/// [`ptywatch_main_if_requested`]).
pub const PTYWATCH_ARG: &str = "--ferrum-ptywatch";

/// The most zero-width characters a snapshot takes of one cell, and so what
/// a remote frame carries: real text needs a few (a stack of accents in Vietnamese, Hebrew points
/// and cantillation marks: up to about 5), an emoji sequence up to about 10 (a couple with skin
/// tones: 9 after its first character); the emulator keeps any number (a program can write
/// thousands into one cell), which every snapshot copied.
pub const MAX_ZEROWIDTH: usize = 16;

/// The argument that runs a binary as the [`TerminalConfig::env_remove`] step before the
/// program (`<exe>` [`ENV_EXEC_ARG`] `<n> <name>... <k> <kept>... <program> <args>...`; see
/// [`ptywatch_main_if_requested`]).
pub const ENV_EXEC_ARG: &str = "--ferrum-env-exec";

/// [`ENV_EXEC_ARG`] with the program's `argv[0]` ([`TerminalConfig::argv0`]) after the kept
/// names: `<exe>` [`ENV_EXEC_ARGV0`] `<n> <name>... <k> <kept>... <argv0> <program> <args>...`.
pub const ENV_EXEC_ARGV0: &str = "--ferrum-env-exec-argv0";

/// Call first thing in `main` (before any thread, configuration or argument parsing) of
/// every binary that starts terminals with [`TerminalConfig::die_with_parent`]: when this
/// process was started as such a watcher (`<exe>` [`PTYWATCH_ARG`] `<pid>`, with the two
/// fds it needs), it runs the watcher and never returns; otherwise it returns at once.
/// Started by hand, or without the two fds, the watcher exits with status 2 and prints
/// nothing. Test binaries that use the flag call it from an `.init_array` function (before
/// the test harness parses its arguments). A binary that never called it cannot start a
/// `die_with_parent` terminal: [`Terminal::spawn`] fails (its watcher would be that binary's
/// own `main` run again). The same holds for [`TerminalConfig::env_remove`]: started as
/// `<exe>` [`ENV_EXEC_ARG`] ..., this process removes the names from its environment and
/// executes the program in its place (never returns; status 2 for a malformed call, 127 when
/// the program cannot be executed).
pub fn ptywatch_main_if_requested() {
    let mut args = std::env::args_os();
    match args.nth(1) {
        Some(a) if a == PTYWATCH_ARG => sys::ptywatch_main(args.next()),
        Some(a) if a == ENV_EXEC_ARG => sys::env_exec_main(args, false),
        Some(a) if a == ENV_EXEC_ARGV0 => sys::env_exec_main(args, true),
        _ => {}
    }
    PTYWATCH_ENTERED.store(true, Ordering::SeqCst);
}

/// [`ptywatch_main_if_requested`] ran in this process.
static PTYWATCH_ENTERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether this binary enters the watcher first ([`ptywatch_main_if_requested`] was called).
pub(crate) fn ptywatch_entered() -> bool {
    PTYWATCH_ENTERED.load(Ordering::SeqCst)
}

impl Default for TerminalConfig {
    fn default() -> Self {
        TerminalConfig {
            shell: None,
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            env_remove: Vec::new(),
            argv0: None,
            notify: false,
            die_with_parent: false,
            cols: 80,
            rows: 24,
            scrollback_lines: 10_000,
            osc52: Osc52Policy::Deny,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermEvent {
    /// Window title set by the application (empty string = reset).
    Title(String),
    Bell,
    /// A notification the program sent (OSC 9 message, OSC 777 `notify`, OSC 99), only with
    /// [`TerminalConfig::notify`]: raw text, at most 4096 bytes together before lossy UTF-8
    /// decoding. The app reveals and bounds it; it is never markup. One is pending at a
    /// time (the newest).
    Notify { title: String, body: String },
    /// A progress state (OSC 9;4), only with [`TerminalConfig::notify`], and only when it
    /// differs from the last one reported (the percentage is ignored).
    Progress(Progress),
    /// Shell exited; exit code (128 + signal if killed by a signal).
    Exit(Option<i32>),
    /// OSC 52 clipboard write. Only emitted when the terminal's [`Osc52Policy`] is
    /// `Allow` and the payload is at most 1 MiB. The app must not apply it to the
    /// system clipboard unless the user has opted in to that policy.
    ClipboardStore(String),
    /// An OSC 52 clipboard write was refused (policy `Deny`, or payload over
    /// 1 MiB). `bytes` is the decoded payload size; the payload itself is discarded.
    /// Lets the app tell the user that a program tried to set the clipboard.
    ClipboardStoreBlocked { bytes: usize },
    /// OSC 7 working directory report.
    CwdChanged(PathBuf),
}

/// The state of an OSC 9;4 progress report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    /// `0`: no progress shown.
    Clear,
    /// `1` (a percentage) or `3` (indeterminate).
    Working,
    /// `2`.
    Error,
    /// `4`.
    Paused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionKind {
    Simple,
    /// Double click.
    Word,
    /// Triple click.
    Line,
    Block,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchDirection {
    Forward,
    Backward,
}

/// A position in the whole buffer: `line` is negative inside scrollback
/// (`0` = first line of the live screen).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridPos {
    pub line: i32,
    pub col: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub start: GridPos,
    /// Inclusive.
    pub end: GridPos,
}

struct Dims {
    cols: usize,
    rows: usize,
}

impl Dimensions for Dims {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

#[derive(Default)]
struct SearchState {
    query: String,
    last: Option<(Point, Point)>,
}

pub struct Terminal {
    term: Arc<FairMutex<Term<Listener>>>,
    shared: Arc<Shared>,
    sender: pty_loop::LoopSender,
    thread: Option<JoinHandle<()>>,
    child: Arc<sys::ChildControl>,
    /// [`Terminal::end`] ran: the process is being (or was) ended and the pty closed; the grid
    /// stays. A drop does nothing more.
    ended: bool,
    search: Mutex<SearchState>,
}

fn clamp_dims(cols: u16, rows: u16) -> (usize, usize) {
    (cols.max(2) as usize, rows.max(1) as usize)
}

fn window_size(cols: usize, rows: usize, cw: u16, ch: u16) -> WindowSize {
    let (cols, rows) = (cols.min(u16::MAX as usize) as u16, rows.min(u16::MAX as usize) as u16);
    // The pty backend multiplies cells by pixel size in u16; avoid overflow.
    let ok = cols.checked_mul(cw).is_some() && rows.checked_mul(ch).is_some();
    WindowSize {
        num_lines: rows,
        num_cols: cols,
        cell_width: if ok { cw } else { 0 },
        cell_height: if ok { ch } else { 0 },
    }
}

impl Terminal {
    pub fn spawn(cfg: TerminalConfig, waker: Waker) -> Result<Terminal> {
        let (shell, args) = match cfg.shell.filter(|s| !s.is_empty()) {
            Some(s) => (s, cfg.args),
            None => {
                let (s, default_args) = sys::default_shell()?;
                (s, if cfg.args.is_empty() { default_args } else { cfg.args })
            }
        };

        let mut env: HashMap<String, String> = HashMap::new();
        env.insert("TERM".into(), "xterm-256color".into());
        env.insert("COLORTERM".into(), "truecolor".into());
        env.insert("TERM_PROGRAM".into(), "ferrum".into());
        env.extend(cfg.env);
        if cfg.argv0.is_some() && cfg.env_remove.is_empty() {
            anyhow::bail!("argv0: needs env_remove");
        }
        let (shell, args) = match cfg.env_remove.is_empty() {
            true => (shell, args),
            false => sys::env_exec(shell, args, &cfg.env_remove, env.keys(), cfg.argv0)?,
        };

        let opts = sys::pty_options(shell, args, cfg.cwd, env)?;
        let (cols, rows) = clamp_dims(cfg.cols, cfg.rows);
        let ws = window_size(cols, rows, 0, 0);
        let pty = tty::new(&opts, ws, 0)?;
        let child = Arc::new(sys::ChildControl::new(&pty, cfg.die_with_parent)?);

        let shared = Arc::new(Shared::new(waker, ws));
        let _ = shared.child.set(child.clone());
        let osc52 = cfg.osc52;
        let tcfg = TermConfig { scrolling_history: cfg.scrollback_lines, ..TermConfig::default() };
        let term = Arc::new(FairMutex::new(Term::new(
            tcfg,
            &Dims { cols, rows },
            Listener(shared.clone()),
        )));

        let lp = PtyLoop::new(term.clone(), shared.clone(), pty)?;
        let sender = lp.sender();
        let _ = shared.input.set(sender.clone());
        shared.set_osc52_policy(osc52);
        shared.set_notify(cfg.notify);
        let thread = lp.spawn()?;

        Ok(Terminal {
            term,
            shared,
            sender,
            thread: Some(thread),
            child,
            ended: false,
            search: Mutex::new(SearchState::default()),
        })
    }

    pub fn pid(&self) -> u32 {
        self.child.pid()
    }

    /// True once the shell has exited and the pty thread has finished.
    pub fn is_exited(&self) -> bool {
        self.shared.exited.load(Ordering::Acquire)
    }

    /// Number of waker invocations so far (diagnostics / tests).
    pub fn wake_count(&self) -> u64 {
        self.shared.wake_count.load(Ordering::Relaxed)
    }

    /// Tells the terminal whether anyone is looking, so a flood of output in a terminal that
    /// is not painted does not wake the UI. Cheap (an atomic store): call it freely.
    pub fn set_visibility(&self, v: Visibility) {
        self.shared.set_visibility(v);
    }

    pub fn visibility(&self) -> Visibility {
        self.shared.visibility()
    }

    /// Sets the theme used to answer OSC 4/10/11 color queries.
    pub fn set_palette(&self, palette: Palette) {
        *self.shared.palette.lock().unwrap_or_else(|e| e.into_inner()) = palette;
    }

    /// With [`TerminalConfig::notify`]: whether a [`Visibility::Hidden`] terminal wakes the
    /// UI for a title (set while a list showing this terminal's row is on screen). Off by
    /// default: a hidden terminal's title is picked up with the next wake for any other
    /// reason. Cheap (an atomic store).
    pub fn set_title_wakes(&self, on: bool) {
        self.shared.set_title_wakes(on);
    }

    /// Current OSC 52 policy.
    pub fn osc52_policy(&self) -> Osc52Policy {
        self.shared.osc52_policy()
    }

    /// Changes the OSC 52 policy; applies to requests parsed from now on.
    pub fn set_osc52_policy(&self, policy: Osc52Policy) {
        self.shared.set_osc52_policy(policy);
    }

    // ------------------------------------------------------------------ events

    /// Drains pending events. Call on the UI thread after a wakeup.
    pub fn poll(&self) -> Vec<TermEvent> {
        self.shared.drain_events()
    }

    // ------------------------------------------------------------------- input

    fn mode(&self) -> TermMode {
        *self.term.lock().mode()
    }

    /// Writes raw bytes to the child (never blocks; queued to the pty thread).
    /// If the child has stopped reading and the input backlog is over its cap
    /// (16 MiB) the bytes are dropped; use [`Terminal::try_write`] to observe that.
    pub fn write(&self, bytes: &[u8]) {
        let _ = self.try_write(bytes);
    }

    /// Like [`Terminal::write`], but returns false (and queues nothing) when the
    /// input backlog is full because the child is not reading its stdin, or after
    /// [`Terminal::end`].
    pub fn try_write(&self, bytes: &[u8]) -> bool {
        // (m-B) after `end` nothing reaches a process, also during the kill's
        // grace or for a group's leftovers
        if self.ended {
            return false;
        }
        self.sender.input(bytes.to_vec())
    }

    /// Bytes of user input queued for the child and not yet fully written.
    pub fn input_backlog(&self) -> usize {
        self.sender.user_backlog()
    }

    /// Pastes text, honoring bracketed-paste mode. Scrolls to the bottom.
    pub fn paste(&self, text: &str) {
        if self.ended {
            return;
        }
        self.scroll_to_bottom();
        let mode = self.mode();
        if mode.contains(TermMode::BRACKETED_PASTE) {
            // Strip ESC so pasted text cannot terminate the bracket early.
            let clean: String = text.chars().filter(|&c| c != '\x1b').collect();
            let mut out = Vec::with_capacity(clean.len() + 12);
            out.extend_from_slice(b"\x1b[200~");
            out.extend_from_slice(clean.as_bytes());
            out.extend_from_slice(b"\x1b[201~");
            let _ = self.sender.input(out);
        } else {
            let t = text.replace("\r\n", "\r").replace('\n', "\r");
            let _ = self.sender.input(t.into_bytes());
        }
    }

    /// Encodes and sends a key press. Returns false if the key has no encoding.
    /// Scrolls the view to the bottom.
    pub fn key_input(&self, key: TermKey, mods: TermMods) -> bool {
        if self.ended {
            return false;
        }
        let mode = self.mode();
        let bytes = encode_key(
            key,
            mods,
            KeyModes {
                app_cursor: mode.contains(TermMode::APP_CURSOR),
                app_keypad: mode.contains(TermMode::APP_KEYPAD),
            },
        );
        if bytes.is_empty() {
            return false;
        }
        self.scroll_to_bottom();
        let _ = self.sender.input(bytes);
        true
    }

    /// Forwards a mouse event if the application enabled mouse reporting (or
    /// alternate-scroll applies). Returns true when the event was consumed; the
    /// app then must not treat it as selection / scrolling. Apps typically skip
    /// this call while Shift is held to let the user select anyway.
    pub fn mouse_event(&self, ev: MouseEvent) -> bool {
        // (after `end`: not consumed, so the app selects and scrolls its kept screen)
        if self.ended {
            return false;
        }
        let mode = self.mode();
        let modes = MouseModes {
            click: mode.contains(TermMode::MOUSE_REPORT_CLICK),
            drag: mode.contains(TermMode::MOUSE_DRAG),
            motion: mode.contains(TermMode::MOUSE_MOTION),
            sgr: mode.contains(TermMode::SGR_MOUSE),
            utf8: mode.contains(TermMode::UTF8_MOUSE),
        };
        if modes.active() {
            if let Some(b) = encode_mouse(ev, modes) {
                let _ = self.sender.input(b);
            }
            return true;
        }
        if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL)
            && matches!(ev.kind, MouseKind::ScrollUp | MouseKind::ScrollDown)
        {
            let key = if ev.kind == MouseKind::ScrollUp { TermKey::Up } else { TermKey::Down };
            let b = encode_key(
                key,
                TermMods::NONE,
                KeyModes { app_cursor: mode.contains(TermMode::APP_CURSOR), app_keypad: false },
            );
            let _ = self.sender.input(b);
            return true;
        }
        false
    }

    /// Reports focus change if the application asked for it (DECSET 1004).
    pub fn focus(&self, focused: bool) {
        if !self.ended && self.mode().contains(TermMode::FOCUS_IN_OUT) {
            let _ = self.sender.input(if focused { &b"\x1b[I"[..] } else { &b"\x1b[O"[..] });
        }
    }

    // ------------------------------------------------------------------ resize

    pub fn resize(&self, cols: u16, rows: u16) {
        self.resize_px(cols, rows, 0, 0);
    }

    /// Resizes grid (with reflow) and pty winsize; `cell_w`/`cell_h` are pixel
    /// sizes of one cell (0 if unknown). Nothing after [`Terminal::end`] (no SIGWINCH reaches
    /// a process; the kept screen keeps its size).
    pub fn resize_px(&self, cols: u16, rows: u16, cell_w: u16, cell_h: u16) {
        if self.ended {
            return;
        }
        let (cols, rows) = clamp_dims(cols, rows);
        let ws = window_size(cols, rows, cell_w, cell_h);
        *self.shared.window.lock().unwrap_or_else(|e| e.into_inner()) = ws;
        self.term.lock().resize(Dims { cols, rows });
        self.sender.send(Msg::Resize(ws));
    }

    pub fn size(&self) -> (usize, usize) {
        let t = self.term.lock();
        (t.columns(), t.screen_lines())
    }

    // --------------------------------------------------------------- scrollback

    /// Scrolls the view; positive = towards older output.
    pub fn scroll(&self, delta_lines: i32) {
        self.term.lock().scroll_display(Scroll::Delta(delta_lines));
    }

    pub fn scroll_to_bottom(&self) {
        let mut t = self.term.lock();
        if t.grid().display_offset() != 0 {
            t.scroll_display(Scroll::Bottom);
        }
    }

    pub fn scroll_to_top(&self) {
        self.term.lock().scroll_display(Scroll::Top);
    }

    /// Lines the view is scrolled above the bottom (0 = following output).
    pub fn scroll_offset(&self) -> usize {
        self.term.lock().grid().display_offset()
    }

    /// Scrollback + screen lines (for a scrollbar).
    pub fn total_lines(&self) -> usize {
        self.term.lock().total_lines()
    }

    // ---------------------------------------------------------------- selection

    fn point_at(t: &Term<Listener>, row: usize, col: usize) -> Point {
        let row = row.min(t.screen_lines().saturating_sub(1));
        let col = col.min(t.columns().saturating_sub(1));
        Point::new(Line(row as i32 - t.grid().display_offset() as i32), Column(col))
    }

    fn side(right_half: bool) -> Side {
        if right_half { Direction::Right } else { Direction::Left }
    }

    /// Starts a selection at a viewport cell. `right_half`: pointer is in the
    /// right half of the cell (matters for simple / block selections).
    pub fn selection_start(&self, kind: SelectionKind, row: usize, col: usize, right_half: bool) {
        let mut t = self.term.lock();
        let p = Self::point_at(&t, row, col);
        let ty = match kind {
            SelectionKind::Simple => SelectionType::Simple,
            SelectionKind::Word => SelectionType::Semantic,
            SelectionKind::Line => SelectionType::Lines,
            SelectionKind::Block => SelectionType::Block,
        };
        t.selection = Some(Selection::new(ty, p, Self::side(right_half)));
    }

    pub fn selection_update(&self, row: usize, col: usize, right_half: bool) {
        let mut t = self.term.lock();
        let p = Self::point_at(&t, row, col);
        if let Some(s) = t.selection.as_mut() {
            s.update(p, Self::side(right_half));
        }
    }

    /// Finishes a drag; an empty selection (plain click) is dropped.
    pub fn selection_end(&self) {
        let mut t = self.term.lock();
        if t.selection.as_ref().is_some_and(|s| s.is_empty()) {
            t.selection = None;
        }
    }

    pub fn selection_clear(&self) {
        self.term.lock().selection = None;
    }

    pub fn select_all(&self) {
        let mut t = self.term.lock();
        let start = Point::new(t.topmost_line(), Column(0));
        let end = Point::new(t.bottommost_line(), t.last_column());
        let mut s = Selection::new(SelectionType::Simple, start, Direction::Left);
        s.update(end, Direction::Right);
        t.selection = Some(s);
    }

    pub fn has_selection(&self) -> bool {
        self.term.lock().selection.is_some()
    }

    pub fn selection_text(&self) -> Option<String> {
        self.term.lock().selection_to_string().filter(|s| !s.is_empty())
    }

    // -------------------------------------------------------------------- links

    /// Hyperlink (OSC 8) or plain `http(s)://` / `file://` URL under a viewport cell.
    /// URL detection is limited to the physical row. OSC 8 targets are filtered
    /// through a scheme allowlist, see [`Terminal::link_info_at`].
    pub fn link_at(&self, row: usize, col: usize) -> Option<String> {
        self.link_info_at(row, col).map(|l| l.uri)
    }

    /// Like [`Terminal::link_at`] but also tells whether the link is an OSC 8
    /// hyperlink and what text is displayed for it, so the app can show the real
    /// target before opening it.
    ///
    /// OSC 8 targets are only returned for the `http`, `https` and `mailto` schemes
    /// (`file:` and custom schemes are refused, as are URIs containing control or
    /// whitespace characters); a cell carrying a refused hyperlink yields `None`.
    pub fn link_info_at(&self, row: usize, col: usize) -> Option<LinkInfo> {
        let t = self.term.lock();
        if row >= t.screen_lines() || col >= t.columns() {
            return None;
        }
        let line = Line(row as i32 - t.grid().display_offset() as i32);
        let grow = &t.grid()[line];
        if let Some(h) = grow[Column(col)].hyperlink() {
            if !osc8_uri_allowed(h.uri()) {
                return None;
            }
            let same = |c: usize| grow[Column(c)].hyperlink().is_some_and(|o| o == h);
            let (mut s, mut e) = (col, col);
            while s > 0 && same(s - 1) {
                s -= 1;
            }
            while e + 1 < t.columns() && same(e + 1) {
                e += 1;
            }
            let visible_text: String = (s..=e)
                .map(|c| &grow[Column(c)])
                .filter(|c| !c.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER))
                .map(|c| if c.c == '\0' { ' ' } else { c.c })
                .collect();
            return Some(LinkInfo { uri: h.uri().to_string(), is_osc8: true, visible_text });
        }
        // The rows of the soft-wrapped line around this one (an address can run over several).
        const MAX_WRAPPED: i32 = 16;
        let last = Column(t.columns() - 1);
        let wraps = |l: Line| t.grid()[l][last].flags.contains(Flags::WRAPLINE);
        let (mut top, mut bottom) = (line, line);
        while top > t.topmost_line() && line.0 - top.0 < MAX_WRAPPED && wraps(top - 1) {
            top -= 1;
        }
        while bottom < t.bottommost_line() && bottom.0 - line.0 < MAX_WRAPPED && wraps(bottom) {
            bottom += 1;
        }
        // Collect ((row, col), char) skipping wide spacers, find whitespace-delimited token.
        let mut chars: Vec<((i32, usize), char)> = Vec::with_capacity(t.columns());
        for l in top.0..=bottom.0 {
            for c in 0..t.columns() {
                let cell = &t.grid()[Line(l)][Column(c)];
                if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                    continue;
                }
                // (a program's own link beside the address is not part of it)
                chars.push(((l, c), if cell.hyperlink().is_some() { ' ' } else { cell.c }));
            }
        }
        let col = (line.0, col);
        let idx = chars.iter().position(|&(c, _)| c >= col)?;
        let ok = |ch: char| !ch.is_whitespace() && ch != '\0';
        let (idx, _) = if chars[idx].0 == col { (idx, ()) } else { (idx.checked_sub(1)?, ()) };
        if !ok(chars[idx].1) {
            return None;
        }
        let mut s = idx;
        while s > 0 && ok(chars[s - 1].1) {
            s -= 1;
        }
        let mut e = idx;
        while e + 1 < chars.len() && ok(chars[e + 1].1) {
            e += 1;
        }
        let mut token: String = chars[s..=e].iter().map(|&(_, c)| c).collect();
        // Strip leading wrappers / trailing punctuation; keep the click inside it.
        let lead = token.chars().take_while(|c| "([<'\"".contains(*c)).count();
        let mut end_trim = 0;
        for c in token.chars().rev() {
            if ".,;:!?)]}>'\"".contains(c) {
                end_trim += 1;
            } else {
                break;
            }
        }
        let total = token.chars().count();
        if lead + end_trim >= total {
            return None;
        }
        let rel = idx - s;
        if rel < lead || rel >= total - end_trim {
            return None;
        }
        token = token.chars().skip(lead).take(total - lead - end_trim).collect();
        let lower = token.to_ascii_lowercase();
        if ["http://", "https://", "file://", "ftp://"].iter().any(|p| lower.starts_with(p))
            && token.len() > 8
        {
            Some(LinkInfo { uri: token.clone(), is_osc8: false, visible_text: token })
        } else {
            None
        }
    }

    // ------------------------------------------------------------------- search

    /// Searches scrollback + screen (literal text; case-insensitive unless the
    /// query contains an uppercase letter). Repeating the same query continues
    /// from the previous match, wrapping around. The view scrolls to reveal it.
    pub fn search(&self, query: &str, direction: SearchDirection) -> Option<SearchMatch> {
        let mut st = self.search.lock().unwrap_or_else(|e| e.into_inner());
        if query.is_empty() {
            *st = SearchState::default();
            return None;
        }
        let mut re = RegexSearch::new(&regex_escape(query)).ok()?;
        let mut t = self.term.lock();
        if st.query != query {
            st.query = query.to_string();
            st.last = None;
        }
        let off = t.grid().display_offset() as i32;
        let (origin, side, dir) = match (direction, st.last) {
            (SearchDirection::Forward, Some((_, e))) => {
                (e.add(&*t, Boundary::None, 1), Direction::Left, Direction::Right)
            }
            (SearchDirection::Backward, Some((s, _))) => {
                (s.sub(&*t, Boundary::None, 1), Direction::Right, Direction::Left)
            }
            (SearchDirection::Forward, None) => {
                (Point::new(Line(-off), Column(0)), Direction::Left, Direction::Right)
            }
            (SearchDirection::Backward, None) => (
                Point::new(Line(t.screen_lines() as i32 - 1 - off), t.last_column()),
                Direction::Right,
                Direction::Left,
            ),
        };
        let m = t.search_next(&mut re, origin, dir, side, None)?;
        let (s, e) = (*m.start(), *m.end());
        st.last = Some((s, e));
        t.scroll_to_point(s);
        let g = |p: Point| GridPos { line: p.line.0, col: p.column.0 };
        Some(SearchMatch { start: g(s), end: g(e) })
    }

    pub fn search_clear(&self) {
        *self.search.lock().unwrap_or_else(|e| e.into_inner()) = SearchState::default();
    }

    // ---------------------------------------------------------------- snapshot

    /// Copies the visible viewport (honoring the scroll offset) into `buf`.
    /// Returns true if anything changed since the previous snapshot into `buf`.
    /// Re-arms the waker.
    pub fn snapshot(&self, buf: &mut RenderBuf) -> bool {
        self.shared.consume();
        let t = self.term.lock();
        let (cols, rows) = (t.columns(), t.screen_lines());
        let off = t.grid().display_offset();
        let mode = *t.mode();

        let mut changed = false;
        if buf.cols != cols || buf.rows != rows {
            buf.cols = cols;
            buf.rows = rows;
            buf.cells.clear();
            buf.cells.resize(cols * rows, Cell::default());
            buf.line_gen = vec![0; rows];
            buf.dirty = vec![true; rows];
            buf.selection = vec![None; rows];
            buf.all_dirty = true;
            changed = true;
        } else {
            buf.all_dirty = false;
            buf.dirty.iter_mut().for_each(|d| *d = false);
        }
        let next_gen = buf.generation + 1;
        let grid = t.grid();

        // Selection per row.
        let sel = t.selection.as_ref().and_then(|s| s.to_range(&t));
        for r in 0..rows {
            let line = Line(r as i32 - off as i32);
            let new_sel = sel.and_then(|s| {
                if line < s.start.line || line > s.end.line {
                    return None;
                }
                if s.is_block {
                    let (a, b) = (s.start.column.0.min(s.end.column.0), s.start.column.0.max(s.end.column.0));
                    Some((a, b))
                } else {
                    let a = if line == s.start.line { s.start.column.0 } else { 0 };
                    let b = if line == s.end.line { s.end.column.0 } else { cols - 1 };
                    Some((a, b.min(cols - 1)))
                }
            });

            let grow = &grid[line];
            let mut row_changed = buf.selection[r] != new_sel;
            buf.selection[r] = new_sel;
            let base = r * cols;
            for c in 0..cols {
                let src = &grow[Column(c)];
                let dst = &mut buf.cells[base + c];
                if cell_differs(dst, src) {
                    convert_cell(dst, src);
                    row_changed = true;
                }
            }
            if row_changed {
                buf.dirty[r] = true;
                buf.line_gen[r] = next_gen;
                changed = true;
            }
        }

        // Cursor.
        let cs = t.cursor_style();
        let cur_row = t.grid().cursor.point.line.0 + off as i32;
        let mut cursor = Cursor {
            row: cur_row.max(0) as usize,
            col: t.grid().cursor.point.column.0,
            shape: match cs.shape {
                VteShape::Block => CursorShape::Block,
                VteShape::Underline => CursorShape::Underline,
                VteShape::Beam => CursorShape::Beam,
                VteShape::HollowBlock => CursorShape::HollowBlock,
                VteShape::Hidden => CursorShape::Block,
            },
            visible: mode.contains(TermMode::SHOW_CURSOR)
                && cs.shape != VteShape::Hidden
                && cur_row >= 0
                && (cur_row as usize) < rows,
            blinking: cs.blinking,
        };
        if grid[t.grid().cursor.point].flags.contains(Flags::WIDE_CHAR_SPACER) && cursor.col > 0 {
            cursor.col -= 1;
        }
        if cursor != buf.cursor {
            for r in [buf.cursor.row, cursor.row] {
                if r < rows {
                    buf.dirty[r] = true;
                    buf.line_gen[r] = next_gen;
                }
            }
            buf.cursor = cursor;
            changed = true;
        }

        let flags = TermFlags {
            alt_screen: mode.contains(TermMode::ALT_SCREEN),
            mouse_mode: mode.intersects(TermMode::MOUSE_MODE),
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
            app_cursor: mode.contains(TermMode::APP_CURSOR),
            app_keypad: mode.contains(TermMode::APP_KEYPAD),
            focus_reporting: mode.contains(TermMode::FOCUS_IN_OUT),
        };
        let total = t.total_lines();
        if flags != buf.flags || off != buf.scroll_offset || total != buf.total_lines {
            changed = true;
        }
        buf.flags = flags;
        buf.scroll_offset = off;
        buf.total_lines = total;
        if changed {
            buf.generation = next_gen;
        }
        changed
    }
}

/// Schemes an OSC 8 target may use. `file:` is deliberately absent: the program
/// controls the target, and opening e.g. a `.desktop` file or an executable through
/// the desktop's URL handler would run attacker-chosen code.
const OSC8_SCHEMES: [&str; 3] = ["http", "https", "mailto"];

fn osc8_uri_allowed(uri: &str) -> bool {
    if uri.len() > 2048 || uri.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let Some((scheme, _)) = uri.split_once(':') else { return false };
    OSC8_SCHEMES.iter().any(|s| scheme.eq_ignore_ascii_case(s))
}

fn regex_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for c in s.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn conv_color(c: Color) -> TermColor {
    match c {
        Color::Spec(rgb) => TermColor::Rgb(rgb.r, rgb.g, rgb.b),
        Color::Indexed(i) if i < 16 => TermColor::Ansi(i),
        Color::Indexed(i) => TermColor::Indexed(i),
        Color::Named(n) => {
            let i = n as usize;
            match i {
                0..=15 => TermColor::Ansi(i as u8),
                259..=266 => TermColor::Ansi((i - 259) as u8),
                x if x == NamedColor::Background as usize => TermColor::Background,
                _ => TermColor::Foreground,
            }
        }
    }
}

fn conv_flags(f: Flags, link: bool) -> CellFlags {
    let mut o = CellFlags::empty();
    let map = [
        (Flags::BOLD, CellFlags::BOLD),
        (Flags::ITALIC, CellFlags::ITALIC),
        (Flags::UNDERLINE, CellFlags::UNDERLINE),
        (Flags::DOUBLE_UNDERLINE, CellFlags::DOUBLE_UNDERLINE),
        (Flags::UNDERCURL, CellFlags::CURLY_UNDERLINE),
        (Flags::DOTTED_UNDERLINE, CellFlags::DOTTED_UNDERLINE),
        (Flags::DASHED_UNDERLINE, CellFlags::DASHED_UNDERLINE),
        (Flags::STRIKEOUT, CellFlags::STRIKETHROUGH),
        (Flags::INVERSE, CellFlags::INVERSE),
        (Flags::DIM, CellFlags::DIM),
        (Flags::HIDDEN, CellFlags::HIDDEN),
        (Flags::WIDE_CHAR, CellFlags::WIDE),
        (Flags::WIDE_CHAR_SPACER, CellFlags::WIDE_SPACER),
        (Flags::LEADING_WIDE_CHAR_SPACER, CellFlags::WIDE_SPACER),
        (Flags::WRAPLINE, CellFlags::WRAPLINE),
    ];
    for (a, b) in map {
        if f.contains(a) {
            o |= b;
        }
    }
    if link {
        o |= CellFlags::LINK;
    }
    o
}

fn cell_differs(dst: &Cell, src: &alacritty_terminal::term::cell::Cell) -> bool {
    dst.ch != src.c
        || dst.fg != conv_color(src.fg)
        || dst.bg != conv_color(src.bg)
        || dst.zerowidth.as_deref() != zerowidth(src)
        || dst.flags != conv_flags(src.flags, src.hyperlink().is_some())
}

fn convert_cell(dst: &mut Cell, src: &alacritty_terminal::term::cell::Cell) {
    dst.ch = src.c;
    dst.fg = conv_color(src.fg);
    dst.bg = conv_color(src.bg);
    dst.zerowidth = zerowidth(src).map(|z| z.to_vec().into_boxed_slice());
    dst.flags = conv_flags(src.flags, src.hyperlink().is_some());
}

/// A cell's zero-width characters, at most [`MAX_ZEROWIDTH`].
fn zerowidth(src: &alacritty_terminal::term::cell::Cell) -> Option<&[char]> {
    src.zerowidth().map(|z| &z[..z.len().min(MAX_ZEROWIDTH)])
}

/// Waits (polling) until the pty thread reports exit, up to `limit`.
fn wait_exited(shared: &Shared, limit: Duration) -> bool {
    let end = Instant::now() + limit;
    while !shared.exited.load(Ordering::Acquire) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(2));
    }
    shared.exited.load(Ordering::Acquire)
}

/// Hangup -> (grace) -> kill escalation (Unix: SIGHUP / SIGKILL to the process group;
/// Windows: close the pseudoconsole / terminate the job), then stops the pty thread and
/// joins it (which reaps the child and closes the pty). `deadline` bounds the total wait;
/// returns true if everything was torn down. `session`: the child was running when the close
/// began, so its session id still names its session (see `stop_session`).
fn finish_shutdown(
    shared: &Shared,
    sender: &pty_loop::LoopSender,
    child: &sys::ChildControl,
    thread: JoinHandle<()>,
    deadline: Option<Instant>,
    session: bool,
) -> bool {
    let start = Instant::now();
    let left = |want: Duration| match deadline {
        Some(d) => want.min(d.saturating_duration_since(Instant::now())),
        None => want,
    };
    // `die_with_parent` (Linux): the other processes of the child's
    // SESSION (a job-control shell's `cmd &` runs in a group of its own there, which the
    // group's hangup never reaches) get the hangup too
    let jobs = session && child.signal_session(HANGUP) > 0;
    if !shared.exited.load(Ordering::Acquire) && !wait_exited(shared, left(Duration::from_millis(500))) {
        child.kill();
        wait_exited(shared, left(Duration::from_millis(1000)));
    }
    // `die_with_parent` (Linux 6.9+): members of the child's group that ignored the hangup
    // (a tool under `nohup`) while the child itself exited on it get SIGKILL once the grace
    // is over, through the child's pidfd, never by number. Waits
    // only while something is left, within the grace and the deadline.
    if child.group_left().is_some() {
        let grace = start + Duration::from_millis(500);
        let end = deadline.map_or(grace, |d| d.min(grace));
        while child.group_left() == Some(true) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        child.kill_group_left();
    }
    if session {
        stop_session(child, jobs, start, deadline);
    }
    if deadline.is_some() && !shared.exited.load(Ordering::Acquire) {
        return false;
    }
    sender.send(Msg::Shutdown);
    let _ = thread.join();
    true
}

/// SIGHUP (Unix; unused on Windows, where the session signals are no-ops).
#[cfg(unix)]
const HANGUP: i32 = libc::SIGHUP;
#[cfg(not(unix))]
const HANGUP: i32 = 1;
#[cfg(unix)]
const KILL: i32 = libc::SIGKILL;
#[cfg(not(unix))]
const KILL: i32 = 9;

/// The end of the hangup's grace for the child's session (`jobs`: some
/// member got the hangup): waits while one is left, within the grace of 500 ms from `start`
/// and the deadline (a check every 20 ms, only during a close), then SIGKILL to what is left,
/// in a few passes (what a member forked before a SIGKILL landed). Trusted only because the
/// child was running when the close began (`finish_shutdown`'s `session`): its session id
/// then still names its session (the child was reaped during this close, at most about a
/// second and a half ago, far too little for the pid numbers to go round `pid_max` to a new
/// session of that number; and while any member lives the number is not free at all).
fn stop_session(child: &sys::ChildControl, jobs: bool, start: Instant, deadline: Option<Instant>) {
    if jobs {
        let grace = start + Duration::from_millis(500);
        let end = deadline.map_or(grace, |d| d.min(grace));
        while child.signal_session(0) > 0 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    for _ in 0..4 {
        if child.signal_session(KILL) == 0 {
            break;
        }
    }
}

impl Terminal {
    /// Terminates the shell and waits (up to `timeout`) until it is reaped and the
    /// pty thread has finished. For app exit, where leaving a process behind is worse
    /// than waiting. Returns false on timeout; teardown then continues in the
    /// background exactly as with a plain drop.
    pub fn shutdown_blocking(mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let running = !self.shared.exited.load(Ordering::Acquire);
        if running {
            self.child.hangup(&self.sender);
        }
        let Some(thread) = self.thread.take() else { return true };
        if finish_shutdown(&self.shared, &self.sender, &self.child, thread, Some(deadline), running) {
            true
        } else {
            // Timed out (the child was killed but is not reaped yet). The join
            // handle is gone, so just ask the pty thread to stop; it reaps the child
            // when its pty drops.
            self.sender.send(Msg::Shutdown);
            false
        }
    }
}

impl Terminal {
    /// Ends the process exactly as a drop does (the hangup now; on a detached reaper thread the
    /// kill escalation, the group's leftovers, the reap and the pty's close) but keeps the grid:
    /// the screen and the scrollback stay readable, and nothing reaches a process any more: input,
    /// pastes, keys, mouse and focus reports and sizes are dropped from here on, also during the
    /// kill's grace (m-B). Never blocks. A second call, and the drop
    /// afterwards, do nothing.
    pub fn end(&mut self) {
        if std::mem::replace(&mut self.ended, true) {
            return;
        }
        self.end_now();
    }

    /// Has [`Terminal::end`] run?
    pub fn is_ended(&self) -> bool {
        self.ended
    }

    fn end_now(&mut self) {
        let running = !self.shared.exited.load(Ordering::Acquire);
        if running {
            self.child.hangup(&self.sender);
        }
        let Some(thread) = self.thread.take() else { return };
        let (shared, sender, child) = (self.shared.clone(), self.sender.clone(), self.child.clone());
        let spawned = std::thread::Builder::new().name("ferrum-term-reaper".into()).spawn(move || {
            finish_shutdown(&shared, &sender, &child, thread, None, running);
            // the child is reaped: the `die_with_parent` watcher stands down
            // here, so its wait (up to a second for a stopped watcher) never runs on the thread
            // that drops the terminal later
            child.stand_down_watch();
        });
        if let Err(e) = spawned {
            // No thread to escalate from: kill outright so nothing lingers.
            log::warn!("cannot spawn terminal reaper: {e}");
            if !self.shared.exited.load(Ordering::Acquire) {
                self.child.kill();
            }
            if running {
                self.child.signal_session(KILL);
            }
            self.sender.send(Msg::Shutdown);
        }
    }
}

impl Drop for Terminal {
    /// Never blocks the caller: the hangup is sent right away and a detached reaper
    /// thread handles the kill escalation, reaping the child and joining the pty
    /// thread. Use [`Terminal::shutdown_blocking`] to wait for that instead.
    fn drop(&mut self) {
        if !self.ended {
            self.end_now();
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod ptywatch_hook_tests {
    use super::*;

    /// This test binary never calls `ptywatch_main_if_requested`, so a
    /// `die_with_parent` terminal is refused (the flag cannot be used in a binary that forgot
    /// the hook); one without the flag starts.
    #[test]
    fn a_binary_without_the_watcher_hook_cannot_set_die_with_parent() {
        let waker: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let cfg = |die_with_parent| TerminalConfig { shell: Some("/bin/sh".into()), args: vec!["-c".into(), "exit 0".into()], die_with_parent, ..Default::default() };
        let e = Terminal::spawn(cfg(true), waker.clone()).err().expect("refused without the hook");
        assert!(format!("{e:#}").contains("die_with_parent") && format!("{e:#}").contains("ptywatch_main_if_requested"), "{e:#}");
        let t = Terminal::spawn(cfg(false), waker).expect("a plain terminal starts");
        assert!(t.shutdown_blocking(Duration::from_secs(5)));
    }
}

//! Integrated terminal: a `PanelView` (id `terminal`) rendering a `ferrum_term`
//! emulator grid, with multiple terminals, selection, links, find and settings.
//!
//! Module map: `grid.rs` (row caches + painting), `boxdraw.rs` (box/block glyph
//! primitives), `powerline.rs` (Powerline separators drawn as images), `input.rs` (keys,
//! mouse, wheel), `cmds.rs` (commands, default bindings, scripted-mode helpers).
//!
//! Symbols (Private Use Area characters) come from the font fallback chain of
//! `TextSystem::font_for_pua`; a symbol no font has leaves its cell empty
//! and shows a one-time hint per window.
//!
//! Rules kept: no pty is spawned until the panel is first shown; the model snapshot is
//! taken once per painted frame; the cursor only blinks while the view and window are
//! focused (and stops after 10 s of inactivity); resizes are debounced.
//!
//! Sessions run on the window's host (`host::term::HostTerminal`): on a WSL host the default
//! terminal is the distribution user's shell running inside the distribution (cwd = the
//! remote folder, the login-shell environment), `Terminal: Create New Terminal (Local)`
//! opens a local shell beside it. A remote terminal answers selection / link / find queries
//! asynchronously: the view remembers what it asked ([`Ask`]) and finishes the action when
//! the answer arrives, never waiting.

mod boxdraw;
mod cmds;
mod grid;
pub(crate) mod input;
mod powerline;

pub use input::open_uri as open_external;
pub use cmds::{DEFAULT_COMMANDS_TO_SKIP_SHELL, add_default_bindings, cell_center, invalidate_rows, register_commands, running_count, screen_text, shell_count, close_task, shutdown_all, skip_shell_filter, take_terminals};

use crate::icons::{self, Icon};
use crate::keymap::ContextKeys;
use crate::notify::Level;
use crate::workbench::views::PanelView;
use crate::workbench::{Focus, TIMER_USER_BASE, Workbench};
use ferrum_gfx::ui::{ScrollMetrics, Scrollbar, TextInput, TextInputStyle};
use ferrum_gfx::{Color, Cx, Event, FontId, FontSpec, Point, Rect, Scene};
use crate::host::term::{Answer, HostTermEvent, HostTerminal};
use ferrum_term::{CursorShape, Palette, RenderBuf, SearchMatch, TerminalConfig};
use grid::{GridStyle, RowCache, col, edge};
use serde_json::{Value, json};
use std::any::Any;
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub const ID: &str = "terminal";

/// The hint shown the first time a symbol has no font.
pub const SYMBOL_HINT: &str = "Your prompt uses symbols this font does not have. Install a Nerd Font or set terminal.integrated.fontFamily.";
pub(crate) const SYMBOL_HINT_TOAST: &str = "terminal.symbolHint";
/// `dont_show` key of the hint ("Don't show again").
pub(crate) const DONT_SHOW_SYMBOL_HINT: &str = "terminal.symbolHint";

const TIMER_BLINK: u64 = TIMER_USER_BASE + 0x7E10;
const TIMER_RESIZE: u64 = TIMER_USER_BASE + 0x7E11;
const TIMER_BELL: u64 = TIMER_USER_BASE + 0x7E12;

const BLINK_INTERVAL: Duration = Duration::from_millis(530);
const BLINK_IDLE_STOP: Duration = Duration::from_secs(10);
const RESIZE_DEBOUNCE: Duration = Duration::from_millis(70);
const BELL_FLASH: Duration = Duration::from_millis(1200);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CursorStyleSetting {
    Block,
    Beam,
    Underline,
}

#[derive(Clone, Debug, PartialEq)]
struct TermSettings {
    font_size: f32,
    family: String,
    scrollback: usize,
    cursor_style: CursorStyleSetting,
    blink: bool,
    copy_on_select: bool,
}

/// Most scrollback lines a setting can ask for (VS Code's own maximum): a workspace file must
/// not be able to make the terminal hold millions of rows. The setting is a restricted key,
/// so while a folder is untrusted only the user's value counts.
pub const MAX_SCROLLBACK: f64 = 100_000.0;

fn clamp_scrollback(v: f64, is_number: bool) -> usize {
    if is_number && v >= 0.0 { v.min(MAX_SCROLLBACK) as usize } else { 1000 }
}

#[cfg(test)]
mod scrollback_tests {
    use super::*;

    #[test]
    fn scrollback_is_capped() {
        assert_eq!(clamp_scrollback(1e9, true), 100_000);
        assert_eq!(clamp_scrollback(500.0, true), 500);
        assert_eq!(clamp_scrollback(-1.0, true), 1000);
        assert_eq!(clamp_scrollback(5.0, false), 1000);
        assert!(crate::trust::is_restricted_key("terminal.integrated.scrollback"));
    }
}

fn read_settings(wb: &Workbench) -> TermSettings {
    let s = &wb.settings;
    let fs = s.get_f64("terminal.integrated.fontSize");
    let sb = s.get_f64("terminal.integrated.scrollback");
    TermSettings {
        font_size: if fs >= 6.0 { fs.min(72.0) as f32 } else { 13.5 },
        family: s.get_string("terminal.integrated.fontFamily").replace(['\'', '"'], ""),
        scrollback: clamp_scrollback(sb, s.value("terminal.integrated.scrollback").is_number()),
        cursor_style: match s.get_string("terminal.integrated.cursorStyle").as_str() {
            "line" => CursorStyleSetting::Beam,
            "underline" => CursorStyleSetting::Underline,
            _ => CursorStyleSetting::Block,
        },
        blink: s.get_bool("terminal.integrated.cursorBlinking"),
        copy_on_select: s.get_bool("terminal.integrated.copyOnSelection"),
    }
}

/// What a pending asynchronous terminal query is for.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Ask {
    /// Copy the selection to the clipboard.
    Copy,
    /// Ctrl+click: open the link.
    OpenLink,
    /// Ctrl+hover: show the link target in the status bar.
    HoverLink,
    /// Find: highlight the match.
    Find,
    /// `runSelectedText` from the terminal selection.
    RunSelected,
}

/// One terminal session.
pub(crate) struct Tab {
    pub term: HostTerminal,
    pub buf: RenderBuf,
    pub rows: Vec<RowCache>,
    pub title: String,
    pub shell_name: String,
    pub cwd: Option<crate::host::HostPath>,
    /// Asynchronous queries in flight (remote terminals): request id -> purpose.
    pub asks: HashMap<u64, Ask>,
    /// The last selected text a remote terminal reported (dump-state).
    pub last_selection: Option<String>,
    /// The session ended without an exit status (connection lost): why.
    pub lost: Option<String>,
    /// The host generation the session was started on (0 = local).
    pub generation: u64,
    /// `Some(code)` once the shell exited and the tab is kept open for a non-zero code.
    pub exited: Option<Option<i32>>,
    pub bell_until: Option<Instant>,
    /// Grid size last sent to the pty.
    pub dims: (u16, u16),
    pub pending: Option<((u16, u16), Instant)>,
    pub last_resize: Instant,
    pub wakes_seen: u64,
    pub selecting: bool,
    /// Button whose press was reported to the application (so its release is too).
    pub reported: Option<ferrum_term::MouseButton>,
    pub wheel_accum: f32,
    pub find_match: Option<SearchMatch>,
    /// This tab runs one command instead of a shell ([`Task`]): its tag. The exit of the
    /// command is reported to whoever asked for it (`Workbench::task_exits`).
    pub task: Option<String>,
}

/// One command run in a terminal tab of its own, in front of the user (an agent's own
/// sign-in command): the program is started directly, never through a shell, and what the
/// user types goes to that program only. When it exits, `(tag, exit code)` is pushed to
/// `Workbench::task_exits` on the wake that brings the exit (no polling).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    /// Absolute path of the program.
    pub program: String,
    pub args: Vec<String>,
    pub cwd: std::path::PathBuf,
    /// The tab's title.
    pub title: String,
    pub tag: String,
    /// Run it on the window's REMOTE host (inside the WSL distribution), in this directory
    /// there: `program` is then a path of that host. `None`: this machine.
    pub remote_cwd: Option<ferrum_remote::RemotePath>,
}

/// Show the terminal panel, focus it, open a new terminal (the window's host: the WSL
/// distribution's shell in a remote window) and type `text` into it without running it.
pub fn type_in_new_terminal(wb: &mut Workbench, cx: &mut Cx, text: &str) -> bool {
    let Some(i) = wb.panel.index_of(ID) else { return false };
    wb.panel.active = i;
    wb.panel.visible = true;
    wb.focus_panel(cx);
    let text = text.to_string();
    cmds::with_view(wb, |v, _| v.type_in_new(text)).is_some()
}

/// Show the terminal panel, focus it and run `task` in a new tab.
pub fn run_task(wb: &mut Workbench, cx: &mut Cx, task: Task) -> bool {
    let Some(i) = wb.panel.index_of(ID) else { return false };
    wb.panel.active = i;
    // Agent Mode: the task sheet shows this one command; no shell is ever started there
    let agent_mode = crate::agent_mode::is_agent(wb);
    if agent_mode {
        crate::agent_mode::pane::sheet_started(wb, task.tag.strip_prefix("agent.signin.").unwrap_or(&task.tag), &task.tag);
    }
    wb.focus_panel(cx);
    cmds::with_view(wb, |v, _| {
        v.user_started |= !agent_mode;
        v.spawn_failed = false;
        v.tasks.push(task);
    })
    .is_some()
}

impl Tab {
    pub fn display_title(&self) -> &str {
        if self.title.is_empty() { &self.shell_name } else { &self.title }
    }

    /// Snapshot into `buf` (once per frame / script poll); keeps the row caches honest.
    pub fn snapshot(&mut self) {
        self.term.snapshot(&mut self.buf);
        if self.buf.all_dirty {
            self.rows.clear();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum UiHit {
    Tab(usize),
    Kill(usize),
    New,
    KillActive,
}

impl UiHit {
    /// The tooltip of an icon-only button (`None`: a tab). Exhaustive.
    fn tip(self) -> Option<(&'static str, &'static str)> {
        match self {
            UiHit::New => Some(("New Terminal", "workbench.action.terminal.new")),
            UiHit::Kill(_) | UiHit::KillActive => Some(("Kill Terminal", "workbench.action.terminal.kill")),
            UiHit::Tab(_) => None,
        }
    }
}

/// Geometry of the last paint, used for input.
#[derive(Clone, Default)]
pub(crate) struct Geo {
    pub rect: Rect,
    pub origin: Point,
    pub grid: Rect,
    pub track: Rect,
    pub cw: f32,
    pub ch: f32,
    pub hits: Vec<(Rect, UiHit)>,
    pub find: Rect,
}

pub(crate) struct FindBar {
    pub input: TextInput,
    pub open: bool,
}

pub struct TerminalView {
    pub(crate) tabs: Vec<Tab>,
    pub(crate) active: usize,
    want_new: u32,
    /// Lines `runSelectedText` asked for before any shell existed: sent once it is spawned.
    /// Text for the shell once it exists: (text, press Enter after it).
    pending_text: Vec<(String, bool)>,
    /// Commands waiting for a tab of their own (spawned by the next paint).
    tasks: Vec<Task>,
    spawn_failed: bool,
    /// The next new terminal is a LOCAL shell even on a remote host.
    want_local: bool,
    /// The user deliberately opened a terminal (toggle / new / focus command, Enter or a
    /// click on the placeholder). A panel that is merely visible because the layout was
    /// restored never spawns a shell on its own.
    pub(crate) user_started: bool,
    settings: TermSettings,
    settings_at: Option<Instant>,
    theme_name: String,
    style: GridStyle,
    font: FontId,
    cursor_color: Color,
    cursor_fg: Color,
    selection_color: Color,
    match_color: Color,
    pub(crate) geo: Geo,
    pub(crate) scrollbar: Scrollbar,
    pub(crate) focused: bool,
    blink_on: bool,
    blink_armed: bool,
    blink_due: Instant,
    last_activity: Instant,
    osc52_notified: bool,
    /// The missing-symbol hint was considered in this window (shown at most once).
    symbol_hint: bool,
    /// Powerline separator images.
    seps: powerline::Cache,
    pub(crate) link_shown: bool,
    pub(crate) find: FindBar,
    /// Total snapshots taken for painting (diagnostics).
    pub(crate) paints: u64,
}

impl Default for TerminalView {
    fn default() -> Self {
        Self::new()
    }
}

impl TerminalView {
    pub fn new() -> TerminalView {
        TerminalView {
            tabs: Vec::new(),
            active: 0,
            want_new: 0,
            pending_text: Vec::new(),
            tasks: Vec::new(),
            spawn_failed: false,
            want_local: false,
            user_started: false,
            settings: TermSettings {
                font_size: 14.0,
                family: String::new(),
                scrollback: 1000,
                cursor_style: CursorStyleSetting::Block,
                blink: false,
                copy_on_select: false,
            },
            settings_at: None,
            theme_name: String::new(),
            style: GridStyle { font: FontId::MONO, size: 14.0, cw: 8.0, ch: 17.0, pal: Palette::default(), epoch: 1 },
            font: FontId::MONO,
            cursor_color: Color::WHITE,
            cursor_fg: Color::BLACK,
            selection_color: Color::TRANSPARENT,
            match_color: Color::TRANSPARENT,
            geo: Geo::default(),
            scrollbar: Scrollbar::vertical(),
            focused: false,
            blink_on: true,
            blink_armed: false,
            blink_due: Instant::now(),
            last_activity: Instant::now(),
            osc52_notified: false,
            symbol_hint: false,
            seps: powerline::Cache::default(),
            link_shown: false,
            find: FindBar { input: TextInput::new().with_placeholder("Find"), open: false },
            paints: 0,
        }
    }

    pub(crate) fn active_tab(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active)
    }

    pub(crate) fn touch(&mut self) {
        self.last_activity = Instant::now();
        self.blink_on = true;
    }

    /// Ask for one more terminal; it is spawned by the next paint (with the right size).
    pub fn request_new(&mut self) {
        self.want_new += 1;
        self.spawn_failed = false;
        self.user_started = true;
    }

    /// Ask for one more LOCAL terminal (on a remote host: a shell on this machine).
    pub fn request_new_local(&mut self) {
        self.want_local = true;
        self.request_new();
    }

    /// Send `text` + Enter to the active shell; with no shell yet, one is created and the
    /// text is sent as soon as it exists.
    pub fn run_text(&mut self, text: String) {
        match self.active_tab() {
            Some(t) if t.exited.is_none() => {
                t.term.paste(text.trim_end_matches(['\n', '\r']));
                t.term.write(b"\r");
            }
            _ => {
                self.pending_text.push((text, true));
                if self.tabs.is_empty() {
                    self.request_new();
                }
            }
        }
    }

    /// Open a NEW terminal and type `text` into its shell WITHOUT pressing Enter (the user
    /// reviews it and runs it: Git's "Open in Terminal" after an authentication failure).
    pub fn type_in_new(&mut self, text: String) {
        self.request_new();
        self.pending_text.push((text, false));
    }

    /// A deliberate user action showed the terminal: a shell may be started.
    pub fn user_opened(&mut self) {
        if !self.user_started {
            self.user_started = true;
            self.spawn_failed = false;
        }
    }

    pub fn invalidate_rows(&mut self) {
        self.style.epoch += 1;
    }

    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    // ------------------------------------------------------------------ style

    fn ensure_style(&mut self, wb: &Workbench, cx: &mut Cx) {
        let now = Instant::now();
        let mut changed = false;
        if self.settings_at.is_none_or(|t| now.duration_since(t) > Duration::from_millis(300)) {
            let s = read_settings(wb);
            if s != self.settings || self.settings_at.is_none() {
                if s.family != self.settings.family || self.settings_at.is_none() {
                    self.font = if s.family.is_empty() {
                        FontId::MONO
                    } else {
                        cx.text().font(&FontSpec::new(s.family.clone()))
                    };
                }
                self.settings = s;
                changed = true;
            }
            self.settings_at = Some(now);
        }
        if self.theme_name != wb.theme.name {
            self.theme_name = wb.theme.name.clone();
            let t = crate::theme::load_theme(&wb.theme.name);
            let mut ansi = [[0u8; 4]; 16];
            for (i, a) in ansi.iter_mut().enumerate() {
                *a = t.ansi(i);
            }
            let fg = t.color("terminal.foreground").unwrap_or([204, 204, 204, 255]);
            let bg = t.color("terminal.background").unwrap_or([24, 24, 24, 255]);
            self.style.pal = Palette { ansi, fg, bg };
            self.cursor_color = col(t.color("terminalCursor.foreground").unwrap_or(fg));
            self.cursor_fg = col(t.color("terminalCursor.background").unwrap_or(bg));
            self.selection_color = t.color("terminal.selectionBackground").map(col).unwrap_or(wb.theme.selection);
            self.match_color = t.color("terminal.findMatchHighlightBackground").map(col).unwrap_or(wb.theme.find_match_highlight);
            for tab in &self.tabs {
                tab.term.set_palette(self.style.pal.clone());
            }
            changed = true;
        }
        // Half pixels are kept (the default is 13.5), like the editor font.
        let size = crate::workbench::editor_font_px(self.settings.font_size, wb.m.zoom);
        let mm = cx.text().monospace_metrics(self.font, size);
        let ch = mm.line_height.max((size * 1.15).round());
        let (font, cw) = (self.font, mm.advance);
        if font != self.style.font || size != self.style.size || cw != self.style.cw || ch != self.style.ch {
            self.style.font = font;
            self.style.size = size;
            self.style.cw = cw;
            self.style.ch = ch;
            changed = true;
        }
        if changed {
            self.style.epoch += 1;
        }
    }

    // ------------------------------------------------------------------ tabs

    fn spawn_tab(&mut self, wb: &mut Workbench, cols: u16, rows: u16) {
        let local = std::mem::take(&mut self.want_local);
        // The window's host: inside WSL the default shell is the distro user's shell, in
        // the remote folder, with the login-shell environment (the server's base).
        if !local && wb.host.is_remote() {
            let Some(conn) = wb.host.conn().cloned() else {
                self.spawn_failed = true;
                let why = wb.host.offline().unwrap_or_default();
                wb.notify(Level::Warning, &format!("Cannot start a terminal: {why}"));
                return;
            };
            let r = wb.host.remote();
            let env_shell = r.and_then(|r| r.env.as_ref()).map(|e| e.shell.clone()).filter(|s| !s.is_empty());
            // `terminal.integrated.shell.linux` / `shellArgs.linux` apply inside the distro
            // (restricted keys: the user's values only while the folder is untrusted).
            let shell = wb.settings.terminal_shell().filter(|s| s.starts_with('/'));
            let args = wb.settings.get::<Vec<String>>("terminal.integrated.shellArgs.linux").unwrap_or_default();
            let shell_name = shell
                .clone()
                .or(env_shell)
                .map(|s| s.rsplit('/').next().unwrap_or("sh").to_string())
                .unwrap_or_else(|| "sh".into());
            let cwd = wb.workspace.as_ref().and_then(|w| w.root.as_remote().cloned());
            let cfg = ferrum_remote::RemoteTerminalConfig { shell, args, cwd, env: Vec::new(), cols, rows, scrollback_lines: self.settings.scrollback, ..Default::default() };
            let term = HostTerminal::spawn_remote(&conn, cfg, wb.waker.clone());
            term.set_palette(self.style.pal.clone());
            let generation = wb.host.generation();
            self.push_tab(term, shell_name, cols, rows, generation);
            return;
        }
        let cwd = wb.workspace.as_ref().and_then(|w| w.local_root()).filter(|p| p.is_dir());
        // A Windows window on a folder inside a distro: that distro's shell at the folder is
        // the default (`wsl.exe -d <distro> --cd <linux path>`, `wsl.exe` from System32, never
        // from the workspace), unless the user chose a Windows shell / profile, or asked for a
        // local Windows terminal explicitly ("Create New Local Terminal").
        let wsl_default = if cfg!(windows) && !local { wsl_folder_default(wb) } else { None };
        let (shell, args, shell_name) = if let Some((p, a, n)) = wsl_default {
            (Some(p), a, n)
        } else if cfg!(windows) {
            match windows_shell(wb) {
                Ok(c) => (Some(c.program), c.args, c.name),
                Err(e) => {
                    self.spawn_failed = true;
                    wb.notify(Level::Error, &format!("Could not start the terminal shell: {e}"));
                    return;
                }
            }
        } else {
            let shell = wb.settings.terminal_shell();
            let shell_name = std::path::Path::new(
                shell.as_deref().filter(|s| !s.is_empty()).map(str::to_string).or_else(|| std::env::var("SHELL").ok()).as_deref().unwrap_or("bash"),
            )
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "bash".into());
            let args = wb.settings.get::<Vec<String>>("terminal.integrated.shellArgs.linux").unwrap_or_default();
            (shell, args, shell_name)
        };
        let cfg = TerminalConfig {
            shell,
            args,
            cwd,
            cols,
            rows,
            scrollback_lines: self.settings.scrollback,
            ..TerminalConfig::default()
        };
        match HostTerminal::spawn_local(cfg, wb.waker.clone()) {
            Ok(term) => {
                term.set_palette(self.style.pal.clone());
                let name = if wb.host.is_remote() { format!("{shell_name} (local)") } else { shell_name };
                self.push_tab(term, name, cols, rows, 0);
            }
            Err(e) => {
                self.spawn_failed = true;
                wb.notify(Level::Error, &format!("Could not start the terminal shell: {e:#}"));
            }
        }
    }

    /// A tab that runs `task`'s program directly (always on this machine).
    fn spawn_task(&mut self, wb: &mut Workbench, cols: u16, rows: u16, task: Task) {
        if let Some(cwd) = &task.remote_cwd {
            // the distribution's terminal: the command runs where the agent runs
            let Some(conn) = wb.host.conn().cloned() else {
                wb.notify(Level::Error, &format!("Could not start `{}`: not connected to {}", task.title, wb.host.label()));
                wb.agent.task_exits.push((task.tag, None));
                (wb.waker)();
                return;
            };
            let cfg = ferrum_remote::RemoteTerminalConfig { shell: Some(task.program.clone()), args: task.args.clone(), cwd: Some(cwd.clone()), env: Vec::new(), cols, rows, scrollback_lines: self.settings.scrollback, ..Default::default() };
            let term = HostTerminal::spawn_remote(&conn, cfg, wb.waker.clone());
            term.set_palette(self.style.pal.clone());
            let generation = wb.host.generation();
            self.push_tab(term, task.title.clone(), cols, rows, generation);
            if let Some(t) = self.tabs.last_mut() {
                t.task = Some(task.tag);
            }
            return;
        }
        let cfg = TerminalConfig { shell: Some(task.program.clone()), args: task.args.clone(), cwd: Some(task.cwd.clone()), cols, rows, scrollback_lines: self.settings.scrollback, ..TerminalConfig::default() };
        match HostTerminal::spawn_local(cfg, wb.waker.clone()) {
            Ok(term) => {
                term.set_palette(self.style.pal.clone());
                self.push_tab(term, task.title.clone(), cols, rows, 0);
                if let Some(t) = self.tabs.last_mut() {
                    t.task = Some(task.tag);
                }
            }
            Err(e) => {
                wb.notify(Level::Error, &format!("Could not start `{}`: {e:#}", task.title));
                wb.agent.task_exits.push((task.tag, None));
                (wb.waker)();
            }
        }
    }

    fn push_tab(&mut self, term: HostTerminal, shell_name: String, cols: u16, rows: u16, generation: u64) {
        self.tabs.push(Tab {
            term,
            buf: RenderBuf::new(),
            rows: Vec::new(),
            title: String::new(),
            shell_name,
            cwd: None,
            asks: HashMap::new(),
            last_selection: None,
            lost: None,
            generation,
            exited: None,
            bell_until: None,
            dims: (cols, rows),
            pending: None,
            last_resize: Instant::now(),
            wakes_seen: 0,
            selecting: false,
            reported: None,
            wheel_accum: 0.0,
            find_match: None,
            task: None,
        });
        self.active = self.tabs.len() - 1;
        self.touch();
    }

    /// Close (kill) tab `i`. Hides the panel when it was the last one.
    pub(crate) fn close_tab(&mut self, i: usize, wb: &mut Workbench, cx: &mut Cx) {
        if i >= self.tabs.len() {
            return;
        }
        let t = self.tabs.remove(i); // dropping the Terminal hangs up the shell without blocking
        if let Some(tag) = t.task.clone().filter(|_| t.exited.is_none()) {
            // a command tab closed before its command ended: whoever asked for it is told
            wb.agent.task_exits.push((tag, None));
            (wb.waker)();
        }
        drop(t);
        if self.active > i || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1).min(self.tabs.len().saturating_sub(1));
        }
        self.find.open = false;
        if self.tabs.is_empty() {
            if wb.panel.active_id() == Some(ID) {
                wb.panel.visible = false;
            }
            if wb.focus == Focus::Panel {
                wb.focus_editor(cx);
            }
        } else if let Some(t) = self.tabs.get(self.active) {
            t.term.focus(self.focused);
        }
        cx.request_redraw();
    }

    pub(crate) fn switch_to(&mut self, i: usize, cx: &mut Cx) {
        if i < self.tabs.len() && i != self.active {
            if let Some(t) = self.tabs.get(self.active) {
                t.term.focus(false);
            }
            self.active = i;
            if let Some(t) = self.tabs.get(i) {
                t.term.focus(self.focused);
            }
            self.find.open = false;
            self.touch();
            cx.request_redraw();
        }
    }

    fn apply_resize(tab: &mut Tab, dims: (u16, u16), cw: f32, ch: f32) {
        tab.term.resize_px(dims.0, dims.1, cw as u16, ch as u16);
        tab.dims = dims;
        tab.pending = None;
        tab.last_resize = Instant::now();
    }

    /// Tell each pty whether its output is being looked at, so output in a terminal that is
    /// not painted (panel hidden, other panel / terminal tab active, window occluded) never
    /// wakes the UI, and an unfocused window only gets slow updates.
    fn sync_visibility(&mut self, wb: &Workbench, cx: &Cx) {
        use ferrum_term::Visibility;
        let shown = wb.panel.visible && wb.panel.active_id() == Some(ID) && !cx.is_occluded();
        let active = self.active;
        for (i, t) in self.tabs.iter_mut().enumerate() {
            let v = if !shown || i != active {
                Visibility::Hidden
            } else if !wb.window_focused {
                Visibility::Throttled
            } else {
                Visibility::Visible
            };
            t.term.set_visibility(v);
        }
    }

    fn process_events(&mut self, wb: &mut Workbench, cx: &mut Cx) -> bool {
        let mut redraw = false;
        let mut to_close: Vec<usize> = Vec::new();
        let mut run: Vec<String> = Vec::new();
        // Sessions of an older connection are gone after a reconnect: close their tabs.
        let generation = wb.host.generation();
        for (i, tab) in self.tabs.iter().enumerate() {
            if tab.term.is_remote() && tab.generation != generation {
                to_close.push(i);
            }
        }
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            let wc = tab.term.wake_count();
            if wc != tab.wakes_seen {
                tab.wakes_seen = wc;
                if i == self.active {
                    redraw = true;
                    self.last_activity = Instant::now();
                }
            }
            for ev in tab.term.poll() {
                redraw = true;
                match ev {
                    HostTermEvent::Title(t) => tab.title = t,
                    HostTermEvent::Bell => {
                        tab.bell_until = Some(Instant::now() + BELL_FLASH);
                        wb.timers.request(cx, BELL_FLASH + Duration::from_millis(50), TIMER_BELL);
                    }
                    HostTermEvent::Exit(code) => {
                        if let Some(tag) = tab.task.take() {
                            wb.agent.task_exits.push((tag, code));
                        }
                        match code {
                            Some(0) | None => to_close.push(i),
                            Some(_) => tab.exited = Some(code),
                        }
                    }
                    // The connection is gone: keep the tab (its last screen) marked, so the
                    // user sees what happened; a reconnect closes it.
                    HostTermEvent::Failed(why) => {
                        tab.lost = Some(why);
                        tab.exited = Some(None);
                    }
                    HostTermEvent::Reply { id, text, text2, flag, span } => {
                        let Some(ask) = tab.asks.remove(&id) else { continue };
                        match ask {
                            Ask::Copy => {
                                tab.last_selection = text.clone();
                                if let Some(t) = text.filter(|t| !t.is_empty()) {
                                    cx.clipboard_set(t);
                                }
                            }
                            Ask::RunSelected => {
                                if let Some(t) = text.filter(|t| !t.is_empty()) {
                                    run.push(t);
                                }
                            }
                            Ask::OpenLink => {
                                if let Some(info) = crate::host::term::link_from_reply(text, text2, flag)
                                    && !input::open_uri(&info.uri)
                                {
                                    wb.notify(Level::Warning, "Only http and https links can be opened from the terminal.");
                                }
                            }
                            Ask::HoverLink => {
                                let shown = crate::host::term::link_from_reply(text, text2, flag).map(|info| input::link_text(&info));
                                match shown {
                                    Some(t) => wb.status.set(crate::statusbar::StatusItem::new("terminal.link", t).left(-1000)),
                                    None => wb.status.remove("terminal.link"),
                                }
                            }
                            Ask::Find => tab.find_match = crate::host::term::match_from_span(span),
                        }
                    }
                    HostTermEvent::CwdChanged(p) => tab.cwd = Some(p),
                    HostTermEvent::ClipboardStoreBlocked => {
                        if !self.osc52_notified {
                            self.osc52_notified = true;
                            wb.notify(
                                Level::Info,
                                "A program in the terminal tried to set the clipboard (OSC 52). This is disabled for safety.",
                            );
                        }
                    }
                    HostTermEvent::ClipboardStore(_) => {}
                }
            }
        }
        to_close.sort_unstable();
        to_close.dedup();
        for i in to_close.into_iter().rev() {
            self.close_tab(i, wb, cx);
        }
        for t in run {
            self.run_text(t);
        }
        redraw
    }

    /// Ask the active terminal for its selected text for `why` (answered now locally, by
    /// a later reply remotely).
    pub(crate) fn ask_selection(&mut self, why: Ask) -> Option<String> {
        let tab = self.tabs.get_mut(self.active)?;
        match tab.term.selection_text() {
            Answer::Now(t) => t,
            Answer::Later(id) => {
                tab.asks.insert(id, why);
                None
            }
        }
    }

    // ------------------------------------------------------------------ painting helpers

    fn want_blink(&self, focused: bool, cx: &Cx) -> bool {
        let Some(t) = self.tabs.get(self.active) else { return false };
        focused
            && cx.is_focused()
            && !cx.is_headless()
            && t.exited.is_none()
            && (self.settings.blink || t.buf.cursor.blinking)
            && self.last_activity.elapsed() < BLINK_IDLE_STOP
    }

    fn find_style(wb: &Workbench) -> TextInputStyle {
        let th = &wb.theme;
        TextInputStyle {
            font: FontId::UI,
            font_size: wb.m.ui,
            text: th.input_fg,
            placeholder: th.input_placeholder,
            background: th.input_bg,
            border: th.input_border,
            focus_border: th.focus_border,
            selection: th.selection,
            caret: th.input_fg,
            radius: wb.m.px(6.0),
            padding: wb.m.px(8.0),
        }
    }

    fn paint_tab_ui(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, list_w: f32) {
        let th = wb.theme.clone();
        let m = wb.m;
        self.geo.hits.clear();
        let mouse = cx.mouse_pos();
        let row_h = m.px(24.0);
        let ib = m.px(20.0);
        let sb_w = m.px(10.0);
        if list_w > 0.0 {
            let lr = Rect::new(rect.right() - list_w, rect.y, list_w, rect.h);
            scene.fill_rect(lr, th.panel_bg);
            scene.fill_rect(Rect::new(lr.x, lr.y, 1.0, lr.h), th.panel_border);
            // Header row with the new-terminal button.
            let hdr = Rect::new(lr.x, lr.y, lr.w, row_h);
            let nb = Rect::new(hdr.right() - ib - m.px(6.0), hdr.y + (row_h - ib) * 0.5, ib, ib);
            if mouse.is_some_and(|p| nb.contains(p)) {
                scene.fill_rounded(nb, m.px(6.0), th.status_hover_bg);
            }
            draw_plus(scene, nb.inset(m.px(5.0)), th.icon_fg);
            self.geo.hits.push((nb, UiHit::New));
            let lt = cx.text().shape("Terminals", crate::workbench::UI_SEMIBOLD, m.ui_small, th.panel_title_inactive_fg);
            scene.draw_text_line(&lt, Point::new(hdr.x + m.px(10.0), hdr.y), row_h);
            for (i, tab) in self.tabs.iter().enumerate() {
                let r = Rect::new(lr.x + 1.0, lr.y + row_h * (i as f32 + 1.0), lr.w - 1.0, row_h);
                if r.bottom() > lr.bottom() {
                    break;
                }
                let hovered = mouse.is_some_and(|p| r.contains(p));
                if i == self.active {
                    scene.fill_rect(r, if self.focused { th.list_active_bg } else { th.list_inactive_bg });
                } else if hovered {
                    scene.fill_rect(r, th.list_hover_bg);
                }
                let fg = if i == self.active && self.focused { th.list_active_fg } else { th.fg };
                let icon_r = Rect::new(r.x + m.px(8.0), r.y + (row_h - ib) * 0.5, ib, ib);
                let bell = tab.bell_until.is_some_and(|t| t > Instant::now());
                icons::draw(scene, if bell { Icon::Bell } else { Icon::Terminal }, icon_r.inset(m.px(3.0)), if bell { th.warning_icon } else { fg });
                let mut title = tab.display_title().to_string();
                if tab.exited.is_some() {
                    title.push_str(" (exited)");
                }
                let tl = cx.text().shape(&title, FontId::UI, m.ui, fg);
                let tx = icon_r.right() + m.px(6.0);
                scene.push_clip(Rect::new(tx, r.y, (r.right() - tx - ib - m.px(6.0)).max(0.0), r.h));
                scene.draw_text_line(&tl, Point::new(tx, r.y), row_h);
                scene.pop_clip();
                let kb = Rect::new(r.right() - ib - m.px(6.0), r.y + (row_h - ib) * 0.5, ib, ib);
                if hovered || i == self.active {
                    if mouse.is_some_and(|p| kb.contains(p)) {
                        scene.fill_rounded(kb, m.px(6.0), th.status_hover_bg);
                    }
                    draw_trash(scene, kb.inset(m.px(4.0)), fg);
                }
                self.geo.hits.push((kb, UiHit::Kill(i)));
                self.geo.hits.push((r, UiHit::Tab(i)));
            }
        } else if mouse.is_some_and(|p| rect.contains(p)) {
            // Single terminal: floating new / kill buttons at the top right (hover only).
            let x = rect.right() - sb_w - ib * 2.0 - m.px(10.0);
            let y = rect.y + m.px(4.0);
            for (k, hit) in [UiHit::New, UiHit::KillActive].into_iter().enumerate() {
                let r = Rect::new(x + k as f32 * (ib + m.px(4.0)), y, ib, ib);
                scene.fill_rounded(r, m.px(6.0), if mouse.is_some_and(|p| r.contains(p)) { th.status_hover_bg } else { th.panel_bg.with_alpha(0.85) });
                if hit == UiHit::New {
                    draw_plus(scene, r.inset(m.px(5.0)), th.icon_fg);
                } else {
                    draw_trash(scene, r.inset(m.px(4.0)), th.icon_fg);
                }
                self.geo.hits.push((r, hit));
            }
        }
    }
}

fn draw_plus(scene: &mut Scene, r: Rect, c: Color) {
    let cx = r.x + r.w * 0.5;
    let cy = r.y + r.h * 0.5;
    scene.fill_rect(Rect::new(r.x, cy - 0.5, r.w, 1.0), c);
    scene.fill_rect(Rect::new(cx - 0.5, r.y, 1.0, r.h), c);
}

fn draw_trash(scene: &mut Scene, r: Rect, c: Color) {
    let w = r.w;
    scene.fill_rect(Rect::new(r.x, r.y + w * 0.12, w, 1.0), c); // lid
    scene.fill_rect(Rect::new(r.x + w * 0.35, r.y, w * 0.3, 1.0), c); // handle
    scene.border(Rect::new(r.x + w * 0.12, r.y + w * 0.2, w * 0.76, r.h - w * 0.2), 1.0, 1.0, c);
    scene.fill_rect(Rect::new(r.x + w * 0.4, r.y + w * 0.38, 1.0, r.h * 0.45), c);
    scene.fill_rect(Rect::new(r.x + w * 0.6, r.y + w * 0.38, 1.0, r.h * 0.45), c);
}

impl PanelView for TerminalView {
    fn id(&self) -> &'static str {
        ID
    }

    fn title(&self) -> String {
        "Terminal".into()
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn on_focus(&mut self, _wb: &mut Workbench, focused: bool) {
        self.focused = focused;
        if let Some(t) = self.tabs.get(self.active) {
            t.term.focus(focused);
        }
        self.touch();
    }

    fn tooltip_at(&mut self, wb: &Workbench, pos: Point) -> Option<crate::tooltip::Target> {
        let (r, h) = self.geo.hits.iter().find(|(r, h)| r.contains(pos) && !matches!(h, UiHit::Tab(_)))?;
        let (title, cmd) = h.tip()?;
        Some(crate::tooltip::Target::new(*r, wb.tip_with_key(title, cmd), crate::tooltip::Place::Below))
    }

    fn context_keys(&self, focused: bool, keys: &mut ContextKeys) {
        keys.set("terminalFindFocus", focused && self.find.open && self.find.input.is_focused());
        keys.set("terminalProcessSupported", true);
        keys.set("terminalCount", !self.tabs.is_empty());
        keys.set("terminalTabsMultiple", self.tabs.len() > 1);
        let sel = self.tabs.get(self.active).is_some_and(|t| t.term.has_selection());
        keys.set("terminalTextSelected", focused && sel);
    }

    fn on_wake(&mut self, wb: &mut Workbench, cx: &mut Cx) -> bool {
        self.sync_visibility(wb, cx);
        let mut redraw = self.process_events(wb, cx);
        let now = Instant::now();
        if self.blink_armed && now >= self.blink_due {
            // The blink timer fires a full wake; toggle once its deadline passed.
            self.blink_armed = false;
            self.blink_on = !self.blink_on;
            redraw = true;
        }
        let (cw, ch) = (self.style.cw, self.style.ch);
        let active = self.active;
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            if let Some((dims, due)) = tab.pending
                && now >= due
                && i == active
            {
                Self::apply_resize(tab, dims, cw, ch);
                redraw = true;
            }
            if tab.bell_until.is_some_and(|t| t <= now) {
                tab.bell_until = None;
                redraw = true;
            }
        }
        redraw && wb.panel.visible && wb.panel.active_id() == Some(ID)
    }

    fn dump_state(&self) -> Value {
        json!({
            "active": self.active,
            "paints": self.paints,
            // The tab list's rows and their kill buttons as last painted (`click-at`).
            "listRows": self.geo.hits.iter().filter(|(_, h)| matches!(h, UiHit::Tab(_))).map(|(r, _)| json!([r.x, r.y, r.w, r.h])).collect::<Vec<_>>(),
            "killButtons": self.geo.hits.iter().filter(|(_, h)| matches!(h, UiHit::Kill(_))).map(|(r, _)| json!([r.x, r.y, r.w, r.h])).collect::<Vec<_>>(),
            // every icon-only button as last painted, with its tooltip
            "tips": self.geo.hits.iter().filter_map(|(r, h)| Some(json!({"tip": h.tip()?.0, "rect": [r.x, r.y, r.w, r.h]}))).collect::<Vec<_>>(),
            "find": json!({
                "open": self.find.open,
                "query": self.find.input.text(),
                "rect": [self.geo.find.x, self.geo.find.y, self.geo.find.w, self.geo.find.h],
                "match": self.tabs.get(self.active).is_some_and(|t| t.find_match.is_some()),
            }),
            "screen": self.tabs.get(self.active).map(|t| (0..t.buf.rows).map(|r| t.buf.row_text(r)).collect::<Vec<_>>()),
            // How each Private Use Area cell of the active terminal was last drawn.
            "glyphs": self.tabs.get(self.active).map(|t| t.rows.iter().enumerate().filter(|(_, rc)| rc.valid).flat_map(|(r, rc)| rc.glyphs.iter().map(move |(c, ch, g)| {
                let mut o = json!({ "row": r, "col": c, "ch": format!("U+{:04X}", *ch as u32) });
                match g {
                    grid::Glyph::Powerline => o["drawn"] = json!("powerline"),
                    grid::Glyph::Font(f) => o["font"] = json!(f),
                    grid::Glyph::Empty => o["empty"] = json!(true),
                }
                o
            })).collect::<Vec<_>>()),
            "symbolHint": self.symbol_hint,
            "tabs": self.tabs.iter().map(|t| json!({
                "remote": t.term.is_remote(),
                "lost": t.lost,
                "pid": t.term.pid(),
                "wakes": t.term.wake_count(),
                "visibility": format!("{:?}", t.term.visibility()),
                "title": t.display_title(),
                "exited": t.exited.map(|c| c.unwrap_or(-1)),
                "task": t.task,
                "cols": t.buf.cols,
                "rows": t.buf.rows,
                "ptyCols": t.dims.0,
                "ptyRows": t.dims.1,
                "scrollOffset": t.buf.scroll_offset,
                "altScreen": t.buf.flags.alt_screen,
                // A remote terminal is never asked from here (a dump must not send requests).
                "selection": if t.term.is_remote() {
                    t.last_selection.clone()
                } else {
                    match t.term.selection_text() {
                        Answer::Now(s) => s,
                        Answer::Later(_) => None,
                    }
                },
                "cwd": t.cwd.as_ref().map(|p| p.display()),
            })).collect::<Vec<_>>(),
        })
    }

    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, rect: Rect) -> bool {
        let r = self.handle_event(wb, ev, cx, rect);
        if r {
            cx.request_redraw();
        }
        r
    }

    fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, focused: bool) {
        self.focused = focused;
        self.sync_visibility(wb, cx);
        self.ensure_style(wb, cx);
        let m = wb.m;
        let (cw, ch) = (self.style.cw, self.style.ch);
        let pad_l = m.px(10.0);
        let pad_t = m.px(4.0);
        let sb_w = m.px(10.0);
        let list_w = if self.tabs.len() > 1 { m.px(150.0) } else { 0.0 };
        let grid_rect = Rect::new(
            rect.x + pad_l,
            rect.y + pad_t,
            (rect.w - pad_l - sb_w - list_w).max(cw * 2.0),
            (rect.h - pad_t).max(ch),
        );
        let cols = ((grid_rect.w / cw).floor() as u16).max(2);
        let rows = ((grid_rect.h / ch).floor() as u16).max(1);

        // Lazy creation: nothing is spawned until the user opened the terminal and the
        // panel is painted (a restored layout alone shows the placeholder).
        for task in std::mem::take(&mut self.tasks) {
            self.spawn_task(wb, cols, rows, task);
        }
        // a tab that runs a command is not a shell: no extra shell next to it
        if self.tabs.is_empty() && !self.spawn_failed && wb.panel.visible && self.user_started {
            self.want_new = self.want_new.max(1);
        }
        while self.want_new > 0 {
            self.want_new -= 1;
            self.spawn_tab(wb, cols, rows);
        }
        if !self.pending_text.is_empty()
            && let Some(t) = self.tabs.get(self.active)
            && t.exited.is_none()
        {
            for (text, enter) in std::mem::take(&mut self.pending_text) {
                t.term.paste(text.trim_end_matches(['\n', '\r']));
                if enter {
                    t.term.write(b"\r");
                }
            }
        }
        let list_w = if self.tabs.len() > 1 { m.px(150.0) } else { 0.0 };

        let bg = col(self.style.pal.bg);
        scene.fill_rect(Rect::new(rect.x, rect.y, rect.w - list_w, rect.h), bg);
        self.geo.rect = rect;
        self.geo.grid = grid_rect;
        self.geo.origin = grid_rect.origin();
        self.geo.cw = cw;
        self.geo.ch = ch;
        self.geo.track = Rect::new(rect.right() - list_w - sb_w, rect.y, sb_w, rect.h);

        if self.tabs.is_empty() {
            let msg = if self.spawn_failed {
                "The terminal shell could not be started."
            } else if !self.user_started {
                "Press Enter or click here to start a terminal."
            } else {
                "No terminals. Use Terminal: Create New Terminal."
            };
            let l = cx.text().shape(msg, FontId::UI, m.ui, wb.theme.desc_fg);
            scene.draw_text_line(&l, Point::new(rect.x + pad_l, rect.y + pad_t), m.px(22.0));
            self.paint_tab_ui(wb, scene, cx, rect, 0.0);
            return;
        }

        let want_blink = self.want_blink(focused, cx);
        let blink_on = self.blink_on;
        let ui_focused = focused && wb.window_focused;
        let (selection_color, match_color, cursor_color, cursor_fg) =
            (self.selection_color, self.match_color, self.cursor_color, self.cursor_fg);
        let cursor_setting = self.settings.cursor_style;
        let find_open = self.find.open;
        let active = self.active;
        {
            let Self { tabs, style, scrollbar, seps, .. } = &mut *self;
            let tab = &mut tabs[active];
            // Resize (debounced while dragging a sash).
            let want = (cols, rows);
            if tab.dims != want {
                if tab.last_resize.elapsed() > Duration::from_millis(150) && tab.pending.is_none() {
                    Self::apply_resize(tab, want, cw, ch);
                } else {
                    let due = Instant::now() + RESIZE_DEBOUNCE;
                    tab.pending = Some((want, due));
                    wb.timers.request(cx, RESIZE_DEBOUNCE + Duration::from_millis(5), TIMER_RESIZE);
                }
            } else {
                tab.pending = None;
            }

            tab.snapshot();
            let rows_n = tab.buf.rows;
            if tab.rows.len() != rows_n {
                tab.rows.resize_with(rows_n, RowCache::default);
            }
            scene.push_clip(Rect::new(rect.x, rect.y, rect.w - list_w, rect.h));
            let origin = grid_rect.origin();
            for r in 0..rows_n {
                let rc = &mut tab.rows[r];
                if !rc.valid || rc.lgen != tab.buf.line_gen[r] || rc.epoch != style.epoch {
                    grid::build_row(rc, &tab.buf, r, style, cx.text());
                }
                let y = origin.y + r as f32 * ch;
                if y > rect.bottom() {
                    break;
                }
                let sel = tab.buf.selection[r].map(|(a, b)| (a, b, selection_color));
                let fm = tab.find_match.and_then(|mt| {
                    let line = mt.start.line + tab.buf.scroll_offset as i32;
                    let end_line = mt.end.line + tab.buf.scroll_offset as i32;
                    let ri = r as i32;
                    if ri < line || ri > end_line {
                        return None;
                    }
                    let a = if ri == line { mt.start.col } else { 0 };
                    let b = if ri == end_line { mt.end.col } else { tab.buf.cols.saturating_sub(1) };
                    Some((a, b.min(tab.buf.cols.saturating_sub(1)), match_color))
                });
                grid::paint_row(scene, rc, origin.x, y, style, sel, if find_open { fm } else { None }, seps);
            }

            // Cursor.
            let cur = tab.buf.cursor;
            if cur.visible && tab.exited.is_none() && (blink_on || !ui_focused) && cur.row < rows_n && cur.col < tab.buf.cols {
                let cell = tab.buf.cell(cur.row, cur.col);
                let wide = cell.flags.contains(ferrum_term::CellFlags::WIDE);
                let x0 = origin.x + edge(cur.col, cw);
                let x1 = origin.x + edge(cur.col + if wide { 2 } else { 1 }, cw);
                let y = origin.y + cur.row as f32 * ch;
                let cell_r = Rect::new(x0, y, x1 - x0, ch);
                let shape = if !ui_focused {
                    CursorShape::HollowBlock
                } else if cur.shape == CursorShape::Block {
                    match cursor_setting {
                        CursorStyleSetting::Block => CursorShape::Block,
                        CursorStyleSetting::Beam => CursorShape::Beam,
                        CursorStyleSetting::Underline => CursorShape::Underline,
                    }
                } else {
                    cur.shape
                };
                if focused {
                    cx.set_ime_cursor_area(cell_r);
                }
                match shape {
                    CursorShape::Block => {
                        scene.fill_rect(cell_r, cursor_color);
                        // The character on the cursor: a separator is covered by the block,
                        // a symbol uses the font its cell uses (none: nothing).
                        let font = if ferrum_gfx::is_pua(cell.ch) {
                            (!powerline::is_drawn(cell.ch)).then(|| cx.text().font_for_pua(cell.ch, style.font)).flatten()
                        } else {
                            Some(style.font)
                        };
                        if cell.ch != ' '
                            && let Some(font) = font
                        {
                            let mut s = String::new();
                            s.push(cell.ch);
                            if let Some(z) = &cell.zerowidth {
                                s.extend(z.iter());
                            }
                            let l = cx.text().shape(&s, font, style.size, cursor_fg);
                            scene.draw_text_line(&l, Point::new(x0, y), ch);
                        }
                    }
                    CursorShape::Beam => scene.fill_rect(Rect::new(x0, y, m.px(2.0).max(1.0), ch), cursor_color),
                    CursorShape::Underline => {
                        let t = m.px(2.0).max(2.0);
                        scene.fill_rect(Rect::new(x0, y + ch - t, x1 - x0, t), cursor_color);
                    }
                    CursorShape::HollowBlock => scene.border(cell_r, 1.0, 0.0, cursor_color),
                }
            }
            scene.pop_clip();

            // Scrollbar over the scrollback.
            let total = tab.buf.total_lines as f32 * ch;
            let viewport = rows_n as f32 * ch;
            let off = (tab.buf.total_lines.saturating_sub(rows_n).saturating_sub(tab.buf.scroll_offset)) as f32 * ch;
            let metrics = ScrollMetrics { viewport, content: total.max(viewport), offset: off };
            let track = Rect::new(rect.right() - list_w - sb_w, rect.y, sb_w, (rows_n as f32 * ch + pad_t).min(rect.h));
            scrollbar.paint(scene, track, metrics, &crate::editor::paint_style(&wb.theme));
        }

        // A symbol no font has: say so once per window.
        if !self.symbol_hint && self.tabs[active].rows.iter().any(|r| r.valid && r.missing) {
            self.symbol_hint = true;
            if !wb.store.state.dont_show.iter().any(|k| k == DONT_SHOW_SYMBOL_HINT) {
                wb.toasts.push_keyed(
                    SYMBOL_HINT_TOAST,
                    Level::Info,
                    SYMBOL_HINT,
                    vec![
                        crate::notify::ToastAction::new("Open settings", "workbench.action.openSettings", json!({ "query": "terminal.integrated.fontFamily" })),
                        crate::notify::ToastAction::new("Don't show again", "ferrum.terminal.dontShowSymbolHint", Value::Null),
                    ],
                    false,
                );
            }
        }

        // Exit banner.
        if let Some(code) = self.tabs[active].exited {
            let msg = match &self.tabs[active].lost {
                Some(_) => format!("[The terminal process is gone: {}] Press any key to close the terminal.", wb.host.offline().unwrap_or_else(|| "the connection was lost".into())),
                None => format!("[Process exited with code {}] Press any key to close the terminal.", code.unwrap_or(-1)),
            };
            let bar = Rect::new(rect.x, rect.bottom() - m.px(26.0), rect.w - list_w, m.px(26.0));
            scene.fill_rect(bar, wb.theme.widget_bg);
            let l = cx.text().shape(&msg, FontId::UI, m.ui, wb.theme.error_fg);
            scene.draw_text_line(&l, Point::new(bar.x + pad_l, bar.y), bar.h);
        }

        // Find bar.
        self.geo.find = Rect::ZERO;
        if self.find.open {
            // The Forge popup box, as the editor's find widget:
            // radius 8, the popup border, elevation 1 through the one shadow helper.
            let w = m.px(268.0).min(grid_rect.w);
            let r = Rect::new(rect.right() - list_w - sb_w - w - m.px(12.0), rect.y + m.px(8.0), w, m.px(34.0));
            self.geo.find = r;
            crate::view_kit::popup_box(scene, &wb.theme, &m, r, m.px(8.0), wb.theme.widget_bg, wb.theme.popup_border, 1);
            self.find.input.style = Self::find_style(wb);
            self.find.input.paint(scene, cx, r.inset(m.px(4.0)));
        }

        self.paint_tab_ui(wb, scene, cx, rect, list_w);

        // Blink scheduling: only while focused (and recently used).
        if want_blink {
            if !self.blink_armed {
                self.blink_armed = true;
                self.blink_due = Instant::now() + BLINK_INTERVAL;
                wb.timers.request(cx, BLINK_INTERVAL, TIMER_BLINK);
            }
        } else {
            self.blink_on = true;
        }
        // A hovered-link tooltip must not outlive the Ctrl key.
        if self.link_shown && !cx.is_headless() && !cx.modifiers().ctrl {
            wb.status.remove("terminal.link");
            self.link_shown = false;
        }
        self.paints += 1;
    }
}

/// What a new default terminal of this window would run (dump-state `/terminalDefault`;
/// nothing is started): `{"remote": true, "shell"}` on a remote host, else the local
/// program + arguments + tab name.
pub fn default_shell_json(wb: &Workbench) -> serde_json::Value {
    use serde_json::json;
    if wb.host.is_remote() {
        let shell = wb.settings.terminal_shell().filter(|s| s.starts_with('/')).or_else(|| wb.host.remote().and_then(|r| r.env.as_ref()).map(|e| e.shell.clone()));
        return json!({ "remote": true, "shell": shell });
    }
    if cfg!(windows) {
        if let Some((p, a, n)) = wsl_folder_default(wb) {
            return json!({ "remote": false, "program": p, "args": a, "name": n, "wslFolder": true });
        }
        return match windows_shell(wb) {
            Ok(c) => json!({ "remote": false, "program": c.program, "args": c.args, "name": c.name, "wslFolder": false }),
            Err(e) => json!({ "remote": false, "error": e }),
        };
    }
    json!({ "remote": false, "program": wb.settings.terminal_shell().or_else(|| std::env::var("SHELL").ok()), "wslFolder": false })
}

/// The WSL default of a local window whose folder is inside a distro (see `spawn_tab`).
fn wsl_folder_default(wb: &Workbench) -> Option<(String, Vec<String>, String)> {
    let root = wb.workspace.as_ref()?.local_root()?;
    let user = wb.settings.user_layer();
    let explicit = ["terminal.integrated.shell.windows", "terminal.integrated.defaultProfile.windows"]
        .iter()
        .any(|k| ferrum_workspace::settings::lookup(user, k).is_some_and(|v| v.as_str().is_some_and(|s| !s.trim().is_empty())));
    let system32 = ferrum_platform::winpath::join(&ferrum_platform::shell::env_here().system_root, "System32");
    crate::host::launch::wsl_folder_shell(&root.to_string_lossy(), explicit, &system32)
}

/// The Windows shell from the USER settings layer only (`terminal.integrated.shell.windows`,
/// `shellArgs.windows`, `defaultProfile.windows`, `profiles.windows`): a workspace can never
/// choose the program, even when trusted. While the folder is untrusted no program is
/// looked up inside it.
fn windows_shell(wb: &Workbench) -> Result<ferrum_platform::shell::ShellChoice, String> {
    use ferrum_platform::shell::{Profile, Settings, select_here};
    use serde_json::Value;
    let user = wb.settings.user_layer();
    let get = |k: &str| ferrum_workspace::settings::lookup(user, k);
    let strings = |v: Option<Value>| -> Vec<String> {
        match v {
            Some(Value::String(s)) => vec![s],
            Some(Value::Array(a)) => a.into_iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
            _ => Vec::new(),
        }
    };
    let mut profiles = Vec::new();
    if let Some(Value::Object(m)) = get("terminal.integrated.profiles.windows") {
        for (name, v) in m {
            let Value::Object(o) = v else { continue }; // null disables a profile
            profiles.push((
                name,
                Profile {
                    path: strings(o.get("path").cloned()),
                    args: strings(o.get("args").cloned()),
                    source: o.get("source").and_then(Value::as_str).map(str::to_string),
                    distro: o.get("distro").and_then(Value::as_str).map(str::to_string),
                },
            ));
        }
    }
    let s = Settings {
        legacy_shell: get("terminal.integrated.shell.windows").and_then(|v| v.as_str().map(str::to_string)),
        legacy_args: strings(get("terminal.integrated.shellArgs.windows")),
        default_profile: get("terminal.integrated.defaultProfile.windows").and_then(|v| v.as_str().map(str::to_string)),
        profiles,
    };
    let forbidden: Vec<std::path::PathBuf> = if wb.is_trusted() { Vec::new() } else { wb.workspace.iter().filter_map(|w| w.local_root()).collect() };
    select_here(&s, &forbidden)
}

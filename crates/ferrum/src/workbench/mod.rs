//! Central workbench state: layout, focus, documents, editor groups, views, services.

pub mod edit;
mod files;
pub mod folding;
pub use files::restored_close_detail;
pub mod history;
mod input;
pub mod paint;
pub mod views;
pub mod breadcrumbs;
pub mod chrome_focus;
pub mod welcome;
pub mod pane;

pub use edit::{EditError, UndoGroup};
pub use files::{OpenOptions, SaveKind, parse_path_arg};

use crate::commands::CommandRegistry;
use crate::docs::bus::{DocBus, DocEvent, EditOrigin};
use crate::docs::{DocId, DocStore, Document, StoreEvent};
use crate::editor::ViewId;
use crate::editor::ext::{EditorExtension, EditorOverlay};
use crate::editor::EditorView;
use crate::keymap::{ContextKeys, Keymap};
use crate::menu::PopupMenu;
use crate::modal::Modal;
use crate::notify::{Level, Notifications};
use crate::quick_input::QuickInput;
use crate::statusbar::{StatusBar, StatusItem};
use crate::tabs::EditorGroup;
use crate::theme::UiTheme;
use ferrum_gfx::ui::HitMap;
use ferrum_gfx::{Cx, FontId, FontSpec, Keystroke, Point, Rect, Size};
use ferrum_text::commands::EditConfig;
use ferrum_text::{Buffer, SelectionSet};
use ferrum_workspace::tree::FileTreeConfig;
use ferrum_workspace::{FileFinder, Settings, StateStore, Watcher};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use views::{FileDecorationProvider, PanelView, SidebarView, ViewHost};

/// Wakes the UI thread from any thread.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

pub const TIMER_BLINK: u64 = 1;
pub const TIMER_SCROLL: u64 = 2;
pub const TIMER_AUTOSAVE: u64 = 3;
pub const TIMER_AUTOSCROLL: u64 = 4;
pub const TIMER_TOAST: u64 = 5;
pub const TIMER_SESSION: u64 = 6;
/// Crash-recovery journal flush (armed only while edits wait to be journaled).
pub const TIMER_JOURNAL: u64 = 7;
/// One shot, armed only while a quit waits for saves (`Workbench::quit_wait_expired`).
pub const TIMER_QUIT_WAIT: u64 = 8;
/// One shot, armed only while a lane operation is running: after it, a long-running
/// operation is shown in the status bar (`Workbench::lane_status`).
pub const TIMER_LANE_STATUS: u64 = 9;
/// One shot, armed only while the pointer rests on an item that has a tooltip
/// (`workbench.hover.delay`, see `tooltip.rs`).
pub const TIMER_TOOLTIP: u64 = 10;
/// One shot, armed only while an open passphrase vault has Lock When Idle set: at the service's
/// deadline, re-armed only when a snapshot moves it (`vault::idle_lock_fired` sends `LockIfIdle`).
pub const TIMER_VAULT_IDLE_LOCK: u64 = 11;
/// First timer id available to extensions / views.
pub const TIMER_USER_BASE: u64 = 1000;
/// The "Unable to watch for file changes" notification.
pub const WATCH_UNAVAILABLE_KEY: &str = "files.watchUnavailable";

const BLINK_INTERVAL: Duration = Duration::from_millis(530);
/// The caret stops blinking (stays solid) after this much inactivity.
const BLINK_IDLE_STOP: Duration = Duration::from_secs(10);

/// `ferrum.density`: row and bar heights of the chrome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Density {
    Compact,
    #[default]
    Comfortable,
    Spacious,
}

impl Density {
    /// The setting's value; anything unknown is the default, `comfortable`.
    pub fn parse(s: &str) -> Density {
        match s {
            "compact" => Density::Compact,
            "spacious" => Density::Spacious,
            _ => Density::Comfortable,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Density::Compact => "compact",
            Density::Comfortable => "comfortable",
            Density::Spacious => "spacious",
        }
    }
}

/// The medium (500) weight of the UI font (Inter), registered at start-up.
pub const UI_MEDIUM: FontId = FontId::UI_MEDIUM;
/// The semibold (600) weight of the UI font: titles, setting names, headings.
pub const UI_SEMIBOLD: FontId = FontId::UI_SEMIBOLD;

/// The editor font size at `zoom`, rounded to the nearest half pixel (13.5 stays 13.5).
pub fn editor_font_px(editor_font: f32, zoom: f32) -> f32 {
    ((editor_font * zoom * 2.0).round() / 2.0).max(6.0)
}

/// `editor.lineHeight` with VS Code's meaning, in pixels for a `font_px` font at `zoom`:
/// 0 (or anything invalid) = automatic, the font's own line height or 1.36 × the size,
/// whichever is larger; 0 < v < 8 = a multiple of the font size; v ≥ 8 = pixels (at zoom 1).
pub fn editor_line_height_px(setting: f64, font_px: f32, zoom: f32, natural: f32) -> f32 {
    let v = setting as f32;
    if !v.is_finite() || v <= 0.0 {
        natural.max((font_px * 1.36).round())
    } else if v < 8.0 {
        (font_px * v).round().max(font_px.ceil())
    } else {
        (v.min(150.0) * zoom).round().max(font_px.ceil())
    }
}

/// Zoom-dependent sizes. All UI code reads sizes from here.
#[derive(Clone, Copy, Debug)]
pub struct Metrics {
    pub zoom: f32,
    pub ui: f32,
    pub ui_small: f32,
    pub editor_font: f32,
    pub editor_line_h: f32,
    pub editor_adv: f32,
    /// `ferrum.density` and the sizes it sets (zoomed), computed here
    /// for the chrome.
    pub density: Density,
    pub row_h: f32,
    pub tab_h: f32,
    pub tab_strip_h: f32,
    pub panel_header_h: f32,
    pub activity_btn: f32,
    pub activity_gap: f32,
    pub quick_row_h: f32,
    pub menu_row_h: f32,
    pub settings_row_pad: f32,
    pub status_h: f32,
    pub title_h: f32,
    pub breadcrumb_h: f32,
}

impl Metrics {
    /// Metrics with the default line height (automatic) and density (comfortable).
    pub fn new(zoom_level: f32, editor_font: f32, cx: &mut Cx) -> Metrics {
        Self::with(zoom_level, editor_font, 0.0, Density::Comfortable, cx)
    }

    /// Metrics for `editor.lineHeight` = `line_height` and `ferrum.density` = `density`.
    pub fn with(zoom_level: f32, editor_font: f32, line_height: f64, density: Density, cx: &mut Cx) -> Metrics {
        let zoom = 1.2f32.powf(zoom_level);
        let ef = editor_font_px(editor_font, zoom);
        let mm = cx.text().monospace_metrics(FontId::MONO, ef);
        let px = |v: f32| (v * zoom).round();
        // compact / comfortable / spacious
        let d = |c: f32, m: f32, sp: f32| {
            px(match density {
                Density::Compact => c,
                Density::Comfortable => m,
                Density::Spacious => sp,
            })
        };
        Metrics {
            zoom,
            ui: (13.0 * zoom).round(),
            ui_small: (11.0 * zoom).round(),
            editor_font: ef,
            editor_line_h: editor_line_height_px(line_height, ef, zoom, mm.line_height),
            editor_adv: mm.advance,
            density,
            row_h: d(22.0, 26.0, 30.0),
            tab_h: d(28.0, 32.0, 36.0),
            tab_strip_h: d(34.0, 40.0, 44.0),
            panel_header_h: d(34.0, 40.0, 44.0),
            activity_btn: d(32.0, 36.0, 40.0),
            activity_gap: d(4.0, 6.0, 6.0),
            quick_row_h: d(24.0, 28.0, 32.0),
            menu_row_h: d(24.0, 28.0, 30.0),
            settings_row_pad: d(12.0, 18.0, 22.0),
            status_h: d(26.0, 30.0, 30.0),
            title_h: d(34.0, 38.0, 38.0),
            breadcrumb_h: d(24.0, 28.0, 28.0),
        }
    }

    /// Metrics from the settings (`editor.lineHeight`, `ferrum.density`).
    pub fn from_settings(zoom_level: f32, editor_font: f32, s: &Settings, cx: &mut Cx) -> Metrics {
        let density = Density::parse(&s.get_string("ferrum.density"));
        Self::with(zoom_level, editor_font, s.get_f64("editor.lineHeight"), density, cx)
    }

    /// Scale a zoom-1 size.
    pub fn px(&self, v: f32) -> f32 {
        (v * self.zoom).round()
    }
}

#[cfg(test)]
mod metrics_tests {
    use super::*;

    #[test]
    fn editor_font_rounds_to_half_pixels() {
        assert_eq!(editor_font_px(13.5, 1.0), 13.5);
        assert_eq!(editor_font_px(14.0, 1.0), 14.0);
        assert_eq!(editor_font_px(13.3, 1.0), 13.5);
        assert_eq!(editor_font_px(13.2, 1.0), 13.0);
        assert_eq!(editor_font_px(13.5, 1.2), 16.0); // 16.2
        assert_eq!(editor_font_px(2.0, 1.0), 6.0);
    }

    #[test]
    fn editor_line_height_follows_vs_code() {
        // 0: automatic (the font's height or 1.36 x the size).
        assert_eq!(editor_line_height_px(0.0, 14.0, 1.0, 17.0), 19.0);
        assert_eq!(editor_line_height_px(0.0, 14.0, 1.0, 21.0), 21.0);
        assert_eq!(editor_line_height_px(-3.0, 14.0, 1.0, 17.0), 19.0);
        assert_eq!(editor_line_height_px(f64::NAN, 14.0, 1.0, 17.0), 19.0);
        // 0 < v < 8: a multiplier (the Forge default: 1.63 x 13.5 = 22).
        assert_eq!(editor_line_height_px(1.63, 13.5, 1.0, 17.0), 22.0);
        assert_eq!(editor_line_height_px(1.5, 20.0, 1.0, 25.0), 30.0);
        // v >= 8: pixels, scaled with the window zoom like every other size.
        assert_eq!(editor_line_height_px(22.0, 13.5, 1.0, 17.0), 22.0);
        assert_eq!(editor_line_height_px(22.0, 16.0, 1.2, 20.0), 26.0);
        // never smaller than the glyphs
        assert_eq!(editor_line_height_px(8.0, 13.5, 1.0, 17.0), 14.0);
        assert_eq!(editor_line_height_px(0.5, 13.5, 1.0, 17.0), 14.0);
    }

    #[test]
    fn density_parses_with_comfortable_default() {
        assert_eq!(Density::parse("compact"), Density::Compact);
        assert_eq!(Density::parse("spacious"), Density::Spacious);
        assert_eq!(Density::parse("comfortable"), Density::Comfortable);
        assert_eq!(Density::parse("tight"), Density::Comfortable);
        assert_eq!(Density::default().name(), "comfortable");
    }
}

/// What the title bar drew last frame (dump-state `/titleBar`, hit tests between frames).
#[derive(Clone, Debug, Default)]
pub struct TitlePaint {
    pub command_center: Option<Rect>,
    pub command_center_text: String,
    pub title_text: bool,
    pub chat_label_w: Option<f32>,
    /// The width of the "Agent mode" button's label, and where the menu titles end (the room
    /// the button must leave the command centre is measured from there).
    pub agent_label_w: Option<f32>,
    pub menus_end: Option<f32>,
    /// The menu titles as painted (the ones that fit; dump-state `/titleBar/menus`).
    pub menus: Vec<Rect>,
    /// Back and Forward as painted: (rect, enabled); `None` when they are not shown.
    pub nav: Option<[(Rect, bool); 2]>,
}

/// The bottom panel's header as last painted (dump-state `/panelHeader`).
#[derive(Clone, Debug, Default)]
pub struct PanelPaint {
    /// (rect, title, active) per view tab.
    pub tabs: Vec<(Rect, String, bool)>,
    pub underline: Option<Rect>,
}

/// A chrome part that takes the keyboard without being a `Focus`:
/// F6 / Shift+F6 reach it; Left / Right (title and status bar) or Up / Down (activity bar)
/// move between its items; Enter or Space activates; Escape returns to the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChromePart {
    TitleBar,
    ActivityBar,
    StatusBar,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChromeFocus {
    pub part: ChromePart,
    pub index: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineNumbers {
    On,
    Off,
    Relative,
}

/// `editor.wordWrap`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WordWrap {
    Off,
    /// At the viewport width.
    On,
    /// At `editor.wordWrapColumn`.
    Column,
    /// At the smaller of the two.
    Bounded,
}

impl WordWrap {
    pub fn parse(s: &str) -> WordWrap {
        match s {
            "on" => WordWrap::On,
            "wordWrapColumn" => WordWrap::Column,
            "bounded" => WordWrap::Bounded,
            _ => WordWrap::Off,
        }
    }
}

/// `editor.showFoldingControls`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoldingControls {
    Always,
    Never,
    Mouseover,
}

/// `editor.minimap.size`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MinimapSize {
    Proportional,
    Fill,
    Fit,
}

/// `editor.minimap.*`.
#[derive(Clone, Debug, PartialEq)]
pub struct MinimapSettings {
    pub enabled: bool,
    pub left: bool,
    pub render_characters: bool,
    pub max_column: u32,
    pub scale: u32,
    /// `showSlider: always` (else `mouseover`).
    pub slider_always: bool,
    pub size: MinimapSize,
}

impl Default for MinimapSettings {
    fn default() -> Self {
        MinimapSettings { enabled: true, left: false, render_characters: true, max_column: 120, scale: 1, slider_always: false, size: MinimapSize::Proportional }
    }
}

/// Editor rendering settings (from settings.json).
#[derive(Clone, Debug)]
pub struct EditorSettings {
    pub line_numbers: LineNumbers,
    pub rulers: Vec<u32>,
    pub indent_guides: bool,
    pub match_brackets: bool,
    pub render_whitespace_selection: bool,
    pub block_cursor: bool,
    pub blink: bool,
    pub word_wrap: WordWrap,
    pub word_wrap_column: u32,
    pub wrapping_indent: crate::editor::wrap::WrapIndent,
    pub folding: bool,
    /// `editor.foldingStrategy: indentation` (else `auto`).
    pub folding_indentation: bool,
    pub folding_controls: FoldingControls,
    pub folding_highlight: bool,
    pub folding_max_regions: usize,
    pub minimap: MinimapSettings,
    pub smooth_scrolling: bool,
    pub trim_trailing_whitespace: bool,
    pub insert_final_newline: bool,
    pub auto_save: String,
    pub auto_save_delay: u64,
    pub confirm_delete: bool,
}

impl Default for EditorSettings {
    fn default() -> Self {
        EditorSettings {
            line_numbers: LineNumbers::On,
            rulers: Vec::new(),
            indent_guides: true,
            match_brackets: true,
            render_whitespace_selection: true,
            block_cursor: false,
            blink: true,
            word_wrap: WordWrap::Off,
            word_wrap_column: 80,
            wrapping_indent: crate::editor::wrap::WrapIndent::Same,
            folding: true,
            folding_indentation: false,
            folding_controls: FoldingControls::Mouseover,
            folding_highlight: true,
            folding_max_regions: crate::editor::fold::MAX_REGIONS,
            minimap: MinimapSettings::default(),
            smooth_scrolling: true,
            trim_trailing_whitespace: false,
            insert_final_newline: false,
            auto_save: "off".into(),
            auto_save_delay: 1000,
            confirm_delete: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Editor,
    Sidebar,
    Panel,
    /// The Secondary Side Bar (VS Code's auxiliary bar: Chat).
    Aux,
    /// Agent Mode's side pane.
    Pane,
}

/// The opened folder and its background services, on the window's host (`crate::host`).
pub struct Workspace {
    pub root: crate::host::HostPath,
    pub tree: crate::host::services::HostTree,
    pub finder: crate::host::services::HostFinder,
    pub git: crate::host::services::HostGit,
    pub branch: Option<String>,
    /// The remote folder's watcher (a local workspace uses `Workbench::watcher`).
    pub remote_watcher: Option<ferrum_remote::RemoteWatcher>,
    /// The connection generation the services were made on (`Host::generation`).
    pub generation: u64,
    /// The explorer's last (excludes, trash) configuration.
    pub tree_cfg: Option<(Vec<String>, bool)>,
    /// Folders to expand once they are listed (the explorer after a reconnect).
    pub pending_expand: Vec<crate::host::HostPath>,
}

impl Workspace {
    /// The root as a local path (`None` for a remote workspace: code that touches the local
    /// disk, language servers and journals use this and leave remote folders alone).
    pub fn local_root(&self) -> Option<PathBuf> {
        self.root.as_local().map(Path::to_path_buf)
    }

    /// The folder `root` with dormant services (Agent Mode): no
    /// thread, no watch, no process; every query answers empty.
    pub fn dormant(root: crate::host::HostPath, generation: u64) -> Workspace {
        use crate::host::services::{HostFinder, HostGit, HostTree};
        Workspace {
            root,
            tree: HostTree::Dormant,
            finder: HostFinder::Dormant,
            git: HostGit::Dormant,
            branch: None,
            remote_watcher: None,
            generation,
            tree_cfg: None,
            pending_expand: Vec::new(),
        }
    }

    /// Every service is the dormant variant.
    pub fn is_dormant(&self) -> bool {
        self.tree.is_dormant() && self.finder.is_dormant() && self.git.is_dormant()
    }

    /// Back to the dormant variants: the live services are dropped here (their threads
    /// end and their watches are released as on a folder switch).
    pub fn go_dormant(&mut self) {
        let generation = self.generation;
        let root = self.root.clone();
        *self = Workspace::dormant(root, generation);
    }
}

/// Interactive chrome regions recorded during paint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    MenuTitle(usize),
    /// The title bar's command centre (runs `workbench.action.quickOpen`).
    CommandCenter,
    /// The title bar's Chat button (toggles the chat).
    TitleChat,
    /// The IDE title bar's "Agent mode" button (runs `ferrum.mode.agent`).
    TitleAgentMode,
    /// Agent Mode's title bar: "Open in editor".
    TitleOpenInEditor,
    /// Agent Mode's title bar: the nav toggle and New chat (shown while the nav is hidden).
    TitleNavToggle,
    TitleNewChat,
    /// The title bar's Share button (the collaboration session popover).
    TitleShare,
    /// The title bar's avatar stack (the session's participants).
    TitleAvatars,
    /// The title bar's layout controls: 0 Primary Side Bar, 1 Panel, 2 Secondary Side Bar.
    TitleLayout(u8),
    /// The title bar's history buttons left of the command centre: 0 Back, 1 Forward.
    TitleNav(u8),
    Activity(usize),
    ActivityManage,
    SidebarSash,
    AuxSash,
    PanelSash,
    GroupSash(usize),
    PanelTab(usize),
    PanelClose,
    PanelMaximize,
    SidebarAction(usize),
    Status(usize),
    ToastClose(u64),
    WelcomeAction(usize),
    /// An item of the full welcome page (`welcome::WelcomeState::items` index).
    Welcome(usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WbDrag {
    Sash { hit: Hit, start: Point, start_size: f32 },
    Editor { group: usize },
    Tab { group: usize, index: usize, start_x: f32, moved: bool },
}

/// Timers requested through the workbench (also fired by the scripted runner, whose
/// headless context never fires timers itself).
#[derive(Default)]
pub struct Timers {
    pub list: Vec<(Instant, u64)>,
}

impl Timers {
    pub fn request(&mut self, cx: &mut Cx, after: Duration, id: u64) {
        cx.request_timer(after, id);
        self.list.retain(|t| t.1 != id);
        self.list.push((Instant::now() + after, id));
    }
    pub fn cancel(&mut self, cx: &mut Cx, id: u64) {
        cx.cancel_timer(id);
        self.list.retain(|t| t.1 != id);
    }
    pub fn fired(&mut self, id: u64) {
        self.list.retain(|t| t.1 != id);
    }
    pub fn take_due(&mut self, now: Instant) -> Vec<u64> {
        let mut due: Vec<(Instant, u64)> = self.list.iter().filter(|t| t.0 <= now).copied().collect();
        self.list.retain(|t| t.0 > now);
        due.sort_by_key(|t| t.0);
        due.into_iter().map(|t| t.1).collect()
    }
    pub fn next_deadline(&self) -> Option<Instant> {
        self.list.iter().map(|t| t.0).min()
    }
}

pub struct Blink {
    pub on: bool,
    pub last_activity: Instant,
    /// The caret stops blinking (stays solid, no timer) after this much inactivity.
    pub idle_stop: Duration,
    /// Blink in headless mode too (scripted tests of the blink timer only).
    pub headless_test: bool,
}

/// A closed editor, for "Reopen Closed Editor" (file documents only).
#[derive(Clone, Debug)]
pub struct ClosedEditor {
    pub path: crate::host::HostPath,
    pub line: u32,
    pub col: u32,
}

/// Work to do after a document's save completes.
#[derive(Clone, Debug, PartialEq)]
pub enum AfterSave {
    CloseView(ViewId),
    Quit,
    /// Continue a pending "close every editor" flow (folder switch / close all).
    CloseAll,
}

/// What to do once every editor closed without unsaved changes being lost.
#[derive(Clone, Debug, PartialEq)]
pub enum AfterCloseAll {
    Nothing,
    OpenFolder(PathBuf, bool),
    /// Switch the window to another host (connect to / leave WSL). The flag: this switch is the one
    /// the settings turning Remote off started, so it posts that notice when it completes. The
    /// notice lives and dies with the prompt that carries it.
    SwitchHost(crate::host::ui::HostTarget, bool),
}

/// Startup options from the command line.
#[derive(Clone, Debug, Default)]
pub struct StartOptions {
    /// Folders / files (files may carry `:line:col`).
    pub paths: Vec<String>,
    pub headless: bool,
    pub size: Option<Size>,
    /// Restore the most recent folder when no path is given.
    pub restore_last: bool,
    /// Scripted test mode (`--script`): registers test-only commands.
    pub test_mode: bool,
    /// `--remote wsl+<distro> <path>` / `--folder-uri vscode-remote://...`.
    pub remote: Option<crate::host::launch::RemoteArg>,
    /// `--join <link>`: join a collaboration session.
    pub join: Option<String>,
    /// `--open-url <ferrum://...>` (the URL handler): the join prompt prefilled
    /// with the link, or the reason it was refused. Never joins by itself.
    pub open_url: Option<crate::collab::url::UrlArg>,
    /// Not an interactive window: `--script`, `--no-render`, `--screenshot`, a windowed
    /// script, `FERRUM_EXIT_AFTER` (crash recovery: see `journal::Journal::for_run`).
    pub unattended: bool,
    /// The model test: the workbench runs on simulated effects (see [`ModelMode`]).
    pub model: Option<ModelMode>,
    /// `--agent` / `--ide`: this window's mode; `None`: the IDE.
    pub mode: Option<crate::agent_mode::WindowMode>,
    /// `--agent` was given with Agents off (`features::agent_flag_notice`): the window is the IDE
    /// and says so. The request for Agent Mode is not kept.
    pub agents_off_notice: bool,
}

/// The workbench of the model test (`tests/lane_model.rs`): the REAL workbench, document
/// store and journal on simulated effects — an in-memory file system and a job queue the
/// test runs in the order it chooses (`docs::effects::Sim`), the journal below
/// `journal_root`. No file watcher is started (the test delivers the events), no leftover
/// scan runs (the test opens the files; recovery happens in the loader).
#[derive(Clone)]
pub struct ModelMode {
    pub effects: Arc<dyn crate::docs::effects::Effects>,
    pub journal_root: PathBuf,
}

impl std::fmt::Debug for ModelMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ModelMode({})", self.journal_root.display())
    }
}

pub struct Workbench {
    pub size: Size,
    pub theme: UiTheme,
    pub m: Metrics,
    pub zoom_level: f32,
    pub base_editor_font: f32,
    pub editor: EditorSettings,
    pub commands: CommandRegistry,
    pub keymap: Keymap,
    pub chord: Vec<Keystroke>,
    pub docs: DocStore,
    pub groups: Vec<EditorGroup>,
    pub active_group: usize,
    /// Relative widths of the editor groups.
    pub group_weights: Vec<f32>,
    pub sidebar: ViewHost<dyn SidebarView>,
    /// The Secondary Side Bar (right; Chat). Toggled with ctrl+alt+b, resizable, its
    /// visibility / width remembered per workspace.
    pub aux: ViewHost<dyn SidebarView>,
    pub panel: ViewHost<dyn PanelView>,
    pub panel_maximized: bool,
    pub status: StatusBar,
    pub toasts: Notifications,
    /// The hover tooltip (`tooltip.rs`).
    pub tip: crate::tooltip::Tooltip,
    pub quick: Option<QuickInput>,
    /// The modal on screen; more wait in `modal_queue` (never silently replaced).
    pub modal: Option<Modal>,
    pub modal_queue: std::collections::VecDeque<Modal>,
    /// Monotonic clock for time-dependent UI rules (the dialog input guard); virtual in
    /// scripted headless mode (advanced by the script's `advance <ms>` step).
    pub clock: crate::clock::Clock,
    /// The user's own input event (key / mouse / text / drop, a scripted `cmd`) is being
    /// handled: a dialog shown now was asked for by the user, not raised in the background.
    pub in_user_input: bool,
    /// Open menu-bar dropdown: (menu index, popup).
    pub menu_open: Option<(usize, PopupMenu)>,
    pub context_menu: Option<PopupMenu>,
    /// The anchored dropdown with a filter (`dropdown.rs`): the chat composer's controls.
    pub dropdown: Option<crate::dropdown::Dropdown>,
    pub focus: Focus,
    pub workspace: Option<Workspace>,
    pub watcher: Option<Watcher>,
    pub settings: Settings,
    /// Which built-in features are on (read from the user settings at startup; `features::apply` follows a
    /// change of the settings, and `features::set_state` is the one place both copies change).
    pub features: crate::features::Features,
    /// The active renderer and what decided it ([`crate::renderer`]).
    pub renderer: crate::renderer::Renderer,
    /// Which features [`crate::features::install`] has installed (a process installs each once).
    pub features_installed: crate::features::Features,
    /// The feature whose install function is running (views register under it).
    pub installing: Option<crate::features::Feature>,
    /// The views each feature registered, by view id.
    pub feature_views: Vec<(crate::features::Feature, &'static str)>,
    /// The views of a feature that is switched off, kept until it is switched on again.
    pub feature_stash: Vec<crate::features::Stashed>,
    /// Where the `ferrum://` handler is registered (Collaboration on: registered; off: removed): the
    /// per-user registry key on Windows, a recording fake in every scripted or headless run, `None`
    /// elsewhere.
    pub url_handler: Option<std::sync::Arc<dyn crate::url_handler::Registry>>,
    pub store: StateStore,
    pub extensions: Vec<Box<dyn EditorExtension>>,
    pub overlays: Vec<Box<dyn EditorOverlay>>,
    pub file_decorations: Vec<Box<dyn FileDecorationProvider>>,
    pub waker: Waker,
    pub timers: Timers,
    pub hits: HitMap<Hit>,
    pub hover: Option<Hit>,
    pub drag: Option<WbDrag>,
    pub closed_stack: Vec<ClosedEditor>,
    pub recent_commands: Vec<String>,
    pub recent_files: Vec<PathBuf>,
    pub next_view_id: ViewId,
    pub blink: Blink,
    pub headless: bool,
    /// File > New Window requests a headless (scripted) run recorded instead of opening.
    pub new_windows_requested: u32,
    /// Real-time collaboration: the session this window hosts, or the one it joined.
    pub collab: crate::collab::Collab,
    pub quit_requested: bool,
    /// The user quit with "Quit and Keep Changes": journals of unsaved documents stay.
    pub keep_journals_at_exit: bool,
    /// SIGTERM / SIGINT / SIGHUP arrived while a write was still landing: quit when it has (or
    /// when the bounded wait ends), keeping the recovery journals.
    pub signal_quit: bool,
    /// The quit of a termination signal went through (the scripted runner ends its script there).
    pub signal_exit: bool,
    /// Tests (`workbench.test.holdSaves`): saves wait after their will-save hooks until
    /// `workbench.test.resumeSaves` — a format-on-save that takes its time.
    pub test_hold_saves: bool,
    /// The next local folder open skips the "reopen in WSL?" check ("Reopen Folder in
    /// Windows" was chosen).
    pub skip_wsl_prompt: bool,
    /// Scripted `bench-type`: the last run's keypress-to-frame statistics.
    pub bench_type: Option<serde_json::Value>,
    pub window_focused: bool,
    /// When (on [`Self::clock`]) the window last got the focus back: a terminal chat's banner
    /// takes no click or focus move until its input guard has passed since then, as a dialog does.
    pub window_focus_at: std::time::Duration,
    pub started: Instant,
    pub first_frame_done: bool,
    pub after_save: Vec<(DocId, AfterSave)>,
    pub pending_open_after_create: Option<crate::host::HostPath>,
    /// Remote keys (`wsl+Ubuntu:/..`) with leftover crash-recovery journals, offered when
    /// that host is connected (kept untouched until then).
    pub pending_remote_recovery: Vec<String>,
    /// Clipboard text we last copied and whether it was a whole-line copy.
    pub last_copy: Option<(String, bool)>,
    /// Key press time awaiting the paint that shows it (typing latency probe).
    pub key_probe: Option<Instant>,
    pub latency_samples: Vec<Duration>,
    pub pending_quit: bool,
    /// Chrome rects of the last layout.
    pub layout: paint::Layout,
    pub start: StartOptions,
    pub menu_titles: Vec<&'static str>,
    pub frame_count: u64,
    /// An edit happened with `files.autoSave = afterDelay`; arm the timer.
    pub autosave_pending: bool,
    /// Author / group for `apply_edits` while set (`with_edit_context`).
    pub edit_ctx: Option<ferrum_text::oplog::EditContext>,
    /// Open atomic snapshots (`snapshot_doc`): document, liveness of the snapshot, checkpoint.
    pub atomics: Vec<edit::OpenHold>,
    /// Outcome of the last test-only `workbench.test.revertGroup` (dump-state `/lastRevert`).
    pub last_revert: Value,
    /// A mouse button is believed down (set / cleared at the top of event handling).
    pub mouse_down: bool,
    /// Where the pointer was last seen (a drop from the system lands there).
    pub pointer: Option<Point>,
    /// Files and folders being dragged from the Explorer (a drop on the chat attaches them).
    pub file_drag: Option<Vec<std::path::PathBuf>>,
    /// Last decoration colour scheme sent to the window.
    pub window_theme_dark: Option<bool>,
    /// The title bar as last painted: the command centre's rect when
    /// it is shown, its text, whether the window title text is drawn instead, and the
    /// Chat button's label width (the button's rect depends on it).
    pub title_paint: TitlePaint,
    pub panel_paint: PanelPaint,
    /// Keyboard focus in the title bar, activity bar or status bar, and the focus
    /// ring last drawn for it.
    pub chrome_focus: Option<ChromeFocus>,
    pub chrome_ring: Option<Rect>,
    /// Breadcrumb segments as last painted: (group, rect, segment).
    pub breadcrumbs: Vec<(usize, Rect, breadcrumbs::Segment)>,
    /// The welcome page of empty editor groups.
    pub welcome: welcome::WelcomeState,
    /// Frames requested by background wakes / wakes handled (dump-state `/redraws`, `/wakes`).
    pub redraws: u64,
    pub wakes: u64,
    syntax_seen: std::collections::HashMap<DocId, u64>,
    /// Documents painted most recently, newest first (`paint.rs` `keep_syntax`).
    pub(crate) syntax_recent: Vec<DocId>,
    /// Language intelligence (LSP) state shared by its extension, overlays and commands.
    pub lsp: crate::lsp::Lsp,
    /// Document lifecycle event bus (see `docs::bus`).
    pub bus: DocBus,
    /// Workspace trust of the open folder (see `trust.rs`).
    pub trust: crate::trust::TrustState,
    /// A "close every editor" flow waiting for saves / answers.
    pub pending_close_all: Option<AfterCloseAll>,
    /// Saves at the HEAD of their document's lane waiting for their `will_save` participant
    /// (format on save): the lane operation and its request.
    pub save_requests: std::collections::HashMap<DocId, (crate::docs::lane::Token, crate::docs::lane::SaveReq)>,
    /// Renames / moves of files open documents are bound to: each waits for its documents'
    /// lanes, then the file is renamed on disk and the documents rebound (`docs::lane`).
    pub moves: crate::docs::lane::MoveBook<crate::host::HostPath>,
    /// The user answered the quit prompt (Don't Save); the quit waits only for a write that
    /// was already on its way.
    pub quit_decided: bool,
    /// Results of the script executor's file operations (`files::ScriptOpDone`).
    pub(crate) script_ops: (crossbeam_channel::Sender<files::ScriptOpDone>, crossbeam_channel::Receiver<files::ScriptOpDone>),
    /// A lane operation running longer than the threshold is shown in the status bar.
    pub lane_status_shown: bool,
    /// Kind of each save being written (failure handling: autosave never prompts).
    pub save_kinds: std::collections::HashMap<DocId, SaveKind>,
    /// System file dialogs (Open Folder / Open File / Save As), see `dialogs`.
    pub dialogs: crate::dialogs::Dialogs,
    /// Crash-recovery journal (see `journal`).
    pub journal: crate::journal::Journal,
    /// The window's host (local, or a WSL distribution through `ferrum-server`).
    pub host: crate::host::Host,
    pub remote_ui: crate::host::ui::RemoteUi,
    /// The window title last set (dump-state `/title`).
    pub window_title: String,
    /// AI agents (chat, activity, follow, review, inline chat); see `crate::agent`.
    pub agent: crate::agent::AgentService,
    /// "Unable to watch for file changes" was said this session.
    pub watch_unavailable_told: bool,
    /// Fold ranges of the documents and their worker (`folding.rs`).
    pub folding: folding::Folding,
    /// The window's mode: the IDE, or Agent Mode (the chat only,
    /// dormant workspace services).
    pub mode: crate::agent_mode::WindowMode,
    /// Agent Mode's own state (`crate::agent_mode`).
    pub am: crate::agent_mode::State,
    /// Optional components: downloads in flight, removals, the last error.
    pub components: crate::components::State,
}

impl Workbench {
    pub fn new(start: StartOptions, waker: Waker, cx: &mut Cx) -> Workbench {
        // background searches of huge documents (the find widget) wake this window
        crate::editor::find::set_waker(waker.clone());
        // SIGTERM / SIGINT / SIGHUP quit through `quit_on_signal` (only when `main` asked for it).
        ferrum_platform::signals::install(waker.clone());
        let settings = crate::trust::load_settings(None, true);
        // The window's mode: the flags, then the kind of start, then
        // the user's `ferrum.startupMode`; "ask" paints the first-run page first.
        let features = crate::features::Features::from_user(&settings);
        // (With Agents off it is always the IDE and never asks.)
        // (A genuine first start also offers the features: `at_process_start` recorded it.)
        let (first_choice, first_defaults) = crate::features::first_run_choice();
        let startup = crate::agent_mode::firstrun::resolve_choosing(&start, crate::agent_mode::firstrun::user_setting(&settings).as_deref(), features, first_choice);
        let theme_name = settings.color_theme();
        let theme = UiTheme::new(crate::theme::load_theme(&theme_name));
        let base_font = settings.font_size().clamp(6.0, 72.0) as f32;
        let zoom_level = settings.get_f64("window.zoomLevel") as f32;
        let m = Metrics::from_settings(zoom_level, base_font, &settings, cx);
        let keymap = Keymap::load(&keybindings_path());
        if let Some(e) = &keymap.load_error {
            log::warn!("keybindings: {e}");
        }
        let store = StateStore::load_default();
        let size = start
            .size
            .or_else(|| {
                store
                    .state
                    .window
                    .as_ref()
                    .map(|w| Size::new(w.width as f32, w.height as f32))
            })
            .unwrap_or(Size::new(1280.0, 800.0));
        // Headless / scripted runs never open a real dialog: a fake answers the script.
        let dialogs = crate::dialogs::Dialogs::new(&waker, start.headless || start.test_mode);
        let journal = match &start.model {
            Some(m) => crate::journal::Journal::with_root(crate::journal::Config::from_settings(&settings), m.journal_root.clone()),
            None => crate::journal::Journal::for_run(crate::journal::Config::from_settings(&settings), start.unattended || start.headless),
        };
        let effects = start.model.as_ref().map_or_else(crate::docs::effects::os, |m| m.effects.clone());
        let mut wb = Workbench {
            size,
            theme,
            m,
            zoom_level,
            base_editor_font: base_font,
            editor: EditorSettings::default(),
            commands: {
                let mut c = CommandRegistry::with_builtins();
                c.set_features(features);
                c
            },
            keymap,
            chord: Vec::new(),
            docs: DocStore::with_effects(waker.clone(), effects),
            groups: vec![EditorGroup::new()],
            active_group: 0,
            group_weights: vec![1.0],
            sidebar: ViewHost::new(248.0, true),
            aux: ViewHost::new(440.0, false),
            panel: ViewHost::new(240.0, false),
            panel_maximized: false,
            status: StatusBar::default(),
            toasts: Notifications::default(),
            tip: Default::default(),
            quick: None,
            modal: None,
            modal_queue: Default::default(),
            clock: if start.headless { crate::clock::Clock::virtual_clock() } else { crate::clock::Clock::real() },
            in_user_input: false,
            menu_open: None,
            context_menu: None,
            dropdown: None,
            focus: Focus::Editor,
            workspace: None,
            watcher: None,
            renderer: crate::renderer::Renderer::new(cx.renderer(), &settings),
            settings,
            features,
            features_installed: crate::features::Features::none(),
            installing: None,
            feature_views: Vec::new(),
            feature_stash: Vec::new(),
            url_handler: crate::url_handler::for_process(start.test_mode || start.headless || start.model.is_some()),
            store,
            extensions: Vec::new(),
            overlays: Vec::new(),
            file_decorations: Vec::new(),
            waker,
            timers: Timers::default(),
            hits: HitMap::new(),
            hover: None,
            drag: None,
            closed_stack: Vec::new(),
            recent_commands: Vec::new(),
            recent_files: Vec::new(),
            next_view_id: 1,
            blink: Blink {
                on: true,
                last_activity: Instant::now(),
                idle_stop: BLINK_IDLE_STOP,
                headless_test: false,
            },
            headless: start.headless,
            new_windows_requested: 0,
            collab: Default::default(),
            quit_requested: false,
            keep_journals_at_exit: false,
            signal_quit: false,
            signal_exit: false,
            test_hold_saves: false,
            skip_wsl_prompt: false,
            bench_type: None,
            window_focused: true,
            window_focus_at: std::time::Duration::ZERO,
            started: Instant::now(),
            first_frame_done: false,
            after_save: Vec::new(),
            pending_open_after_create: None,
            pending_remote_recovery: Vec::new(),
            last_copy: None,
            key_probe: None,
            latency_samples: Vec::new(),
            pending_quit: false,
            layout: paint::Layout::default(),
            start: start.clone(),
            menu_titles: crate::menu::menubar().iter().map(|m| m.title).collect(),
            frame_count: 0,
            autosave_pending: false,
            edit_ctx: None,
            atomics: Vec::new(),
            last_revert: Value::Null,
            mouse_down: false,
            pointer: None,
            file_drag: None,
            window_theme_dark: None,
            title_paint: TitlePaint::default(),
            panel_paint: PanelPaint::default(),
            chrome_focus: None,
            chrome_ring: None,
            breadcrumbs: Vec::new(),
            welcome: Default::default(),
            redraws: 0,
            wakes: 0,
            syntax_seen: Default::default(),
            syntax_recent: Vec::new(),
            lsp: Default::default(),
            bus: DocBus::default(),
            trust: Default::default(),
            pending_close_all: None,
            save_requests: Default::default(),
            moves: Default::default(),
            quit_decided: false,
            script_ops: crossbeam_channel::unbounded(),
            lane_status_shown: false,
            save_kinds: Default::default(),
            dialogs,
            journal,
            host: crate::host::Host::Local,
            remote_ui: Default::default(),
            window_title: "Ferrum".into(),
            agent: Default::default(),
            watch_unavailable_told: false,
            folding: Default::default(),
            mode: startup.mode(),
            am: Default::default(),
            components: Default::default(),
        };
        // Start arguments of a feature that is off are dropped here, before any mode's start
        // reads them. `main` already refused `--join` and `--remote` with exit code 2 and passes
        // a `--open-url` link unread (`UrlArg::Off`); a caller that gets here anyway (the
        // workbench built directly) is told in the window, never silently.
        if !features.on(crate::features::Feature::Collaboration) && (wb.start.join.is_some() || wb.start.open_url.is_some()) {
            log::info!("Collaboration is turned off: a link given at start-up is ignored");
            wb.start.join = None;
            wb.start.open_url = None;
            wb.notify_feature_off(crate::features::Feature::Collaboration);
        }
        if !features.on(crate::features::Feature::Remote) && wb.start.remote.take().is_some() {
            log::info!("Remote development is turned off: a remote folder given at start-up is ignored");
            wb.notify_feature_off(crate::features::Feature::Remote);
        }
        if wb.renderer.info.announce_fallback() {
            wb.notify(Level::Warning, crate::renderer::FALLBACK_NOTICE);
        }
        if wb.start.agents_off_notice && !features.on(crate::features::Feature::Agents) {
            wb.notify_feature_off(crate::features::Feature::Agents);
        }
        wb.docs.journal_root = wb.journal.loader_root();
        wb.commands.test_mode = start.test_mode;
        crate::journal::ui::register(&mut wb.commands);
        if start.test_mode {
            crate::journal::ui::register_test(&mut wb.commands);
        }
        wb.bus.record = start.test_mode;
        if wb.start.model.is_none() {
            // (The model test delivers the watcher events itself: no watcher.)
            wb.try_start_watcher();
        }
        wb.register_builtin_views();
        crate::agent_mode::register(&mut wb);
        wb.apply_settings(cx);
        wb.load_ui_state_global();
        if startup == crate::agent_mode::firstrun::Startup::Ask {
            // The first-run page: nothing is opened and nothing starts until the answer.
            wb.am.first_run = Some(crate::agent_mode::firstrun::FirstRun::for_start(true, first_choice, features, first_defaults));
        } else if wb.mode == crate::agent_mode::WindowMode::Agent {
            crate::agent_mode::start(&mut wb, cx);
        } else {
            wb.open_start_paths(cx);
        }
        // The `ferrum://` handler: written only when it is missing or names another program. The
        // first-run page waits for its answer (`firstrun::choose` does it then).
        if wb.am.first_run.is_none() {
            crate::features::url_handler_at_start(&wb);
        }
        // A failed write of the first-run defaults is told once the window exists.
        if let Some(e) = crate::features::take_import_error() {
            wb.notify(crate::notify::Level::Warning, &format!("Could not save the chosen features to your settings: {e}"));
        }
        // Leftover journals of an earlier session (a crash): found off the UI thread. In
        // Agent Mode deferred to the first Open in Editor (nothing is deleted by not
        // scanning); on the first-run page deferred to the answer.
        if wb.mode == crate::agent_mode::WindowMode::Ide && wb.am.first_run.is_none() {
            crate::agent_mode::start_journal_scan(&mut wb);
        }
        wb.update_builtin_status();
        wb
    }

    /// Built-in sidebar / panel views. New views register here (one line each).
    fn register_builtin_views(&mut self) {
        self.register_sidebar_view(Box::new(crate::explorer::Explorer::new()));
        crate::search_view::install(self);
        crate::scm::install(self);
        crate::extensions_view::install(self);
        crate::host::ui::register_exits(self);
        crate::trust::register_commands(self);
        crate::dialogs::register(self);
        crate::components::register(self);
        crate::features::install(self, crate::features::Feature::Remote);
        history::register(self);
        // Scripted tests only: `{"enabled": true, "idleMs": 300}` lets the caret blink
        // headlessly with a short idle stop (the blink timer's armed state is dumped).
        self.commands.register(
            crate::commands::Command::new("workbench.test.caretBlink", "Caret Blink (test)", |wb, cx, a| {
                wb.blink.headless_test = a.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                if let Some(ms) = a.get("idleMs").and_then(Value::as_u64) {
                    wb.blink.idle_stop = Duration::from_millis(ms);
                }
                wb.reset_blink(cx);
            })
            .test_only(),
        );
    // Scripted tests: a notification with `level`, `message`, button `actions` (labels; the
        // buttons run nothing) and `sticky`.
            self.commands.register(
            crate::commands::Command::new("workbench.test.notify", "Test: Notify", |wb, _, args| {
                let level = match args.get("level").and_then(Value::as_str) {
                    Some("error") => crate::notify::Level::Error,
                    Some("warning") => crate::notify::Level::Warning,
                    _ => crate::notify::Level::Info,
                };
                let msg = args.get("message").and_then(Value::as_str).unwrap_or("");
                // A button is a label (runs nothing) or `{"label", "command"}`.
                let actions: Vec<crate::notify::ToastAction> = args
                    .get("actions")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|a| match a.as_str() {
                        Some(l) => Some(crate::notify::ToastAction::new(l, "noop", Value::Null)),
                        None => Some(crate::notify::ToastAction::new(a.get("label")?.as_str()?, a.get("command")?.as_str()?, Value::Null)),
                    })
                    .collect();
                let sticky = args.get("sticky").and_then(Value::as_bool).unwrap_or(false);
                if actions.is_empty() && !sticky {
                    wb.notify(level, msg);
                } else {
                    let key = format!("test.notify.{}", wb.toasts.list.len() + wb.toasts.hidden_count());
                    wb.toasts.push_keyed(&key, level, msg, actions, sticky);
                }
            })
            .test_only(),
        );
        // Scripted tests only: open a host path (`{"path": "/linux/path", "line": n}`). Core: it
        // works whatever feature is off.
        self.commands.register(
            crate::commands::Command::new("workbench.test.open", "Open Host File (test)", |wb, cx, a| {
                if let Some(p) = a.get("path").and_then(Value::as_str).and_then(|p| wb.host_path_arg(p)) {
                    let goto = a.get("line").and_then(Value::as_u64).map(|l| (l as u32, 1));
                    wb.open_host_file(cx, &p, crate::workbench::OpenOptions { goto, ..Default::default() });
                }
            })
            .test_only(),
        );
        crate::features::register_test_entry(self);
        // Scripted tests only: Open Recent's handler given an id directly (`{"id": "<recent id>"}`),
        // to reach `switch_host` with a target that got past every filter.
        self.commands.register(
            crate::commands::Command::new("workbench.test.openRecent", "Open Recent by Id (test)", |wb, cx, a| {
                if let Some(id) = a.get("id").and_then(Value::as_str) {
                    crate::commands::workbench_cmds::open_recent(wb, cx, id);
                }
            })
            .test_only(),
        );
        // Scripted tests only: `{"id", "text", "command"}` puts an item in the status bar.
        self.commands.register(
            crate::commands::Command::new("workbench.test.statusItem", "Status Item (test)", |wb, _, a| {
                let g = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("");
                let mut it = crate::statusbar::StatusItem::new(g("id"), g("text")).left(5);
                if !g("command").is_empty() {
                    it = it.command(g("command"));
                }
                wb.status.set(it);
            })
            .test_only(),
        );
        // Scripted tests only: `{"us": 0}` sets the minimap's frame budget (its pause path).
        self.commands.register(
            crate::commands::Command::new("workbench.test.minimapBudget", "Minimap Budget (test)", |wb, _, a| {
                let us = a.get("us").and_then(Value::as_u64).unwrap_or(6000);
                for g in &mut wb.groups {
                    for tv in g.tabs.iter_mut().filter_map(|t| t.view_mut()) {
                        tv.minimap.budget = Some(Duration::from_micros(us));
                    }
                }
            })
            .test_only(),
        );
        self.register_panel_view(Box::new(crate::output::OutputView::new()));
        // Seam for the terminal engineer: replace this placeholder with the real view.
        self.register_panel_view(Box::new(crate::output::PlaceholderPanel {
            id: "terminal",
            title: "Terminal",
            message: "The integrated terminal is not available in this build yet.",
        }));
        self.register_panel_view(Box::new(crate::terminal::TerminalView::new()));
        crate::features::install(self, crate::features::Feature::LanguageServers);
        // Vault before Agents: a window that turns Agents on live then has the same view order as a start.
        crate::features::install(self, crate::features::Feature::Vault);
        crate::features::install(self, crate::features::Feature::Agents);
        // (the terminal chats' commands; needs Agents)
        crate::features::install(self, crate::features::Feature::TerminalAgents);
        crate::features::install(self, crate::features::Feature::Collaboration);
        // Agents may have been turned off while Ferrum was closed (a settings edit): its routines leave
        // the system scheduler, as they do when the switch is turned off in a window.
        if !self.features.on(crate::features::Feature::Agents) {
            crate::routines::leave_os_scheduler_at_start();
        }
    }

    /// A view in the Secondary Side Bar (Chat).
    pub fn register_aux_view(&mut self, v: Box<dyn SidebarView>) {
        let id = v.id();
        self.record_feature_view(id);
        if let Some(i) = self.aux.index_of(id) {
            self.aux.views[i] = Some(v);
        } else {
            self.aux.ids.push(id);
            self.aux.views.push(Some(v));
        }
    }

    /// A view registered while a feature installs belongs to that feature.
    fn record_feature_view(&mut self, id: &'static str) {
        if let Some(f) = self.installing
            && !self.feature_views.contains(&(f, id))
        {
            self.feature_views.push((f, id));
        }
    }

    pub fn register_sidebar_view(&mut self, v: Box<dyn SidebarView>) {
        let id = v.id();
        self.record_feature_view(id);
        if let Some(i) = self.sidebar.index_of(id) {
            self.sidebar.views[i] = Some(v);
        } else {
            self.sidebar.ids.push(id);
            self.sidebar.views.push(Some(v));
        }
    }

    pub fn register_panel_view(&mut self, v: Box<dyn PanelView>) {
        let id = v.id();
        self.record_feature_view(id);
        if let Some(i) = self.panel.index_of(id) {
            self.panel.views[i] = Some(v);
        } else {
            self.panel.ids.push(id);
            self.panel.views.push(Some(v));
        }
    }

    pub fn add_extension(&mut self, e: Box<dyn EditorExtension>) {
        self.extensions.push(e);
    }

    pub fn show_overlay(&mut self, o: Box<dyn EditorOverlay>) {
        self.overlays.push(o);
    }

    /// Show a modal dialog; if one is already showing, this one waits its turn. A dialog not
    /// raised by the user's own input event is marked `background` (see `modal.rs`).
    pub fn show_modal(&mut self, mut m: Modal) {
        if !self.in_user_input {
            m.background = true;
        }
        if self.modal.is_none() && !self.dialogs.is_open() {
            m.became_front(self.clock.now());
            self.modal = Some(m);
        } else {
            self.modal_queue.push_back(m);
        }
    }

    /// Show the next queued dialog (after a system file dialog closed).
    pub(crate) fn advance_modal_queue(&mut self, cx: &mut Cx) {
        if self.modal.is_none() && !self.dialogs.is_open() {
            self.next_modal(cx);
        }
    }

    /// Make `m` the front dialog (from the queue): its input guard restarts and it counts
    /// as a background dialog (the user did not ask for it with the input that is now
    /// arriving).
    pub(crate) fn set_front_modal(&mut self, mut m: Modal) {
        m.background = true;
        m.became_front(self.clock.now());
        self.modal = Some(m);
    }

    /// A folder other than the one a dialog is about was opened: drop those dialogs
    /// (shown or queued) WITHOUT running their callbacks (an answer must never apply to a
    /// different folder).
    pub(crate) fn drop_folder_modals(&mut self, new_root: &crate::host::HostPath) {
        let stale = |m: &Modal| m.folder.as_ref().is_some_and(|f| f != new_root);
        self.modal_queue.retain(|m| {
            let keep = !stale(m);
            if !keep {
                log::info!("dropping dialog about another folder: {}", m.message);
            }
            keep
        });
        if self.modal.as_ref().is_some_and(stale) {
            if let Some(m) = self.modal.take() {
                log::info!("dropping dialog about another folder: {}", m.message);
            }
            if let Some(next) = self.modal_queue.pop_front() {
                self.set_front_modal(next);
            }
        }
    }

    // ------------------------------------------------------------------ settings

    pub fn apply_settings(&mut self, cx: &mut Cx) {
        // A changed `ferrum.features.*` (a hand edit, the Settings editor) takes effect at once.
        let switches = crate::features::Features::from_user(&self.settings);
        if switches != self.features {
            crate::features::apply(self, cx, switches);
        }
        if let Some(notice) = self.renderer.settings_changed(&self.settings) {
            self.notify(Level::Info, notice);
        }
        let s = &self.settings;
        let defaults = ferrum_workspace::settings::default_settings();
        let user_set = |k: &str| s.value(k) != defaults.get(k).cloned().unwrap_or(Value::Null);
        self.base_editor_font = s.font_size().clamp(6.0, 72.0) as f32;
        self.zoom_level = s.get_f64("window.zoomLevel").clamp(-5.0, 8.0) as f32;
        if user_set("editor.fontFamily") {
            let fam = s.font_family().replace(['\'', '"'], "");
            cx.text().set_font(FontId::MONO, FontSpec::new(fam));
        }
        let tab = s.tab_size().clamp(1, 16);
        self.docs.tab_width = tab;
        let detect = s.get_bool("editor.detectIndentation");
        let spaces = s.insert_spaces();
        for id in self.docs.ids() {
            if let Some(d) = self.docs.get_mut(id) {
                d.buffer.tab_width = tab;
                if !detect {
                    d.buffer.indent = if spaces {
                        ferrum_text::IndentStyle::Spaces(tab)
                    } else {
                        ferrum_text::IndentStyle::Tabs
                    };
                }
            }
        }
        let e = &mut self.editor;
        e.line_numbers = match s.get_string("editor.lineNumbers").as_str() {
            "off" => LineNumbers::Off,
            "relative" => LineNumbers::Relative,
            _ => LineNumbers::On,
        };
        e.rulers = s.get::<Vec<u32>>("editor.rulers").unwrap_or_default();
        e.render_whitespace_selection = matches!(
            s.get_string("editor.renderWhitespace").as_str(),
            "selection" | "all" | "boundary"
        );
        e.block_cursor = s.get_string("editor.cursorStyle") == "block";
        e.blink = s.get_string("editor.cursorBlinking") != "solid";
        e.word_wrap = WordWrap::parse(&s.get_string("editor.wordWrap"));
        e.word_wrap_column = s.get_i64("editor.wordWrapColumn").clamp(1, 10_000) as u32;
        e.wrapping_indent = crate::editor::wrap::WrapIndent::parse(&s.get_string("editor.wrappingIndent"));
        e.folding = s.get_bool("editor.folding");
        e.folding_indentation = s.get_string("editor.foldingStrategy") == "indentation";
        e.folding_controls = match s.get_string("editor.showFoldingControls").as_str() {
            "always" => FoldingControls::Always,
            "never" => FoldingControls::Never,
            _ => FoldingControls::Mouseover,
        };
        e.folding_highlight = s.get_bool("editor.foldingHighlight");
        e.folding_max_regions = s.get_i64("editor.foldingMaximumRegions").clamp(10, 65_000) as usize;
        e.minimap = MinimapSettings {
            enabled: s.get_bool("editor.minimap.enabled"),
            left: s.get_string("editor.minimap.side") == "left",
            render_characters: s.get_bool("editor.minimap.renderCharacters"),
            max_column: s.get_i64("editor.minimap.maxColumn").clamp(1, 10_000) as u32,
            scale: s.get_i64("editor.minimap.scale").clamp(1, 3) as u32,
            slider_always: s.get_string("editor.minimap.showSlider") == "always",
            size: match s.get_string("editor.minimap.size").as_str() {
                "fill" => MinimapSize::Fill,
                "fit" => MinimapSize::Fit,
                _ => MinimapSize::Proportional,
            },
        };
        e.trim_trailing_whitespace = s.get_bool("files.trimTrailingWhitespace");
        e.insert_final_newline = s.get_bool("files.insertFinalNewline");
        e.auto_save = s.auto_save();
        e.auto_save_delay = s.get_i64("files.autoSaveDelay").clamp(50, 600_000) as u64;
        e.confirm_delete = s.get_bool("explorer.confirmDelete");
        if let Some(v) = s.value("editor.smoothScrolling").as_bool() {
            e.smooth_scrolling = v;
        }
        if let Some(v) = s.value("editor.guides.indentation").as_bool() {
            e.indent_guides = v;
        }
        let theme = s.color_theme();
        let excludes = s.files_exclude();
        let trash = s.get_bool("files.enableTrash");
        if !self.theme.is_named(&theme) {
            self.set_theme(&theme, false);
        }
        crate::agent::follow::set_colors(self);
        if let Some(ws) = self.workspace.as_mut() {
            // A remote tree lists again on every change: only send what changed.
            let cfg = (excludes.clone(), trash);
            if ws.tree_cfg.as_ref() != Some(&cfg) {
                ws.tree_cfg = Some(cfg);
                ws.tree.set_exclude_globs(excludes);
                ws.tree.set_use_trash(trash);
            }
        }
        if let Some(err) = self.settings.last_error.clone() {
            self.notify(Level::Error, &format!("Failed to parse settings: {err}"));
        }
        self.recompute_metrics(cx);
        crate::lsp::settings_changed(self);
        if self.agent.installed {
            crate::agent::reload_settings(self);
        }
        let jc = crate::journal::Config::from_settings(&self.settings);
        if jc != self.journal.cfg {
            self.journal.configure(jc, &mut self.docs);
            self.docs.journal_root = self.journal.loader_root();
        }
    }

    pub fn recompute_metrics(&mut self, cx: &mut Cx) {
        self.m = Metrics::from_settings(self.zoom_level, self.base_editor_font, &self.settings, cx);
    }

    /// Switch the color theme. `persist` writes `workbench.colorTheme`.
    pub fn set_theme(&mut self, name: &str, persist: bool) {
        let t = crate::theme::load_theme(name);
        self.theme = UiTheme::new(t);
        crate::agent::follow::set_colors(self);
        if persist
            && let Err(e) = self
                .settings
                .set_user("workbench.colorTheme", Value::String(self.theme.name.clone()))
            {
                self.notify(Level::Error, &format!("Could not save settings: {e:#}"));
            }
    }

    // ------------------------------------------------------------------ notifications

    /// Show a toast (also logged). Usable by every view / extension.
    pub fn notify(&mut self, level: Level, message: &str) {
        match level {
            Level::Error => log::error!("{message}"),
            Level::Warning => log::warn!("{message}"),
            Level::Info => log::info!("{message}"),
        }
        self.toasts.push(level, message);
    }

    /// "<Feature> is turned off." for a start argument that named it: sticky, with [Turn on] (which
    /// only changes the user setting: it never follows the link or starts what was refused) and
    /// [Cancel]. Writes nothing; keeps nothing of the argument.
    pub fn notify_feature_off(&mut self, f: crate::features::Feature) {
        let message = format!("{} is turned off.", f.title());
        log::info!("{message}");
        let turn_on = crate::notify::ToastAction::new("Turn on", "ferrum.features.enable", serde_json::json!({"id": f.id()}));
        self.toasts.push_keyed("ferrum.feature.off", Level::Info, &message, vec![turn_on, crate::notify::ToastAction::new("Cancel", "", Value::Null)], true);
    }

    // ------------------------------------------------------------------ commands

    /// Run a command by id on behalf of the user. Returns false if unknown.
    pub fn run_command(&mut self, cx: &mut Cx, id: &str, args: &Value) -> bool {
        self.run_command_from(cx, id, args, crate::commands::Provenance::User)
    }

    /// Run a command with an explicit provenance. External requests only run ids on
    /// `commands::EXTERNAL_ALLOWLIST` (returns false otherwise, without running anything).
    pub fn run_command_from(&mut self, cx: &mut Cx, id: &str, args: &Value, from: crate::commands::Provenance) -> bool {
        if from == crate::commands::Provenance::External && !crate::commands::externally_allowed(id) {
            log::warn!("refused externally requested command {id}");
            return false;
        }
        if self.collab.guest.is_some()
            && let Some(why) = crate::collab::guest_refusal(id)
        {
            self.notify(Level::Info, why);
            // (Handled: refused with its message.)
            return true;
        }
        if from == crate::commands::Provenance::User && crate::agent_mode::commands::gate(self, cx, id, args) {
            // Agent Mode: refused with a notice, or shown as a page.
            cx.request_redraw();
            return true;
        }
        let Some(c) = self.commands.get(id) else {
            log::warn!("command not found: {id}");
            self.notify(Level::Warning, &format!("command '{id}' not found"));
            return false;
        };
        let (h, palette) = (c.handler.clone(), c.palette);
        h(self, cx, args);
        if palette && from == crate::commands::Provenance::User {
            self.recent_commands.retain(|c| c != id);
            self.recent_commands.insert(0, id.to_string());
            self.recent_commands.truncate(20);
        }
        self.flush_doc_events();
        cx.request_redraw();
        true
    }

    /// `when` context for keybinding evaluation.
    pub fn context(&self) -> ContextKeys {
        let mut k = ContextKeys::new();
        k.set("isLinux", true);
        for f in crate::features::Feature::ALL {
            if self.features.on(f) {
                k.set_static_true(f.context_key());
            }
        }
        k.set(crate::agent_mode::CONTEXT_KEY, self.mode == crate::agent_mode::WindowMode::Agent);
        let in_quick = self.quick.is_some();
        let blocked = in_quick || self.modal.is_some() || self.menu_open.is_some() || self.context_menu.is_some();
        k.set("inQuickOpen", in_quick);
        k.set("modalOpen", self.modal.is_some());
        k.set("menuOpen", self.menu_open.is_some() || self.context_menu.is_some());
        k.set("sideBarVisible", self.sidebar.visible);
        k.set("panelVisible", self.panel.visible);
        k.set("sideBarFocus", !blocked && self.focus == Focus::Sidebar && self.sidebar.visible);
        let panel_focus = !blocked && self.focus == Focus::Panel && self.panel.visible;
        k.set("panelFocus", panel_focus);
        k.set("terminalFocus", panel_focus && self.panel.active_id() == Some("terminal"));
        k.set("multipleEditorGroups", self.groups.len() > 1);
        k.set("notificationToastsVisible", !self.toasts.list.is_empty());
        k.set("workspaceFolderCount", self.workspace.is_some());
        let editor_focus = !blocked && self.focus == Focus::Editor;
        if let Some((doc, view)) = self.active_doc_view() {
            k.set("editorIsOpen", true);
            let find_focused = view.find.visible && view.find.focus != crate::editor::find::FindFocus::None;
            k.set("editorFocus", editor_focus);
            k.set("editorTextFocus", editor_focus && !find_focused);
            k.set("textInputFocus", editor_focus && !find_focused);
            k.set("findWidgetVisible", view.find.visible);
            k.set(
                "findInputFocussed",
                editor_focus && view.find.focus == crate::editor::find::FindFocus::Find,
            );
            k.set(
                "replaceInputFocussed",
                editor_focus && view.find.focus == crate::editor::find::FindFocus::Replace,
            );
            k.set("inputFocus", in_quick || (editor_focus && find_focused));
            k.set("editorHasSelection", view.sels.iter().any(|s| !s.is_empty()));
            k.set("editorHasMultipleSelections", view.sels.len() > 1);
            k.set("editorReadonly", doc.read_only.is_some() || !doc.is_ready());
            k.set("foldingEnabled", self.editor.folding && !doc.is_virtual());
            k.set_str("editorLangId", doc.language.id);
            k.set_str("resourceLangId", doc.language.id);
            if let Some(p) = doc.path() {
                k.set_str(
                    "resourceFilename",
                    &p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                );
                k.set_str(
                    "resourceExtname",
                    &p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default(),
                );
            }
        } else {
            k.set("inputFocus", in_quick);
            // A pane tab (the Settings editor) adds its own keys.
            if let Some(g) = self.groups.get(self.active_group)
                && let Some(crate::tabs::Tab { content: crate::tabs::TabContent::Pane { pane: Some(p), .. }, .. }) = g.active_tab()
            {
                p.context_keys(!blocked && self.focus == Focus::Editor, &mut k);
            }
        }
        for v in self.sidebar.views.iter().flatten() {
            v.global_context_keys(&mut k);
        }
        if !blocked {
            // (Agent Mode: the side bar's place is the navigation; the Explorer's keys never apply)
            let sf = self.focus == Focus::Sidebar && self.mode == crate::agent_mode::WindowMode::Ide;
            if let Some(Some(v)) = self.sidebar.views.get(self.sidebar.active)
                && self.sidebar.visible
            {
                v.context_keys(sf, &mut k);
            }
            let pf = self.focus == Focus::Panel;
            if let Some(Some(v)) = self.panel.views.get(self.panel.active)
                && self.panel.visible
            {
                v.context_keys(pf, &mut k);
            }
            // (Agent Mode: a page in the centre has the keyboard, not the chat behind it.)
            let af = self.focus == Focus::Aux && self.aux.visible && !crate::agent_mode::pages::on_page(self);
            if let Some(Some(v)) = self.aux.views.get(self.aux.active)
                && self.aux.visible
            {
                v.context_keys(af, &mut k);
            }
            crate::agent_mode::pages::context_keys(self, &mut k);
        }
        k.set("auxiliaryBarVisible", self.aux.visible);
        k.set("auxiliaryBarFocus", !blocked && self.focus == Focus::Aux && self.aux.visible);
        crate::agent::context_keys(self, &mut k);
        for o in &self.overlays {
            o.context_keys(&mut k);
        }
        for e in &self.extensions {
            e.context_keys(&mut k);
        }
        k
    }

    // ------------------------------------------------------------------ editor access

    pub fn active_group(&self) -> &EditorGroup {
        &self.groups[self.active_group.min(self.groups.len() - 1)]
    }

    pub fn active_view(&self) -> Option<&EditorView> {
        self.groups.get(self.active_group)?.active_view()
    }

    pub fn active_view_mut(&mut self) -> Option<&mut EditorView> {
        self.groups.get_mut(self.active_group)?.active_view_mut()
    }

    pub fn active_doc_id(&self) -> Option<DocId> {
        self.active_view().map(|v| v.doc)
    }

    pub fn active_doc_view(&self) -> Option<(&Document, &EditorView)> {
        let v = self.active_view()?;
        Some((self.docs.get(v.doc)?, v))
    }

    /// Run `f` with the active view and its document (no edit tracking: movement,
    /// scrolling, selection changes).
    pub fn with_active<R>(&mut self, f: impl FnOnce(&mut EditorView, &mut Document, &Metrics) -> R) -> Option<R> {
        let m = self.m;
        let g = self.groups.get_mut(self.active_group)?;
        let view = g.active_view_mut()?;
        let doc = self.docs.get_mut(view.doc)?;
        if !doc.is_ready() {
            return None;
        }
        Some(f(view, doc, &m))
    }

    /// Run an editing function on the active editor; tracks the resulting edits,
    /// notifies syntax / other views / extensions and reveals the caret.
    pub fn edit_active(&mut self, f: impl FnOnce(&mut Buffer, &mut SelectionSet, &EditConfig)) -> bool {
        let m = self.m;
        let Some(g) = self.groups.get_mut(self.active_group) else { return false };
        let Some(view) = g.active_view_mut() else { return false };
        let Some(doc) = self.docs.get_mut(view.doc) else { return false };
        if !doc.is_ready() {
            return false;
        }
        if let Some(reason) = doc.read_only.clone() {
            self.toasts.push(Level::Info, &format!("Cannot edit in read-only editor: {reason}"));
            return false;
        }
        let v0 = doc.buffer.version();
        let cfg = doc.edit_config.clone();
        doc.buffer.begin_capture();
        f(&mut doc.buffer, &mut view.sels, &cfg);
        let (edits, calls) = doc.buffer.end_capture();
        view.reveal(doc, &m, false);
        if doc.buffer.version() == v0 {
            return false;
        }
        // Every content change of a buffer goes through its one recording path, so the
        // capture is complete (no text diff needed).
        debug_assert_eq!(calls, doc.buffer.version() - v0, "buffer capture incomplete");
        let (doc_id, vid) = (view.doc, view.id);
        self.notify_edit(doc_id, Some(vid), &edits, EditOrigin::User);
        true
    }

    pub fn alloc_view_id(&mut self) -> ViewId {
        let id = self.next_view_id;
        self.next_view_id += 1;
        id
    }

    /// Go to a 1-based line/column in the active editor.
    pub fn goto_line_col(&mut self, line: u32, col: u32) {
        crate::lsp::nav::before_jump(self);
        self.with_active(|view, doc, m| {
            let b = &doc.buffer;
            let row = line.saturating_sub(1).min(b.max_row());
            let ls = b.line_start(row);
            let line_text = b.line(row);
            let mut off = ls;
            for (n, (i, _)) in line_text.char_indices().enumerate() {
                if n + 1 >= col as usize {
                    off = ls + i;
                    break;
                }
                off = ls + i + line_text[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            }
            let off = b.clip_offset(off.min(b.line_end(row)));
            view.sels.set_single(ferrum_text::Selection::cursor(off));
            view.reveal(doc, m, true);
        });
        self.focus = Focus::Editor;
    }

    pub fn set_active_language(&mut self, lang: &'static ferrum_syntax::Language) {
        if let Some(id) = self.active_doc_id() {
            self.docs.set_language(id, lang);
        }
    }

    // ------------------------------------------------------------------ blink / timers

    pub fn reset_blink(&mut self, cx: &mut Cx) {
        self.blink.on = true;
        if self.headless && !self.blink.headless_test {
            return; // deterministic screenshots: the caret never blinks offscreen
        }
        self.blink.last_activity = Instant::now();
        if self.editor.blink && self.window_focused && self.focus == Focus::Editor && self.active_view().is_some() {
            self.timers.request(cx, BLINK_INTERVAL, TIMER_BLINK);
        }
    }

    pub fn on_timer(&mut self, id: u64, cx: &mut Cx) {
        self.timers.fired(id);
        match id {
            TIMER_BLINK => {
                let idle = self.blink.last_activity.elapsed() > self.blink.idle_stop;
                if !self.window_focused || self.focus != Focus::Editor || idle || !self.editor.blink {
                    if !self.blink.on {
                        self.blink.on = true;
                        cx.request_redraw();
                    }
                    return;
                }
                self.blink.on = !self.blink.on;
                self.timers.request(cx, BLINK_INTERVAL, TIMER_BLINK);
                cx.request_redraw();
            }
            TIMER_SCROLL => {
                let now = Instant::now();
                let mut again = false;
                for g in &mut self.groups {
                    for tv in g.tabs.iter_mut().filter_map(|t| t.view_mut()) {
                        if tv.scroll.is_animating() {
                            again |= tv.scroll.tick(now);
                        }
                    }
                }
                if again {
                    self.timers.request(cx, ferrum_gfx::ui::SmoothScroll::FRAME, TIMER_SCROLL);
                }
                cx.request_redraw();
            }
            TIMER_AUTOSAVE => self.autosave(cx),
            TIMER_AUTOSCROLL => self.autoscroll_tick(cx),
            TIMER_TOAST => {
                if let Some(next) = self.toasts.expire(Instant::now()) {
                    self.timers.request(cx, next + Duration::from_millis(20), TIMER_TOAST);
                }
                cx.request_redraw();
            }
            TIMER_SESSION => self.save_session(),
            TIMER_JOURNAL => {
                self.journal.timer_armed = false;
                self.journal.flush(&mut self.docs, false);
            }
            TIMER_QUIT_WAIT => self.quit_wait_expired(cx),
            TIMER_TOOLTIP => self.tooltip_fired(cx),
            TIMER_VAULT_IDLE_LOCK => crate::vault::idle_lock_fired(self, cx),
            crate::collab::presence::TIMER_FLAG => crate::collab::presence::flag_timer(self, cx),
            crate::agent::subagents::TIMER_PULSE => crate::agent::subagents::pulse_fired(self, cx),
            crate::agent::subagents::TIMER_SUBAGENT => crate::agent::subagents::timer_fired(cx),
            TIMER_LANE_STATUS => {
                self.lane_status(cx, true);
                cx.request_redraw();
            }
            // Extension / view timers: give everyone a chance to poll.
            _ => self.on_wake(cx),
        }
    }

    /// Start (or continue) smooth-scroll animation timers.
    pub fn kick_scroll_animation(&mut self, cx: &mut Cx) {
        let animating = self
            .groups
            .iter()
            .any(|g| g.tabs.iter().filter_map(|t| t.view()).any(|v| v.scroll.is_animating()));
        if animating {
            self.timers.request(cx, ferrum_gfx::ui::SmoothScroll::FRAME, TIMER_SCROLL);
        }
    }

    // ------------------------------------------------------------------ wake

    /// Drain every background channel (called on `Event::Wake`, and by the scripted
    /// runner while waiting).
    pub fn on_wake(&mut self, cx: &mut Cx) {
        self.wakes += 1;
        // A termination signal (or one that waited for a write to land): the quit of
        // `quit_on_signal`; nothing else of this wake matters then.
        if ferrum_platform::signals::take() || self.signal_quit {
            self.quit_on_signal(cx);
            if self.quit_requested {
                return;
            }
        }
        // A wake repaints only when something VISIBLE changed: each source below reports
        // that itself, and a cheap signature of the chrome (toasts, modals, overlays,
        // status text, tabs) catches the rest. Background noise (log lines nobody is
        // looking at, progress with unchanged text, identical git state, parses of hidden
        // documents) costs no frame.
        let mut pt = crate::agent_mode::PhaseTimer::new();
        let sig_before = self.visible_signature();
        let mut redraw = false;
        // Fold ranges computed on the folding worker.
        redraw |= self.poll_folding();
        // The remote connection manager (bootstrap, connect, disconnect, replies, remote
        // watcher events) and the remote commands' background answers.
        redraw |= crate::host::on_wake(self, cx);
        redraw |= crate::host::ui::on_wake(self);
        redraw |= crate::components::on_wake(self, cx);
        redraw |= crate::collab::on_wake(self, cx);
        // File watcher -> tree, finder, git, settings, keybindings, open documents.
        // Their visible effects arrive through the pollers below (tree reloads, git
        // state, document reloads), not through the raw events.
        if let Some(w) = &self.watcher {
            let events = w.poll();
            if !events.is_empty() {
                if self.mode == crate::agent_mode::WindowMode::Ide {
                    crate::lsp::fs_events(self, &events);
                }
                // Agent turns: note which changes may be the agent's (before the reloads).
                crate::agent::attribution::fs_events(self, &events);
                crate::agent::customize::fs_events(self, &events);
                crate::agent::guard::fs_events(self, &events);
                if let Some(ws) = self.workspace.as_mut() {
                    ws.tree.apply_local_events(&events);
                    ws.finder.apply_local_events(&events);
                    ws.git.handle_local_events(&events);
                }
                let kb = keybindings_path();
                if events.iter().any(|e| e.path == kb) {
                    self.keymap = Keymap::load(&kb);
                    if let Some(e) = self.keymap.load_error.clone() {
                        self.notify(Level::Error, &format!("keybindings.json: {e}"));
                    }
                    redraw = true;
                }
                if self.settings.handle_fs_events(&events) {
                    self.apply_settings(cx);
                    redraw = true;
                }
                redraw |= self.doc_fs_events(&events);
            }
        }
        pt.mark("wake:watcher");
        if let Some(ws) = self.workspace.as_mut() {
            if ws.tree.poll() {
                redraw = true;
            }
            if !ws.pending_expand.is_empty() {
                let pend = std::mem::take(&mut ws.pending_expand);
                for p in pend {
                    if ws.tree.entry_id(&p).is_some() {
                        ws.tree.expand(&p);
                    } else if !ws.tree.has_pending_ops() && !ws.tree.visible_rows().iter().any(|r| r.loading) {
                        // Listed and gone: drop it.
                    } else {
                        ws.pending_expand.push(p);
                    }
                }
            }
            for o in ws.tree.take_outcomes() {
                redraw = true;
                if let Err(e) = &o.result {
                    let msg = format!("{:?} failed for {}: {e}", o.op, crate::pathfmt::escape(&o.path.display()));
                    self.toasts.push(Level::Error, &msg);
                    log::error!("{msg}");
                    if matches!(o.op, ferrum_workspace::tree::FileOp::Rename | ferrum_workspace::tree::FileOp::Move | ferrum_workspace::tree::FileOp::Delete) {
                        // Nothing was renamed: the documents' lanes go on, bound as before.
                        let p = o.path.clone();
                        self.move_failed(&p);
                    }
                } else {
                    use ferrum_workspace::tree::FileOp;
                    if !o.skipped.is_empty() {
                        let names = crate::pathfmt::host_path_list(&o.skipped, 5);
                        let msg = format!(
                            "{} special file(s) (FIFO, socket or device) were not copied: {names}",
                            o.skipped.len()
                        );
                        self.toasts.push(Level::Warning, &msg);
                        log::warn!("{msg}");
                    }
                    match o.op {
                        FileOp::CreateFile if self.pending_open_after_create.as_ref() == Some(&o.path) => {
                            self.pending_open_after_create = None;
                            let p = o.path.clone();
                            self.open_host_file(cx, &p, OpenOptions::default());
                        }
                        FileOp::Rename | FileOp::Move => {
                            if let Some(to) = o.dest.as_ref() {
                                let from = o.path.clone();
                                self.host_files_moved(&from, to);
                            }
                        }
                        FileOp::Delete => {
                            let p = o.path.clone();
                            self.host_files_deleted(&p);
                        }
                        _ => {}
                    }
                }
            }
        }
        if let Some(ws) = self.workspace.as_mut() {
            // `poll` drops states identical to the previous one, so a change is a change.
            if ws.git.poll() {
                if let Some(s) = ws.git.state() {
                    let branch = s.branch.name.clone().or_else(|| s.branch.oid.as_ref().map(|o| o.chars().take(8).collect()));
                    if branch != ws.branch {
                        ws.branch = branch;
                    }
                }
                redraw = true;
            }
        }
        // File operations of the script executor that finished.
        redraw |= self.drain_script_ops();
        // Documents: loads, saves, external changes.
        pt.mark("wake:misc1");
        for ev in self.docs.poll() {
            redraw = true;
            self.handle_doc_event(ev, cx);
        }
        pt.mark("wake:docs");
        // The documents' operation lanes: whatever reached the head is prepared / started
        // (a save's participants, a rename whose lanes are ready). Event-driven: nothing
        // here runs unless a lane exists.
        if self.docs.any_lane() || !self.moves.is_empty() {
            self.pump_lanes(cx);
        }
        self.lane_status(cx, false);
        // Read-only views of remote files (until documents load through the server).
        redraw |= crate::host::preview::on_wake(self, cx);
        // Syntax parses: only a finished parse of a document on screen changes pixels.
        redraw |= self.syntax_changed_visible();
        // Leftover crash-recovery journals found at startup.
        redraw |= crate::journal::ui::on_wake(self, cx);
        // System file dialog answers; the simple dialog's background listings.
        redraw |= crate::dialogs::on_wake(self, cx);
        redraw |= crate::dialogs::simple::poll(self);
        // Quick open streaming results.
        if let Some(q) = &self.quick
            && matches!(q.mode, crate::quick_input::QuickMode::Files)
            && let Some(ws) = &self.workspace
            && ws.finder.results_version() != q.finder_version
        {
            crate::quick_input::refresh(self);
            redraw = true;
        }
        // The find widget's background search of a huge document: its matches stream in.
        let m = self.m;
        for g in &mut self.groups {
            if let Some(v) = g.active_view_mut()
                && v.find.poll()
            {
                // the first match after the caret, like typing in a small document's widget
                if v.find.current.is_none() {
                    let p = v.sels.primary();
                    if p.is_empty()
                        && let Some(i) = v.find.next_index(p.start(), true).filter(|&i| v.find.matches[i].start >= p.start())
                    {
                        let mr = v.find.matches[i].clone();
                        v.sels.set_single(ferrum_text::Selection::new(mr.start, mr.end));
                        v.find.current = Some(i);
                        if let Some(doc) = self.docs.get(v.doc) {
                            v.reveal(doc, &m, true);
                        }
                    } else {
                        v.find.sync_current(&v.sels);
                    }
                }
                redraw = true;
            }
        }
        pt.mark("wake:misc2");
        // Views and extensions.
        for i in 0..self.sidebar.views.len() {
            if let Some(r) = views::with_sidebar(self, i, |v, wb| v.on_wake(wb, cx)) {
                redraw |= r;
            }
        }
        for i in 0..self.panel.views.len() {
            if let Some(r) = views::with_panel(self, i, |v, wb| v.on_wake(wb, cx)) {
                redraw |= r;
            }
        }
        pt.mark("wake:views");
        // AI agents (reports itself whether anything visible changed).
        redraw |= crate::agent::on_wake(self, cx);
        redraw |= crate::vault::on_wake_all(self, cx);
        redraw |= crate::agent::after_vault(self, cx);
        #[cfg(debug_assertions)]
        crate::agent::count_left_events(self);
        redraw |= crate::agent_mode::on_wake(self, cx);
        pt.mark("wake:agent");
        for i in 0..self.aux.views.len() {
            let v = views::with_aux(self, i, |v, wb| v.on_wake(wb, cx));
            redraw |= v.unwrap_or(false);
        }
        let mut exts = std::mem::take(&mut self.extensions);
        for e in exts.iter_mut() {
            redraw |= e.on_wake(self, cx);
        }
        exts.append(&mut self.extensions);
        self.extensions = exts;
        pt.mark("wake:exts");
        self.flush_doc_events();
        pt.mark("wake:docEvents");
        // Edits applied during this wake (format, rename, search replace, reload) get the
        // same bookkeeping an input event would trigger (autosave / LSP flags), without
        // being mistaken for typing.
        self.after_wake(cx);
        pt.mark("wake:after");
        if redraw || self.visible_signature() != sig_before {
            cx.request_redraw();
        }
        pt.mark("wake:sig");
    }

    /// Cheap fingerprint of chrome that background work can change without telling anyone
    /// (toasts, dialogs, overlays, status items, tab set).
    fn visible_signature(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.toasts.version().hash(&mut h);
        self.modal.is_some().hash(&mut h);
        self.modal_queue.len().hash(&mut h);
        self.overlays.len().hash(&mut h);
        self.quick.is_some().hash(&mut h);
        self.dialogs.is_open().hash(&mut h);
        self.host.offline().hash(&mut h);
        self.host.generation().hash(&mut h);
        self.aux.visible.hash(&mut h);
        // the title bar's Chat badge
        crate::agent::attention_count(self).hash(&mut h);
        for i in self.status.items() {
            i.id.hash(&mut h);
            i.text.hash(&mut h);
        }
        for g in &self.groups {
            g.tabs.len().hash(&mut h);
            g.active.hash(&mut h);
            for t in &g.tabs {
                t.doc().hash(&mut h);
                t.pane_kind().hash(&mut h);
                t.preview.hash(&mut h);
            }
        }
        self.workspace.as_ref().and_then(|w| w.branch.as_deref()).hash(&mut h);
        h.finish()
    }

    /// True when a document shown in some group finished a parse since we last looked
    /// (parses of hidden documents only update the remembered generation).
    fn syntax_changed_visible(&mut self) -> bool {
        let visible: Vec<DocId> = self.groups.iter().filter_map(|g| g.active_view().map(|v| v.doc)).collect();
        let mut changed = false;
        let mut seen = std::mem::take(&mut self.syntax_seen);
        seen.retain(|id, _| self.docs.get(*id).is_some());
        for d in self.docs.iter() {
            let Some(s) = d.syntax.as_ref() else { continue };
            let g = s.generation();
            if seen.insert(d.id, g) != Some(g) && visible.contains(&d.id) {
                changed = true;
            }
        }
        self.syntax_seen = seen;
        changed
    }

    /// Start the file watcher if there is none (at start; again when a folder is opened and
    /// when the window regains focus while watching is unavailable). On
    /// failure the user is told once (VS Code: "Unable to watch for file changes"), and open
    /// documents are checked against their files whenever the window regains focus.
    pub(crate) fn try_start_watcher(&mut self) {
        if self.watcher.is_some() || self.start.model.is_some() {
            return;
        }
        // Scripted tests simulate a system without watches (inotify instances exhausted).
        let simulated = self.start.test_mode && std::env::var_os("FERRUM_TEST_NO_WATCHER").is_some();
        let r = if simulated { Err(anyhow::anyhow!("simulated: too many open files")) } else { Watcher::new(self.waker.clone()) };
        match r {
            Ok(w) => {
                self.settings.watch(&w);
                w.watch_file(&keybindings_path());
                for p in self.docs.paths() {
                    w.watch_file(&p);
                }
                if let Some(ws) = self.workspace.as_mut() {
                    ws.tree.set_local_watcher(&w);
                }
                if self.watch_unavailable_told {
                    log::info!("file watcher started");
                    self.toasts.dismiss_key(WATCH_UNAVAILABLE_KEY);
                }
                self.watcher = Some(w);
            }
            Err(e) => {
                log::warn!("file watcher unavailable: {e:#}");
                self.watching_unavailable();
            }
        }
    }

    /// Watching for file changes does not work (no watcher, or the system refused a watch):
    /// told once per session, with Learn More.
    pub(crate) fn watching_unavailable(&mut self) {
        if std::mem::replace(&mut self.watch_unavailable_told, true) {
            return;
        }
        self.toasts.push_keyed(
            WATCH_UNAVAILABLE_KEY,
            Level::Warning,
            "Unable to watch for file changes. Ferrum checks open files for changes made by other programs when its window regains focus.",
            vec![crate::notify::ToastAction::new("Learn More", "workbench.action.files.fileWatchingHelp", Value::Null)],
            true,
        );
    }

    /// The window regained focus while some open files are not watched (no watcher, or a
    /// watch the system refused): each is compared with the file on disk (one stat), and a
    /// changed or missing one is read again — what a watcher event would have done.
    pub(crate) fn recheck_unwatched_docs(&mut self) {
        if self.start.model.is_some() {
            return;
        }
        if self.watcher.is_none() {
            self.try_start_watcher();
        }
        let w = self.watcher.clone();
        let unwatched: Vec<PathBuf> = self.docs.paths().into_iter().filter(|p| w.as_ref().is_none_or(|w| !w.is_watched(p))).collect();
        if unwatched.is_empty() {
            return;
        }
        if w.is_some() && unwatched.iter().any(|p| p.parent().is_some_and(|d| self.docs.fs().metadata(d).is_ok())) {
            self.watching_unavailable();
        }
        for p in unwatched {
            self.docs.recheck_file(&p);
        }
    }

    /// File-watcher events about the files of open documents: a file that is gone marks its
    /// document deleted (the buffer stays); anything else is an external change — a Reload
    /// on the document's lane. Returns whether something visible changed.
    pub fn doc_fs_events(&mut self, events: &[ferrum_workspace::FsEvent]) -> bool {
        let mut redraw = false;
        let open: Vec<PathBuf> = self.docs.paths();
        for e in events {
            if open.contains(&e.path) {
                if e.kind == ferrum_workspace::FsEventKind::Removed && self.docs.fs().symlink_metadata(&e.path).is_err() {
                    // Deleted outside the explorer (git, shell): keep the buffer.
                    self.files_deleted(&e.path);
                    redraw = true;
                } else {
                    self.docs.check_external(&e.path);
                }
            }
        }
        redraw
    }

    pub(crate) fn handle_doc_event(&mut self, ev: StoreEvent, cx: &mut Cx) {
        let about = ev.doc();
        self.handle_doc_event_inner(ev, cx);
        // The "changed on disk" notification lives exactly as long as that state.
        if !self.toasts.is_empty() && !self.docs.get(about).is_some_and(|d| d.conflict) {
            self.toasts.dismiss_key(&format!("disk.changed.{about}"));
        }
        // ... and the "could not re-read" one as long as the re-read is owed.
        if !self.toasts.is_empty() && self.docs.reread_failure(about).is_none() {
            self.toasts.dismiss_key(&format!("disk.reread.{about}"));
        }
    }

    fn handle_doc_event_inner(&mut self, ev: StoreEvent, cx: &mut Cx) {
        match ev {
            StoreEvent::Loaded(id) => {
                self.apply_pending_view_state(id);
                if !self.settings.get_bool("editor.detectIndentation") {
                    let tab = self.docs.tab_width;
                    let spaces = self.settings.insert_spaces();
                    if let Some(d) = self.docs.get_mut(id) {
                        d.buffer.indent = if spaces {
                            ferrum_text::IndentStyle::Spaces(tab)
                        } else {
                            ferrum_text::IndentStyle::Tabs
                        };
                    }
                }
                self.journal.loaded(&mut self.docs, id);
                if self.docs.get(id).is_some() {
                    self.publish(DocEvent::Opened(id));
                    // A document with a tab whose grammar group is not installed asks once
                    // (`dont_show` key `components.grammars.<group>`).
                    crate::components::grammar_prompt::document_shown(self, id);
                }
            }
            StoreEvent::Recovered { doc, info } => crate::journal::ui::recovered(self, cx, doc, *info),
            StoreEvent::CollabEdited { doc, edits } => self.notify_edit(doc, None, &edits, EditOrigin::Remote),
            StoreEvent::CollabReloaded { doc, old, lost, undo_reset } => crate::collab::guest::reloaded(self, doc, old, lost, undo_reset),
            StoreEvent::CollabMessage { text, .. } => self.notify(crate::notify::Level::Error, &text),
            StoreEvent::CollabProgress { doc, percent } => crate::collab::guest::progress(self, doc, percent),
            StoreEvent::CollabPresence { participant, presence, .. } => crate::collab::presence::received(self, cx, participant, presence),
            StoreEvent::LoadFailed(id, e) => {
                let title = self.docs.get(id).map(|d| d.title()).unwrap_or_default();
                log::warn!("{title}: {e}");
            }
            StoreEvent::Saved { doc: id, recorded } => {
                if self.docs.get(id).is_some() {
                    self.publish(DocEvent::Saved(id));
                }
                // Clean now: the journal is closed and deleted (the save was recorded in it
                // before the rename, so a crash at any point recovers the right state) — on
                // the proof of THIS save's own saved record.
                self.journal.disk_synced(&mut self.docs, id, recorded);
                self.after_saved(cx, id);
            }
            StoreEvent::PrepareSave { doc, token, req } => self.prepare_save(cx, doc, token, *req),
            StoreEvent::MoveReady { doc, ticket } => self.move_ready(doc, ticket),
            StoreEvent::RevertSkipped(id) => self.forget_revert_press(id),
            StoreEvent::SaveFailed(id, e) => self.on_save_failed(cx, id, e),
            StoreEvent::LoadedLossy(id) => {
                let title = self.docs.get(id).map(|d| d.title()).unwrap_or_default();
                self.notify(
                    Level::Warning,
                    &format!("'{title}' is not valid UTF-8; undecodable bytes were replaced (saving will ask first)."),
                );
            }
            StoreEvent::ConflictCleared(_) => {}
            StoreEvent::Reloaded { doc, new, ident, revert, at, stamp } => {
                log::info!("reloaded {} after external change", self.docs.get(doc).map(|d| d.title()).unwrap_or_default());
                // Applied only while the document still has the version the read is for
                // (checked again here: an earlier event of this poll may have edited it).
                if !self.docs.get(doc).is_some_and(|d| d.buffer.version() == at) {
                    if revert {
                        self.revert_stale(doc);
                    } else if let Some(p) = self.docs.get(doc).and_then(|d| d.host_path()) {
                        self.docs.check_external_host(&p);
                    }
                    return;
                }
                // A change that may be an agent's is judged once the agent's messages sent
                // before the write are in (the watermark, `agent::attribution`): until then
                // the reload waits (bounded) and is handled again from here when released.
                if !revert {
                    crate::agent::attribution::remote_reload(self, doc);
                    if crate::agent::attribution::must_hold(self, doc) {
                        crate::agent::attribution::hold(self, StoreEvent::Reloaded { doc, new, ident, revert, at, stamp });
                        return;
                    }
                }
                if let Some(d) = self.docs.get_mut(doc) {
                    d.disk_ident = ident;
                }
                let why = if revert { crate::journal::ReloadWhy::Revert { at } } else { crate::journal::ReloadWhy::External };
                // A file an agent wrote itself during its turn: the reload is the agent's
                // edit (its author and turn group), through the same edit path.
                match crate::agent::reload_context(self, doc, &new) {
                    Some(token) => {
                        let ctx = token.ctx;
                        self.with_edit_context(ctx, |wb| wb.apply_disk_text(doc, &new, why, stamp));
                        crate::agent::attribution::after_reload(self, doc, token);
                    }
                    None => self.apply_disk_text(doc, &new, why, stamp),
                }
            }
            StoreEvent::RevertFailed(id, why) => {
                self.forget_revert_press(id);
                self.revert_failed(id, &why);
            }
            StoreEvent::RereadFailed(id, why) => {
                // The file changed on disk and could not be read several times in a row: the
                // editor may show old text. Told once (it ends when a read lands); Retry reads
                // again now (the window regaining focus or a save also retries).
                let title = self.docs.get(id).map(|d| crate::pathfmt::escape(&d.title())).unwrap_or_default();
                let msg = format!("'{title}' changed on disk but could not be read again ({why}). The editor may not show the file's current contents.");
                log::warn!("{msg}");
                self.toasts.push_keyed(
                    &format!("disk.reread.{id}"),
                    Level::Warning,
                    &msg,
                    vec![crate::notify::ToastAction::new("Retry", "workbench.files.action.rereadFromDisk", serde_json::json!({"doc": id}))],
                    true,
                );
                cx.request_redraw();
            }
            // (The tab's "could not re-read" mark came or went.)
            StoreEvent::RereadMark(_) => cx.request_redraw(),
            StoreEvent::RevertStale(id) => self.revert_stale(id),
            StoreEvent::SavedElsewhere { doc, saved_to } => self.saved_elsewhere(cx, doc, saved_to),
            StoreEvent::Duplicate { doc, existing } => {
                // The same file under another spelling (symlink): show the open document.
                let groups: Vec<usize> = (0..self.groups.len()).filter(|&g| self.groups[g].index_of_doc(doc).is_some()).collect();
                self.close_doc_views(doc);
                for g in groups {
                    self.open_doc(cx, existing, OpenOptions { group: Some(g.min(self.groups.len() - 1)), ..Default::default() });
                }
            }
            StoreEvent::Rebound { doc, old } => {
                self.journal.rebound(&mut self.docs, doc);
                if let Some(new) = self.docs.get(doc).and_then(|d| d.host_path()) {
                    self.publish(DocEvent::Renamed { doc, old: crate::host::HostPath::Remote(old), new });
                }
            }
            // (Also a local file found gone by the store: after a rename, a save, a re-read.)
            StoreEvent::RemoteDeleted(id) => {
                self.journal.base_at_risk(&mut self.docs, id);
                if let Some(p) = self.docs.get(id).and_then(|d| d.host_path()) {
                    self.publish(DocEvent::Deleted { doc: id, path: p });
                }
            }
            StoreEvent::ExternalConflict(id) => {
                // The file the journal applies to changed under unsaved changes.
                self.journal.base_at_risk(&mut self.docs, id);
                crate::agent::attribution::external_conflict(self, id);
                // NOT a dialog — it appeared without a user action and swallowed
                // what the user was typing. Like VS Code: the editor keeps the user's edits,
                // a notification says the file changed (Compare / Reload), auto-save leaves
                // the file alone, and the blocking question (Overwrite / Compare / Cancel)
                // comes only when the user saves. "Reload" is Revert File: a destructive
                // intent for the buffer as it is at that press, on the document's lane.
                let title = self.docs.get(id).map(|d| d.title()).unwrap_or_default();
                let msg = changed_on_disk_message(&title);
                log::info!("{msg}");
                self.toasts.push_keyed(
                    &format!("disk.changed.{id}"),
                    Level::Warning,
                    &msg,
                    vec![
                        crate::notify::ToastAction::new("Compare", "workbench.files.action.compareWithSaved", serde_json::json!({"doc": id})),
                        crate::notify::ToastAction::new("Reload", "workbench.action.files.revert", serde_json::json!({"doc": id})),
                    ],
                    true,
                );
                cx.request_redraw();
            }
        }
    }

    /// Replace a document's text with what is on disk (through the edit path) and mark it
    /// clean — only once its text IS the disk text (external change of a clean buffer,
    /// "Reload" in a conflict, "Revert File": `why`). If the replacement fails the document
    /// keeps its text and stays dirty; a revert says so.
    pub(crate) fn apply_disk_text(&mut self, doc: DocId, new: &Buffer, why: crate::journal::ReloadWhy, stamp: Option<crate::docs::DiskStamp>) {
        let disk_text = crate::docs::TextIdent::of(new.rope());
        if let Err(e) = self.replace_text(doc, new.rope(), EditOrigin::Reload) {
            log::warn!("reload failed: {e}");
            if why != crate::journal::ReloadWhy::External {
                self.revert_failed(doc, &e.to_string());
            }
            return;
        }
        if let Some(d) = self.docs.get_mut(doc) {
            d.buffer.set_line_ending(new.line_ending());
            // An external change may add / drop a BOM or switch to UTF-16: the buffer must write
            // what is now on disk back the same way.
            d.buffer.set_encoding(new.encoding());
            d.conflict = false;
            d.disk_now = None;
            d.deleted_on_disk = false;
            // The reload landed: this is the file's text now — and the buffer was loaded
            // from the file with this stamp: what the document believes is on disk.
            d.disk_text = Some(disk_text);
            if stamp.is_some() {
                d.disk = stamp;
            }
        }
        let _ = self.docs.resolve_conflict(doc, false);
        if !self.docs.mark_clean(doc) {
            // (The edit path changed the text on the way: never "clean" then.)
            log::warn!("reload: the document's text is not the file's text; it stays unsaved");
            if why != crate::journal::ReloadWhy::External {
                self.revert_failed(doc, "the text could not be replaced exactly");
            }
            return;
        }
        self.journal.reloaded(&mut self.docs, doc, why);
    }

    /// A revert ended without replacing anything: its press is forgotten — unless a later
    /// Revert is waiting on the lane (the registered press belongs to that one).
    fn forget_revert_press(&mut self, doc: DocId) {
        // (Not while a newer Revert waits or is already being read — found by the model
        // test: the older press's skipped revert took the newer press with it; the newer
        // revert then landed without its proof and its recovery data stayed.)
        if !self.docs.lane(doc).is_some_and(|l| l.revert_queued() || l.head.as_ref().is_some_and(|h| matches!(h.req, crate::docs::lane::Req::Revert { .. }))) {
            self.journal.expire_revert(doc);
        }
    }

    /// "Revert File" (or "Reload") did not happen: the document keeps its unsaved changes and
    /// stays dirty; the user is told.
    pub(crate) fn revert_failed(&mut self, doc: DocId, why: &str) {
        let t = self.docs.get(doc).map(|d| d.title()).unwrap_or_default();
        self.notify(Level::Warning, &format!("'{t}' could not be reverted: {why}. Your unsaved changes are kept."));
    }

    /// "Revert File" was not applied because the document was edited while the file was
    /// being read: nothing replaced, nothing marked clean, its recovery data stays. Told
    /// once (VS Code style), with "Revert Again".
    pub(crate) fn revert_stale(&mut self, doc: DocId) {
        self.forget_revert_press(doc);
        let t = self.docs.get(doc).map(|d| d.title()).unwrap_or_default();
        let msg = revert_stale_message(&t);
        log::info!("{msg}");
        self.toasts.push_keyed(
            &format!("revert.stale.{doc}"),
            Level::Warning,
            &msg,
            vec![crate::notify::ToastAction::new("Revert Again", "workbench.action.files.revert", serde_json::json!({"doc": doc}))],
            true,
        );
    }

    // ------------------------------------------------------------------ status bar

    /// Refresh the built-in status bar items (cheap; called before each paint).
    pub fn update_builtin_status(&mut self) {
        // Stale data must not look live: no branch while the host is unreachable.
        let branch = if self.host.offline().is_some() { None } else { self.workspace.as_ref().and_then(|w| w.branch.clone()) };
        match branch {
            Some(b) => self.status.set(
                StatusItem::new("status.scm.branch", b)
                    .left(100)
                    .icon(crate::icons::Icon::Branch)
                    // A 6 px Moss dot instead of the branch icon.
                    .dot(self.theme.state_success)
                    .tooltip("Git branch"),
            ),
            None => self.status.remove("status.scm.branch"),
        }
        if !self.chord.is_empty() {
            let s = format!(
                "({}) was pressed. Waiting for second key of chord...",
                crate::keymap::format_label(&self.chord)
            );
            self.status.set(StatusItem::new("status.chord", s).left(50));
        } else {
            self.status.remove("status.chord");
        }
        let info = self.active_doc_view().map(|(doc, view)| {
            let b = &doc.buffer;
            let head = view.sels.primary().head;
            let row = b.row_of(head);
            let col = b.display_col_of(head) + 1;
            let sel = view.selected_chars(doc);
            let pos = if view.sels.len() > 1 && sel == 0 {
                format!("{} selections", view.sels.len())
            } else if view.sels.len() > 1 {
                format!("{} selections ({} characters selected)", view.sels.len(), sel)
            } else if sel > 0 {
                format!("Ln {}, Col {} ({} selected)", row + 1, col, sel)
            } else {
                format!("Ln {}, Col {}", row + 1, col)
            };
            let indent = match b.indent {
                ferrum_text::IndentStyle::Tabs => format!("Tab Size: {}", b.tab_width),
                ferrum_text::IndentStyle::Spaces(n) => format!("Spaces {n}"),
            };
            let enc = match b.encoding() {
                ferrum_text::Encoding::Utf8 => "UTF-8",
                ferrum_text::Encoding::Utf8Bom => "UTF-8 with BOM",
                ferrum_text::Encoding::Utf16Le => "UTF-16 LE",
                ferrum_text::Encoding::Utf16Be => "UTF-16 BE",
            };
            let eol = match b.line_ending() {
                ferrum_text::LineEnding::Lf => "LF",
                ferrum_text::LineEnding::Crlf => "CRLF",
            };
            let ro = doc.read_only.is_some() && doc.is_ready();
            let unsaved = doc.autosave_skipped.clone().filter(|_| doc.is_dirty());
            (pos, indent, enc, eol, doc.language.name, ro, unsaved)
        });
        match info {
            Some((pos, indent, enc, eol, lang, ro, unsaved)) => {
                match unsaved {
                    Some(why) => self.status.set(
                        StatusItem::new("status.editor.autosaveSkipped", "Not auto-saved")
                            .right(115)
                            .icon(crate::icons::Icon::Warning)
                            .command("workbench.action.files.save")
                            .tooltip(&format!("Auto Save did not save this file: {why}. Save it explicitly.")),
                    ),
                    None => self.status.remove("status.editor.autosaveSkipped"),
                }
                let goto = self.tip_with_key("Go to Line/Column", "workbench.action.gotoLine");
                self.status.set(StatusItem::new("status.editor.selection", pos).right(100).command("workbench.action.gotoLine").tooltip(&goto));
                self.status.set(StatusItem::new("status.editor.indentation", indent).right(90).command("editor.action.changeIndentation").tooltip("Select Indentation"));
                self.status.set(StatusItem::new("status.editor.encoding", enc).right(80).command("workbench.action.editor.changeEncoding").tooltip("Select Encoding"));
                self.status.set(StatusItem::new("status.editor.eol", eol).right(70).command("ferrum.toggleEOL").tooltip("Select End of Line Sequence"));
                self.status.set(StatusItem::new("status.editor.mode", lang).right(60).command("workbench.action.editor.changeLanguageMode").tooltip("Select Language Mode"));
                if ro {
                    self.status.set(StatusItem::new("status.editor.readonly", "Read-only").right(110).tooltip("This file is read-only"));
                } else {
                    self.status.remove("status.editor.readonly");
                }
            }
            None => {
                for id in [
                    "status.editor.selection",
                    "status.editor.indentation",
                    "status.editor.encoding",
                    "status.editor.eol",
                    "status.editor.mode",
                    "status.editor.readonly",
                    "status.editor.autosaveSkipped",
                ] {
                    self.status.remove(id);
                }
            }
        }
        // (VS Code's bell: the count of notifications not in view)
        let hidden = self.toasts.hidden_count();
        let tip = match hidden {
            0 if self.toasts.list.is_empty() => "No Notifications".to_string(),
            0 => "Clear All Notifications".to_string(),
            n => format!("{n} More Notification{} (Clear All Notifications)", if n == 1 { "" } else { "s" }),
        };
        self.status.set(
            StatusItem::new("status.notifications", if hidden > 0 { hidden.to_string() } else { String::new() })
                .right(-1000)
                .icon(crate::icons::Icon::Bell)
                .command("notifications.clearAll")
                .tooltip(&tip),
        );
        crate::scm::decorate_status(self);
        crate::trust::decorate_status(self);
        crate::host::ui::decorate_status(self);
        crate::vault::decorate_status(self);
    }

    pub fn request_redraw_soon(&self, cx: &mut Cx) {
        cx.request_redraw();
    }
}

/// `~/.config/ferrum/keybindings.json`.
/// What the user is told when a Revert was not applied because the document was edited
/// while the file was being read (exact text: tests and docs quote it).
pub fn revert_stale_message(title: &str) -> String {
    format!("'{title}' was edited while it was being reverted; your changes are kept.")
}

/// What the user is told when a save completed for a path the document no longer has
/// (exact texts: tests and docs quote them). `moved_to`: the document was renamed / moved
/// to that name while it was being saved.
pub fn saved_elsewhere_message(saved_to: &str, now: &str, moved: bool) -> String {
    if moved {
        format!("'{saved_to}' was renamed to '{now}' while it was being saved; the saved text is in '{saved_to}'. '{now}' keeps your changes, not saved yet: save it again to write them there.")
    } else {
        format!("'{now}' was saved to '{saved_to}', which is no longer its file; your changes are kept, not saved yet.")
    }
}

/// What the user is told when the file changed (or was replaced, or renamed away) while a
/// save of it was being written: the file was not touched, nothing was left next to it; the
/// text is still in the editor, unsaved, and in its recovery data (exact text: tests and
/// docs quote it).
pub fn save_changed_message(title: &str) -> String {
    format!("'{title}' changed on disk while it was being saved; the file on disk was not replaced. '{title}' still has your changes, not saved yet (they are also kept in the recovery data).")
}

/// The notification for a file that changed on disk under unsaved changes (exact text:
/// tests and docs quote it).
pub fn changed_on_disk_message(title: &str) -> String {
    format!("'{title}' has changed on disk. Your changes are kept and it is not saved automatically; saving will ask whether to overwrite or compare.")
}

pub fn keybindings_path() -> PathBuf {
    ferrum_workspace::settings::config_dir().join("keybindings.json")
}

/// Build the workspace services for the local folder `root` (all background, watcher-driven).
pub fn make_workspace(root: &Path, waker: &Waker, watcher: Option<&Watcher>, settings: &Settings, trusted: bool) -> Workspace {
    use crate::host::services::{HostFinder, HostGit, HostTree};
    let cfg = FileTreeConfig {
        exclude_globs: settings.files_exclude(),
        use_trash: settings.get_bool("files.enableTrash"),
    };
    let tree_cfg = Some((cfg.exclude_globs.clone(), cfg.use_trash));
    let tree = HostTree::local(root.to_path_buf(), cfg, waker.clone(), watcher);
    let finder = HostFinder::Local(FileFinder::new(root.to_path_buf(), waker.clone()));
    let mut git = HostGit::local(root.to_path_buf(), waker.clone(), watcher);
    git.set_trusted(trusted);
    Workspace {
        root: crate::host::HostPath::Local(root.to_path_buf()),
        tree,
        finder,
        git,
        branch: None,
        remote_watcher: None,
        generation: 0,
        tree_cfg,
        pending_expand: Vec::new(),
    }
}

/// Build the workspace services for the remote folder `root` on `conn`: the server lists,
/// watches, indexes and runs git; the client keeps the explorer model.
pub fn make_remote_workspace(conn: &ferrum_remote::Connection, generation: u64, root: &ferrum_remote::RemotePath, waker: &Waker, settings: &Settings, trusted: bool) -> Workspace {
    use crate::host::services::{HostFinder, HostGit, HostTree};
    let cfg = FileTreeConfig {
        exclude_globs: settings.files_exclude(),
        use_trash: settings.get_bool("files.enableTrash"),
    };
    let tree_cfg = Some((cfg.exclude_globs.clone(), cfg.use_trash));
    let watcher = ferrum_remote::RemoteWatcher::new(conn, waker.clone());
    // The workspace settings file is read again when it changes.
    watcher.watch_file(&root.join_str(".vscode/settings.json"));
    let tree = HostTree::remote(conn, root.clone(), cfg, waker.clone(), Some(&watcher));
    let finder = HostFinder::Remote(crate::host::services::remote_finder(conn, root, waker));
    let mut git = HostGit::remote(crate::host::services::remote_git(conn, root, waker));
    git.set_trusted(trusted);
    Workspace {
        root: crate::host::HostPath::Remote(root.clone()),
        tree,
        finder,
        git,
        branch: None,
        remote_watcher: Some(watcher),
        generation,
        tree_cfg,
        pending_expand: Vec::new(),
    }
}

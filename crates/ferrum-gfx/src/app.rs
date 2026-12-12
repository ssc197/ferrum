//! App shell: window + event loop + redraw-on-demand + timers + waker.

use crate::backend::{Backend, RendererInfo};
use crate::clipboard::Clipboard;
use crate::geometry::{Color, Point, Rect, Size};
use crate::input::{ClickTracker, CursorIcon, Event, Key, Modifiers, MouseButton};
use crate::gpu_info::{GpuInfo, RenderStats};
#[cfg(feature = "gpu")]
use crate::renderer::{self, Gpu, Renderer};
use crate::scene::Scene;
use crate::software::{SoftwareRenderer, SoftwareStats};
use crate::text::{TextConfig, TextSystem};
use anyhow::{Context as _, Result};
use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use std::collections::VecDeque;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseScrollDelta, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key as WKey, KeyCode, NamedKey, PhysicalKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
use winit::window::{Window, WindowId};

/// Wakes the UI thread from any thread; delivers [`Event::Wake`]. Calls are coalesced.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// The app window's native handle, for owning system dialogs ([`Cx::native_window`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeWindow {
    Win32 { hwnd: isize },
    X11 { window: u64 },
    Wayland,
    Other,
}

/// Window creation options.
#[derive(Clone, Debug)]
pub struct WindowConfig {
    pub title: String,
    /// Initial logical size.
    pub size: Size,
    pub min_size: Option<Size>,
    /// Wayland app_id / X11 WM_CLASS.
    pub app_id: String,
    pub maximized: bool,
    pub decorations: bool,
    /// Color the window is cleared to before `paint` (also `Scene::clear_color`).
    pub background: Color,
    /// Logical pixels per wheel "line" (wheel notches are reported as lines).
    pub scroll_line_px: f32,
    pub text: TextConfig,
    /// Renderer backend (`FERRUM_RENDERER=gpu|software|auto` overrides it).
    pub backend: Backend,
    /// Colour scheme of the client-side window decoration: `Some(true)` dark, `Some(false)`
    /// light, `None` follows the desktop (the XDG portal, which on some setups times out and
    /// falls back to a light frame around a dark editor). Update it later with
    /// [`Cx::set_window_theme`].
    pub dark_decorations: Option<bool>,
    /// Windows only: ordinal of the icon resource embedded in the executable (`1 ICON` in the
    /// `.rc`). It becomes the big window icon (taskbar, Alt-Tab), loaded at the 256 px entry so
    /// every DPI scales from a crisp image. `None`, or a missing resource, uses `taskbar_icon`.
    pub icon_resource: Option<u16>,
    /// Windows only: big (taskbar, Alt-Tab) icon as `(width, height, RGBA)`, used when
    /// `icon_resource` is `None` or fails to load (debug builds without rc.exe); falls back to
    /// `icon` when also `None`. Ignored on other platforms.
    pub taskbar_icon: Option<(u32, u32, Vec<u8>)>,
    /// Window icon as `(width, height, straight-alpha RGBA)`: X11 shows it in the title bar
    /// and task switcher (`_NET_WM_ICON`), Windows in the title bar, taskbar and Alt-Tab.
    /// Wayland ignores it and takes the desktop file's icon through `app_id`.
    pub icon: Option<(u32, u32, Vec<u8>)>,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            title: "Ferrum".into(),
            size: Size::new(1200.0, 800.0),
            min_size: Some(Size::new(400.0, 300.0)),
            app_id: "ferrum".into(),
            maximized: false,
            decorations: true,
            background: Color::rgb(0x1e1e1e),
            scroll_line_px: 57.0,
            text: TextConfig::default(),
            backend: Backend::Auto,
            dark_decorations: None,
            icon_resource: None,
            taskbar_icon: None,
            icon: None,
        }
    }
}

/// Implemented by the application.
pub trait AppHandler {
    /// Called once after the window, renderer and fonts are ready (before the first paint).
    fn init(&mut self, cx: &mut Cx);
    /// Input and system events. Call `cx.request_redraw()` when something changed.
    fn event(&mut self, ev: Event, cx: &mut Cx);
    /// Build the frame. Called only when a redraw was requested (or the OS needs one).
    fn paint(&mut self, scene: &mut Scene, cx: &mut Cx);
}

/// Where the time of one frame went (CPU side).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameTimings {
    /// Waiting for a swapchain image (software: for a free shared-memory buffer).
    pub acquire: Duration,
    /// `AppHandler::paint`.
    pub paint: Duration,
    /// GPU: instance building, glyph rasterization, uploads, encode + submit.
    /// Software: flattening, damage computation and rasterization.
    pub render: Duration,
    /// Queue present / buffer commit.
    pub present: Duration,
    pub total: Duration,
}

enum UserEvent {
    Wake,
}

/// Events produced off the UI thread (e.g. clipboard reads), delivered with the next wake.
type Inbox = Arc<Mutex<VecDeque<Event>>>;

/// Wake flag of an offscreen [`Cx`]: set by its waker, observed by the caller.
#[derive(Default)]
struct WakeSignal {
    flag: Mutex<bool>,
    cv: Condvar,
}

/// Application context passed to every [`AppHandler`] callback.
pub struct Cx {
    text: TextSystem,
    window: Option<Arc<Window>>,
    size: Size,
    scale: f32,
    redraw: bool,
    quit: bool,
    timers: Vec<(Instant, u64)>,
    waker: Waker,
    /// Present for offscreen contexts (the waker sets it).
    wake_signal: Option<Arc<WakeSignal>>,
    inbox: Inbox,
    clipboard: Option<Clipboard>,
    display: Option<RawDisplayHandle>,
    cursor: CursorIcon,
    focused: bool,
    occluded: bool,
    mods: Modifiers,
    mouse_pos: Option<Point>,
    last_frame: Duration,
    timings: FrameTimings,
    frame_count: u64,
    gpu_info: Option<GpuInfo>,
    render_stats: RenderStats,
    backend: Backend,
    renderer: RendererInfo,
    software_stats: Option<SoftwareStats>,
    verify_frame: bool,
    frame_check: Option<FrameCheck>,
}

/// Result of [`Cx::verify_next_frame`]: the software frame about to be presented, compared with
/// a from-scratch render of the same scene.
#[derive(Clone, Debug, Default)]
pub struct FrameCheck {
    pub width: u32,
    pub height: u32,
    /// Pixels (0x00RRGGBB, row-major) of the buffer that was presented.
    pub pixels: Vec<u32>,
    /// How many pixels differ from the from-scratch render (0 = identical).
    pub mismatches: usize,
    /// First differing pixel: (x, y, presented, expected).
    pub first_mismatch: Option<(u32, u32, u32, u32)>,
}

impl Cx {
    /// A context without any window or GPU, for state-level tests and headless runs.
    ///
    /// * The waker is functional: calling it queues a wake that [`Cx::take_wake`] /
    ///   [`Cx::wait_wake`] observe (the caller then runs its own wake handling).
    /// * Timers never fire by themselves: drive them with [`Cx::pump_timers`] and
    ///   [`Cx::next_timer_deadline`].
    /// * The clipboard is in-process; [`Cx::clipboard_request`] results are queued and
    ///   returned by [`Cx::take_events`].
    ///
    /// Loads the system font database (metadata only), like a window would.
    pub fn offscreen(text: TextConfig, size: Size, scale: f32) -> Cx {
        Self::offscreen_with(TextSystem::new(text), size, scale)
    }

    pub(crate) fn offscreen_with(text: TextSystem, size: Size, scale: f32) -> Self {
        let signal = Arc::new(WakeSignal::default());
        let s2 = signal.clone();
        let waker: Waker = Arc::new(move || {
            let mut g = s2.flag.lock().unwrap_or_else(|e| e.into_inner());
            *g = true;
            s2.cv.notify_all();
        });
        let mut cx = Self::new_headless(text, size, scale);
        cx.waker = waker;
        cx.wake_signal = Some(signal);
        cx
    }

    pub(crate) fn new_headless(text: TextSystem, size: Size, scale: f32) -> Self {
        Self {
            text,
            window: None,
            size,
            scale,
            redraw: false,
            quit: false,
            timers: Vec::new(),
            waker: Arc::new(|| {}),
            wake_signal: None,
            inbox: Arc::new(Mutex::new(VecDeque::new())),
            clipboard: Some(Clipboard::local()),
            display: None,
            cursor: CursorIcon::Default,
            focused: true,
            occluded: false,
            mods: Modifiers::NONE,
            mouse_pos: None,
            last_frame: Duration::ZERO,
            timings: FrameTimings::default(),
            frame_count: 0,
            gpu_info: None,
            render_stats: RenderStats::default(),
            backend: Backend::Software,
            renderer: RendererInfo::default(),
            software_stats: None,
            verify_frame: false,
            frame_check: None,
        }
    }

    pub(crate) fn set_viewport(&mut self, size: Size, scale: f32) {
        self.size = size;
        self.scale = scale;
    }

    pub(crate) fn set_gpu_info(&mut self, info: GpuInfo) {
        self.gpu_info = Some(info);
    }

    pub(crate) fn set_renderer(&mut self, r: RendererInfo) {
        self.renderer = r;
        self.backend = r.backend;
    }

    /// Which renderer is active and what decided it (`auto`, the setting, `FERRUM_RENDERER`,
    /// or a fallback from the GPU renderer).
    pub fn renderer(&self) -> RendererInfo {
        self.renderer
    }

    /// Logical window size.
    pub fn size(&self) -> Size {
        self.size
    }
    /// Physical pixels per logical pixel.
    pub fn scale_factor(&self) -> f32 {
        self.scale
    }
    /// Schedule a repaint (coalesced; at most one per frame).
    pub fn request_redraw(&mut self) {
        self.redraw = true;
    }
    /// Consume the pending repaint request (offscreen drivers count frames with this; a
    /// window clears it when it paints).
    pub fn take_redraw_request(&mut self) -> bool {
        std::mem::take(&mut self.redraw)
    }
    /// True if a repaint has been requested and not yet performed.
    pub fn redraw_requested(&self) -> bool {
        self.redraw
    }
    /// The text system (shaping, fonts, metrics).
    pub fn text(&mut self) -> &mut TextSystem {
        &mut self.text
    }

    /// Clipboard text, or None if empty/unavailable. Blocks for at most ~500 ms when the
    /// selection owner does not answer (then returns None); prefer
    /// [`Cx::clipboard_request`] for paste.
    pub fn clipboard_get(&mut self) -> Option<String> {
        self.clipboard_mut().get()
    }
    /// Read the clipboard on a worker thread; the result arrives as
    /// [`Event::ClipboardText`] (empty string when empty/unavailable). Never blocks.
    /// In windowed mode the event is dispatched to [`AppHandler::event`] (followed by
    /// [`Event::Wake`]); offscreen it is queued for [`Cx::take_events`] and the waker
    /// is called.
    pub fn clipboard_request(&mut self) {
        let inbox = self.inbox.clone();
        let waker = self.waker.clone();
        self.clipboard_mut().request(move |text| {
            inbox
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(Event::ClipboardText(text.unwrap_or_default()));
            waker();
        });
    }
    /// The image on the clipboard, if any (PNG / a Windows DIB as PNG; `clipimage`). Blocks
    /// for at most [`crate::clipimage::READ_TIMEOUT`]; for a user's paste only.
    pub fn clipboard_image(&mut self) -> Option<crate::clipimage::ClipImage> {
        self.clipboard_mut().image()
    }
    pub fn clipboard_set(&mut self, text: impl Into<String>) {
        self.clipboard_mut().set(text.into());
    }
    fn clipboard_mut(&mut self) -> &mut Clipboard {
        let display = self.display;
        // SAFETY: the display handle belongs to the window owned by this Cx; the clipboard
        // is dropped together with (before) the window.
        self.clipboard
            .get_or_insert_with(|| unsafe { Clipboard::new(display) })
    }

    /// The native handle of the app window (owner of system dialogs), `None` headless.
    // `c_ulong` is 32 bits on Windows: the cast is not a no-op everywhere.
    #[allow(clippy::unnecessary_cast)]
    pub fn native_window(&self) -> Option<NativeWindow> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let w = self.window.as_ref()?;
        let h = w.window_handle().ok()?;
        Some(match h.as_raw() {
            RawWindowHandle::Win32(h) => NativeWindow::Win32 { hwnd: h.hwnd.get() },
            RawWindowHandle::Xlib(h) => NativeWindow::X11 { window: h.window as u64 },
            RawWindowHandle::Xcb(h) => NativeWindow::X11 { window: h.window.get() as u64 },
            RawWindowHandle::Wayland(_) => NativeWindow::Wayland,
            _ => NativeWindow::Other,
        })
    }

    /// The cursor shape last asked for (scripted runs read it).
    pub fn cursor_icon(&self) -> CursorIcon {
        self.cursor
    }

    pub fn set_cursor(&mut self, icon: CursorIcon) {
        if icon == self.cursor {
            return;
        }
        self.cursor = icon;
        if let Some(w) = &self.window {
            if icon == CursorIcon::None {
                w.set_cursor_visible(false);
            } else {
                w.set_cursor_visible(true);
                w.set_cursor(map_cursor(icon));
            }
        }
    }
    /// Software backend, windowed: the next presented frame is compared with a from-scratch
    /// render of its scene and the result is kept for [`Cx::take_frame_check`]. (Used by the
    /// scripted windowed mode to assert that what reaches the screen is what the app painted.)
    pub fn verify_next_frame(&mut self) {
        self.verify_frame = true;
        self.redraw = true;
    }
    /// The result of the last [`Cx::verify_next_frame`], once that frame has been rendered.
    pub fn take_frame_check(&mut self) -> Option<FrameCheck> {
        self.frame_check.take()
    }
    /// Ask the window manager for a new inner size (logical px). A normal `Resize` follows.
    pub fn request_window_size(&mut self, size: Size) {
        if let Some(w) = &self.window {
            let _ = w.request_inner_size(winit::dpi::LogicalSize::new(size.w as f64, size.h as f64));
        }
    }
    /// Maximise or restore the window.
    pub fn set_window_maximized(&mut self, on: bool) {
        if let Some(w) = &self.window {
            w.set_maximized(on);
        }
    }
    /// Make the window decoration follow the app's colour theme (dark or light) instead of the
    /// desktop's setting.
    pub fn set_window_theme(&mut self, dark: bool) {
        if let Some(w) = &self.window {
            w.set_theme(Some(if dark { winit::window::Theme::Dark } else { winit::window::Theme::Light }));
        }
    }
    pub fn set_title(&mut self, title: &str) {
        if let Some(w) = &self.window {
            w.set_title(title);
        }
    }
    /// Tell the IME where the caret is (logical px) so candidate windows appear next to it.
    pub fn set_ime_cursor_area(&mut self, rect: Rect) {
        if let Some(w) = &self.window {
            w.set_ime_cursor_area(
                winit::dpi::LogicalPosition::new(rect.x as f64, rect.y as f64),
                winit::dpi::LogicalSize::new(rect.w.max(1.0) as f64, rect.h.max(1.0) as f64),
            );
        }
    }
    /// A thread-safe handle that wakes the event loop and delivers [`Event::Wake`]
    /// (offscreen: sets the flag read by [`Cx::take_wake`]).
    pub fn waker(&self) -> Waker {
        self.waker.clone()
    }
    /// Offscreen contexts: true if the waker was called since the last call (clears it).
    /// Always false for a windowed context (its wakes arrive as [`Event::Wake`]).
    pub fn take_wake(&mut self) -> bool {
        match &self.wake_signal {
            Some(s) => std::mem::take(&mut *s.flag.lock().unwrap_or_else(|e| e.into_inner())),
            None => false,
        }
    }
    /// Offscreen contexts: wait up to `timeout` for the waker to be called; returns (and
    /// clears) the wake flag. Windowed contexts return false immediately.
    pub fn wait_wake(&mut self, timeout: Duration) -> bool {
        let Some(s) = &self.wake_signal else {
            return false;
        };
        let g = s.flag.lock().unwrap_or_else(|e| e.into_inner());
        let (mut g, _) =
            s.cv.wait_timeout_while(g, timeout, |f| !*f)
                .unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *g)
    }
    /// Events produced off the UI thread that are waiting for delivery (offscreen
    /// contexts; e.g. [`Event::ClipboardText`]). Windowed runs dispatch them itself.
    pub fn take_events(&mut self) -> Vec<Event> {
        self.inbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect()
    }
    /// Deliver `Event::Timer(id)` after `after`. Re-requesting an id replaces it.
    pub fn request_timer(&mut self, after: Duration, id: u64) {
        let at = Instant::now() + after;
        self.timers.retain(|t| t.1 != id);
        self.timers.push((at, id));
    }
    pub fn cancel_timer(&mut self, id: u64) {
        self.timers.retain(|t| t.1 != id);
    }
    pub fn has_timer(&self, id: u64) -> bool {
        self.timers.iter().any(|t| t.1 == id)
    }
    /// Remove and return the ids of timers due at `now` (earliest first). For offscreen
    /// runs, where nothing fires timers automatically; pass a future `now` to advance
    /// time manually. In a windowed run the event loop does this itself.
    pub fn pump_timers(&mut self, now: Instant) -> Vec<u64> {
        self.take_due_timers(now)
    }
    /// Deadline of the earliest pending timer.
    pub fn next_timer_deadline(&self) -> Option<Instant> {
        self.timers.iter().map(|t| t.0).min()
    }
    /// Exit the event loop after the current callback.
    pub fn quit(&mut self) {
        self.quit = true;
    }
    /// True once [`Cx::quit`] was called.
    pub fn quit_requested(&self) -> bool {
        self.quit
    }
    pub fn is_focused(&self) -> bool {
        self.focused
    }
    /// True while the window is fully hidden from view (minimized, on another workspace,
    /// covered): nothing is painted, so background views should not ask for redraws.
    pub fn is_occluded(&self) -> bool {
        self.occluded
    }
    pub fn modifiers(&self) -> Modifiers {
        self.mods
    }
    /// Last known pointer position (None when outside the window).
    pub fn mouse_pos(&self) -> Option<Point> {
        self.mouse_pos
    }
    /// CPU time of the previous frame (paint + render + present).
    pub fn last_frame_time(&self) -> Duration {
        self.last_frame
    }
    /// Breakdown of the previous frame.
    pub fn last_frame_timings(&self) -> FrameTimings {
        self.timings
    }
    pub fn frame_count(&self) -> u64 {
        self.frame_count
    }
    /// Adapter in use (a synthetic "software rasterizer" entry for the software backend).
    pub fn gpu_info(&self) -> Option<&GpuInfo> {
        self.gpu_info.as_ref()
    }
    /// GPU: instance/draw-call counts and atlas sizes. Software: `quads` = flattened
    /// draw items, `draw_calls` = damage rects presented (see [`Cx::software_stats`]).
    pub fn render_stats(&self) -> RenderStats {
        self.render_stats
    }
    /// The renderer backend in use (`Gpu` or `Software`).
    pub fn backend(&self) -> Backend {
        self.backend
    }
    /// Damage and timing statistics of the last software frame (None on the GPU path).
    pub fn software_stats(&self) -> Option<&SoftwareStats> {
        self.software_stats.as_ref()
    }
    /// True when rendering offscreen (no window).
    pub fn is_headless(&self) -> bool {
        self.window.is_none()
    }

    fn take_due_timers(&mut self, now: Instant) -> Vec<u64> {
        let mut due: Vec<(Instant, u64)> = Vec::new();
        self.timers.retain(|t| {
            if t.0 <= now {
                due.push(*t);
                false
            } else {
                true
            }
        });
        due.sort_by_key(|t| t.0);
        due.into_iter().map(|t| t.1).collect()
    }
}

fn map_cursor(c: CursorIcon) -> winit::window::CursorIcon {
    use winit::window::CursorIcon as W;
    match c {
        CursorIcon::Default | CursorIcon::None => W::Default,
        CursorIcon::Text => W::Text,
        CursorIcon::Pointer => W::Pointer,
        CursorIcon::Grab => W::Grab,
        CursorIcon::Grabbing => W::Grabbing,
        CursorIcon::ResizeEw => W::EwResize,
        CursorIcon::ResizeNs => W::NsResize,
        CursorIcon::ResizeNwse => W::NwseResize,
        CursorIcon::ResizeNesw => W::NeswResize,
        CursorIcon::ColResize => W::ColResize,
        CursorIcon::RowResize => W::RowResize,
        CursorIcon::Move => W::Move,
        CursorIcon::NotAllowed => W::NotAllowed,
        CursorIcon::Wait => W::Wait,
        CursorIcon::Progress => W::Progress,
        CursorIcon::Crosshair => W::Crosshair,
        CursorIcon::Help => W::Help,
    }
}

#[cfg(feature = "gpu")]
struct SurfaceState {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
}

/// Software presentation: shared-memory buffers via softbuffer. The renderer draws
/// straight into the buffer it is handed (using the buffer age), so no extra full-size
/// copy of the frame exists besides the (usually two) presentation buffers.
struct SoftState {
    renderer: SoftwareRenderer,
    surface: softbuffer::Surface<Arc<Window>, Arc<Window>>,
    _context: softbuffer::Context<Arc<Window>>,
}

#[cfg(feature = "gpu")]
struct GpuState {
    // Field order is drop order: renderer, surface, then the device/instance.
    renderer: Renderer,
    surface: SurfaceState,
    gpu: Gpu,
}

enum Gfx {
    #[cfg(feature = "gpu")]
    Gpu(Box<GpuState>),
    Software(Box<SoftState>),
}

/// How many software frames after a window-level change are committed with full-surface
/// damage (see [`present_plan`]).
pub const FULL_PRESENT_FRAMES: u32 = 3;
/// A compositor may commit its own decoration / surface state after our frame; one more full
/// present this long after the last window-level change overwrites whatever it left behind.
pub const SETTLE_REDRAW_DELAY: Duration = Duration::from_millis(200);

/// What to do with a rendered software frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentPlan {
    /// Nothing changed on screen: do not commit (an idle window costs nothing).
    Skip,
    /// Commit only the damaged tiles.
    Partial,
    /// Commit the whole surface (a window-level change may have left compositor-side residue
    /// that tile damage never covers).
    Full,
}

/// Decide how to present a frame: `damage_empty` is the renderer's verdict, `full_frames` the
/// number of full presents still owed after a resize / scale / focus / occlusion change
/// (decremented here), `force_full` the `FERRUM_SOFT_FULL_DAMAGE` debug knob. Presenting an
/// up-to-date buffer with full damage is always correct, so a full present is chosen even
/// when the renderer reports no damage.
pub fn present_plan(damage_empty: bool, full_frames: &mut u32, force_full: bool) -> PresentPlan {
    if force_full {
        return PresentPlan::Full;
    }
    if *full_frames > 0 {
        *full_frames -= 1;
        return PresentPlan::Full;
    }
    if damage_empty { PresentPlan::Skip } else { PresentPlan::Partial }
}

struct Runner<A: AppHandler> {
    app: A,
    config: WindowConfig,
    proxy: EventLoopProxy<UserEvent>,
    wake_pending: Arc<AtomicBool>,
    fonts: Option<std::thread::JoinHandle<cosmic_text::FontSystem>>,
    cx: Option<Cx>,
    gfx: Option<Gfx>,
    scene: Scene,
    clicks: ClickTracker,
    drops: Vec<PathBuf>,
    error: Option<anyhow::Error>,
    started: Instant,
    occluded: bool,
    /// Consecutive surface acquisition failures (for retry backoff).
    surface_failures: u32,
    /// Retry a failed frame at this time (no busy loop on persistent errors).
    retry_at: Option<Instant>,
    /// GPU device/instance kept until the event loop is gone (EGL teardown order).
    #[cfg(feature = "gpu")]
    late_gpu: Option<Gpu>,
    /// Software frames still owed a full-surface present (see [`present_plan`]).
    full_present_frames: u32,
    /// One extra full-present redraw at this time after a window-level change.
    settle_at: Option<Instant>,
    /// `FERRUM_SOFT_FULL_DAMAGE=1`: always present the whole surface.
    force_full_damage: bool,
    /// The renderer decision; updated when the GPU renderer cannot start.
    renderer: RendererInfo,
}

/// Open the window and run the event loop until `cx.quit()`.
///
/// Call this from the main thread before spawning threads of your own: on WSL with the
/// GPU backend it may need to set `GALLIUM_DRIVER` (see the crate docs), which is only
/// done while the process is single-threaded.
pub fn run(config: WindowConfig, app: impl AppHandler + 'static) -> Result<()> {
    // The same check `ferrum` makes at start: a missing window library is an error here, not winit's panic.
    ferrum_platform::display::preflight().map_err(anyhow::Error::msg)?;
    let started = Instant::now();
    let renderer = RendererInfo::decide(config.backend, Backend::from_env());
    let backend = renderer.backend;
    // Must stay first: may set an environment variable, which is only sound before any
    // thread is spawned (this crate spawns the font thread right below).
    #[cfg(feature = "gpu")]
    if backend == Backend::Gpu {
        renderer::prepare_env();
    }
    log::info!("renderer backend: {backend:?}");
    // Parse font metadata in parallel with window + renderer creation.
    let fonts = std::thread::Builder::new()
        .name("ferrum-fonts".into())
        .spawn(crate::text::load_font_system)
        .context("spawn font thread")?;
    // winit panics (instead of erroring) when e.g. libxkbcommon-x11 is missing on X11.
    let event_loop = std::panic::catch_unwind(|| EventLoop::<UserEvent>::with_user_event().build())
        .map_err(|_| {
            anyhow::anyhow!(
                "event loop creation panicked (missing libxkbcommon / display libraries?)"
            )
        })?
        .context("create event loop")?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    let scene = Scene::new(config.size, 1.0);
    let mut config = config;
    config.backend = backend;
    let mut runner = Runner {
        app,
        config,
        proxy,
        wake_pending: Arc::new(AtomicBool::new(false)),
        fonts: Some(fonts),
        cx: None,
        gfx: None,
        scene,
        clicks: ClickTracker::default(),
        drops: Vec::new(),
        error: None,
        started,
        occluded: false,
        surface_failures: 0,
        retry_at: None,
        #[cfg(feature = "gpu")]
        late_gpu: None,
        full_present_frames: 0,
        settle_at: None,
        force_full_damage: std::env::var_os("FERRUM_SOFT_FULL_DAMAGE").is_some_and(|v| v != "0"),
        renderer,
    };
    event_loop.run_app(&mut runner).context("event loop")?;
    // Drop renderer objects before the window.
    runner.gfx = None;
    #[cfg(feature = "gpu")]
    {
        runner.late_gpu = None;
    }
    if let Some(e) = runner.error.take() {
        return Err(e);
    }
    Ok(())
}

/// Schedule a retry of a failed frame with exponential backoff (16 ms .. 1 s).
fn schedule_retry(failures: &mut u32, retry_at: &mut Option<Instant>) {
    *failures += 1;
    let n = (*failures).min(7);
    let ms = (16u64 << n.saturating_sub(1)).min(1000);
    *retry_at = Some(Instant::now() + Duration::from_millis(ms));
}

#[cfg(feature = "gpu")]
fn create_gpu_gfx(el: &ActiveEventLoop, window: &Arc<Window>) -> Result<Gfx> {
    let odh = el.owned_display_handle();
    let make_display = move || -> renderer::DisplayHandle { Box::new(odh.clone()) };
    let win2 = window.clone();
    let make_surface = move |inst: &wgpu::Instance| -> Option<wgpu::Surface<'static>> {
        match inst.create_surface(win2.clone()) {
            Ok(s) => Some(s),
            Err(e) => {
                log::warn!("create_surface failed: {e}");
                None
            }
        }
    };
    let (gpu, surface) = renderer::create_gpu(Some(&make_display), Some(&make_surface))?;
    let surface = surface.context("no surface")?;
    let phys = window.inner_size();
    let caps = surface.get_capabilities(&gpu.adapter);
    // Prefer a non-sRGB 8-bit format: we composite in sRGB space like browsers do.
    let format = caps
        .formats
        .iter()
        .copied()
        .find(|f| {
            matches!(
                f,
                wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm
            )
        })
        .or_else(|| caps.formats.first().copied())
        .context("surface has no formats")?;
    let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Mailbox) {
        wgpu::PresentMode::Mailbox
    } else {
        wgpu::PresentMode::Fifo
    };
    let alpha_mode = if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::Opaque) {
        wgpu::CompositeAlphaMode::Opaque
    } else {
        caps.alpha_modes
            .first()
            .copied()
            .unwrap_or(wgpu::CompositeAlphaMode::Auto)
    };
    let config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        color_space: Default::default(),
        width: phys.width.max(1),
        height: phys.height.max(1),
        present_mode,
        desired_maximum_frame_latency: 1,
        alpha_mode,
        view_formats: vec![],
    };
    surface.configure(&gpu.device, &config);
    log::info!(
        "surface: {:?} {:?} {}x{} (formats {:?}, modes {:?})",
        format,
        present_mode,
        config.width,
        config.height,
        caps.formats,
        caps.present_modes
    );
    let renderer = Renderer::new(&gpu.device, &gpu.queue, format);
    Ok(Gfx::Gpu(Box::new(GpuState {
        renderer,
        surface: SurfaceState { surface, config },
        gpu,
    })))
}

fn create_soft_gfx(window: &Arc<Window>) -> Result<Gfx> {
    let context = softbuffer::Context::new(window.clone())
        .map_err(|e| anyhow::anyhow!("softbuffer context: {e}"))?;
    let surface = softbuffer::Surface::new(&context, window.clone())
        .map_err(|e| anyhow::anyhow!("softbuffer surface: {e}"))?;
    Ok(Gfx::Software(Box::new(SoftState {
        renderer: SoftwareRenderer::new(),
        surface,
        _context: context,
    })))
}

impl<A: AppHandler> Runner<A> {
    fn init_window(&mut self, el: &ActiveEventLoop) -> Result<()> {
        let c = &self.config;
        let mut attrs = Window::default_attributes()
            .with_title(c.title.clone())
            .with_inner_size(winit::dpi::LogicalSize::new(
                c.size.w as f64,
                c.size.h as f64,
            ))
            .with_maximized(c.maximized)
            .with_decorations(c.decorations)
            .with_theme(c.dark_decorations.map(|d| if d { winit::window::Theme::Dark } else { winit::window::Theme::Light }))
            .with_visible(true);
        if let Some(m) = c.min_size {
            attrs = attrs.with_min_inner_size(winit::dpi::LogicalSize::new(m.w as f64, m.h as f64));
        }
        if let Some((w, h, rgba)) = &c.icon {
            match winit::window::Icon::from_rgba(rgba.clone(), *w, *h) {
                Ok(icon) => attrs = attrs.with_window_icon(Some(icon)),
                Err(e) => log::warn!("window icon: {e}"),
            }
        }
        #[cfg(windows)]
        {
            use winit::platform::windows::WindowAttributesExtWindows;
            // winit's window icon is only ICON_SMALL (title bar); the taskbar and Alt-Tab show
            // ICON_BIG, which must be set separately or the button has no icon.
            if let Some(icon) = big_icon(c) {
                attrs = attrs.with_taskbar_icon(Some(icon));
            }
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            use winit::platform::wayland::WindowAttributesExtWayland;
            attrs =
                WindowAttributesExtWayland::with_name(attrs, c.app_id.clone(), c.app_id.clone());
        }
        let window = Arc::new(el.create_window(attrs).context("create window")?);
        let t_window = self.started.elapsed();
        window.set_ime_allowed(true);
        let display_raw = window.display_handle().ok().map(|h| h.as_raw());
        log::info!(
            "window created ({}) in {:?}",
            match display_raw {
                Some(RawDisplayHandle::Wayland(_)) => "wayland",
                Some(RawDisplayHandle::Xlib(_)) | Some(RawDisplayHandle::Xcb(_)) => "x11",
                _ => "other",
            },
            t_window
        );

        #[cfg_attr(not(feature = "gpu"), allow(unused_mut))]
        let mut backend = self.config.backend;
        #[cfg(feature = "gpu")]
        let gfx = if backend == Backend::Gpu {
            match crate::backend::test_gpu_failure().map_or_else(|| create_gpu_gfx(el, &window), |why| Err(anyhow::anyhow!(why))) {
                Ok(g) => g,
                Err(e) => {
                    // The window must come up: the CPU renderer takes over. The reason is
                    // logged without paths; the user is told once, after the window is up.
                    log::warn!("GPU renderer unavailable ({}); using the CPU renderer", crate::backend::redact_paths(&format!("{e:#}")));
                    backend = Backend::Software;
                    self.renderer = self.renderer.gpu_failed();
                    create_soft_gfx(&window)?
                }
            }
        } else {
            create_soft_gfx(&window)?
        };
        #[cfg(not(feature = "gpu"))]
        let gfx = create_soft_gfx(&window)?;
        let info = match &gfx {
            #[cfg(feature = "gpu")]
            Gfx::Gpu(g) => g.gpu.info.clone(),
            Gfx::Software(_) => crate::headless::software_info(),
        };
        log::info!(
            "renderer ready ({backend:?}: {info}) at {:?}",
            self.started.elapsed()
        );

        let fs = match self.fonts.take().map(|h| h.join()) {
            Some(Ok(fs)) => fs,
            // UI thread: never the symbols-font loader (it may block); `add_symbols_font` can add it.
            _ => crate::text::load_font_system_with(false),
        };
        let text = TextSystem::with_font_system(fs, self.config.text.clone());
        let phys = window.inner_size();
        let scale = window.scale_factor() as f32;
        let logical = Size::new(phys.width as f32 / scale, phys.height as f32 / scale);
        let proxy = self.proxy.clone();
        let pending = self.wake_pending.clone();
        let waker: Waker = Arc::new(move || {
            if !pending.swap(true, Ordering::SeqCst) {
                let _ = proxy.send_event(UserEvent::Wake);
            }
        });
        let mut cx = Cx::new_headless(text, logical, scale);
        cx.clipboard = None; // lazily created with the real display
        cx.display = display_raw;
        cx.window = Some(window.clone());
        cx.waker = waker;
        cx.gpu_info = Some(info);
        cx.set_renderer(self.renderer);
        self.app.init(&mut cx);
        cx.redraw = true;
        log::info!("startup to init done in {:?}", self.started.elapsed());
        self.cx = Some(cx);
        self.gfx = Some(gfx);
        window.request_redraw();
        Ok(())
    }

    fn dispatch(&mut self, ev: Event) {
        if let Some(cx) = self.cx.as_mut() {
            self.app.event(ev, cx);
        }
    }

    /// Apply side effects requested during callbacks.
    fn flush(&mut self, el: &ActiveEventLoop) {
        let Some(cx) = self.cx.as_mut() else { return };
        if cx.quit {
            el.exit();
            return;
        }
        // While occluded / zero-sized / backing off a failed surface, keep the request
        // pending instead of spinning; it is re-issued when the condition clears.
        if cx.redraw
            && !self.occluded
            && self.retry_at.is_none()
            && let Some(w) = &cx.window
        {
            let s = w.inner_size();
            if s.width > 0 && s.height > 0 {
                w.request_redraw();
            }
        }
    }

    /// The window changed in a way the compositor may answer with surface state of its own
    /// (resize, maximise, scale, un-occlude, focus): owe full presents and one delayed redraw.
    fn window_changed(&mut self) {
        if !matches!(self.gfx, Some(Gfx::Software(_))) {
            return;
        }
        self.full_present_frames = FULL_PRESENT_FRAMES;
        self.settle_at = Some(Instant::now() + SETTLE_REDRAW_DELAY);
        if let Some(cx) = self.cx.as_mut() {
            cx.redraw = true;
        }
    }

    #[cfg(feature = "gpu")]
    fn reconfigure(&mut self, w: u32, h: u32) {
        if let Some(Gfx::Gpu(g)) = self.gfx.as_mut()
            && w > 0
            && h > 0
        {
            g.surface.config.width = w;
            g.surface.config.height = h;
            g.surface
                .surface
                .configure(&g.gpu.device, &g.surface.config);
        }
    }

    fn redraw(&mut self) {
        match self.gfx {
            #[cfg(feature = "gpu")]
            Some(Gfx::Gpu(_)) => self.redraw_gpu(),
            Some(Gfx::Software(_)) => self.redraw_soft(),
            None => {}
        }
    }

    fn finish_frame(cx: &mut Cx, t0: Instant, t_acq: Instant, t_paint: Instant, t_render: Instant) {
        let t_end = Instant::now();
        cx.last_frame = t_end - t0;
        cx.timings = FrameTimings {
            acquire: t_acq - t0,
            paint: t_paint - t_acq,
            render: t_render - t_paint,
            present: t_end - t_render,
            total: t_end - t0,
        };
        cx.frame_count += 1;
        if cx.frame_count == 2 {
            // Startup (driver shader compilation, font scan) leaves large freed heap
            // regions behind; hand them back to the OS once.
            trim_heap();
        }
    }

    #[cfg(feature = "gpu")]
    fn redraw_gpu(&mut self) {
        let (Some(cx), Some(Gfx::Gpu(g))) = (self.cx.as_mut(), self.gfx.as_mut()) else {
            return;
        };
        let GpuState {
            renderer,
            surface: ss,
            gpu,
        } = &mut **g;
        let Some(window) = cx.window.clone() else {
            return;
        };
        let phys = window.inner_size();
        if phys.width == 0 || phys.height == 0 || self.occluded {
            // Minimized / hidden: nothing to draw; `cx.redraw` stays pending.
            return;
        }
        if (phys.width, phys.height) != (ss.config.width, ss.config.height) {
            ss.config.width = phys.width;
            ss.config.height = phys.height;
            ss.surface.configure(&gpu.device, &ss.config);
        }
        let t0 = Instant::now();
        let acquire = || ss.surface.get_current_texture();
        let mut cur = acquire();
        if matches!(cur, wgpu::CurrentSurfaceTexture::Timeout) {
            log::debug!("surface acquire timed out; retrying once");
            cur = acquire();
        }
        let (frame, suboptimal) = match cur {
            wgpu::CurrentSurfaceTexture::Success(f) => (f, false),
            wgpu::CurrentSurfaceTexture::Suboptimal(f) => (f, true),
            wgpu::CurrentSurfaceTexture::Occluded => {
                // Keep the redraw pending; it is re-issued on Occluded(false)/resize.
                cx.redraw = true;
                schedule_retry(&mut self.surface_failures, &mut self.retry_at);
                return;
            }
            wgpu::CurrentSurfaceTexture::Timeout => {
                cx.redraw = true;
                schedule_retry(&mut self.surface_failures, &mut self.retry_at);
                return;
            }
            other => {
                log::debug!(
                    "surface needs reconfigure: {:?}",
                    std::mem::discriminant(&other)
                );
                drop(other);
                // Re-read the window size: the stale config is what made it outdated.
                let s = window.inner_size();
                if s.width > 0 && s.height > 0 {
                    ss.config.width = s.width;
                    ss.config.height = s.height;
                    ss.surface.configure(&gpu.device, &ss.config);
                }
                cx.redraw = true;
                if self.surface_failures == 0 {
                    // First failure: retry right away.
                    self.surface_failures = 1;
                    window.request_redraw();
                } else {
                    schedule_retry(&mut self.surface_failures, &mut self.retry_at);
                }
                return;
            }
        };
        self.surface_failures = 0;
        cx.redraw = false;
        let t_acq = Instant::now();
        self.scene.clear(cx.size, cx.scale);
        self.scene.clear_color = self.config.background;
        self.app.paint(&mut self.scene, cx);
        let t_paint = Instant::now();
        let view = frame.texture.create_view(&Default::default());
        renderer.render(
            &self.scene,
            &mut cx.text,
            &view,
            (ss.config.width, ss.config.height),
        );
        let t_render = Instant::now();
        window.pre_present_notify();
        gpu.queue.present(frame);
        Self::finish_frame(cx, t0, t_acq, t_paint, t_render);
        cx.render_stats = renderer.stats;
        if suboptimal {
            ss.surface.configure(&gpu.device, &ss.config);
        }
    }

    fn redraw_soft(&mut self) {
        let (Some(cx), Some(Gfx::Software(st))) = (self.cx.as_mut(), self.gfx.as_mut()) else {
            return;
        };
        let Some(window) = cx.window.clone() else {
            return;
        };
        let phys = window.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(phys.width), NonZeroU32::new(phys.height)) else {
            return; // minimized: keep the redraw pending
        };
        if self.occluded {
            return;
        }
        let t0 = Instant::now();
        if let Err(e) = st.surface.resize(w, h) {
            log::warn!("software surface resize failed: {e}");
            schedule_retry(&mut self.surface_failures, &mut self.retry_at);
            return;
        }
        let mut buf = match st.surface.buffer_mut() {
            Ok(b) => b,
            Err(e) => {
                log::warn!("software buffer unavailable: {e}");
                st.renderer.invalidate();
                schedule_retry(&mut self.surface_failures, &mut self.retry_at);
                return;
            }
        };
        self.surface_failures = 0;
        cx.redraw = false;
        let age = buf.age();
        let t_acq = Instant::now();
        self.scene.clear(cx.size, cx.scale);
        self.scene.clear_color = self.config.background;
        self.app.paint(&mut self.scene, cx);
        let t_paint = Instant::now();
        let damage: Vec<softbuffer::Rect> = st
            .renderer
            .render(&self.scene, &mut cx.text, &mut buf, w.get(), h.get(), age)
            .iter()
            .filter_map(|r| {
                Some(softbuffer::Rect {
                    x: r.x,
                    y: r.y,
                    width: NonZeroU32::new(r.w)?,
                    height: NonZeroU32::new(r.h)?,
                })
            })
            .collect();
        if cx.verify_frame {
            cx.verify_frame = false;
            let n = (w.get() * h.get()) as usize;
            let mut fresh = vec![0u32; n];
            let mut r = SoftwareRenderer::new();
            r.render(&self.scene, &mut cx.text, &mut fresh, w.get(), h.get(), 0);
            let got = &buf[..n];
            let mismatches = got.iter().zip(&fresh).filter(|(a, b)| a != b).count();
            let first_mismatch = got
                .iter()
                .zip(&fresh)
                .position(|(a, b)| a != b)
                .map(|i| ((i as u32) % w, (i as u32) / w, got[i], fresh[i]));
            cx.frame_check = Some(FrameCheck {
                width: w.get(),
                height: h.get(),
                pixels: got.to_vec(),
                mismatches,
                first_mismatch,
            });
        }
        let t_render = Instant::now();
        // An empty damage list means the frame is identical to what is on screen: skip
        // the commit entirely. The renderer's history stays consistent because this
        // buffer now holds the same frame.
        match present_plan(damage.is_empty(), &mut self.full_present_frames, self.force_full_damage) {
            PresentPlan::Skip => {}
            PresentPlan::Partial => {
                window.pre_present_notify();
                if let Err(e) = buf.present_with_damage(&damage) {
                    log::warn!("software present failed: {e}");
                    st.renderer.invalidate();
                }
            }
            PresentPlan::Full => {
                window.pre_present_notify();
                if let Err(e) = buf.present() {
                    log::warn!("software present failed: {e}");
                    st.renderer.invalidate();
                }
            }
        }
        Self::finish_frame(cx, t0, t_acq, t_paint, t_render);
        let s = st.renderer.stats();
        cx.render_stats = RenderStats {
            quads: s.items,
            glyphs: 0,
            draw_calls: damage.len() as u32,
            mask_atlas_size: 0,
            color_atlas_size: 0,
        };
        cx.software_stats = Some(s.clone());
    }
}

impl<A: AppHandler> ApplicationHandler<UserEvent> for Runner<A> {
    fn new_events(&mut self, _el: &ActiveEventLoop, _cause: StartCause) {}

    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.cx.is_some() {
            return;
        }
        if let Err(e) = self.init_window(el) {
            log::error!("startup failed: {e:#}");
            self.error = Some(e);
            el.exit();
        }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, ev: UserEvent) {
        match ev {
            UserEvent::Wake => {
                self.wake_pending.store(false, Ordering::SeqCst);
                let queued = self
                    .cx
                    .as_mut()
                    .map(|cx| cx.take_events())
                    .unwrap_or_default();
                for e in queued {
                    self.dispatch(e);
                }
                self.dispatch(Event::Wake);
            }
        }
        self.flush(el);
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(cx) = self.cx.as_mut() else { return };
        let scale = cx.scale;
        let mut changed = false;
        let ev = match event {
            WindowEvent::CloseRequested => Some(Event::CloseRequested),
            WindowEvent::Resized(s) => {
                let logical = Size::new(s.width as f32 / scale, s.height as f32 / scale);
                cx.size = logical;
                cx.redraw = true;
                self.retry_at = None;
                self.surface_failures = 0;
                #[cfg(feature = "gpu")]
                self.reconfigure(s.width, s.height);
                changed = true;
                Some(Event::Resize(logical))
            }
            WindowEvent::Occluded(o) => {
                self.occluded = o;
                cx.occluded = o;
                if !o {
                    cx.redraw = true;
                    self.retry_at = None;
                    changed = true;
                }
                None
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                cx.scale = scale_factor as f32;
                cx.redraw = true;
                if let Some(w) = &cx.window {
                    let s = w.inner_size();
                    cx.size = Size::new(s.width as f32 / cx.scale, s.height as f32 / cx.scale);
                }
                changed = true;
                Some(Event::ScaleChanged(scale_factor as f32))
            }
            WindowEvent::Focused(f) => {
                cx.focused = f;
                changed |= f;
                Some(Event::Focus(f))
            }
            WindowEvent::ModifiersChanged(m) => {
                let s = m.state();
                cx.mods = Modifiers {
                    ctrl: s.control_key(),
                    shift: s.shift_key(),
                    alt: s.alt_key(),
                    meta: s.super_key(),
                };
                Some(Event::ModifiersChanged(cx.mods))
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                if is_synthetic {
                    None
                } else {
                    let key = map_key(&event);
                    match event.state {
                        ElementState::Pressed => {
                            // Windows reports AltGr as Ctrl+Alt; there a Ctrl+Alt chord
                            // that produced text is typing (see `key_press_text`).
                            let (mods, text) = crate::input::key_press_text(
                                cx.mods,
                                event.text.as_deref(),
                                cfg!(windows),
                            );
                            Some(Event::KeyDown {
                                key,
                                mods,
                                text,
                                repeat: event.repeat,
                            })
                        }
                        ElementState::Released => Some(Event::KeyUp { key, mods: cx.mods }),
                    }
                }
            }
            WindowEvent::Ime(ime) => match ime {
                winit::event::Ime::Commit(s) => Some(Event::TextInput(s)),
                winit::event::Ime::Preedit(text, cursor) => {
                    Some(Event::ImePreedit { text, cursor })
                }
                _ => None,
            },
            WindowEvent::CursorMoved { position, .. } => {
                let p = Point::new(position.x as f32 / scale, position.y as f32 / scale);
                cx.mouse_pos = Some(p);
                Some(Event::MouseMove {
                    pos: p,
                    mods: cx.mods,
                })
            }
            WindowEvent::CursorLeft { .. } => {
                cx.mouse_pos = None;
                Some(Event::MouseLeave)
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let button = match button {
                    winit::event::MouseButton::Left => MouseButton::Left,
                    winit::event::MouseButton::Right => MouseButton::Right,
                    winit::event::MouseButton::Middle => MouseButton::Middle,
                    winit::event::MouseButton::Back => MouseButton::Back,
                    winit::event::MouseButton::Forward => MouseButton::Forward,
                    winit::event::MouseButton::Other(n) => MouseButton::Other(n),
                };
                let pos = cx.mouse_pos.unwrap_or_default();
                match state {
                    ElementState::Pressed => {
                        let click_count = self.clicks.press(Instant::now(), pos, button);
                        Some(Event::MouseDown {
                            button,
                            pos,
                            click_count,
                            mods: cx.mods,
                        })
                    }
                    ElementState::Released => Some(Event::MouseUp {
                        button,
                        pos,
                        mods: cx.mods,
                    }),
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (d, precise) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (
                        Point::new(
                            -x * self.config.scroll_line_px,
                            -y * self.config.scroll_line_px,
                        ),
                        false,
                    ),
                    MouseScrollDelta::PixelDelta(p) => (
                        Point::new(-(p.x as f32) / scale, -(p.y as f32) / scale),
                        true,
                    ),
                };
                let pos = cx.mouse_pos.unwrap_or_default();
                Some(Event::Scroll {
                    delta: d,
                    pos,
                    mods: cx.mods,
                    precise,
                })
            }
            WindowEvent::DroppedFile(p) => {
                self.drops.push(p);
                None
            }
            WindowEvent::RedrawRequested => {
                self.redraw();
                None
            }
            _ => None,
        };
        if changed {
            self.window_changed();
        }
        if let Some(ev) = ev {
            self.dispatch(ev);
        }
        self.flush(el);
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if !self.drops.is_empty() {
            let files = std::mem::take(&mut self.drops);
            self.dispatch(Event::FilesDropped(files));
        }
        let now = Instant::now();
        if self.retry_at.is_some_and(|t| t <= now) {
            self.retry_at = None;
            if let Some(cx) = self.cx.as_mut() {
                cx.redraw = true;
            }
        }
        // The one delayed redraw after a window-level change (not re-armed: nothing wakes an
        // idle window).
        if self.settle_at.is_some_and(|t| t <= now) {
            self.settle_at = None;
            self.full_present_frames = self.full_present_frames.max(1);
            if let Some(cx) = self.cx.as_mut() {
                cx.redraw = true;
            }
        }
        let due = self
            .cx
            .as_mut()
            .map(|cx| cx.take_due_timers(now))
            .unwrap_or_default();
        for id in due {
            self.dispatch(Event::Timer(id));
        }
        self.flush(el);
        let next = self
            .cx
            .as_ref()
            .and_then(|cx| cx.timers.iter().map(|t| t.0).min());
        let next = match (next, self.retry_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let next = match (next, self.settle_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        el.set_control_flow(match next {
            Some(t) => ControlFlow::WaitUntil(t),
            None => ControlFlow::Wait,
        });
    }

    fn exiting(&mut self, _el: &ActiveEventLoop) {
        // Renderer + surfaces go now (while the display is alive); the GPU device and
        // instance are dropped after the event loop, as before.
        #[cfg(feature = "gpu")]
        if let Some(Gfx::Gpu(g)) = self.gfx.take() {
            let GpuState {
                renderer,
                surface,
                gpu,
            } = *g;
            drop(renderer);
            drop(surface);
            self.late_gpu = Some(gpu);
        }
        if let Some(cx) = self.cx.as_mut() {
            cx.clipboard = None;
        }
    }
}

/// Return free heap memory to the OS (glibc only; no-op elsewhere).
pub(crate) fn trim_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> i32;
        }
        // SAFETY: malloc_trim is thread-safe and has no preconditions.
        unsafe {
            malloc_trim(0);
        }
    }
}

fn map_named(n: &NamedKey) -> Key {
    match n {
        NamedKey::Enter => Key::Enter,
        NamedKey::Tab => Key::Tab,
        NamedKey::Backspace => Key::Backspace,
        NamedKey::Delete => Key::Delete,
        NamedKey::Escape => Key::Escape,
        NamedKey::Space => Key::Space,
        NamedKey::ArrowUp => Key::Up,
        NamedKey::ArrowDown => Key::Down,
        NamedKey::ArrowLeft => Key::Left,
        NamedKey::ArrowRight => Key::Right,
        NamedKey::Home => Key::Home,
        NamedKey::End => Key::End,
        NamedKey::PageUp => Key::PageUp,
        NamedKey::PageDown => Key::PageDown,
        NamedKey::Insert => Key::Insert,
        NamedKey::ContextMenu => Key::ContextMenu,
        NamedKey::Shift => Key::Shift,
        NamedKey::Control => Key::Control,
        NamedKey::Alt | NamedKey::AltGraph => Key::Alt,
        NamedKey::Super | NamedKey::Meta | NamedKey::Hyper => Key::Meta,
        NamedKey::CapsLock => Key::CapsLock,
        NamedKey::F1 => Key::F(1),
        NamedKey::F2 => Key::F(2),
        NamedKey::F3 => Key::F(3),
        NamedKey::F4 => Key::F(4),
        NamedKey::F5 => Key::F(5),
        NamedKey::F6 => Key::F(6),
        NamedKey::F7 => Key::F(7),
        NamedKey::F8 => Key::F(8),
        NamedKey::F9 => Key::F(9),
        NamedKey::F10 => Key::F(10),
        NamedKey::F11 => Key::F(11),
        NamedKey::F12 => Key::F(12),
        NamedKey::F13 => Key::F(13),
        NamedKey::F14 => Key::F(14),
        NamedKey::F15 => Key::F(15),
        NamedKey::F16 => Key::F(16),
        NamedKey::F17 => Key::F(17),
        NamedKey::F18 => Key::F(18),
        NamedKey::F19 => Key::F(19),
        NamedKey::F20 => Key::F(20),
        NamedKey::F21 => Key::F(21),
        NamedKey::F22 => Key::F(22),
        NamedKey::F23 => Key::F(23),
        NamedKey::F24 => Key::F(24),
        _ => Key::Unknown,
    }
}

/// US-layout character for a physical key (used when the layout yields non-ASCII,
/// e.g. Cyrillic, so `ctrl+c` still works like VS Code's keyCode dispatch).
fn physical_char(code: KeyCode) -> Option<char> {
    use KeyCode::*;
    let c = match code {
        KeyA => 'a',
        KeyB => 'b',
        KeyC => 'c',
        KeyD => 'd',
        KeyE => 'e',
        KeyF => 'f',
        KeyG => 'g',
        KeyH => 'h',
        KeyI => 'i',
        KeyJ => 'j',
        KeyK => 'k',
        KeyL => 'l',
        KeyM => 'm',
        KeyN => 'n',
        KeyO => 'o',
        KeyP => 'p',
        KeyQ => 'q',
        KeyR => 'r',
        KeyS => 's',
        KeyT => 't',
        KeyU => 'u',
        KeyV => 'v',
        KeyW => 'w',
        KeyX => 'x',
        KeyY => 'y',
        KeyZ => 'z',
        Digit0 => '0',
        Digit1 => '1',
        Digit2 => '2',
        Digit3 => '3',
        Digit4 => '4',
        Digit5 => '5',
        Digit6 => '6',
        Digit7 => '7',
        Digit8 => '8',
        Digit9 => '9',
        Minus => '-',
        Equal => '=',
        BracketLeft => '[',
        BracketRight => ']',
        Backslash => '\\',
        Semicolon => ';',
        Quote => '\'',
        Comma => ',',
        Period => '.',
        Slash => '/',
        Backquote => '`',
        _ => return None,
    };
    Some(c)
}

fn map_key(ev: &winit::event::KeyEvent) -> Key {
    match &ev.logical_key {
        WKey::Named(n) => map_named(n),
        WKey::Character(_) | WKey::Dead(_) | WKey::Unidentified(_) => {
            let base = ev.key_without_modifiers();
            let ch = match &base {
                WKey::Character(s) => s.chars().next(),
                WKey::Named(n) => return map_named(n),
                _ => None,
            };
            let phys = match ev.physical_key {
                PhysicalKey::Code(c) => physical_char(c),
                PhysicalKey::Unidentified(_) => None,
            };
            match ch {
                Some(' ') => Key::Space,
                Some(c) if c.is_ascii() => Key::Char(c.to_ascii_lowercase()),
                Some(c) => phys
                    .map(Key::Char)
                    .unwrap_or_else(|| Key::Char(c.to_lowercase().next().unwrap_or(c))),
                None => phys.map(Key::Char).unwrap_or(Key::Unknown),
            }
        }
    }
}

#[cfg(test)]
mod present_tests {
    use super::*;

    #[test]
    fn window_change_owes_three_full_presents_even_with_no_damage() {
        let mut owed = FULL_PRESENT_FRAMES; // what resize / un-occlude / focus / scale set
        for _ in 0..FULL_PRESENT_FRAMES {
            assert_eq!(present_plan(true, &mut owed, false), PresentPlan::Full);
        }
        assert_eq!(owed, 0);
        // Then back to normal: partial damage, or nothing at all.
        assert_eq!(present_plan(false, &mut owed, false), PresentPlan::Partial);
        assert_eq!(present_plan(true, &mut owed, false), PresentPlan::Skip);
    }

    #[test]
    fn idle_steady_state_presents_nothing() {
        let mut owed = 0;
        for _ in 0..1000 {
            assert_eq!(present_plan(true, &mut owed, false), PresentPlan::Skip);
        }
        assert_eq!(owed, 0, "nothing re-arms the counter by itself");
    }

    #[test]
    fn debug_knob_forces_full_damage_and_keeps_the_counter() {
        let mut owed = 2;
        assert_eq!(present_plan(true, &mut owed, true), PresentPlan::Full);
        assert_eq!(present_plan(false, &mut owed, true), PresentPlan::Full);
        assert_eq!(owed, 2);
    }

    #[test]
    fn full_present_frames_with_real_damage_are_still_full() {
        let mut owed = 1;
        assert_eq!(present_plan(false, &mut owed, false), PresentPlan::Full);
        assert_eq!(present_plan(false, &mut owed, false), PresentPlan::Partial);
    }
}

/// The Windows big (taskbar, Alt-Tab) icon: the executable's icon resource at 256 px, else the
/// RGBA `taskbar_icon`, else the small `icon`. Failures are logged, never fatal.
#[cfg(windows)]
fn big_icon(c: &WindowConfig) -> Option<winit::window::Icon> {
    use winit::platform::windows::IconExtWindows;
    if let Some(ord) = c.icon_resource {
        match winit::window::Icon::from_resource(ord, Some(winit::dpi::PhysicalSize::new(256, 256))) {
            Ok(i) => return Some(i),
            Err(e) => log::warn!("taskbar icon resource {ord}: {e}"),
        }
    }
    let (w, h, rgba) = c.taskbar_icon.as_ref().or(c.icon.as_ref())?;
    match winit::window::Icon::from_rgba(rgba.clone(), *w, *h) {
        Ok(i) => Some(i),
        Err(e) => {
            log::warn!("taskbar icon: {e}");
            None
        }
    }
}

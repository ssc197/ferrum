//! ferrum-gfx: window, renderers (GPU via wgpu, or a CPU software rasterizer), text
//! shaping, input events, clipboard and small UI helpers for the Ferrum editor.
//!
//! Model: the app implements [`AppHandler`]; on each requested redraw it paints a fresh
//! [`Scene`] (rects, rounded rects, borders, shadows, lines, text, images, clips,
//! layers). The loop sleeps in `ControlFlow::Wait` when idle. The backend is chosen by
//! [`WindowConfig::backend`] / `FERRUM_RENDERER` (see [`Backend`]); the software backend
//! repaints only the 64×64 tiles whose content changed between frames.

mod app;
mod backend;
mod clipboard;
pub mod clipimage;
mod draw;
pub mod fonts;
pub mod geometry;
mod gpu_info;
mod headless;
pub mod input;
#[cfg(feature = "gpu")]
mod renderer;
pub mod scene;
pub mod software;
pub mod text;
pub mod ui;

pub use app::{AppHandler, Cx, FrameCheck, FrameTimings, NativeWindow, PresentPlan, Waker, WindowConfig, present_plan, run};
pub use backend::{Backend, RendererInfo, RendererSource, choose, redact_paths};
pub use geometry::{Color, Point, Rect, Size};
pub use headless::{Headless, RgbaImage, render_to_png};
pub use input::{CursorIcon, Event, Key, Keystroke, KeystrokeParseError, Modifiers, MouseButton, key_press_text};
pub use gpu_info::{GpuInfo, RenderStats};
pub use scene::{Image, Painted, RectStyle, Scene, ring_strips};
pub use software::{PixelRect, SoftwareRenderer, SoftwareStats};
pub use text::{
    FontId, FontSpec, MonoMetrics, ShapedLine, TextConfig, TextStats, TextStyle, TextSystem, is_pua,
};

/// True when this build contains the wgpu renderer (the `gpu` cargo feature).
pub const GPU_BUILD: bool = cfg!(feature = "gpu");

/// Default text contrast boost shared by both renderers.
pub(crate) const DEFAULT_TEXT_CONTRAST: f32 = 0.6;

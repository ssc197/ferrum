//! The renderer setting `ferrum.window.renderer` (`"auto"` | `"cpu"` | `"gpu"`).
//!
//! A user setting only: it is read from the user's settings file, never from a folder's
//! `.vscode/settings.json` (a repository must not make Ferrum load a graphics driver), and
//! it is read once at the start, from the settings `main` already loads for the window's theme.
//! The decision itself (the environment variable `FERRUM_RENDERER`, then the setting, then
//! `auto`; the fallback to the CPU renderer) is `ferrum_gfx::RendererInfo`. A change while
//! running takes effect at the next start: [`Renderer::settings_changed`] says so once.

use ferrum_gfx::{Backend, RendererInfo, RendererSource};
use ferrum_workspace::Settings;
use serde_json::{Value, json};

pub const SETTING: &str = "ferrum.window.renderer";

/// Shown once, after the window is up, when the GPU renderer was asked for (setting or
/// `FERRUM_RENDERER`) and the CPU renderer is used. No path, no driver text.
pub const FALLBACK_NOTICE: &str = "The GPU renderer could not start. Ferrum is using the CPU renderer.";

/// Shown once per change of the setting in a running window.
pub const CHANGE_NOTICE: &str = "The renderer changes the next time Ferrum starts.";

/// The setting as the renderer takes it: `cpu`, `gpu`, `auto`; absent or invalid is `auto`
/// (an invalid value is logged here and marked by the Settings editor).
pub fn configured(settings: &Settings) -> Backend {
    match settings.renderer_setting() {
        None => Backend::Auto,
        Some(v) => Backend::from_setting(&v).unwrap_or_else(|| {
            log::warn!("{SETTING} is not auto, cpu or gpu; using auto");
            Backend::Auto
        }),
    }
}

/// "Renderer: CPU" / "Renderer: GPU" with what decided it (the About line).
pub fn about_line(info: RendererInfo) -> String {
    let name = if info.backend == Backend::Gpu { "GPU" } else { "CPU" };
    let why = if info.fell_back {
        " (the GPU renderer could not start)"
    } else {
        match info.source {
            RendererSource::Auto => " (chosen automatically)",
            RendererSource::Env => " (set by FERRUM_RENDERER)",
            RendererSource::Setting => "",
        }
    };
    format!("Renderer: {name}{why}")
}

/// dump-state `/renderer`: the active backend and what decided it. No paths.
pub fn dump(info: RendererInfo) -> Value {
    json!({
        "backend": if info.backend == Backend::Gpu { "gpu" } else { "cpu" },
        "decidedBy": info.decided_by(),
    })
}

/// Whether a change of the setting deserves the "next start" notice: the environment
/// variable does not decide (it would win anyway), and the new value would give another
/// renderer than the one in use.
pub fn change_needs_notice(active: RendererInfo, new: Backend, env: Option<Backend>) -> bool {
    env.is_none() && RendererInfo::decide(new, None).backend != active.backend
}

/// The window's renderer: what runs, and the setting as last seen.
pub struct Renderer {
    pub info: RendererInfo,
    seen: Backend,
}

impl Renderer {
    pub fn new(info: RendererInfo, settings: &Settings) -> Renderer {
        Renderer { info, seen: configured_quiet(settings) }
    }

    /// The setting may have changed: `Some(notice)` once for a change that needs a restart.
    /// Not at the start (the value is taken in [`Renderer::new`]), not for the same value.
    pub fn settings_changed(&mut self, settings: &Settings) -> Option<&'static str> {
        let now = configured_quiet(settings);
        if now == self.seen {
            return None;
        }
        self.seen = now;
        change_needs_notice(self.info, now, Backend::from_env()).then_some(CHANGE_NOTICE)
    }
}

/// [`configured`] without the log line (called on every settings reload).
fn configured_quiet(settings: &Settings) -> Backend {
    settings.renderer_setting().and_then(|v| Backend::from_setting(&v)).unwrap_or(Backend::Auto)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(backend: Backend, source: RendererSource, fell_back: bool) -> RendererInfo {
        RendererInfo { backend, source, fell_back }
    }

    #[test]
    fn the_about_line_names_the_renderer_and_what_decided() {
        assert_eq!(about_line(info(Backend::Software, RendererSource::Auto, false)), "Renderer: CPU (chosen automatically)");
        assert_eq!(about_line(info(Backend::Gpu, RendererSource::Auto, false)), "Renderer: GPU (chosen automatically)");
        assert_eq!(about_line(info(Backend::Software, RendererSource::Env, false)), "Renderer: CPU (set by FERRUM_RENDERER)");
        assert_eq!(about_line(info(Backend::Gpu, RendererSource::Setting, false)), "Renderer: GPU");
        assert_eq!(about_line(info(Backend::Software, RendererSource::Setting, false)), "Renderer: CPU");
        assert_eq!(about_line(info(Backend::Software, RendererSource::Setting, true)), "Renderer: CPU (the GPU renderer could not start)");
    }

    #[test]
    fn a_change_to_the_renderer_in_use_needs_no_notice() {
        let cpu = info(Backend::Software, RendererSource::Setting, false);
        assert!(!change_needs_notice(cpu, Backend::Software, None));
        assert!(change_needs_notice(cpu, Backend::Gpu, None));
        // The environment variable decides: the setting would change nothing.
        assert!(!change_needs_notice(cpu, Backend::Gpu, Some(Backend::Software)));
        // The GPU renderer asked for and not started: setting cpu is what runs already.
        let fell = info(Backend::Software, RendererSource::Setting, true);
        assert!(!change_needs_notice(fell, Backend::Software, None));
    }
}

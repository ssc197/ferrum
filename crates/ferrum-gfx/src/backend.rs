//! Renderer backend selection.

/// Which renderer draws the window (or the offscreen image).
///
/// The environment variable `FERRUM_RENDERER=gpu|software|auto` overrides the value
/// configured in [`crate::WindowConfig::backend`] / [`crate::Headless::with_backend`]
/// (which the editor fills from the user setting `ferrum.window.renderer`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Backend {
    /// Pick per machine (see [`Backend::auto_detect`]).
    #[default]
    Auto,
    /// wgpu (Vulkan / GL). Falls back to software if no adapter can be created.
    Gpu,
    /// CPU rasterizer presented through shared memory; never loads a GPU driver.
    Software,
}

impl Backend {
    /// Parse `gpu`, `software` (`sw`, `cpu`) or `auto`.
    pub fn parse(s: &str) -> Option<Backend> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "" => Some(Backend::Auto),
            "gpu" | "wgpu" | "hw" | "hardware" => Some(Backend::Gpu),
            "software" | "sw" | "cpu" | "soft" => Some(Backend::Software),
            _ => None,
        }
    }

    /// The user setting `ferrum.window.renderer`: exactly `auto`, `cpu` or `gpu` (the
    /// environment variable keeps its own words, see [`Backend::parse`]). Anything else is
    /// `None`: the caller treats it as `auto`.
    pub fn from_setting(s: &str) -> Option<Backend> {
        match s {
            "auto" => Some(Backend::Auto),
            "cpu" => Some(Backend::Software),
            "gpu" => Some(Backend::Gpu),
            _ => None,
        }
    }

    /// `FERRUM_RENDERER`, if set to a valid value.
    pub fn from_env() -> Option<Backend> {
        let v = std::env::var("FERRUM_RENDERER").ok()?;
        let b = Backend::parse(&v);
        if b.is_none() {
            log::warn!("unknown FERRUM_RENDERER={v:?} (expected gpu|software|auto)");
        }
        b
    }

    /// The concrete backend to use: the env override if any, else `self`, with `Auto`
    /// resolved by [`Backend::auto_detect`]. Never returns `Auto`.
    pub fn resolve(self) -> Backend {
        self.resolve_with(Backend::from_env())
    }

    /// [`Backend::resolve`] with the environment override passed in. In a build without the
    /// `gpu` feature a `Gpu` result becomes `Software` (logged once).
    pub(crate) fn resolve_with(self, env: Option<Backend>) -> Backend {
        let asked = env.unwrap_or(self);
        let b = match asked {
            Backend::Auto => Backend::auto_detect(),
            b => b,
        };
        if b == Backend::Gpu && !crate::GPU_BUILD {
            static WARNED: std::sync::Once = std::sync::Once::new();
            // Warn only when the GPU was asked for; `Auto` picking it is normal.
            WARNED.call_once(|| {
                if asked == Backend::Gpu {
                    log::warn!("this build has no GPU renderer; using the CPU renderer");
                } else {
                    log::info!("this build has no GPU renderer; using the CPU renderer");
                }
            });
            return Backend::Software;
        }
        b
    }

    /// Decide from cheap signals only — no GPU driver is loaded:
    ///
    /// * WSL (`/dev/dxg` exists): **software**. The only hardware path is Mesa's D3D12
    ///   Gallium driver over GL. Measured with the editor (1280x800): GPU 180 MB RSS
    ///   (124 MB driver libraries: gallium, d3d12, two LLVM copies, the Intel shader
    ///   compiler; 47 MB anonymous) and ~110 ms to the first frame, versus 30 MB RSS and
    ///   ~27 ms with the software renderer, whose damage-tracked typing/caret frames
    ///   rasterize in well under a millisecond (full 1280x800 frames in ~1 ms).
    /// * `LIBGL_ALWAYS_SOFTWARE` set, or no DRM render node (`/dev/dri/renderD*`): the GPU
    ///   path would only reach llvmpipe/lavapipe (a software rasterizer that costs more
    ///   memory than ours): **software**.
    /// * Windows: **software** (presented through GDI by softbuffer). The rule is that
    ///   the CPU path must always work and a GPU is never required; until measurements on
    ///   Windows show the GPU path is cheaper in memory and first-frame time, `Auto` keeps the
    ///   path that loads no driver. `FERRUM_RENDERER=gpu` opts in.
    /// * Otherwise (native Linux driver, macOS): **gpu**.
    pub fn auto_detect() -> Backend {
        if cfg!(windows) {
            return Backend::Software;
        }
        if cfg!(target_os = "linux") {
            if std::path::Path::new("/dev/dxg").exists() {
                return Backend::Software;
            }
            if std::env::var_os("LIBGL_ALWAYS_SOFTWARE").is_some_and(|v| v != "0") {
                return Backend::Software;
            }
            let has_render_node = std::fs::read_dir("/dev/dri")
                .map(|d| {
                    d.flatten()
                        .any(|e| e.file_name().to_string_lossy().starts_with("renderD"))
                })
                .unwrap_or(false);
            if !has_render_node {
                return Backend::Software;
            }
        }
        Backend::Gpu
    }
}

/// What decided the renderer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RendererSource {
    /// Nobody asked for one (or `auto` was): Ferrum chose by the machine.
    #[default]
    Auto,
    /// The user setting `ferrum.window.renderer` (or [`crate::WindowConfig::backend`]).
    Setting,
    /// The environment variable `FERRUM_RENDERER`.
    Env,
}

impl RendererSource {
    pub fn name(self) -> &'static str {
        match self {
            RendererSource::Auto => "auto",
            RendererSource::Setting => "setting",
            RendererSource::Env => "env",
        }
    }
}

/// The renderer a window asked for and how: environment variable first, then the setting,
/// then `auto`. Pure. `source` is `Auto` whenever the winner is `Auto`.
pub fn choose(env: Option<Backend>, setting: Option<Backend>) -> (Backend, RendererSource) {
    let asked = env.or(setting).unwrap_or(Backend::Auto);
    let source = if asked == Backend::Auto {
        RendererSource::Auto
    } else if env.is_some() {
        RendererSource::Env
    } else {
        RendererSource::Setting
    };
    (asked, source)
}

/// The renderer in use and what decided it (`Cx::renderer`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RendererInfo {
    /// `Gpu` or `Software`, never `Auto`.
    pub backend: Backend,
    pub source: RendererSource,
    /// The GPU renderer was wanted (or picked by `auto`) and the CPU renderer is used instead.
    pub fell_back: bool,
}

impl Default for RendererInfo {
    fn default() -> Self {
        RendererInfo { backend: Backend::Software, source: RendererSource::Auto, fell_back: false }
    }
}

impl RendererInfo {
    /// The decision before any window exists: `config` (the setting) and `env`. A GPU that was
    /// asked for in a build without the GPU renderer is already a fallback.
    pub fn decide(config: Backend, env: Option<Backend>) -> RendererInfo {
        let (asked, source) = choose(env, Some(config));
        let backend = config.resolve_with(env);
        RendererInfo { backend, source, fell_back: asked == Backend::Gpu && backend == Backend::Software }
    }

    /// The GPU renderer could not start: the CPU renderer is used.
    pub fn gpu_failed(self) -> RendererInfo {
        RendererInfo { backend: Backend::Software, fell_back: self.fell_back || self.backend == Backend::Gpu, ..self }
    }

    /// Tell the user: the GPU renderer was asked for by the setting or the environment and
    /// the CPU renderer is used. Never when `auto` picked.
    pub fn announce_fallback(&self) -> bool {
        self.fell_back && self.source != RendererSource::Auto
    }

    /// `auto`, `setting`, `env` or `fallback` (dump-state).
    pub fn decided_by(&self) -> &'static str {
        if self.fell_back { "fallback" } else { self.source.name() }
    }
}

/// Does `w` start a path: after an optional opening quote or bracket, `/`, `\`, `~/`, `./`,
/// `../`, or a drive letter with `:\` or `:/`?
fn starts_path(w: &str) -> bool {
    let w = w.trim_start_matches(['"', '\'', '(', '[', '<']);
    let b = w.as_bytes();
    w.starts_with(['/', '\\']) || w.starts_with("~/") || w.starts_with("./") || w.starts_with("../") || (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/'))
}

/// `reason` with its first path, and everything after it, replaced by one `<path>` (log lines
/// carry no paths; a path may contain spaces, so no word after its start can be told apart, and
/// the text that follows a path is lost too). A word with a slash in the middle ("Vulkan/GL")
/// is not a path and stays; the whitespace before the path is kept as it is.
pub fn redact_paths(reason: &str) -> String {
    let mut pos = 0;
    for w in reason.split_whitespace() {
        let start = pos + reason[pos..].find(w).unwrap_or(0);
        if starts_path(w) {
            return format!("{}<path>", &reason[..start]);
        }
        pos = start + w.len();
    }
    reason.to_string()
}

/// Tests only (debug builds): `FERRUM_TEST_GPU_FAIL=1` makes every GPU start fail before any
/// driver is touched, so a test can reach the fallback on a machine that has a GPU.
#[cfg(all(debug_assertions, feature = "gpu"))]
pub(crate) fn test_gpu_failure() -> Option<&'static str> {
    std::env::var_os("FERRUM_TEST_GPU_FAIL").is_some_and(|v| v == "1").then_some("GPU start switched off for tests")
}
#[cfg(all(not(debug_assertions), feature = "gpu"))]
pub(crate) fn test_gpu_failure() -> Option<&'static str> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_names() {
        assert_eq!(Backend::parse("GPU"), Some(Backend::Gpu));
        assert_eq!(Backend::parse(" software "), Some(Backend::Software));
        assert_eq!(Backend::parse("auto"), Some(Backend::Auto));
        assert_eq!(Backend::parse("metal"), None);
        assert_ne!(Backend::auto_detect(), Backend::Auto);
    }

    #[test]
    fn the_setting_takes_exactly_auto_cpu_gpu() {
        assert_eq!(Backend::from_setting("auto"), Some(Backend::Auto));
        assert_eq!(Backend::from_setting("cpu"), Some(Backend::Software));
        assert_eq!(Backend::from_setting("gpu"), Some(Backend::Gpu));
        // The environment variable keeps its own words; the setting does not.
        for bad in ["software", "sw", "CPU", "Gpu", " gpu", "", "metal", "wgpu"] {
            assert_eq!(Backend::from_setting(bad), None, "{bad:?}");
        }
        assert_eq!(Backend::parse("software"), Some(Backend::Software));
    }

    #[test]
    fn the_environment_beats_the_setting_which_beats_auto() {
        use RendererSource::{Auto, Env, Setting};
        let all = [None, Some(Backend::Auto), Some(Backend::Gpu), Some(Backend::Software)];
        for env in all {
            for set in all {
                let (asked, src) = choose(env, set);
                let want = env.or(set).unwrap_or(Backend::Auto);
                assert_eq!(asked, want, "env {env:?} setting {set:?}");
                let want_src = if want == Backend::Auto { Auto } else if env.is_some() { Env } else { Setting };
                assert_eq!(src, want_src, "env {env:?} setting {set:?}");
            }
        }
        assert_eq!(choose(Some(Backend::Software), Some(Backend::Gpu)), (Backend::Software, Env));
        assert_eq!(choose(None, Some(Backend::Gpu)), (Backend::Gpu, Setting));
        assert_eq!(choose(None, None), (Backend::Auto, Auto));
        // An invalid setting is "no setting" to the caller (None): auto.
        assert_eq!(choose(None, Backend::from_setting("bogus")), (Backend::Auto, Auto));
    }

    #[test]
    fn a_failed_gpu_start_is_a_fallback_and_only_a_user_choice_is_announced() {
        let gpu_asked = RendererInfo::decide(Backend::Gpu, None);
        assert_eq!(gpu_asked.source, RendererSource::Setting);
        let failed = gpu_asked.gpu_failed();
        assert_eq!(failed.backend, Backend::Software);
        assert!(failed.fell_back && failed.announce_fallback());
        assert_eq!(failed.decided_by(), "fallback");
        // The environment asked for it: announced too.
        let env = RendererInfo::decide(Backend::Software, Some(Backend::Gpu)).gpu_failed();
        assert!(env.announce_fallback());
        // Auto picked the GPU and it failed: a fallback, but nobody asked: no notice.
        let auto = RendererInfo { backend: Backend::Gpu, source: RendererSource::Auto, fell_back: false }.gpu_failed();
        assert!(auto.fell_back && !auto.announce_fallback());
        // Auto picking the CPU, or the CPU asked for: nothing.
        assert!(!RendererInfo::decide(Backend::Auto, None).announce_fallback());
        assert!(!RendererInfo::decide(Backend::Software, None).announce_fallback());
    }

    #[test]
    fn a_build_without_the_gpu_renderer_counts_as_a_failed_gpu_start() {
        let i = RendererInfo::decide(Backend::Gpu, None);
        if crate::GPU_BUILD {
            assert_eq!((i.backend, i.fell_back), (Backend::Gpu, false));
        } else {
            assert_eq!((i.backend, i.fell_back), (Backend::Software, true));
            assert!(i.announce_fallback());
        }
    }

    #[test]
    fn logged_reasons_carry_no_paths() {
        let keep = "no Vulkan/GL adapter (wgpu/gles, n/a, and/or): failed";
        assert_eq!(redact_paths(keep), keep);
        assert_eq!(redact_paths("no adapter  found"), "no adapter  found", "whitespace kept");
        let r = redact_paths("cannot open /home/Jane Q Doe/x now");
        assert_eq!(r, "cannot open <path>");
        let r = redact_paths("load error: C:\\Users\\John Smith\\x.dll failed");
        assert!(!r.contains("John") && !r.contains("Smith") && !r.contains("Users") && r.starts_with("load error: "), "{r}");
        let r = redact_paths("open \\\\wsl.localhost\\Ubuntu\\home\\a b\\c");
        assert_eq!(r, "open <path>");
        let r = redact_paths("\"/usr/lib/x.so\": not found");
        assert_eq!(r, "<path>");
        assert_eq!(redact_paths("see ~/lib and ./x and ../y"), "see <path>");
        assert_eq!(redact_paths("d:/tmp/z"), "<path>");
    }

    #[test]
    #[cfg(not(feature = "gpu"))]
    fn without_the_gpu_feature_gpu_resolves_to_software() {
        assert_eq!(Backend::Gpu.resolve_with(None), Backend::Software);
        assert_eq!(Backend::Auto.resolve_with(Some(Backend::Gpu)), Backend::Software);
    }

    #[test]
    #[cfg(feature = "gpu")]
    fn with_the_gpu_feature_gpu_stays_gpu() {
        assert_eq!(Backend::Gpu.resolve_with(None), Backend::Gpu);
    }
}

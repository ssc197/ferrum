//! Renderer backend selection.

/// Which renderer draws the window (or the offscreen image).
///
/// The environment variable `FERRUM_RENDERER=gpu|software|auto` overrides the value
/// configured in [`crate::WindowConfig::backend`] / [`crate::Headless::with_backend`].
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

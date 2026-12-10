//! Offscreen rendering of the exact same Scene/renderer path used on screen, for
//! visual tests and screenshots. Works with both backends; the software backend needs
//! no GPU at all.

use crate::app::Cx;
use crate::backend::{Backend, RendererInfo};
use crate::geometry::Size;
use crate::gpu_info::GpuInfo;
#[cfg(feature = "gpu")]
use crate::renderer::{self, Gpu, Renderer};
use crate::scene::Scene;
use crate::software::{SoftwareRenderer, SoftwareStats};
use crate::text::{TextConfig, TextSystem};
use anyhow::{Context as _, Result};
use std::path::Path;

/// An RGBA8 sRGB image (straight alpha), row-major.
#[derive(Clone, Debug)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl RgbaImage {
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        [
            self.data[i],
            self.data[i + 1],
            self.data[i + 2],
            self.data[i + 3],
        ]
    }

    pub fn save_png(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let file =
            std::fs::File::create(path).with_context(|| format!("create {}", path.display()))?;
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), self.width, self.height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        let mut w = enc.write_header().context("png header")?;
        w.write_image_data(&self.data).context("png data")?;
        Ok(())
    }
}

/// Synthetic adapter description reported by the software backend.
pub(crate) fn software_info() -> GpuInfo {
    GpuInfo {
        name: "ferrum software rasterizer".into(),
        backend: "Software".into(),
        device_type: "Cpu".into(),
        driver: format!(
            "{} raster threads max",
            std::thread::available_parallelism()
                .map(|n| n.get().min(4))
                .unwrap_or(1)
        ),
        software: true,
    }
}

#[cfg(feature = "gpu")]
struct GpuEngine {
    // Field order is drop order: GPU resources before the device/instance.
    renderer: Renderer,
    gpu: Gpu,
}

enum Engine {
    #[cfg(feature = "gpu")]
    Gpu(Box<GpuEngine>),
    Software {
        renderer: Box<SoftwareRenderer>,
        fb: Vec<u32>,
        /// RGBA copy of `fb`, updated only where tiles were repainted.
        rgba: Vec<u8>,
        size: (u32, u32),
    },
}

/// A reusable offscreen renderer (renderer + text system + offscreen `Cx`).
pub struct Headless {
    engine: Engine,
    scene: Scene,
    cx: Cx,
    info: GpuInfo,
    backend: Backend,
}

impl Headless {
    /// Offscreen renderer using the configured backend (`FERRUM_RENDERER`, else auto).
    pub fn new(text: TextConfig) -> Result<Self> {
        Self::with_backend(text, Backend::Auto)
    }

    /// Offscreen renderer with an explicit backend (`FERRUM_RENDERER` still overrides).
    /// A GPU that cannot be initialized falls back to the software renderer.
    pub fn with_backend(text: TextConfig, backend: Backend) -> Result<Self> {
        let mut renderer = RendererInfo::decide(backend, Backend::from_env());
        let resolved = renderer.backend;
        #[cfg(feature = "gpu")]
        let (engine, info) = {
            let mut engine = None;
            let mut info = software_info();
            if resolved == Backend::Gpu {
                if let Some(why) = crate::backend::test_gpu_failure() {
                    log::warn!("GPU unavailable ({why}); using the CPU renderer");
                } else {
                    renderer::prepare_env();
                    match renderer::create_gpu(None, None) {
                        Ok((gpu, _)) => {
                            let renderer = Renderer::new(
                                &gpu.device,
                                &gpu.queue,
                                wgpu::TextureFormat::Rgba8Unorm,
                            );
                            info = gpu.info.clone();
                            engine = Some(Engine::Gpu(Box::new(GpuEngine { renderer, gpu })));
                        }
                        Err(e) => log::warn!("GPU unavailable ({}); using the software renderer", crate::backend::redact_paths(&format!("{e:#}"))),
                    }
                }
            }
            (engine, info)
        };
        // `resolve` never returns `Gpu` in this build.
        #[cfg(not(feature = "gpu"))]
        let (engine, info): (Option<Engine>, GpuInfo) = {
            debug_assert_ne!(resolved, Backend::Gpu);
            (None, software_info())
        };
        let engine = engine.unwrap_or_else(|| Engine::Software {
            renderer: Box::new(SoftwareRenderer::new()),
            fb: Vec::new(),
            rgba: Vec::new(),
            size: (0, 0),
        });
        let backend = match engine {
            #[cfg(feature = "gpu")]
            Engine::Gpu(_) => Backend::Gpu,
            Engine::Software { .. } => Backend::Software,
        };
        if backend != resolved {
            renderer = renderer.gpu_failed();
        }
        let ts = TextSystem::new(text);
        let mut cx = Cx::offscreen_with(ts, Size::new(800.0, 600.0), 1.0);
        cx.set_gpu_info(info.clone());
        cx.set_renderer(RendererInfo { backend, ..renderer });
        Ok(Self {
            engine,
            scene: Scene::new(Size::new(800.0, 600.0), 1.0),
            cx,
            info,
            backend,
        })
    }

    /// Adapter in use (a synthetic "software rasterizer" entry for the software backend).
    pub fn gpu_info(&self) -> &GpuInfo {
        &self.info
    }

    /// The backend actually in use (`Gpu` or `Software`, never `Auto`).
    pub fn backend(&self) -> Backend {
        self.backend
    }

    /// Damage/timing statistics of the last software render (None on the GPU backend).
    pub fn software_stats(&self) -> Option<&SoftwareStats> {
        match &self.engine {
            Engine::Software { renderer, .. } => Some(renderer.stats()),
            #[cfg(feature = "gpu")]
            Engine::Gpu(_) => None,
        }
    }

    /// The offscreen context (text system; wakes and timers can be pumped manually, see
    /// [`Cx::offscreen`]).
    pub fn cx(&mut self) -> &mut Cx {
        &mut self.cx
    }

    /// Render `size` logical px at `scale`; `build` paints the scene.
    pub fn render(
        &mut self,
        size: Size,
        scale: f32,
        build: impl FnOnce(&mut Scene, &mut Cx),
    ) -> Result<RgbaImage> {
        let w = (size.w * scale).round().max(1.0) as u32;
        let h = (size.h * scale).round().max(1.0) as u32;
        self.cx.set_viewport(size, scale);
        self.scene.clear(size, scale);
        build(&mut self.scene, &mut self.cx);
        let t0 = std::time::Instant::now();
        let text = self.cx.text();
        let data = match &mut self.engine {
            #[cfg(feature = "gpu")]
            Engine::Gpu(g) => {
                let GpuEngine { renderer, gpu } = &mut **g;
                renderer::render_offscreen(gpu, renderer, &self.scene, text, w, h)?
            }
            Engine::Software {
                renderer,
                fb,
                rgba,
                size,
            } => {
                // One retained framebuffer: unchanged tiles are not re-rasterized (or
                // re-converted to RGBA).
                let age = if *size == (w, h) { 1 } else { 0 };
                if *size != (w, h) {
                    fb.clear();
                    fb.resize((w * h) as usize, 0);
                    rgba.clear();
                    rgba.resize((w * h * 4) as usize, 0);
                    *size = (w, h);
                }
                renderer.render(&self.scene, text, fb, w, h, age);
                for r in renderer.repainted() {
                    crate::software::to_rgba_region(fb, rgba, w as usize, *r);
                }
                rgba.clone()
            }
        };
        log::debug!("offscreen render {w}x{h} in {:?}", t0.elapsed());
        Ok(RgbaImage {
            width: w,
            height: h,
            data,
        })
    }
}

#[cfg(feature = "gpu")]
impl Drop for Headless {
    fn drop(&mut self) {
        if let Engine::Gpu(g) = &self.engine {
            let _ = g.gpu.device.poll(wgpu::PollType::wait_indefinitely());
        }
    }
}

/// Render a scene offscreen and write it as a PNG (backend from `FERRUM_RENDERER`/auto).
pub fn render_to_png(
    size: Size,
    scale: f32,
    path: impl AsRef<Path>,
    build: impl FnOnce(&mut Scene, &mut Cx),
) -> Result<GpuInfo> {
    let mut h = Headless::new(TextConfig::default())?;
    let img = h.render(size, scale, build)?;
    img.save_png(path)?;
    Ok(h.gpu_info().clone())
}

//! wgpu renderer: one instanced SDF quad pipeline + one instanced glyph/image pipeline,
//! per-instance clip rects (no draw-call splits on clip changes), growable glyph atlases.
//! Geometry comes from [`crate::draw`], shared with the software rasterizer.

use crate::draw::{Draw, flatten};
use crate::geometry::Color;
use crate::scene::Scene;
use crate::text::TextSystem;
use anyhow::{Context as _, Result};
use bytemuck::{Pod, Zeroable};
use cosmic_text::{CacheKey, SwashContent};
use std::collections::HashMap;

// ------------------------------------------------------------------ GPU selection

/// Information about the GPU adapter in use.
#[derive(Clone, Debug)]
pub struct GpuInfo {
    pub name: String,
    pub backend: String,
    pub device_type: String,
    pub driver: String,
    /// True for CPU rasterizers (llvmpipe, lavapipe, WARP).
    pub software: bool,
}

impl std::fmt::Display for GpuInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} ({}, {}{})",
            self.name,
            self.backend,
            self.device_type,
            if self.driver.is_empty() {
                String::new()
            } else {
                format!(", {}", self.driver)
            }
        )
    }
}

/// Field order is drop order: device/queue must go before the instance (EGL teardown
/// with a live context segfaults on Mesa).
pub(crate) struct Gpu {
    pub queue: wgpu::Queue,
    pub device: wgpu::Device,
    pub adapter: wgpu::Adapter,
    pub info: GpuInfo,
    /// Kept alive for the surface's lifetime; dropped last.
    pub _instance: wgpu::Instance,
}

pub(crate) fn is_wsl() -> bool {
    std::path::Path::new("/dev/dxg").exists()
}

/// Number of threads in this process (Linux), if known.
fn thread_count() -> Option<usize> {
    std::fs::read_dir("/proc/self/task").ok().map(|d| d.count())
}

/// On WSL the GPU is reachable only via Mesa's D3D12 Gallium driver, which Mesa does not
/// pick by default (it falls back to llvmpipe) and which can only be selected through the
/// `GALLIUM_DRIVER` environment variable (there is no EGL attribute for it).
///
/// `setenv` is not thread-safe, so the variable is only set while this process has a
/// single thread: `run()` calls this first thing, before this crate spawns any thread.
/// Call `ferrum_gfx::run` (or create a GPU `Headless`) before spawning threads of your
/// own, or export `GALLIUM_DRIVER=d3d12` yourself; otherwise a warning is logged and the
/// GPU path may end up on llvmpipe. The software backend never needs this.
pub(crate) fn prepare_env() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if !is_wsl() || std::env::var_os("GALLIUM_DRIVER").is_some() {
            return;
        }
        match thread_count() {
            Some(1) => {
                // SAFETY: the process has exactly one thread (this one), so no other
                // thread can read or write the environment concurrently.
                unsafe { std::env::set_var("GALLIUM_DRIVER", "d3d12") };
                log::info!("WSL detected: GALLIUM_DRIVER=d3d12");
            }
            n => log::warn!(
                "WSL detected but {} threads exist: not setting GALLIUM_DRIVER=d3d12 \
                 (export it before launch, or start ferrum_gfx before spawning threads)",
                n.map_or("unknown".to_string(), |n| n.to_string())
            ),
        }
    });
}

fn backend_plan() -> Vec<wgpu::Backends> {
    if let Ok(v) = std::env::var("FERRUM_BACKEND") {
        match v.to_ascii_lowercase().as_str() {
            "gl" | "gles" | "opengl" => return vec![wgpu::Backends::GL],
            "vulkan" | "vk" => return vec![wgpu::Backends::VULKAN],
            _ => log::warn!("unknown FERRUM_BACKEND={v}, using defaults"),
        }
    }
    if is_wsl() {
        // GL (-> D3D12) first: Vulkan on WSL is usually only llvmpipe, and initializing it
        // pulls a large software rasterizer into memory.
        vec![wgpu::Backends::GL, wgpu::Backends::VULKAN]
    } else {
        vec![wgpu::Backends::VULKAN, wgpu::Backends::GL]
    }
}

fn rank(t: wgpu::DeviceType) -> u32 {
    match t {
        wgpu::DeviceType::DiscreteGpu => 4,
        wgpu::DeviceType::IntegratedGpu => 3,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Other => 1,
        wgpu::DeviceType::Cpu => 0,
    }
}

fn is_software(info: &wgpu::AdapterInfo) -> bool {
    let n = info.name.to_ascii_lowercase();
    info.device_type == wgpu::DeviceType::Cpu
        || n.contains("llvmpipe")
        || n.contains("lavapipe")
        || n.contains("softpipe")
        || n.contains("swiftshader")
}

fn instance_flags() -> wgpu::InstanceFlags {
    if std::env::var_os("FERRUM_GPU_DEBUG").is_some() {
        wgpu::InstanceFlags::debugging()
    } else {
        wgpu::InstanceFlags::empty()
    }
}

pub(crate) type DisplayHandle = Box<dyn wgpu::wgt::WgpuHasDisplayHandle>;
pub(crate) type SurfaceFactory<'a> = &'a dyn Fn(&wgpu::Instance) -> Option<wgpu::Surface<'static>>;

/// Create instance/adapter/device, preferring real GPUs over software across backends.
/// `make_surface` creates a surface for the given instance (window mode).
pub(crate) fn create_gpu(
    display: Option<&dyn Fn() -> DisplayHandle>,
    make_surface: Option<SurfaceFactory<'_>>,
) -> Result<(Gpu, Option<wgpu::Surface<'static>>)> {
    let plan = backend_plan();
    let mut fallback: Option<(
        wgpu::Instance,
        wgpu::Adapter,
        Option<wgpu::Surface<'static>>,
    )> = None;
    let mut chosen = None;
    for backends in plan {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = backends;
        desc.flags = instance_flags();
        if let Some(d) = display {
            desc = desc.with_display_handle(d());
        }
        let instance = wgpu::Instance::new(desc);
        let surface = make_surface.and_then(|f| f(&instance));
        let adapters = pollster::block_on(instance.enumerate_adapters(backends));
        let mut best: Option<wgpu::Adapter> = None;
        for a in adapters {
            let info = a.get_info();
            let ok = surface.as_ref().is_none_or(|s| a.is_surface_supported(s));
            log::info!(
                "adapter candidate: {} | {:?} | {:?} | surface_ok={ok}",
                info.name,
                info.backend,
                info.device_type
            );
            if !ok {
                continue;
            }
            let better = match &best {
                None => true,
                Some(b) => {
                    let bi = b.get_info();
                    (rank(info.device_type), !is_software(&info))
                        > (rank(bi.device_type), !is_software(&bi))
                }
            };
            if better {
                best = Some(a);
            }
        }
        if let Some(a) = best {
            if !is_software(&a.get_info()) {
                chosen = Some((instance, a, surface));
                break;
            }
            if fallback.is_none() {
                fallback = Some((instance, a, surface));
            }
        }
    }
    let (instance, adapter, surface) = chosen
        .or(fallback)
        .context("no usable GPU adapter (not even software)")?;
    let ai = adapter.get_info();
    let limits = wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits());
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("ferrum"),
        required_features: wgpu::Features::empty(),
        required_limits: limits,
        memory_hints: wgpu::MemoryHints::MemoryUsage,
        ..Default::default()
    }))
    .context("request_device failed")?;
    let info = GpuInfo {
        name: ai.name.clone(),
        backend: format!("{:?}", ai.backend),
        device_type: format!("{:?}", ai.device_type),
        driver: [ai.driver.as_str(), ai.driver_info.as_str()]
            .iter()
            .filter(|s| !s.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join(" "),
        software: is_software(&ai),
    };
    log::info!("GPU adapter chosen: {info}");
    Ok((
        Gpu {
            _instance: instance,
            adapter,
            device,
            queue,
            info,
        },
        surface,
    ))
}

// ------------------------------------------------------------------ instances

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Globals {
    viewport: [f32; 2],
    flags: u32,
    text_contrast: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Debug)]
struct QuadInstance {
    bounds: [f32; 4],
    rect: [f32; 4],
    clip: [f32; 4],
    color: [f32; 4],
    border_color: [f32; 4],
    params: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Debug)]
struct GlyphInstance {
    bounds: [f32; 4],
    uv: [f32; 4],
    clip: [f32; 4],
    color: [f32; 4],
    params: [f32; 4],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BatchKind {
    Quad,
    Glyph,
}

#[derive(Clone, Debug)]
struct Batch {
    kind: BatchKind,
    start: u32,
    end: u32,
}

fn col(c: Color) -> [f32; 4] {
    [c.r, c.g, c.b, c.a]
}

// ------------------------------------------------------------------ atlas

/// Simple shelf packer. Glyphs have similar heights so shelves pack well.
#[derive(Debug, Clone)]
pub(crate) struct ShelfPacker {
    w: u32,
    h: u32,
    shelves: Vec<(u32, u32, u32)>, // (y, height, next_x)
    next_y: u32,
}

impl ShelfPacker {
    pub fn new(w: u32, h: u32) -> Self {
        Self {
            w,
            h,
            shelves: Vec::new(),
            next_y: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.shelves.is_empty()
    }

    /// Enlarge the packing area, keeping every allocation made so far.
    pub fn grow(&mut self, w: u32, h: u32) {
        self.w = self.w.max(w);
        self.h = self.h.max(h);
    }

    pub fn alloc(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        if w > self.w || h > self.h {
            return None;
        }
        let mut best: Option<usize> = None;
        for (i, &(_, sh, nx)) in self.shelves.iter().enumerate() {
            if sh >= h
                && sh <= h + h / 2 + 2
                && nx + w <= self.w
                && best.is_none_or(|b| self.shelves[b].1 > sh)
            {
                best = Some(i);
            }
        }
        if let Some(i) = best {
            let s = &mut self.shelves[i];
            let pos = (s.2, s.0);
            s.2 += w;
            return Some(pos);
        }
        // New shelf, height rounded up a little so similar glyphs share it.
        let sh = (h + 3) & !3;
        if self.next_y + sh > self.h {
            return None;
        }
        let y = self.next_y;
        self.next_y += sh;
        self.shelves.push((y, sh, w));
        Some((0, y))
    }
}

#[derive(Clone, Copy, Debug)]
struct AtlasEntry {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    left: i32,
    top: i32,
    color: bool,
}

struct AtlasTex {
    tex: wgpu::Texture,
    view: wgpu::TextureView,
    size: u32,
    format: wgpu::TextureFormat,
    packer: ShelfPacker,
}

impl AtlasTex {
    fn new(device: &wgpu::Device, size: u32, format: wgpu::TextureFormat, label: &str) -> Self {
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            // COPY_SRC: grown / repacked atlases copy their content on the GPU.
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        Self {
            tex,
            view,
            size,
            format,
            packer: ShelfPacker::new(size, size),
        }
    }
}

const PAD: u32 = 1;
/// Glyphs/images used within this many frames survive an at-capacity repack.
const KEEP_FRAMES: u64 = 4;

/// Which atlas texture is full (at its maximum size).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Which {
    Mask,
    Color,
}

struct Slot<T> {
    entry: T,
    used: u64,
}

struct Atlas {
    device: wgpu::Device,
    queue: wgpu::Queue,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    mask: AtlasTex,
    color: AtlasTex,
    color_real: bool,
    glyphs: HashMap<CacheKey, Slot<Option<AtlasEntry>>>,
    images: HashMap<u64, Slot<AtlasEntry>>,
    bind_group: wgpu::BindGroup,
    bind_dirty: bool,
    max_size: u32,
    frame: u64,
    /// While set, a full atlas drops the glyph instead of failing (last-resort fallback).
    lenient: bool,
}

fn copy_region(
    enc: &mut wgpu::CommandEncoder,
    src: &wgpu::Texture,
    dst: &wgpu::Texture,
    from: (u32, u32),
    to: (u32, u32),
    size: (u32, u32),
) {
    enc.copy_texture_to_texture(
        wgpu::TexelCopyTextureInfo {
            texture: src,
            mip_level: 0,
            origin: wgpu::Origin3d {
                x: from.0,
                y: from.1,
                z: 0,
            },
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyTextureInfo {
            texture: dst,
            mip_level: 0,
            origin: wgpu::Origin3d {
                x: to.0,
                y: to.1,
                z: 0,
            },
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
    );
}

impl Atlas {
    fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        max_size: u32,
    ) -> Self {
        let mask = AtlasTex::new(
            device,
            512.min(max_size),
            wgpu::TextureFormat::R8Unorm,
            "glyph mask atlas",
        );
        let color = AtlasTex::new(
            device,
            1,
            wgpu::TextureFormat::Rgba8Unorm,
            "color atlas (dummy)",
        );
        let bind_group = Self::bind(device, layout, sampler, &mask, &color);
        Self {
            device: device.clone(),
            queue: queue.clone(),
            layout: layout.clone(),
            sampler: sampler.clone(),
            mask,
            color,
            color_real: false,
            glyphs: HashMap::new(),
            images: HashMap::new(),
            bind_group,
            bind_dirty: false,
            max_size,
            frame: 0,
            lenient: false,
        }
    }

    fn bind(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        m: &AtlasTex,
        c: &AtlasTex,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("atlas"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&m.view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&c.view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
            ],
        })
    }

    fn bind_group(&mut self) -> &wgpu::BindGroup {
        if self.bind_dirty {
            self.bind_group = Self::bind(
                &self.device,
                &self.layout,
                &self.sampler,
                &self.mask,
                &self.color,
            );
            self.bind_dirty = false;
        }
        &self.bind_group
    }

    fn tex(&mut self, which: Which) -> &mut AtlasTex {
        match which {
            Which::Mask => &mut self.mask,
            Which::Color => &mut self.color,
        }
    }

    /// Double the size of one atlas, copying its content so no entry is invalidated
    /// (entries of the other atlas are never touched).
    fn grow(&mut self, which: Which) {
        let max = self.max_size;
        let device = self.device.clone();
        if which == Which::Color && !self.color_real {
            self.color = AtlasTex::new(
                &device,
                256.min(max),
                wgpu::TextureFormat::Rgba8Unorm,
                "color atlas",
            );
            self.color_real = true;
            self.bind_dirty = true;
            log::debug!("color atlas -> {}px", self.color.size);
            return;
        }
        let queue = self.queue.clone();
        let old = self.tex(which);
        let size = (old.size * 2).min(max);
        let label = match which {
            Which::Mask => "glyph mask atlas",
            Which::Color => "color atlas",
        };
        let mut new = AtlasTex::new(&device, size, old.format, label);
        let mut enc = device.create_command_encoder(&Default::default());
        copy_region(
            &mut enc,
            &old.tex,
            &new.tex,
            (0, 0),
            (0, 0),
            (old.size, old.size),
        );
        // Submit now: uploads issued later this frame are ordered after this copy, and
        // uploads issued earlier into the old texture are ordered before it.
        queue.submit(Some(enc.finish()));
        new.packer = old.packer.clone();
        new.packer.grow(size, size);
        log::debug!("{label} -> {size}px (content kept)");
        *old = new;
        self.bind_dirty = true;
    }

    /// The atlas is full at its maximum size: rebuild it keeping only recently used
    /// entries (moved with GPU copies). Invalidates positions of instances built so far.
    fn evict_repack(&mut self, which: Which) {
        let frame = self.frame;
        let mut keep_since = frame.saturating_sub(KEEP_FRAMES);
        let is_color = which == Which::Color;
        let area = |e: &AtlasEntry| ((e.w + 2 * PAD) * (e.h + 2 * PAD)) as u64;
        let total = {
            let t = self.tex(which);
            t.size as u64 * t.size as u64
        };
        let retained_area = |since: u64, a: &Atlas| -> u64 {
            let g: u64 = a
                .glyphs
                .values()
                .filter(|s| s.used >= since)
                .filter_map(|s| s.entry.as_ref())
                .filter(|e| e.color == is_color)
                .map(area)
                .sum();
            let i: u64 = if is_color {
                a.images
                    .values()
                    .filter(|s| s.used >= since)
                    .map(|s| area(&s.entry))
                    .sum()
            } else {
                0
            };
            g + i
        };
        if retained_area(keep_since, self) * 4 > total * 3 {
            // Recent working set nearly fills the atlas: keep only this frame's entries.
            keep_since = frame;
        }
        // Collect (key, entry) of retained entries, tallest first for good shelf packing.
        enum K {
            Glyph(CacheKey),
            Image(u64),
        }
        let mut keep: Vec<(K, AtlasEntry)> = Vec::new();
        let mut dropped = 0usize;
        self.glyphs.retain(|k, s| match s.entry {
            Some(e) if e.color == is_color => {
                if s.used >= keep_since {
                    keep.push((K::Glyph(*k), e));
                } else {
                    dropped += 1;
                }
                false
            }
            // Empty glyphs cost nothing; drop old ones to bound the map.
            None => s.used >= keep_since,
            _ => true,
        });
        if is_color {
            self.images.retain(|k, s| {
                if s.used >= keep_since {
                    keep.push((K::Image(*k), s.entry));
                } else {
                    dropped += 1;
                }
                false
            });
        }
        keep.sort_by_key(|(_, e)| std::cmp::Reverse(e.h));
        let device = self.device.clone();
        let queue = self.queue.clone();
        let old = self.tex(which);
        let mut new = AtlasTex::new(&device, old.size, old.format, "repacked atlas");
        let mut enc = device.create_command_encoder(&Default::default());
        let mut moved = Vec::with_capacity(keep.len());
        for (k, e) in keep {
            let (bx, by, bw, bh, off) = match k {
                // Images carry a replicated 1px border on every side.
                K::Image(_) => (e.x - 1, e.y - 1, e.w + 2, e.h + 2, 1),
                K::Glyph(_) => (e.x, e.y, e.w, e.h, 0),
            };
            let pad = if off == 1 { 2 * PAD } else { PAD };
            let Some((nx, ny)) = new.packer.alloc(e.w + pad, e.h + pad) else {
                dropped += 1;
                continue;
            };
            copy_region(&mut enc, &old.tex, &new.tex, (bx, by), (nx, ny), (bw, bh));
            moved.push((
                k,
                AtlasEntry {
                    x: nx + off,
                    y: ny + off,
                    ..e
                },
            ));
        }
        queue.submit(Some(enc.finish()));
        *old = new;
        self.bind_dirty = true;
        let kept = moved.len();
        for (k, e) in moved {
            match k {
                K::Glyph(key) => {
                    self.glyphs.insert(
                        key,
                        Slot {
                            entry: Some(e),
                            used: frame,
                        },
                    );
                }
                K::Image(id) => {
                    self.images.insert(
                        id,
                        Slot {
                            entry: e,
                            used: frame,
                        },
                    );
                }
            }
        }
        log::info!("{which:?} atlas full: repacked, kept {kept} entries, evicted {dropped}");
    }

    /// Forget every entry of one atlas (its texture is reused from scratch).
    fn reset(&mut self, which: Which) {
        let is_color = which == Which::Color;
        self.glyphs
            .retain(|_, s| s.entry.is_none_or(|e| e.color != is_color));
        if is_color {
            self.images.clear();
        }
        let t = self.tex(which);
        t.packer = ShelfPacker::new(t.size, t.size);
    }

    /// Allocate `w`×`h` in an atlas, growing it (content kept) up to the max size.
    /// `Ok(None)`: can never fit (too large, or lenient mode). `Err`: full at max size.
    fn alloc(&mut self, which: Which, w: u32, h: u32) -> Result<Option<(u32, u32)>, Which> {
        if w > self.max_size || h > self.max_size {
            return Ok(None);
        }
        if which == Which::Color && !self.color_real {
            self.grow(Which::Color);
        }
        loop {
            let max = self.max_size;
            let lenient = self.lenient;
            let t = self.tex(which);
            if let Some(p) = t.packer.alloc(w, h) {
                return Ok(Some(p));
            }
            if t.size < max {
                self.grow(which);
                continue;
            }
            if t.packer.is_empty() || lenient {
                return Ok(None);
            }
            return Err(which);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn upload(
        queue: &wgpu::Queue,
        t: &AtlasTex,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        bpp: u32,
        data: &[u8],
    ) {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &t.tex,
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * bpp),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
    }

    fn glyph(&mut self, text: &mut TextSystem, key: CacheKey) -> Result<Option<AtlasEntry>, Which> {
        let frame = self.frame;
        if let Some(s) = self.glyphs.get_mut(&key) {
            s.used = frame;
            return Ok(s.entry);
        }
        let Some(img) = text.rasterize(key) else {
            self.glyphs.insert(
                key,
                Slot {
                    entry: None,
                    used: frame,
                },
            );
            return Ok(None);
        };
        let (w, h) = (img.placement.width, img.placement.height);
        if w == 0 || h == 0 {
            self.glyphs.insert(
                key,
                Slot {
                    entry: None,
                    used: frame,
                },
            );
            return Ok(None);
        }
        let (which, bpp, data): (Which, u32, std::borrow::Cow<[u8]>) = match img.content {
            SwashContent::Mask => (Which::Mask, 1, (&img.data[..]).into()),
            // Not requested (we render Format::Alpha), but handle defensively: take one channel.
            SwashContent::SubpixelMask => (
                Which::Mask,
                1,
                img.data
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|p| p[1])
                    .collect::<Vec<u8>>()
                    .into(),
            ),
            SwashContent::Color => (Which::Color, 4, premultiply(&img.data).into()),
        };
        let Some((x, y)) = self.alloc(which, w + PAD, h + PAD)? else {
            // Never fits: remember as empty for this run (dropped on the next repack).
            return Ok(None);
        };
        let t = match which {
            Which::Mask => &self.mask,
            Which::Color => &self.color,
        };
        Self::upload(&self.queue, t, x, y, w, h, bpp, &data);
        let entry = AtlasEntry {
            x,
            y,
            w,
            h,
            left: img.placement.left,
            top: img.placement.top,
            color: which == Which::Color,
        };
        self.glyphs.insert(
            key,
            Slot {
                entry: Some(entry),
                used: frame,
            },
        );
        Ok(Some(entry))
    }

    fn image(&mut self, img: &crate::scene::Image) -> Result<Option<AtlasEntry>, Which> {
        let frame = self.frame;
        if let Some(s) = self.images.get_mut(&img.id()) {
            s.used = frame;
            return Ok(Some(s.entry));
        }
        let (w, h) = (img.width(), img.height());
        let Some((x, y)) = self.alloc(Which::Color, w + 2 * PAD, h + 2 * PAD)? else {
            return Ok(None);
        };
        // Upload with a 1px replicated border so bilinear filtering doesn't bleed.
        let src = premultiply(img.rgba());
        let (pw, ph) = (w + 2, h + 2);
        let mut data = vec![0u8; (pw * ph * 4) as usize];
        for py in 0..ph {
            let sy = (py as i64 - 1).clamp(0, h as i64 - 1) as u32;
            for px in 0..pw {
                let sx = (px as i64 - 1).clamp(0, w as i64 - 1) as u32;
                let s = ((sy * w + sx) * 4) as usize;
                let d = ((py * pw + px) * 4) as usize;
                data[d..d + 4].copy_from_slice(&src[s..s + 4]);
            }
        }
        Self::upload(&self.queue, &self.color, x, y, pw, ph, 4, &data);
        let e = AtlasEntry {
            x: x + 1,
            y: y + 1,
            w,
            h,
            left: 0,
            top: 0,
            color: true,
        };
        self.images.insert(
            img.id(),
            Slot {
                entry: e,
                used: frame,
            },
        );
        Ok(Some(e))
    }
}

pub(crate) fn premultiply(rgba: &[u8]) -> Vec<u8> {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| {
            let a = p[3] as u32;
            [
                ((p[0] as u32 * a + 127) / 255) as u8,
                ((p[1] as u32 * a + 127) / 255) as u8,
                ((p[2] as u32 * a + 127) / 255) as u8,
                p[3],
            ]
        })
        .collect()
}

// ------------------------------------------------------------------ renderer

/// Frame statistics from the last render.
#[derive(Clone, Copy, Debug, Default)]
pub struct RenderStats {
    pub quads: u32,
    pub glyphs: u32,
    pub draw_calls: u32,
    pub mask_atlas_size: u32,
    pub color_atlas_size: u32,
}

/// Instance-array lengths before a primitive (to undo a partially prepared one).
#[derive(Clone, Copy)]
struct Mark {
    quads: usize,
    glyphs: usize,
    batches: usize,
    last_end: Option<u32>,
}

/// Position of a primitive: (layer index, primitive index).
type PrimPos = (usize, usize);

pub(crate) struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    format: wgpu::TextureFormat,
    globals_buf: wgpu::Buffer,
    globals_bg: wgpu::BindGroup,
    quad_pipeline: wgpu::RenderPipeline,
    glyph_pipeline: wgpu::RenderPipeline,
    quad_buf: Option<wgpu::Buffer>,
    glyph_buf: Option<wgpu::Buffer>,
    atlas: Atlas,
    quads: Vec<QuadInstance>,
    glyphs: Vec<GlyphInstance>,
    batches: Vec<Batch>,
    pub stats: RenderStats,
    pub text_contrast: f32,
}

impl Renderer {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ferrum ui"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });
        let globals_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let globals_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("globals"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let globals_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("globals"),
            layout: &globals_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: globals_buf.as_entire_binding(),
            }],
        });
        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let atlas_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("atlas"),
            entries: &[
                tex_entry(0),
                tex_entry(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("atlas"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let quad_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("quad"),
            bind_group_layouts: &[Some(&globals_layout)],
            immediate_size: 0,
        });
        let glyph_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("glyph"),
            bind_group_layouts: &[Some(&globals_layout), Some(&atlas_layout)],
            immediate_size: 0,
        });
        let blend = wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING;
        let target = [Some(wgpu::ColorTargetState {
            format,
            blend: Some(blend),
            write_mask: wgpu::ColorWrites::ALL,
        })];
        let quad_attrs = wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4];
        let glyph_attrs = wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4];
        let mk = |label: &str,
                  layout: &wgpu::PipelineLayout,
                  vs: &str,
                  fs: &str,
                  stride: usize,
                  attrs: &[wgpu::VertexAttribute]| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vs),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: stride as u64,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes: attrs,
                    })],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &target,
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let quad_pipeline = mk(
            "quad",
            &quad_layout,
            "vs_quad",
            "fs_quad",
            std::mem::size_of::<QuadInstance>(),
            &quad_attrs,
        );
        let glyph_pipeline = mk(
            "glyph",
            &glyph_layout,
            "vs_glyph",
            "fs_glyph",
            std::mem::size_of::<GlyphInstance>(),
            &glyph_attrs,
        );
        let mut max_size = device.limits().max_texture_dimension_2d.min(4096);
        // Debug/test knob: a small cap exercises the atlas-pressure paths.
        if let Some(m) = std::env::var("FERRUM_ATLAS_MAX")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
        {
            max_size = max_size.min(m.max(64));
        }
        let atlas = Atlas::new(device, queue, &atlas_layout, &sampler, max_size);
        Self {
            device: device.clone(),
            queue: queue.clone(),
            format,
            globals_buf,
            globals_bg,
            quad_pipeline,
            glyph_pipeline,
            quad_buf: None,
            glyph_buf: None,
            atlas,
            quads: Vec::new(),
            glyphs: Vec::new(),
            batches: Vec::new(),
            stats: RenderStats::default(),
            text_contrast: crate::DEFAULT_TEXT_CONTRAST,
        }
    }

    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    /// Build instance data for `scene` and record + submit render passes into `view`.
    ///
    /// Atlas pressure handling (never loops): atlases grow in place (content kept) up to
    /// the max size. When one is full at max size the frame restarts at most once after an
    /// eviction + repack keeping recently used entries; if the frame's own working set
    /// still does not fit, the instances prepared so far are drawn, the atlas is reset and
    /// preparation continues from the overflowing primitive in a second (loading) pass.
    pub fn render(
        &mut self,
        scene: &Scene,
        text: &mut TextSystem,
        view: &wgpu::TextureView,
        size_px: (u32, u32),
    ) {
        self.atlas.frame += 1;
        let globals = Globals {
            viewport: [size_px.0.max(1) as f32, size_px.1.max(1) as f32],
            flags: if self.format.is_srgb() { 1 } else { 0 },
            text_contrast: self.text_contrast,
        };
        self.queue
            .write_buffer(&self.globals_buf, 0, bytemuck::bytes_of(&globals));
        let mut stats = RenderStats::default();
        let mut start: PrimPos = (0, 0);
        let mut lenient_at: Option<PrimPos> = None;
        let mut repacked = false;
        let mut first_pass = true;
        // Set when the atlas was reset right before preparing from `start`.
        let mut fresh_reset = false;
        loop {
            self.quads.clear();
            self.glyphs.clear();
            self.batches.clear();
            match self.prepare(scene, text, start, lenient_at) {
                Ok(()) => {
                    self.draw_pass(view, first_pass.then_some(scene.clear_color), &mut stats);
                    break;
                }
                Err((which, pos)) => {
                    if !repacked && first_pass {
                        repacked = true;
                        self.atlas.evict_repack(which);
                        continue;
                    }
                    if fresh_reset && pos == start {
                        // A single primitive needs more than a whole atlas: draw what fits.
                        log::warn!("glyph atlas too small for one text run; dropping glyphs");
                        lenient_at = Some(pos);
                        fresh_reset = false;
                        continue;
                    }
                    log::debug!("{which:?} atlas full mid-frame: flushing at {pos:?}");
                    self.draw_pass(view, first_pass.then_some(scene.clear_color), &mut stats);
                    first_pass = false;
                    self.atlas.reset(which);
                    start = pos;
                    fresh_reset = true;
                }
            }
        }
        stats.mask_atlas_size = self.atlas.mask.size;
        stats.color_atlas_size = if self.atlas.color_real {
            self.atlas.color.size
        } else {
            0
        };
        self.stats = stats;
        text.end_frame();
    }

    /// Upload the prepared instances and record one render pass. `clear` = first pass.
    fn draw_pass(
        &mut self,
        view: &wgpu::TextureView,
        clear: Option<Color>,
        stats: &mut RenderStats,
    ) {
        Self::upload_instances(
            &self.device,
            &self.queue,
            &mut self.quad_buf,
            bytemuck::cast_slice(&self.quads),
            "quads",
        );
        Self::upload_instances(
            &self.device,
            &self.queue,
            &mut self.glyph_buf,
            bytemuck::cast_slice(&self.glyphs),
            "glyphs",
        );
        let load = match clear {
            Some(c) => {
                let mut clear = wgpu::Color {
                    r: (c.r * c.a) as f64,
                    g: (c.g * c.a) as f64,
                    b: (c.b * c.a) as f64,
                    a: c.a as f64,
                };
                if self.format.is_srgb() {
                    let l = |v: f64| {
                        if v <= 0.04045 {
                            v / 12.92
                        } else {
                            ((v + 0.055) / 1.055).powf(2.4)
                        }
                    };
                    clear = wgpu::Color {
                        r: l(c.r as f64) * c.a as f64,
                        g: l(c.g as f64) * c.a as f64,
                        b: l(c.b as f64) * c.a as f64,
                        a: c.a as f64,
                    };
                }
                wgpu::LoadOp::Clear(clear)
            }
            None => wgpu::LoadOp::Load,
        };
        let atlas_bg = self.atlas.bind_group().clone();
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("frame"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("ui"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.globals_bg, &[]);
            let mut current: Option<BatchKind> = None;
            for b in &self.batches {
                if current != Some(b.kind) {
                    match b.kind {
                        BatchKind::Quad => {
                            pass.set_pipeline(&self.quad_pipeline);
                            if let Some(buf) = &self.quad_buf {
                                pass.set_vertex_buffer(0, buf.slice(..));
                            }
                        }
                        BatchKind::Glyph => {
                            pass.set_pipeline(&self.glyph_pipeline);
                            pass.set_bind_group(1, &atlas_bg, &[]);
                            if let Some(buf) = &self.glyph_buf {
                                pass.set_vertex_buffer(0, buf.slice(..));
                            }
                        }
                    }
                    current = Some(b.kind);
                }
                pass.draw(0..4, b.start..b.end);
            }
        }
        self.queue.submit(Some(encoder.finish()));
        stats.quads += self.quads.len() as u32;
        stats.glyphs += self.glyphs.len() as u32;
        stats.draw_calls += self.batches.len() as u32;
    }

    fn upload_instances(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        buf: &mut Option<wgpu::Buffer>,
        data: &[u8],
        label: &str,
    ) {
        if data.is_empty() {
            return;
        }
        let needed = data.len() as u64;
        if buf.as_ref().is_none_or(|b| b.size() < needed) {
            let size = needed.next_power_of_two().max(4096);
            *buf = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        if let Some(b) = buf {
            queue.write_buffer(b, 0, data);
        }
    }

    fn push_batch(batches: &mut Vec<Batch>, kind: BatchKind, idx: u32) {
        if let Some(last) = batches.last_mut()
            && last.kind == kind
            && last.end == idx
        {
            last.end += 1;
            return;
        }
        batches.push(Batch {
            kind,
            start: idx,
            end: idx + 1,
        });
    }

    fn push_quad(&mut self, q: QuadInstance) {
        let idx = self.quads.len() as u32;
        self.quads.push(q);
        Self::push_batch(&mut self.batches, BatchKind::Quad, idx);
    }

    fn push_glyph(&mut self, g: GlyphInstance) {
        let idx = self.glyphs.len() as u32;
        self.glyphs.push(g);
        Self::push_batch(&mut self.batches, BatchKind::Glyph, idx);
    }

    fn mark(&self) -> Mark {
        Mark {
            quads: self.quads.len(),
            glyphs: self.glyphs.len(),
            batches: self.batches.len(),
            last_end: self.batches.last().map(|b| b.end),
        }
    }

    fn rollback(&mut self, m: Mark) {
        self.quads.truncate(m.quads);
        self.glyphs.truncate(m.glyphs);
        self.batches.truncate(m.batches);
        if let (Some(b), Some(end)) = (self.batches.last_mut(), m.last_end) {
            b.end = end;
        }
    }

    /// Build instances for the primitives from `start` on. On atlas overflow the
    /// failing primitive is rolled back and its position returned.
    fn prepare(
        &mut self,
        scene: &Scene,
        text: &mut TextSystem,
        start: PrimPos,
        lenient_at: Option<PrimPos>,
    ) -> Result<(), (Which, PrimPos)> {
        let s = scene.scale_factor();
        for (li, layer) in scene.used_layers().iter().enumerate().skip(start.0) {
            let first = if li == start.0 { start.1 } else { 0 };
            for (pi, prim) in layer.prims.iter().enumerate().skip(first) {
                let mark = self.mark();
                self.atlas.lenient = lenient_at == Some((li, pi));
                let r = flatten(prim, s, &mut |d| self.push_draw(d, text));
                self.atlas.lenient = false;
                if let Err(which) = r {
                    self.rollback(mark);
                    return Err((which, (li, pi)));
                }
            }
        }
        Ok(())
    }

    fn push_draw(&mut self, d: Draw<'_>, text: &mut TextSystem) -> Result<(), Which> {
        match d {
            Draw::Quad(q) => self.push_quad(QuadInstance {
                bounds: q.bounds,
                rect: q.rect,
                clip: q.clip,
                color: col(q.color),
                border_color: col(q.border_color),
                params: q.params,
            }),
            Draw::Glyph(g) => {
                let Some(e) = self.atlas.glyph(text, g.key)? else {
                    return Ok(());
                };
                self.push_glyph(GlyphInstance {
                    bounds: [
                        (g.x + e.left) as f32,
                        (g.y - e.top) as f32,
                        e.w as f32,
                        e.h as f32,
                    ],
                    uv: [e.x as f32, e.y as f32, e.w as f32, e.h as f32],
                    clip: g.clip,
                    color: col(g.color),
                    params: [if e.color { 1.0 } else { 0.0 }, g.color.a, 0.0, 0.0],
                });
            }
            Draw::Image(im) => {
                let Some(e) = self.atlas.image(im.image)? else {
                    return Ok(());
                };
                // Inset UVs by half a texel to stay inside the image.
                self.push_glyph(GlyphInstance {
                    bounds: im.rect,
                    uv: [
                        e.x as f32 + 0.5,
                        e.y as f32 + 0.5,
                        e.w as f32 - 1.0,
                        e.h as f32 - 1.0,
                    ],
                    clip: im.clip,
                    color: [1.0; 4],
                    params: [2.0, im.opacity, 0.0, 0.0],
                });
            }
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ offscreen

/// Render a scene to an RGBA8 (sRGB) pixel buffer without a window.
pub(crate) fn render_offscreen(
    gpu: &Gpu,
    renderer: &mut Renderer,
    scene: &Scene,
    text: &mut TextSystem,
    w: u32,
    h: u32,
) -> Result<Vec<u8>> {
    let device = &gpu.device;
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("offscreen"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: renderer.format(),
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = tex.create_view(&Default::default());
    renderer.render(scene, text, &view, (w, h));
    let bpr = (w * 4).div_ceil(256) * 256;
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: (bpr * h) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bpr),
                rows_per_image: Some(h),
            },
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    gpu.queue.submit(Some(enc.finish()));
    let (tx, rx) = std::sync::mpsc::channel();
    buf.map_async(wgpu::MapMode::Read, .., move |r| {
        let _ = tx.send(r);
    });
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|e| anyhow::anyhow!("poll failed: {e:?}"))?;
    rx.recv()
        .context("map callback dropped")?
        .map_err(|e| anyhow::anyhow!("map failed: {e:?}"))?;
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    {
        let data = buf
            .get_mapped_range(..)
            .map_err(|e| anyhow::anyhow!("mapped range: {e:?}"))?;
        let bgra = matches!(
            renderer.format(),
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
        );
        for row in 0..h {
            let start = (row * bpr) as usize;
            let line = &data[start..start + (w * 4) as usize];
            if bgra {
                for p in line.as_chunks::<4>().0 {
                    out.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
                }
            } else {
                out.extend_from_slice(line);
            }
        }
    }
    buf.unmap();
    // Un-premultiply for PNG (only matters where alpha < 1).
    for p in out.as_chunks_mut::<4>().0 {
        let a = p[3] as u32;
        if a > 0 && a < 255 {
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod atlas_tests {
    use super::ShelfPacker;

    #[test]
    fn packer_grow_keeps_allocations() {
        let mut p = ShelfPacker::new(16, 16);
        let a = p.alloc(10, 10).expect("fits");
        assert!(p.alloc(10, 10).is_none(), "second does not fit in 16x16");
        p.grow(32, 32);
        let b = p.alloc(10, 10).expect("fits after grow");
        assert_ne!(a, b);
        assert_eq!(a, (0, 0));
    }
}

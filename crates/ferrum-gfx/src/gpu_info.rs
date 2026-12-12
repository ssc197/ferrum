//! Renderer description and frame statistics, shared by both backends (and present in a
//! build without the `gpu` feature).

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

/// Frame statistics from the last render.
#[derive(Clone, Copy, Debug, Default)]
pub struct RenderStats {
    pub quads: u32,
    pub glyphs: u32,
    pub draw_calls: u32,
    pub mask_atlas_size: u32,
    pub color_atlas_size: u32,
}

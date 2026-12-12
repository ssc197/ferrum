//! CPU-side glyph and image caches for the software rasterizer. Glyphs come from the
//! same swash rasterization (`TextSystem::rasterize`) and the same subpixel-binned
//! `CacheKey`s as the GPU atlas, so text is identical between backends.

use crate::scene::Image;
use crate::text::TextSystem;
use cosmic_text::{CacheKey, SwashContent};
use std::collections::HashMap;
use std::sync::{Arc, Weak};

pub(crate) enum GlyphData {
    /// 8-bit coverage.
    Mask(Box<[u8]>),
    /// Premultiplied ARGB.
    Color(Box<[u32]>),
}

pub(crate) struct Glyph {
    pub left: i32,
    pub top: i32,
    pub w: u32,
    pub h: u32,
    pub data: GlyphData,
    used: u64,
}

impl Glyph {
    fn bytes(&self) -> usize {
        match &self.data {
            GlyphData::Mask(d) => d.len(),
            GlyphData::Color(d) => d.len() * 4,
        }
    }
}

/// Glyph slab: `HashMap<CacheKey, index>`; indices stay valid until `maintain`.
#[derive(Default)]
pub(crate) struct GlyphCache {
    map: HashMap<CacheKey, u32, super::FxBuild>,
    slots: Vec<Option<Glyph>>,
    free: Vec<u32>,
    bytes: usize,
}

/// Index meaning "no visible glyph" (space, zero-size, failed rasterization).
pub(crate) const NO_GLYPH: u32 = u32::MAX;

/// Cached glyph bytes above which unused glyphs are evicted.
const GLYPH_BUDGET: usize = 8 << 20;
/// Glyphs used within this many frames are never evicted.
const KEEP_FRAMES: u64 = 120;

pub(crate) fn pack_rgba_premul(rgba: &[u8]) -> Box<[u32]> {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .map(|p| {
            let a = p[3] as u32;
            let m = |c: u8| (c as u32 * a + 127) / 255;
            (a << 24) | (m(p[0]) << 16) | (m(p[1]) << 8) | m(p[2])
        })
        .collect()
}

impl GlyphCache {
    pub fn get(&self, idx: u32) -> Option<&Glyph> {
        self.slots.get(idx as usize).and_then(|s| s.as_ref())
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Slab index for `key` (rasterizing on first use), or [`NO_GLYPH`].
    pub fn lookup(&mut self, text: &mut TextSystem, key: CacheKey, frame: u64) -> u32 {
        if let Some(&i) = self.map.get(&key) {
            if let Some(Some(g)) = self.slots.get_mut(i as usize) {
                g.used = frame;
            }
            return i;
        }
        let idx = match text.rasterize(key) {
            Some(img) if img.placement.width > 0 && img.placement.height > 0 => {
                let data = match img.content {
                    SwashContent::Mask => GlyphData::Mask(img.data.into_boxed_slice()),
                    SwashContent::SubpixelMask => {
                        GlyphData::Mask(img.data.as_chunks::<4>().0.iter().map(|p| p[1]).collect())
                    }
                    SwashContent::Color => GlyphData::Color(pack_rgba_premul(&img.data)),
                };
                let g = Glyph {
                    left: img.placement.left,
                    top: img.placement.top,
                    w: img.placement.width,
                    h: img.placement.height,
                    data,
                    used: frame,
                };
                self.bytes += g.bytes();
                match self.free.pop() {
                    Some(i) => {
                        self.slots[i as usize] = Some(g);
                        i
                    }
                    None => {
                        self.slots.push(Some(g));
                        (self.slots.len() - 1) as u32
                    }
                }
            }
            _ => NO_GLYPH,
        };
        self.map.insert(key, idx);
        idx
    }

    /// Evict glyphs not used recently once over budget. Call between frames only.
    pub fn maintain(&mut self, frame: u64) {
        if self.bytes <= GLYPH_BUDGET {
            return;
        }
        let cutoff = frame.saturating_sub(KEEP_FRAMES);
        let (slots, free, bytes) = (&mut self.slots, &mut self.free, &mut self.bytes);
        let mut evicted = 0;
        self.map.retain(|_, i| {
            if *i == NO_GLYPH {
                return false;
            }
            let slot = &mut slots[*i as usize];
            if slot.as_ref().is_some_and(|g| g.used < cutoff) {
                if let Some(g) = slot.take() {
                    *bytes -= g.bytes();
                }
                free.push(*i);
                evicted += 1;
                false
            } else {
                true
            }
        });
        log::debug!(
            "software glyph cache: evicted {evicted}, {} bytes left",
            self.bytes
        );
    }
}

pub(crate) struct CachedImage {
    pub w: u32,
    pub h: u32,
    pub data: Box<[u32]>,
    pub exact: bool,
    source: Weak<Image>,
}

/// Premultiplied copies of images, keyed by image id; dropped with their source image.
#[derive(Default)]
pub(crate) struct ImageCache {
    map: HashMap<u64, u32>,
    slots: Vec<Option<CachedImage>>,
}

impl ImageCache {
    pub fn get(&self, idx: u32) -> Option<&CachedImage> {
        self.slots.get(idx as usize).and_then(|s| s.as_ref())
    }

    pub fn lookup(&mut self, img: &Arc<Image>) -> u32 {
        if let Some(&i) = self.map.get(&img.id()) {
            return i;
        }
        let c = CachedImage {
            w: img.width(),
            h: img.height(),
            data: pack_rgba_premul(img.rgba()),
            exact: img.exact(),
            source: Arc::downgrade(img),
        };
        let i = match self.slots.iter().position(|s| s.is_none()) {
            Some(i) => {
                self.slots[i] = Some(c);
                i
            }
            None => {
                self.slots.push(Some(c));
                self.slots.len() - 1
            }
        } as u32;
        self.map.insert(img.id(), i);
        i
    }

    /// Drop copies of images nobody holds any more. Call between frames only.
    pub fn maintain(&mut self) {
        let slots = &mut self.slots;
        self.map.retain(|_, i| {
            let alive = slots[*i as usize]
                .as_ref()
                .is_some_and(|c| c.source.strong_count() > 0);
            if !alive {
                slots[*i as usize] = None;
            }
            alive
        });
    }
}

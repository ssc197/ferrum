//! Windowed demo. `FERRUM_DEMO_EXIT_AFTER=3` quits after 3 seconds (via a timer).

#[path = "shared/demo_app.rs"]
mod demo_app;

use ferrum_gfx::{Size, WindowConfig};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Counts live Rust heap bytes so the demo can report its own (non-driver) heap use.
struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size(), Ordering::Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size(), Ordering::Relaxed);
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        LIVE.fetch_add(n, Ordering::Relaxed);
        LIVE.fetch_sub(l.size(), Ordering::Relaxed);
        unsafe { System.realloc(p, l, n) }
    }
}
#[global_allocator]
static GLOBAL: Counting = Counting;

pub fn heap_bytes() -> usize {
    LIVE.load(Ordering::Relaxed)
}

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(
        env_logger::Env::default()
            .default_filter_or("info,wgpu_core=warn,wgpu_hal=warn,naga=warn,sctk_adwaita=off"),
    )
    .init();
    let config = WindowConfig {
        title: "Ferrum gfx demo".into(),
        size: Size::new(1200.0, 760.0),
        ..Default::default()
    };
    ferrum_gfx::run(config, demo_app::DemoApp::new())
}

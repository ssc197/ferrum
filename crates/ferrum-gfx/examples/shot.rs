//! Headless screenshot of the demo scene: `cargo run --example shot -- out.png [scale] [w h]`.

#[path = "shared/demo_app.rs"]
mod demo_app;

use ferrum_gfx::{AppHandler, Size};

pub fn heap_bytes() -> usize {
    0
}

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(
        env_logger::Env::default()
            .default_filter_or("info,wgpu_core=warn,wgpu_hal=warn,naga=warn,sctk_adwaita=off"),
    )
    .init();
    let args: Vec<String> = std::env::args().collect();
    let path = args.get(1).cloned().unwrap_or_else(|| "shot.png".into());
    let scale: f32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1.0);
    let w: f32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(1200.0);
    let h: f32 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(760.0);
    let mut app = demo_app::DemoApp::new();
    app.prepare_screenshot();
    let info = ferrum_gfx::render_to_png(Size::new(w, h), scale, &path, |scene, cx| {
        app.init(cx);
        app.paint(scene, cx);
    })?;
    println!(
        "wrote {path} ({}x{} @{scale}x) using {info}",
        w * scale,
        h * scale
    );
    Ok(())
}

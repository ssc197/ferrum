//! Writes Ferrum's icon files from the one source of the mark, `ferrum::brand`.
//! The outputs are committed, so builds need no extra tool:
//!
//! * `assets/brand/ferrum.svg`, `ferrum-simple.svg`, `ferrum-16.svg`, `ferrum-mono.svg`
//! * `assets/brand/png/ferrum-{16,24,32,48,64,128,256,512}.png` (16 and 24: the hinted
//!   drawing; 32: simple; 48 and up: full)
//! * `crates/ferrum/windows/ferrum.ico` (frames 16 … 256, PNG-compressed)
//!
//! `cargo run -p ferrum --example gen_icons [REPO_ROOT]`. The test
//! `brand::tests::committed_icons_match_the_generator` fails while they are stale.

use ferrum::brand::{self, Mark};
use std::path::PathBuf;

fn main() -> std::io::Result<()> {
    let root = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."));
    let brand_dir = root.join("assets/brand");
    std::fs::create_dir_all(brand_dir.join("png"))?;
    let write = |p: PathBuf, data: &[u8]| -> std::io::Result<()> {
        std::fs::write(&p, data)?;
        println!("{:>8} B  {}", data.len(), p.display());
        Ok(())
    };
    for (mark, file) in [
        (Mark::Full, "ferrum.svg"),
        (Mark::Simple, "ferrum-simple.svg"),
        (Mark::Hinted16, "ferrum-16.svg"),
        (Mark::Mono, "ferrum-mono.svg"),
    ] {
        write(brand_dir.join(file), brand::svg(mark).as_bytes())?;
    }
    for s in brand::PNG_SIZES {
        write(brand_dir.join(format!("png/ferrum-{s}.png")), &brand::icon_png(s))?;
    }
    write(root.join("crates/ferrum/windows/ferrum.ico"), &brand::ico(&brand::ICO_SIZES))?;
    Ok(())
}

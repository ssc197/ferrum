//! The mark in the app and in the packages, on the real
//! `ferrum` binary: the title-bar mark is the brand art at its exact pixel size, and the
//! Linux packages carry every icon size and the scalable SVG.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

const RUST: [u8; 3] = [0xB7, 0x41, 0x0E];
const IVORY: [u8; 3] = [0xF7, 0xEF, 0xE6];

/// A headless screenshot of an empty window at `scale`: `(width, height, RGBA)`.
fn screenshot(scale: &str) -> (u32, u32, Vec<u8>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let shot = root.join("shot.png");
    let script = root.join("script.txt");
    std::fs::write(&script, "settle\n").unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--screenshot").arg(&shot).arg("--size").arg("800x500").arg("--scale").arg(scale).arg("--script").arg(&script);
    cmd.env("FERRUM_CONFIG_DIR", root.join("cfg"))
        .env("FERRUM_STATE_DIR", root.join("state"))
        .env("HOME", root.join("home"))
        .env("FERRUM_LOG", "warn");
    let out = common::output(&mut cmd);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let bytes = std::fs::read(&shot).expect("screenshot written");
    ferrum_gfx::clipimage::png_thumbnail(&bytes, 1 << 14).expect("PNG")
}

fn pixel(img: &(u32, u32, Vec<u8>), x: u32, y: u32) -> [u8; 3] {
    let i = ((y * img.0 + x) * 4) as usize;
    [img.2[i], img.2[i + 1], img.2[i + 2]]
}

#[test]
fn title_bar_mark_is_the_brand_art() {
    // 1x: an 18 px box at (14, 10) of the 38 px title bar: the simple
    // drawing (ingot + F) at 18/200 of the art: the F's stem covers x 5.9-8.1, y 4.5-13.5.
    let img = screenshot("1");
    let (x0, y0) = (14, 10);
    assert_eq!(pixel(&img, x0 + 7, y0 + 6), IVORY, "stem top");
    assert_eq!(pixel(&img, x0 + 1, y0 + 9), RUST, "ingot left edge");
    assert_eq!(pixel(&img, x0 + 4, y0 + 9), RUST, "left of the stem");
    assert_eq!(pixel(&img, x0 + 7, y0 + 12), IVORY, "stem bottom");
    // 2x: 36 physical pixels, the simple drawing (no spark).
    let img = screenshot("2");
    let (x0, y0) = (28, 20);
    assert_eq!(pixel(&img, x0 + 14, y0 + 18), IVORY, "F stem");
    assert_eq!(pixel(&img, x0 + 16, y0 + 4), RUST, "ingot above the F");
    assert_eq!(pixel(&img, x0 + 26, y0 + 24), RUST, "no spark in the simple mark");
}

/// Licence and notice files of the bundled Symbols Nerd Font that every package ships.
const SYMBOLS_LICENCE_FILES: [&str; 5] = [
    "SymbolsNerdFont-LICENSE.txt",
    "SymbolsNerdFont-NOTICE.txt",
    "SymbolsNerdFont-Apache-2.0.txt",
    "SymbolsNerdFont-CC-BY-4.0.txt",
    "SymbolsNerdFont-OFL-1.1.txt",
];

/// The text of member `name` of an uncompressed tar archive (empty when absent).
fn tar_member(tar: &[u8], name: &str) -> String {
    let mut off = 0;
    while off + 512 <= tar.len() {
        let h = &tar[off..off + 512];
        let n = String::from_utf8_lossy(&h[..100]).trim_end_matches('\0').to_string();
        if n.is_empty() {
            break;
        }
        let size = usize::from_str_radix(String::from_utf8_lossy(&h[124..136]).trim_matches(|c: char| c == '\0' || c == ' '), 8).unwrap_or(0);
        if n == name {
            return String::from_utf8_lossy(&tar[off + 512..off + 512 + size]).into_owned();
        }
        off += 512 + size.div_ceil(512) * 512;
    }
    String::new()
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// `scripts/package-linux.sh --bin <this build's ferrum>`: the .deb has every hicolor size
/// and the scalable SVG (`dpkg-deb -c`), the tar.gz the same under `icons/`. Ignored: it
/// strips and compresses the whole binary (run it with `--ignored package`).
#[test]
#[ignore]
fn package_linux_installs_every_icon() {
    if Command::new("dpkg-deb").arg("--version").output().is_err() {
        eprintln!("dpkg-deb not installed: skipped");
        return;
    }
    let out_dir = tempfile::tempdir().expect("tempdir");
    let mut cmd = Command::new("bash");
    cmd.arg(repo().join("scripts/package-linux.sh"))
        .arg("--dev-no-components")
        .arg("--bin")
        .arg(env!("CARGO_BIN_EXE_ferrum"))
        .arg("--out")
        .arg(out_dir.path());
    let o = common::output(&mut cmd);
    assert!(o.status.success(), "{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let deb = std::fs::read_dir(out_dir.path())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "deb"))
        .expect("a .deb");
    let list = Command::new("dpkg-deb").arg("-c").arg(&deb).output().expect("dpkg-deb -c");
    let list = String::from_utf8_lossy(&list.stdout);
    for n in [16, 24, 32, 48, 64, 128, 256, 512] {
        let want = format!("usr/share/icons/hicolor/{n}x{n}/apps/ferrum.png");
        assert!(list.contains(&want), "{want} missing:\n{list}");
    }
    assert!(list.contains("usr/share/icons/hicolor/scalable/apps/ferrum.svg"), "{list}");
    assert!(list.contains("usr/share/doc/ferrum/OFL-Inter.txt"), "{list}");
    // The symbols font's licences and attribution notice.

    for f in SYMBOLS_LICENCE_FILES {
        assert!(list.contains(&format!("usr/share/doc/ferrum/{f}")), "{f} missing:\n{list}");
    }
    let copyright = Command::new("dpkg-deb").arg("--fsys-tarfile").arg(&deb).output().expect("dpkg-deb --fsys-tarfile");
    let doc = tar_member(&copyright.stdout, "./usr/share/doc/ferrum/copyright");
    assert!(doc.contains("Symbols Nerd Font") && doc.contains("CC BY 4.0") && doc.contains("SymbolsNerdFont-NOTICE.txt"), "{doc}");
    let tgz = std::fs::read_dir(out_dir.path())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().ends_with(".tar.gz"))
        .expect("a tar.gz");
    let t = Command::new("tar").arg("tzf").arg(&tgz).output().expect("tar");
    let t = String::from_utf8_lossy(&t.stdout);
    assert!(t.contains("/icons/512x512/ferrum.png") && t.contains("/icons/scalable/ferrum.svg"), "{t}");
    assert!(t.contains("/licenses/OFL-JetBrainsMono.txt"), "{t}");
    for f in SYMBOLS_LICENCE_FILES {
        assert!(t.contains(&format!("/licenses/{f}")), "{f} missing:\n{t}");
    }
}

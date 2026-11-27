//! Images on the clipboard (paste an image into the chat) and the small image helpers the
//! chat needs: PNG decode for a thumbnail, a Windows DIB / BMP converted to PNG.
//!
//! What is read, per platform (the text clipboard is unchanged, `clipboard.rs`):
//! * Windows: the registered `PNG` format (what browsers and most screenshot tools put
//!   there), else `CF_DIB` (Print Screen, Snipping Tool) converted to PNG.
//! * Linux: the `image/png` target through the user's own `wl-paste` (Wayland, also WSLg)
//!   or `xclip` (X11) when installed (found on absolute `PATH` entries only); smithay-clipboard
//!   and arboard (without its large `image` dependency) read text only.
//! * Offscreen / tests: an in-process image ([`set_local`]).
//!
//! Every read is bounded ([`READ_TIMEOUT`]) and runs off the calling thread; the size is
//! capped ([`MAX_IMAGE_BYTES`]) before anything is decoded.

use std::sync::Mutex;
use std::time::Duration;

/// Longest a clipboard image read may take.
pub const READ_TIMEOUT: Duration = Duration::from_millis(1500);

/// Largest image read from the clipboard (bytes of the encoded image). Larger ones are
/// refused before decoding.
pub const MAX_IMAGE_BYTES: usize = 32 << 20;

/// An encoded image: its MIME type (`image/png`, ...) and bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipImage {
    pub mime: String,
    pub bytes: Vec<u8>,
}

static LOCAL: Mutex<Option<ClipImage>> = Mutex::new(None);
/// The open workspace folders: a clipboard tool is never one of their programs, and their
/// directories never reach the tool's `PATH` (`ferrum_platform::cli`).
static ROOTS: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

/// The in-process clipboard image (offscreen contexts, scripted tests).
pub fn set_local(img: Option<ClipImage>) {
    *LOCAL.lock().unwrap_or_else(|e| e.into_inner()) = img;
}

/// The workspace folders the clipboard tools must not come from (set before a paste).
pub fn set_workspace_roots(roots: Vec<std::path::PathBuf>) {
    *ROOTS.lock().unwrap_or_else(|e| e.into_inner()) = roots;
}

/// The child process of a read in progress (killed when the read times out).
type Running = std::sync::Arc<Mutex<Option<std::process::Child>>>;

/// The image on the clipboard, if any (`system`: read the system clipboard; otherwise only
/// the in-process one). Waits at most [`READ_TIMEOUT`]; a read that takes longer is ended
/// (its tool killed, so its reader thread ends too).
pub(crate) fn read(system: bool) -> Option<ClipImage> {
    if let Some(i) = LOCAL.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return Some(i);
    }
    if !system {
        return None;
    }
    let roots = ROOTS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let running: Running = Default::default();
    let r2 = running.clone();
    let spawned = std::thread::Builder::new().name("ferrum-clip-image".into()).spawn(move || {
        let _ = tx.send(platform::read(&roots, &r2));
    });
    if spawned.is_err() {
        return None;
    }
    match rx.recv_timeout(READ_TIMEOUT) {
        Ok(i) => i.filter(|i| i.bytes.len() <= MAX_IMAGE_BYTES),
        Err(_) => {
            kill(&running);
            None
        }
    }
}

fn kill(running: &Running) {
    if let Some(mut c) = running.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

#[cfg(windows)]
mod platform {
    use super::ClipImage;

    pub fn read(_roots: &[std::path::PathBuf], _running: &super::Running) -> Option<ClipImage> {
        use clipboard_win::{Clipboard, formats, get, raw};
        let _clip = Clipboard::new_attempts(10).ok()?;
        if let Some(png) = raw::register_format("PNG")
            && raw::is_format_avail(png.get())
            && let Ok(bytes) = get::<Vec<u8>, _>(formats::RawData(png.get()))
            && bytes.starts_with(b"\x89PNG")
        {
            return Some(ClipImage { mime: "image/png".into(), bytes });
        }
        // CF_DIB: a BITMAPINFOHEADER and the pixels
        if raw::is_format_avail(formats::CF_DIB)
            && let Ok(dib) = get::<Vec<u8>, _>(formats::RawData(formats::CF_DIB))
            && let Some(bytes) = super::png_from_dib(&dib)
        {
            return Some(ClipImage { mime: "image/png".into(), bytes });
        }
        None
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod platform {
    use super::{ClipImage, Running};
    use ferrum_platform::cli;
    use std::io::Read;
    use std::path::PathBuf;
    use std::process::Stdio;

    /// The shared invocation (`ferrum_platform::cli`): `name` by Ferrum's program policy
    /// (absolute PATH entries only, never inside a workspace folder, an `env` interpreter by
    /// the same policy), in the neutral directory, a sanitized PATH; the child is kept in
    /// `running` so a timed-out read kills it.
    fn run(name: &str, args: &[&str], roots: &[PathBuf], running: &Running) -> Option<Vec<u8>> {
        let p = cli::Program::resolve(name, roots).ok()?;
        let mut c = cli::invocation(&p, args, cli::Cwd::Neutral, roots, None).command();
        let mut child = c.stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
        let stdout = child.stdout.take();
        *running.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
        let mut out = Vec::new();
        let r = stdout?.take(super::MAX_IMAGE_BYTES as u64 + 1).read_to_end(&mut out);
        super::kill(running);
        r.ok()?;
        out.starts_with(b"\x89PNG").then_some(out)
    }

    pub fn read(roots: &[PathBuf], running: &Running) -> Option<ClipImage> {
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
        let bytes = if wayland { run("wl-paste", &["--no-newline", "--type", "image/png"], roots, running) } else { None }
            .or_else(|| run("xclip", &["-selection", "clipboard", "-t", "image/png", "-o"], roots, running))?;
        Some(ClipImage { mime: "image/png".into(), bytes })
    }
}

#[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
mod platform {
    pub fn read(_roots: &[std::path::PathBuf], _running: &super::Running) -> Option<super::ClipImage> {
        None
    }
}

/// A Windows `CF_DIB` (BITMAPINFOHEADER + optional masks / palette + pixels) as PNG.
/// Uncompressed 24 / 32-bit (`BI_RGB`, `BI_BITFIELDS` with the usual masks) only.
pub fn png_from_dib(dib: &[u8]) -> Option<Vec<u8>> {
    let u32_at = |o: usize| dib.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let i32_at = |o: usize| u32_at(o).map(|v| v as i32);
    let u16_at = |o: usize| dib.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let header = u32_at(0)? as usize;
    let w = i32_at(4)?;
    let h = i32_at(8)?;
    let bpp = u16_at(14)?;
    let compression = u32_at(16)?;
    if w <= 0 || h == 0 || w > 16384 || h.unsigned_abs() > 16384 || !(bpp == 24 || bpp == 32) || !(compression == 0 || compression == 3) {
        return None;
    }
    let mut off = header;
    if compression == 3 && header == 40 {
        off += 12; // the three colour masks follow a plain BITMAPINFOHEADER
    }
    let (w, top_down, h) = (w as usize, h < 0, h.unsigned_abs() as usize);
    let stride = (w * bpp as usize / 8).div_ceil(4) * 4;
    let pixels = dib.get(off..off + stride * h)?;
    let mut rgba = vec![0u8; w * h * 4];
    // 32-bit DIBs from many sources leave alpha 0: then the image is opaque
    let alpha_used = bpp == 32 && pixels.chunks(stride).any(|row| row[..w * 4].chunks(4).any(|p| p[3] != 0));
    for y in 0..h {
        let src = &pixels[(if top_down { y } else { h - 1 - y }) * stride..];
        for x in 0..w {
            let (b, g, r, a) = if bpp == 32 { (src[x * 4], src[x * 4 + 1], src[x * 4 + 2], if alpha_used { src[x * 4 + 3] } else { 255 }) } else { (src[x * 3], src[x * 3 + 1], src[x * 3 + 2], 255) };
            rgba[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[r, g, b, a]);
        }
    }
    encode_png(w as u32, h as u32, &rgba)
}

/// RGBA pixels as PNG.
pub fn encode_png(w: u32, h: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        let mut wr = e.write_header().ok()?;
        wr.write_image_data(rgba).ok()?;
    }
    Some(out)
}

/// A PNG decoded and scaled down to fit `max` x `max` (a thumbnail): (width, height, RGBA).
/// Images larger than 64 megapixels are not decoded.
pub fn png_thumbnail(bytes: &[u8], max: u32) -> Option<(u32, u32, Vec<u8>)> {
    let mut d = png::Decoder::new(std::io::Cursor::new(bytes));
    d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = d.read_info().ok()?;
    let (w, h) = (r.info().width, r.info().height);
    if w == 0 || h == 0 || (w as u64) * (h as u64) > 64_000_000 {
        return None;
    }
    let mut buf = vec![0; r.output_buffer_size()?];
    let info = r.next_frame(&mut buf).ok()?;
    let ch = match info.color_type {
        png::ColorType::Rgba => 4,
        png::ColorType::Rgb => 3,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Grayscale => 1,
        png::ColorType::Indexed => return None,
    };
    let scale = (max as f32 / w.max(h) as f32).min(1.0);
    let (tw, th) = (((w as f32 * scale).round() as u32).max(1), ((h as f32 * scale).round() as u32).max(1));
    let mut out = vec![0u8; (tw * th * 4) as usize];
    for y in 0..th {
        for x in 0..tw {
            let sx = ((x as f32 + 0.5) / scale) as u32;
            let sy = ((y as f32 + 0.5) / scale) as u32;
            let i = ((sy.min(h - 1) * w + sx.min(w - 1)) as usize) * ch;
            let p = &buf[i..i + ch];
            let px = match ch {
                4 => [p[0], p[1], p[2], p[3]],
                3 => [p[0], p[1], p[2], 255],
                2 => [p[0], p[0], p[0], p[1]],
                _ => [p[0], p[0], p[0], 255],
            };
            out[((y * tw + x) * 4) as usize..((y * tw + x) * 4 + 4) as usize].copy_from_slice(&px);
        }
    }
    Some((tw, th, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dib_to_png_and_thumbnail() {
        // a 2 x 2 bottom-up 24-bit DIB: blue, green / red, white
        let mut dib = Vec::new();
        dib.extend(40u32.to_le_bytes());
        dib.extend(2i32.to_le_bytes());
        dib.extend(2i32.to_le_bytes());
        dib.extend(1u16.to_le_bytes());
        dib.extend(24u16.to_le_bytes());
        dib.extend(0u32.to_le_bytes());
        dib.extend([0u8; 20]);
        // bottom row first: red, white (+2 padding)
        dib.extend([0, 0, 255, 255, 255, 255, 0, 0]);
        // top row: blue, green
        dib.extend([255, 0, 0, 0, 255, 0, 0, 0]);
        let png = png_from_dib(&dib).unwrap();
        let (w, h, px) = png_thumbnail(&png, 64).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(&px[0..4], &[0, 0, 255, 255], "top-left blue");
        assert_eq!(&px[4..8], &[0, 255, 0, 255]);
        assert_eq!(&px[8..12], &[255, 0, 0, 255]);
        // scaled down
        let big = encode_png(200, 100, &vec![128u8; 200 * 100 * 4]).unwrap();
        let (w, h, _) = png_thumbnail(&big, 64).unwrap();
        assert_eq!((w, h), (64, 32));
        assert!(png_from_dib(b"nonsense").is_none());
    }
}

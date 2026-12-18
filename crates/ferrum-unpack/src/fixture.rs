//! Archives for tests: a `ustar` writer that writes exactly what it is told, a hostile entry
//! too, and the gzip around it. The release's archives are built by the release scripts; this
//! writes the same format.

use std::io::Write;

/// One entry of an archive under construction.
#[derive(Clone, Debug)]
pub struct Entry {
    pub path: Vec<u8>,
    /// The type flag of the header: `b'0'` a file, `b'5'` a directory, `b'2'` a symbolic link...
    pub kind: u8,
    pub data: Vec<u8>,
    /// The size the header claims, when it is not the data's.
    pub claimed: Option<u64>,
    pub link: Vec<u8>,
}

pub fn file(path: &str, data: &[u8]) -> Entry {
    Entry { path: path.as_bytes().to_vec(), kind: b'0', data: data.to_vec(), claimed: None, link: Vec::new() }
}

pub fn dir(path: &str) -> Entry {
    Entry { path: format!("{path}/").into_bytes(), kind: b'5', data: Vec::new(), claimed: None, link: Vec::new() }
}

/// An entry of another kind (`b'2'`: a symbolic link to `link`, `b'1'`: a hard link, ...).
pub fn special(path: &str, kind: u8, link: &str) -> Entry {
    Entry { path: path.as_bytes().to_vec(), kind, data: Vec::new(), claimed: None, link: link.as_bytes().to_vec() }
}

fn octal(field: &mut [u8], n: u64) {
    let s = format!("{:0width$o}", n, width = field.len() - 1);
    field[..s.len()].copy_from_slice(s.as_bytes());
}

/// The header block and the padded data of one entry.
pub fn entry_bytes(e: &Entry) -> Vec<u8> {
    let mut h = [0u8; 512];
    // A path of more than 100 bytes is split at a slash into the prefix and the name.
    let (prefix, name): (&[u8], &[u8]) = if e.path.len() <= 100 {
        (&[], &e.path)
    } else {
        let cut = (0..e.path.len()).rev().find(|i| e.path[*i] == b'/' && e.path.len() - i - 1 <= 100 && *i <= 155).expect("a path that fits a ustar header");
        (&e.path[..cut], &e.path[cut + 1..])
    };
    h[..name.len()].copy_from_slice(name);
    h[345..345 + prefix.len()].copy_from_slice(prefix);
    octal(&mut h[100..108], if e.kind == b'5' { 0o755 } else { 0o644 });
    octal(&mut h[108..116], 0);
    octal(&mut h[116..124], 0);
    octal(&mut h[124..136], e.claimed.unwrap_or(e.data.len() as u64));
    octal(&mut h[136..148], 0);
    h[156] = e.kind;
    h[157..157 + e.link.len()].copy_from_slice(&e.link);
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[148..156].copy_from_slice(b"        ");
    let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
    let s = format!("{sum:06o}\0 ");
    h[148..156].copy_from_slice(s.as_bytes());
    let mut out = h.to_vec();
    out.extend_from_slice(&e.data);
    out.resize(out.len() + (512 - e.data.len() % 512) % 512, 0);
    out
}

/// The archive of `entries`, not compressed: every entry, then the two empty blocks of the end.
pub fn tar(entries: &[Entry]) -> Vec<u8> {
    let mut out: Vec<u8> = entries.iter().flat_map(entry_bytes).collect();
    out.resize(out.len() + 1024, 0);
    out
}

pub fn gzip(data: &[u8]) -> Vec<u8> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(6));
    enc.write_all(data).expect("writing to memory");
    enc.finish().expect("writing to memory")
}

/// The `.tar.gz` of `entries`. The same entries give the same bytes.
pub fn tar_gz(entries: &[Entry]) -> Vec<u8> {
    gzip(&tar(entries))
}

/// The listing text of an archive of plain files and directories, as [`crate::Listing::text`]
/// writes it for the unpacked tree (`sha256` is the caller's): the directories above every file
/// included.
pub fn listing_text(entries: &[Entry], sha256: &dyn Fn(&[u8]) -> [u8; 32]) -> String {
    let mut lines: Vec<(String, String)> = Vec::new();
    let add_dir = |lines: &mut Vec<(String, String)>, d: &str| {
        if !lines.iter().any(|(p, _)| p == d) {
            lines.push((d.to_string(), format!("{d}/\n")));
        }
    };
    for e in entries {
        let path = String::from_utf8_lossy(&e.path).trim_end_matches('/').to_string();
        let mut end = 0;
        while let Some(i) = path[end..].find('/') {
            add_dir(&mut lines, &path[..end + i]);
            end += i + 1;
        }
        if e.kind == b'5' {
            add_dir(&mut lines, &path);
        } else {
            let hex: String = sha256(&e.data).iter().map(|b| format!("{b:02x}")).collect();
            lines.push((path.clone(), format!("{path}\t{}\t{hex}\n", e.data.len())));
        }
    }
    lines.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    lines.into_iter().map(|(_, l)| l).collect()
}

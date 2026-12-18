//! A language server of several files travels as ONE archive, `ferrum-lsp-<server>-<version>-
//! <platform>.tar.gz`, built by the release scripts. This crate unpacks such an archive and
//! checks the unpacked tree later, for the editor's store and for the host's alike.
//!
//! **The archive** is a gzip stream of one member holding a POSIX `ustar` archive of regular
//! files and directories only. Everything else is refused, and so is every archive that breaks
//! a bound of [`Limits`], before a byte of the offending entry is written:
//!
//! * an entry that is no regular file and no directory: a symbolic or hard link, a device, a
//!   FIFO, a sparse file, a pax or GNU extension header;
//! * a path that is not relative and plain ([`check_path`]): absolute, with `..`, a backslash,
//!   a drive letter, a NUL, a name Windows reserves, too deep or too long;
//! * the same path twice, and two paths that differ only in the case of their letters (the tree
//!   may be unpacked on Windows or macOS);
//! * more entries, a larger file, a larger total, or more unpacked bytes for each packed one
//!   than the limits allow;
//! * a header whose checksum is wrong, an archive that ends early, and anything after its end.
//!
//! **Unpacking** ([`unpack`]) writes into a new directory made exclusively next to the
//! destination, every file created exclusively (a link is never followed), and renames it
//! into place only when the whole archive was read and the tree's digest is the expected
//! one. Files get mode 0400 (0500 for the executables the caller names), directories 0700.
//! Whatever fails, the new directory is removed and the destination is as it was.
//!
//! **The tree's digest** is the SHA-256 of its listing: one line per entry, sorted by path,
//! `<path>\t<size>\t<sha256>\n` for a file and `<path>/\n` for a directory. The listing is
//! kept in the tree as [`STAMP`]; the archive is not needed again. [`verify`] reads the whole
//! tree back (links are never followed), and it passes only when the listing of what is there
//! has the expected digest: a file that was changed, added or removed fails it.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub mod fixture;

/// The SHA-256 of the caller.
pub trait Digest {
    fn new() -> Self;
    fn update(&mut self, data: &[u8]);
    fn finish(self) -> [u8; 32];
}

/// The listing of the tree, kept at its top. No archive member can have this name (a name
/// never starts with a dot).
pub const STAMP: &str = ".ferrum-tree";

/// The hard bounds of an archive and of a tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Files and directories together.
    pub max_entries: usize,
    /// The unpacked bytes of all files.
    pub max_total: u64,
    pub max_file: u64,
    /// Path components of one entry.
    pub max_depth: usize,
    /// Bytes of one path component.
    pub max_name: usize,
    /// Bytes of a whole relative path.
    pub max_path: usize,
    /// Unpacked bytes for each packed byte.
    pub max_ratio: u64,
}

/// The bounds of a language server. The largest server of the catalogue (clangd for macOS) is
/// one program of 177 MB and 333 headers of 16 MB together, at most 7 directories deep with
/// names of at most 36 bytes, and packs to a third of its size: each bound leaves at least
/// twice that.
pub const LIMITS: Limits = Limits { max_entries: 2048, max_total: 512 * 1024 * 1024, max_file: 384 * 1024 * 1024, max_depth: 12, max_name: 100, max_path: 240, max_ratio: 64 };

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The archive, or the tree, is not what it must be.
    Refused(String),
    Io(String),
}

impl Error {
    pub fn message(&self) -> String {
        match self {
            Error::Refused(why) | Error::Io(why) => why.clone(),
        }
    }
}

fn refused<T>(why: impl Into<String>) -> Result<T, Error> {
    Err(Error::Refused(why.into()))
}

fn io_err(what: &Path) -> impl Fn(io::Error) -> Error + '_ {
    move |e| Error::Io(format!("{}: {e}", what.display()))
}

/// One name of a path: letters, digits and `. - _ +`, not starting with a dot, not ending in
/// a dot, and no name Windows reserves. This one rule covers `..`, a backslash, a colon (drive
/// letters, alternate streams), NUL and control characters, and everything not ASCII.
fn check_name(name: &str, limits: &Limits) -> Result<(), String> {
    if name.is_empty() {
        return Err("an empty name".into());
    }
    if name.len() > limits.max_name {
        return Err(format!("a name of more than {} bytes", limits.max_name));
    }
    if !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+')) {
        return Err("only letters, digits and . - _ + are allowed in a name".into());
    }
    if name.starts_with('.') || name.ends_with('.') {
        return Err("a name that starts or ends with a dot".into());
    }
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && matches!(stem.as_bytes()[3], b'1'..=b'9'));
    if device {
        return Err("a name Windows reserves".into());
    }
    Ok(())
}

/// A relative path of plain names separated by `/`, within the limits.
pub fn check_path(path: &str, limits: &Limits) -> Result<(), String> {
    if path.len() > limits.max_path {
        return Err(format!("a path of more than {} bytes", limits.max_path));
    }
    let mut depth = 0;
    for name in path.split('/') {
        check_name(name, limits)?;
        depth += 1;
    }
    if depth > limits.max_depth {
        return Err(format!("more than {} directories deep", limits.max_depth));
    }
    Ok(())
}

fn hex(h: &[u8; 32]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(64);
    for b in h {
        s.push(DIGITS[(b >> 4) as usize] as char);
        s.push(DIGITS[(b & 15) as usize] as char);
    }
    s
}

/// What a tree holds: its entries sorted by path, `None` for a directory and the size and the
/// SHA-256 for a file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing(Vec<Listed>);

/// One entry of a listing: its path, and for a file its size and SHA-256.
type Listed = (String, Option<(u64, [u8; 32])>);

impl Listing {
    fn sorted(mut entries: Vec<Listed>) -> Listing {
        entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        Listing(entries)
    }

    /// The text whose SHA-256 is the tree's digest, and the content of [`STAMP`].
    pub fn text(&self) -> String {
        let mut s = String::new();
        for (path, file) in &self.0 {
            match file {
                Some((size, sha)) => s.push_str(&format!("{path}\t{size}\t{}\n", hex(sha))),
                None => s.push_str(&format!("{path}/\n")),
            }
        }
        s
    }

    pub fn digest<D: Digest>(&self) -> [u8; 32] {
        let mut d = D::new();
        d.update(self.text().as_bytes());
        d.finish()
    }

    /// The bytes of all files.
    pub fn bytes(&self) -> u64 {
        self.0.iter().filter_map(|(_, f)| f.map(|(size, _)| size)).sum()
    }

    pub fn files(&self) -> usize {
        self.0.iter().filter(|(_, f)| f.is_some()).count()
    }

    pub fn has_file(&self, path: &str) -> bool {
        self.0.iter().any(|(p, f)| p == path && f.is_some())
    }
}

/// The bytes of all files of the tree at `dir`, as its [`STAMP`] lists them: nothing else is
/// read. `None`: no tree is there (or its stamp is not a listing).
pub fn listed_bytes(dir: &Path) -> Option<u64> {
    let m = std::fs::symlink_metadata(dir.join(STAMP)).ok()?;
    if !m.is_file() || m.len() > 4 * 1024 * 1024 {
        return None;
    }
    let text = std::fs::read_to_string(dir.join(STAMP)).ok()?;
    let mut total = 0u64;
    for line in text.lines() {
        let mut fields = line.split('\t');
        let (_, size) = (fields.next()?, fields.next());
        if let Some(size) = size {
            total = total.checked_add(size.parse().ok()?)?;
        }
    }
    Some(total)
}

// ---------------------------------------------------------------- reading the archive

/// Counts what the gzip decoder is given, so the ratio is known while reading.
struct Counted<R> {
    inner: R,
    read: u64,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read += n as u64;
        Ok(n)
    }
}

const BLOCK: usize = 512;

struct Tar<R: Read> {
    gz: flate2::bufread::GzDecoder<BufReader<Counted<R>>>,
    /// Unpacked bytes read so far.
    unpacked: u64,
    budget: u64,
    max_ratio: u64,
}

impl<R: Read> Tar<R> {
    /// Fill `buf` whole. `Ok(false)`: the stream ended before its first byte.
    fn fill(&mut self, buf: &mut [u8]) -> Result<bool, Error> {
        let mut got = 0;
        while got < buf.len() {
            match self.gz.read(&mut buf[got..]) {
                Ok(0) if got == 0 => return Ok(false),
                Ok(0) => return refused("the archive ends in the middle of an entry"),
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return refused(format!("the archive is damaged: {e}")),
            }
        }
        self.unpacked += got as u64;
        if self.unpacked > self.budget {
            return refused("the archive unpacks to more than a language server may have");
        }
        // The packed bytes handed to the decoder so far (it reads ahead by one buffer).
        let packed = self.gz.get_ref().get_ref().read.max(1);
        if self.unpacked > packed.saturating_mul(self.max_ratio).saturating_add(1024 * 1024) {
            return refused("the archive unpacks to far more than its size");
        }
        Ok(true)
    }

    fn block(&mut self) -> Result<Option<[u8; BLOCK]>, Error> {
        let mut b = [0u8; BLOCK];
        Ok(self.fill(&mut b)?.then_some(b))
    }
}

/// A number field of a header: octal digits, ended by a space or a NUL.
fn octal(field: &[u8]) -> Option<u64> {
    let digits: Vec<u8> = field.iter().copied().skip_while(|b| *b == b' ').take_while(|b| *b != 0 && *b != b' ').collect();
    if digits.is_empty() || !digits.iter().all(|b| (b'0'..=b'7').contains(b)) {
        return None;
    }
    digits.iter().try_fold(0u64, |n, d| n.checked_mul(8)?.checked_add(u64::from(d - b'0')))
}

fn text_field(field: &[u8]) -> Option<&str> {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    // A NUL ends the field: nothing may follow it.
    if field[end..].iter().any(|b| *b != 0) {
        return None;
    }
    std::str::from_utf8(&field[..end]).ok()
}

enum Kind {
    File(u64),
    Dir,
}

/// The path and the kind of a header block, every rule checked.
fn header(b: &[u8; BLOCK], limits: &Limits) -> Result<(String, Kind), Error> {
    let stored = octal(&b[148..156]).ok_or_else(|| Error::Refused("the archive has a header without a checksum".into()))?;
    let sum: u64 = b.iter().enumerate().map(|(i, v)| if (148..156).contains(&i) { 32 } else { u64::from(*v) }).sum();
    if sum != stored {
        return refused("the archive has a header with a wrong checksum");
    }
    if &b[257..263] != b"ustar\0" || &b[263..265] != b"00" {
        return refused("the archive is not a ustar archive");
    }
    let (Some(name), Some(prefix)) = (text_field(&b[0..100]), text_field(&b[345..500])) else { return refused("the archive has a name that is not plain text") };
    let mut path = if prefix.is_empty() { name.to_string() } else { format!("{prefix}/{name}") };
    let kind = match b[156] {
        b'0' | 0 => Kind::File(0),
        b'5' => Kind::Dir,
        b'1' => return refused(format!("the archive holds a hard link ({path:?})")),
        b'2' => return refused(format!("the archive holds a symbolic link ({path:?})")),
        b'3' | b'4' => return refused(format!("the archive holds a device ({path:?})")),
        b'6' => return refused(format!("the archive holds a FIFO ({path:?})")),
        other => return refused(format!("the archive holds an entry of the kind {:?} ({path:?})", other as char)),
    };
    if matches!(kind, Kind::Dir) && path.ends_with('/') {
        path.pop();
    }
    check_path(&path, limits).map_err(|why| Error::Refused(format!("the archive holds {path:?}: {why}")))?;
    // A size with the high bit set is the binary form of a GNU archive: not ustar.
    let size = octal(&b[124..136]).ok_or_else(|| Error::Refused(format!("the archive has no size for {path:?}")))?;
    match kind {
        Kind::Dir if size != 0 => refused(format!("the archive has a directory with a size ({path:?})")),
        Kind::Dir => Ok((path, Kind::Dir)),
        Kind::File(_) => Ok((path, Kind::File(size))),
    }
}

// ---------------------------------------------------------------- the new directory

/// The directory being filled; removed when dropped unless it was moved into place.
struct Fresh {
    path: PathBuf,
    keep: bool,
}

impl Drop for Fresh {
    fn drop(&mut self) {
        if !self.keep {
            let _ = remove_tree(&self.path);
        }
    }
}

fn mkdir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    std::fs::create_dir(path)
}

fn unique(prefix: &str) -> String {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    format!("{prefix}{}-{}-{nanos:08x}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

const UNPACKING: &str = ".unpack-";
const REPLACED: &str = ".old-";

/// A new directory next to `dest`, made exclusively: a name that exists, a link too, is never
/// used.
fn fresh_sibling(dest: &Path) -> Result<Fresh, Error> {
    let parent = dest.parent().filter(|p| !p.as_os_str().is_empty()).ok_or_else(|| Error::Io(format!("{} has no directory above it", dest.display())))?;
    let mut last = None;
    for _ in 0..8 {
        let path = parent.join(unique(UNPACKING));
        match mkdir(&path) {
            Ok(()) => return Ok(Fresh { path, keep: false }),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last = Some(e),
            Err(e) => return Err(io_err(&path)(e)),
        }
    }
    Err(Error::Io(format!("no new directory could be made in {}: {}", parent.display(), last.map(|e| e.to_string()).unwrap_or_default())))
}

/// Nobody may write the file; only its owner may read it and, when it is a program, run it.
fn seal(file: &File, path: &Path, program: bool) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = path;
        file.set_permissions(std::fs::Permissions::from_mode(if program { 0o500 } else { 0o400 }))
    }
    #[cfg(not(unix))]
    {
        let _ = (file, program);
        let mut p = std::fs::metadata(path)?.permissions();
        p.set_readonly(true);
        std::fs::set_permissions(path, p)
    }
}

/// Remove the directory `path` with what is in it; a link at `path`, or in it, is removed as
/// the name it is and never followed. (Windows deletes no read-only file: the attribute is
/// cleared first.)
pub fn remove_tree(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(m) if m.is_dir() => {
            #[cfg(windows)]
            clear_read_only(path);
            std::fs::remove_dir_all(path)
        }
        Ok(_) => std::fs::remove_file(path),
    }
}

#[cfg(windows)]
fn clear_read_only(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(m) = std::fs::symlink_metadata(&p) else { continue };
        if m.is_dir() {
            clear_read_only(&p);
        } else if m.permissions().readonly() {
            let mut perm = m.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            let _ = std::fs::set_permissions(&p, perm);
        }
    }
}

/// Delete what an unpacking that never ended (the process was killed) left next to `dest`:
/// its directories older than `older_than`. Nothing behind a link is looked at.
pub fn remove_stale(dest: &Path, older_than: std::time::Duration) {
    let Some(parent) = dest.parent() else { return };
    let Ok(rd) = std::fs::read_dir(parent) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !(name.starts_with(UNPACKING) || name.starts_with(REPLACED)) {
            continue;
        }
        // `DirEntry::metadata` does not follow a link.
        let old = e.metadata().ok().filter(|m| m.is_dir()).and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|age| age > older_than);
        if old {
            let _ = remove_tree(&e.path());
        }
    }
}

// ---------------------------------------------------------------- unpack

/// What the archive's paths were, by their lower-case spelling.
#[derive(Default)]
struct Seen {
    /// lower-case path -> (the path as spelled, is it a directory, was it an entry itself)
    paths: HashMap<String, (String, bool, bool)>,
}

impl Seen {
    /// Note the directories above `path`: each must be a directory spelled exactly so. The
    /// new ones are returned, outermost first.
    fn parents(&mut self, path: &str) -> Result<Vec<String>, Error> {
        let mut new = Vec::new();
        let mut end = 0;
        while let Some(i) = path[end..].find('/') {
            let dir = &path[..end + i];
            end += i + 1;
            match self.paths.get(&dir.to_ascii_lowercase()) {
                Some((spelled, true, _)) if spelled == dir => {}
                Some((spelled, true, _)) => return refused(format!("the archive holds {dir:?} and {spelled:?}, which differ only in case")),
                Some((spelled, false, _)) => return refused(format!("the archive holds {path:?} below the file {spelled:?}")),
                None => {
                    self.paths.insert(dir.to_ascii_lowercase(), (dir.to_string(), true, false));
                    new.push(dir.to_string());
                }
            }
        }
        Ok(new)
    }

    /// Note the entry `path`. `Ok(false)`: a directory that is there already, as the parent of
    /// an earlier entry.
    fn entry(&mut self, path: &str, dir: bool) -> Result<bool, Error> {
        match self.paths.get_mut(&path.to_ascii_lowercase()) {
            None => {
                self.paths.insert(path.to_ascii_lowercase(), (path.to_string(), dir, true));
                Ok(true)
            }
            Some((spelled, _, _)) if spelled != path => refused(format!("the archive holds {path:?} and {spelled:?}, which differ only in case")),
            Some((_, true, listed @ false)) if dir => {
                *listed = true;
                Ok(false)
            }
            Some(_) => refused(format!("the archive holds {path:?} twice")),
        }
    }
}

fn join(root: &Path, path: &str) -> PathBuf {
    path.split('/').fold(root.to_path_buf(), |p, name| p.join(name))
}

/// Unpack the archive read from `archive` to the directory `dest` (see the crate docs).
/// `executables`: the files that are programs, each of which the archive must hold.
/// `expect`: the digest the tree must have. With `Ok`, `dest` is the complete tree and holds
/// its [`STAMP`]; what was at `dest` before is gone. With `Err`, `dest` is as it was.
pub fn unpack<D: Digest>(archive: impl Read, dest: &Path, executables: &[&str], expect: Option<&[u8; 32]>, limits: &Limits) -> Result<Listing, Error> {
    let fresh = fresh_sibling(dest)?;
    let listing = fill::<D>(archive, &fresh.path, executables, limits)?;
    let digest = listing.digest::<D>();
    if expect.is_some_and(|e| *e != digest) {
        return refused("the unpacked files did not match their checksum");
    }
    let stamp = fresh.path.join(STAMP);
    let mut f = ferrum_platform::private::create_new_private(&stamp).map_err(io_err(&stamp))?;
    f.write_all(listing.text().as_bytes()).and_then(|()| f.sync_all()).map_err(io_err(&stamp))?;
    seal(&f, &stamp, false).map_err(io_err(&stamp))?;
    drop(f);
    ferrum_platform::private::sync_dir(&fresh.path);
    publish(fresh, dest)?;
    Ok(listing)
}

/// Move the filled directory to `dest`. What is at `dest` is moved aside first and removed
/// after; when the move fails it is put back.
fn publish(mut fresh: Fresh, dest: &Path) -> Result<(), Error> {
    let aside = match std::fs::symlink_metadata(dest) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(io_err(dest)(e)),
        Ok(_) => {
            let aside = dest.with_file_name(unique(REPLACED));
            std::fs::rename(dest, &aside).map_err(io_err(dest))?;
            Some(aside)
        }
    };
    if let Err(e) = std::fs::rename(&fresh.path, dest) {
        if let Some(aside) = &aside {
            let _ = std::fs::rename(aside, dest);
        }
        return Err(io_err(dest)(e));
    }
    fresh.keep = true;
    if let Some(parent) = dest.parent() {
        ferrum_platform::private::sync_dir(parent);
    }
    if let Some(aside) = aside
        && let Err(e) = remove_tree(&aside)
    {
        return Err(Error::Io(format!("the copy that was replaced could not be removed ({}): {e}", aside.display())));
    }
    Ok(())
}

fn fill<D: Digest>(archive: impl Read, root: &Path, executables: &[&str], limits: &Limits) -> Result<Listing, Error> {
    // Headers and padding on top of the files' own bytes.
    let budget = limits.max_total.saturating_add((limits.max_entries as u64 + 64) * 2 * BLOCK as u64);
    let counted = Counted { inner: archive, read: 0 };
    let mut tar = Tar { gz: flate2::bufread::GzDecoder::new(BufReader::with_capacity(64 * 1024, counted)), unpacked: 0, budget, max_ratio: limits.max_ratio };
    let mut seen = Seen::default();
    let mut entries: Vec<Listed> = Vec::new();
    let mut total = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    let mut ended = false;
    while let Some(block) = tar.block()? {
        if block.iter().all(|b| *b == 0) {
            ended = true;
            break;
        }
        let (path, kind) = header(&block, limits)?;
        let new_dirs = seen.parents(&path)?;
        let is_dir = matches!(kind, Kind::Dir);
        let new = seen.entry(&path, is_dir)?;
        if entries.len() + new_dirs.len() + usize::from(new) > limits.max_entries {
            return refused(format!("the archive holds more than {} entries", limits.max_entries));
        }
        if let Kind::File(size) = kind {
            if size > limits.max_file {
                return refused(format!("the archive holds a file of {size} bytes ({path:?}), more than {}", limits.max_file));
            }
            total = total.saturating_add(size);
            if total > limits.max_total {
                return refused(format!("the archive unpacks to more than {} bytes", limits.max_total));
            }
        }
        // Everything about the entry is checked: only now is anything written for it.
        for dir in new_dirs {
            let p = join(root, &dir);
            mkdir(&p).map_err(io_err(&p))?;
            entries.push((dir, None));
        }
        let target = join(root, &path);
        match kind {
            Kind::Dir => {
                if new {
                    mkdir(&target).map_err(io_err(&target))?;
                    entries.push((path, None));
                }
            }
            Kind::File(size) => {
                let mut out = ferrum_platform::private::create_new_private(&target).map_err(io_err(&target))?;
                let mut d = D::new();
                let mut left = size;
                while left > 0 {
                    let n = left.min(buf.len() as u64) as usize;
                    if !tar.fill(&mut buf[..n])? {
                        return refused("the archive ends in the middle of a file");
                    }
                    out.write_all(&buf[..n]).map_err(io_err(&target))?;
                    d.update(&buf[..n]);
                    left -= n as u64;
                }
                let pad = (BLOCK - (size % BLOCK as u64) as usize) % BLOCK;
                if pad > 0 && !tar.fill(&mut buf[..pad])? {
                    return refused("the archive ends in the middle of a file");
                }
                out.sync_all().map_err(io_err(&target))?;
                seal(&out, &target, executables.contains(&path.as_str())).map_err(io_err(&target))?;
                entries.push((path, Some((size, d.finish()))));
            }
        }
    }
    if !ended {
        return refused("the archive has no end");
    }
    // After the end: zero blocks only (tar pads its last record), then the end of the gzip
    // stream, then nothing.
    let mut padding = 0;
    while let Some(block) = tar.block()? {
        padding += 1;
        if block.iter().any(|b| *b != 0) || padding > 64 {
            return refused("the archive has data after its end");
        }
    }
    let mut rest = tar.gz.into_inner();
    match rest.fill_buf() {
        Ok([]) => {}
        Ok(_) => return refused("the archive has data after its end"),
        Err(e) => return refused(format!("the archive is damaged: {e}")),
    }
    let listing = Listing::sorted(entries);
    for exe in executables {
        if !listing.has_file(exe) {
            return refused(format!("the archive has no {exe}"));
        }
    }
    Ok(listing)
}

// ---------------------------------------------------------------- the unpacked tree

/// What one entry of a tree looked like when the tree passed its check.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Seal {
    path: String,
    dir: bool,
    len: u64,
    modified: Option<SystemTime>,
    /// Unix: device, inode, mode and the time of the last change of the inode (which a write,
    /// a rename over the file or a change of its mode moves, and which cannot be set back).
    identity: (u64, u64, u32, i64, i64),
}

/// What a whole tree looked like: while it still looks so, it is not hashed again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeStamp(Vec<Seal>);

fn seal_of(path: String, m: &std::fs::Metadata) -> Seal {
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt;
        (m.dev(), m.ino(), m.mode(), m.ctime(), m.ctime_nsec())
    };
    #[cfg(not(unix))]
    let identity = (0, 0, 0, 0, 0);
    Seal { path, dir: m.is_dir(), len: if m.is_dir() { 0 } else { m.len() }, modified: if m.is_dir() { None } else { m.modified().ok() }, identity }
}

/// Every entry below `root` (the stamp at its top included), sorted, by `symlink_metadata`: a
/// link is an entry, never followed. Refused: anything that is no regular file and no
/// directory, a name that is not plain, and more than the limits allow.
fn walk(root: &Path, limits: &Limits) -> Result<Vec<(String, std::fs::Metadata)>, Error> {
    let top = std::fs::symlink_metadata(root).map_err(io_err(root))?;
    if !top.is_dir() {
        return refused(format!("{} is not a directory", root.display()));
    }
    let mut out = vec![(String::new(), top)];
    let mut dirs = vec![String::new()];
    while let Some(dir) = dirs.pop() {
        let at = if dir.is_empty() { root.to_path_buf() } else { join(root, &dir) };
        for e in std::fs::read_dir(&at).map_err(io_err(&at))? {
            let e = e.map_err(io_err(&at))?;
            let Some(name) = e.file_name().to_str().map(str::to_owned) else { return refused(format!("{} holds a name that is not plain text", at.display())) };
            let path = if dir.is_empty() { name.clone() } else { format!("{dir}/{name}") };
            let m = std::fs::symlink_metadata(e.path()).map_err(io_err(&e.path()))?;
            if path != STAMP {
                check_path(&path, limits).map_err(|why| Error::Refused(format!("the tree holds {path:?}: {why}")))?;
            }
            if m.is_dir() {
                dirs.push(path.clone());
            } else if !m.is_file() {
                return refused(format!("the tree holds {path:?}, which is no regular file"));
            }
            out.push((path, m));
            if out.len() > limits.max_entries + 2 {
                return refused(format!("the tree holds more than {} entries", limits.max_entries));
            }
        }
    }
    out.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    Ok(out)
}

/// What the tree at `root` looks like now, from the entries' metadata only. `None`: it is not
/// a tree that could pass [`verify`] (missing, a link, something in it that is no file).
pub fn stamp(root: &Path, limits: &Limits) -> Option<TreeStamp> {
    Some(TreeStamp(walk(root, limits).ok()?.into_iter().map(|(p, m)| seal_of(p, &m)).collect()))
}

/// Why a tree is not the expected one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeError {
    /// No directory is there.
    Missing,
    /// It differs from the expected tree, or holds what no tree may hold.
    Mismatch(String),
    Io(String),
}

impl TreeError {
    pub fn message(&self) -> String {
        match self {
            TreeError::Missing => "The files are missing.".into(),
            TreeError::Mismatch(why) => format!("The installed files did not match the expected checksum ({why})."),
            TreeError::Io(why) => format!("Could not read the files: {why}"),
        }
    }
}

/// Read the whole tree at `root` and pass only when it is exactly the tree with the digest
/// `expect`: every file and directory of its listing and nothing else, each file with its
/// size and SHA-256, and a [`STAMP`] that is that listing. On Unix, in addition, no entry may
/// be writable by the group or by others, and each of `executables` must be executable by its
/// owner. Returns what the tree looked like, for [`stamp`] to compare later.
pub fn verify<D: Digest>(root: &Path, expect: &[u8; 32], executables: &[&str], limits: &Limits) -> Result<TreeStamp, TreeError> {
    match std::fs::symlink_metadata(root) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(TreeError::Missing),
        Err(e) => return Err(TreeError::Io(format!("{}: {e}", root.display()))),
        Ok(m) if !m.is_dir() => return Err(TreeError::Mismatch("it is not a directory".into())),
        Ok(_) => {}
    }
    let walked = walk(root, limits).map_err(|e| match e {
        Error::Refused(why) => TreeError::Mismatch(why),
        Error::Io(why) => TreeError::Io(why),
    })?;
    let mismatch = |why: String| Err(TreeError::Mismatch(why));
    let mut entries = Vec::new();
    let mut seals = Vec::new();
    let mut total = 0u64;
    let mut has_stamp = false;
    let mut buf = vec![0u8; 256 * 1024];
    for (path, m) in walked {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if m.mode() & 0o022 != 0 {
                return mismatch(format!("{:?} is writable by other users", if path.is_empty() { "." } else { &path }));
            }
            if executables.contains(&path.as_str()) && m.mode() & 0o100 == 0 {
                return mismatch(format!("{path:?} is not executable"));
            }
        }
        seals.push(seal_of(path.clone(), &m));
        if path.is_empty() {
            continue;
        }
        if m.is_dir() {
            entries.push((path, None));
            continue;
        }
        if m.len() > limits.max_file {
            return mismatch(format!("{path:?} has {} bytes", m.len()));
        }
        total = total.saturating_add(m.len());
        if total > limits.max_total {
            return mismatch(format!("the tree has more than {} bytes", limits.max_total));
        }
        let at = join(root, &path);
        // The file itself, never what a link put in its place points to.
        let mut f = ferrum_platform::private::open_private_read(&at).map_err(|e| TreeError::Io(format!("{}: {e}", at.display())))?;
        let mut d = D::new();
        let mut read = 0u64;
        // At most the size plus one byte: a file that grows while it is read is caught.
        let mut r = (&mut f).take(m.len().saturating_add(1));
        loop {
            let n = r.read(&mut buf).map_err(|e| TreeError::Io(format!("{}: {e}", at.display())))?;
            if n == 0 {
                break;
            }
            d.update(&buf[..n]);
            read += n as u64;
        }
        if read != m.len() {
            return mismatch(format!("{path:?} changed while it was read"));
        }
        let sha = d.finish();
        if path == STAMP {
            // The stamp is the listing whose digest is expected.
            if sha != *expect {
                return mismatch("its listing is not the expected one".into());
            }
            has_stamp = true;
        } else {
            entries.push((path, Some((m.len(), sha))));
        }
    }
    if !has_stamp {
        return mismatch("it has no listing".into());
    }
    let listing = Listing::sorted(entries);
    if listing.digest::<D>() != *expect {
        return mismatch("a file was changed, added or removed".into());
    }
    for exe in executables {
        if !listing.has_file(exe) {
            return mismatch(format!("it has no {exe}"));
        }
    }
    Ok(TreeStamp(seals))
}

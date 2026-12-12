//! Writing a [`SaveSnapshot`](crate::SaveSnapshot) to disk without losing the
//! file's identity.
//!
//! Strategy:
//! 1. Resolve symlinks of the final path component (the link is kept, its target
//!    is written).
//! 2. Refuse read-only targets with [`SaveError::ReadOnly`] unless
//!    [`SaveOptions::with_overwrite_readonly`] is set.
//! 3. Normally write a uniquely named temp file next to the target (created with
//!    `O_EXCL` and the original mode, chowned to the original owner), fsync it and
//!    rename it over the target.
//! 4. Write in place (truncate + write + fsync) when the rename would change the
//!    file's identity: hard links (nlink > 1), non-regular files, a directory we
//!    cannot create files in, or an owner we cannot restore.
//!
//! Windows: the rename is `ReplaceFileW` (the target keeps its ACL, attributes,
//! alternate data streams, creation time and short name; an ACL it cannot carry
//! over makes it fail, and we then write in place), the hard-link count comes from
//! `nNumberOfLinks`, and a target held open by another program without delete
//! sharing (a sharing violation, retried for ~300 ms) is written in place instead,
//! which only fails if that program also denies writing.

use ferrum_platform::vfs::{Meta, VFile, Vfs};
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Typed save failure. Save functions return `anyhow::Error`; recover this with
/// `err.downcast_ref::<SaveError>()`.
#[derive(Debug)]
#[non_exhaustive]
pub enum SaveError {
    /// The target file is read-only. Retry with
    /// [`SaveOptions::with_overwrite_readonly`] to overwrite it anyway.
    ReadOnly { path: PathBuf },
    /// The buffer was decoded lossily (invalid bytes became U+FFFD); saving would
    /// destroy the original bytes. Retry with [`SaveOptions::with_allow_lossy`], or
    /// pick an encoding with [`Buffer::set_encoding`](crate::Buffer::set_encoding).
    LossyEncoding { path: PathBuf },
    /// Any other IO failure. `op` names the failing step.
    Io { path: PathBuf, op: &'static str, source: io::Error },
    /// A [`CommitGate`] said no: the target was not touched (the temp file is removed).
    Aborted { path: PathBuf },
    /// The file is not the one the save was prepared for ([`Guard`]): it changed on disk, was
    /// replaced by another file, appeared where none was, or was renamed away. The target
    /// was NOT touched and nothing is left behind (the temp file is removed: the text of the
    /// save is still the document's own, protected by its recovery data). `written`: the
    /// mismatch was found after the new bytes had been written to the temp file (the file
    /// changed WHILE the save ran) rather than before anything was written.
    /// `found`: the file the save found instead (`None`: none).
    Changed { path: PathBuf, written: bool, found: Option<FileStamp> },
    /// A write IN PLACE failed after the file had been truncated (a full disk, an I/O
    /// error): the file now holds part of this save's bytes (or none). `now`: the stamp of
    /// the handle written through — the file as this save left it.
    PartialInPlace { path: PathBuf, why: String, now: Option<FileStamp> },
}

impl fmt::Display for SaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SaveError::ReadOnly { path } => write!(f, "{} is read-only", path.display()),
            SaveError::LossyEncoding { path } => write!(
                f,
                "{} contained bytes invalid in its encoding; saving would replace them with U+FFFD",
                path.display()
            ),
            SaveError::Io { path, op, source } => write!(f, "{op} {}: {source}", path.display()),
            SaveError::Aborted { path } => write!(f, "saving {} was aborted before the file was replaced", path.display()),
            SaveError::Changed { path, written: false, .. } => write!(f, "{} changed on disk; it was not replaced", path.display()),
            SaveError::Changed { path, written: true, .. } => write!(f, "{} changed on disk while it was being saved; it was not replaced", path.display()),
            SaveError::PartialInPlace { why, .. } => write!(f, "{why} (the file was being rewritten in place and may be incomplete)"),
        }
    }
}

impl std::error::Error for SaveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SaveError::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// The identity of a file on disk as a save sees it: (device, inode) — (volume, file index)
/// where the platform reports one — length and modification time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub id: Option<(u64, u64)>,
    pub len: u64,
    pub mtime: Option<std::time::SystemTime>,
}

impl FileStamp {
    pub fn of(m: &fs::Metadata) -> FileStamp {
        #[cfg(unix)]
        let id = {
            use std::os::unix::fs::MetadataExt;
            Some((m.dev(), m.ino()))
        };
        #[cfg(not(unix))]
        let id = None;
        FileStamp { id, len: m.len(), mtime: m.modified().ok() }
    }

    /// The stamp of a [`Vfs`] stat (of a path, or of an open handle).
    pub fn of_meta(m: &Meta) -> FileStamp {
        FileStamp { id: m.id, len: m.len, mtime: m.mtime }
    }
}

/// Is `b` (what the document believes) still the file `n`? Identity when both know it
/// (unknown never contradicts), and the same length and modification time.
pub fn same_file(b: &FileStamp, n: &FileStamp) -> bool {
    let id_ok = match (b.id, n.id) {
        (Some(x), Some(y)) => x == y,
        _ => true,
    };
    id_ok && b.len == n.len && b.mtime == n.mtime
}

/// The conflict check of a save, against the file as it is when the save is prepared (taken
/// on the save's worker right before it writes). `believed`: what the document last
/// confirmed (its load / save / reload), `None` when it believes there is no file.
/// `overwrite`: the user already chose to replace whatever is there (Overwrite, a confirmed
/// Save As). Ok: what the final rename into place must still find (`None`: no file — the
/// rename never replaces one); Err: the file changed — the save does not write, the user is
/// asked ("changed on disk": Overwrite / Compare / Cancel).
#[allow(clippy::result_unit_err)]
pub fn save_check(believed: Option<FileStamp>, now: Option<FileStamp>, overwrite: bool) -> Result<Option<FileStamp>, ()> {
    save_check_of(believed, now, overwrite, None)
}

/// [`save_check`] where an Overwrite choice is bound to the file the user was shown
/// (`only`: `Some(None)` — no file was there; `None`: whatever is there now): a DIFFERENT
/// file at the path is not what the user chose to replace — Err, asked again.
#[allow(clippy::result_unit_err)]
pub fn save_check_of(believed: Option<FileStamp>, now: Option<FileStamp>, overwrite: bool, only: Option<Option<FileStamp>>) -> Result<Option<FileStamp>, ()> {
    match (believed, now) {
        (_, Some(_)) if overwrite && only == Some(None) => Err(()), // a file appeared since
        (_, None) => Ok(None), // gone (deleted on disk) or new: the save creates it
        (_, Some(n)) if overwrite => match only {
            Some(Some(o)) if !same_file(&o, &n) => Err(()),
            _ => Ok(Some(n)),
        },
        (Some(b), Some(n)) if same_file(&b, &n) => Ok(Some(n)),
        _ => Err(()),
    }
}

/// The final rename into place: may it replace what is at the target now? `expect`: what
/// [`save_check`] returned when the save was prepared. Absent then: only while still absent
/// (no-replace); present then: only the same file, unchanged.
pub fn rename_allowed(expect: Option<FileStamp>, now: Option<FileStamp>) -> bool {
    match (expect, now) {
        (None, None) => true,
        (Some(e), Some(n)) => same_file(&e, &n),
        _ => false,
    }
}

/// Whether a save checks the identity of the file it replaces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Guard {
    /// No check (configuration files, tools): the target is replaced whatever it is.
    #[default]
    None,
    /// A document's save: [`save_check`] before anything is written, [`rename_allowed`]
    /// right before the new bytes become the file ([`SaveError::Changed`] otherwise).
    Check { believed: Option<FileStamp>, overwrite: bool, only: Option<Option<FileStamp>> },
}

/// Overrides for saving. `SaveOptions::default()` is the safe behaviour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SaveOptions {
    /// Overwrite a read-only file (the "Overwrite" answer to [`SaveError::ReadOnly`]).
    pub overwrite_readonly: bool,
    /// Save a lossily decoded buffer anyway (the answer to [`SaveError::LossyEncoding`]).
    pub allow_lossy: bool,
    /// The identity check of a document's save.
    pub guard: Guard,
}

impl SaveOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_overwrite_readonly(mut self, yes: bool) -> Self {
        self.overwrite_readonly = yes;
        self
    }

    pub fn with_allow_lossy(mut self, yes: bool) -> Self {
        self.allow_lossy = yes;
        self
    }

    /// Check the target's identity ([`Guard::Check`]).
    pub fn with_guard(mut self, believed: Option<FileStamp>, overwrite: bool) -> Self {
        self.guard = Guard::Check { believed, overwrite, only: None };
        self
    }

    /// [`SaveOptions::with_guard`] whose Overwrite is bound to the file the user was shown
    /// ([`save_check_of`]).
    pub fn with_guard_of(mut self, believed: Option<FileStamp>, overwrite: bool, only: Option<Option<FileStamp>>) -> Self {
        self.guard = Guard::Check { believed, overwrite, only };
        self
    }
}

fn io_err(path: &Path, op: &'static str, source: io::Error) -> anyhow::Error {
    SaveError::Io { path: path.to_path_buf(), op, source }.into()
}

/// Follow symlinks of the last path component (also dangling ones, so saving
/// through a dangling link creates its target instead of replacing the link).
pub(crate) fn resolve_target(fs: &dyn Vfs, path: &Path) -> anyhow::Result<PathBuf> {
    let mut p = path.to_path_buf();
    for _ in 0..40 {
        match fs.symlink_metadata(&p) {
            Ok(m) if m.kind == ferrum_platform::vfs::Kind::Symlink => {
                let link = fs.read_link(&p).map_err(|e| io_err(&p, "reading link", e))?;
                p = if link.is_absolute() {
                    link
                } else {
                    p.parent().unwrap_or(Path::new("")).join(link)
                };
            }
            _ => return Ok(p),
        }
    }
    Err(io_err(path, "resolving", io::Error::other("too many levels of symbolic links")))
}

fn is_readonly(fs: &dyn Vfs, target: &Path, meta: &Meta) -> bool {
    if meta.readonly {
        return true;
    }
    // Write bits may be set for someone else only (e.g. 0644 owned by another user).
    meta.is_file() && matches!(fs.open_write(target), Err(e) if e.kind() == io::ErrorKind::PermissionDenied)
}

/// The bytes a save is about to make visible: length and [`hash128`](crate::hash::hash128).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WrittenBytes {
    pub len: u64,
    pub hash: u128,
    /// The file is about to be truncated and rewritten in place (not atomic: a crash in
    /// the middle leaves neither the old nor the new bytes on disk).
    pub in_place: bool,
}

/// Called with the exact bytes' identity after they are written and synced to the temp
/// file and BEFORE the rename makes them the file (in-place writes: before the file is
/// truncated). The crash journal makes its `saved` record durable here — and, before an
/// in-place write, a full copy of the text, since the old file is about to be destroyed.
pub type CommitHook<'a> = &'a dyn Fn(&WrittenBytes);

/// Like [`CommitHook`], but may stop the save: returning `false` removes the temp file and
/// leaves the target untouched ([`SaveError::Aborted`]). The two-phase remote save waits
/// here for the client's commit; a cancelled local save stops here. Once it returned `true`
/// the save is past its point of no return.
pub type CommitGate<'a> = &'a dyn Fn(&WrittenBytes) -> bool;

/// Counts and hashes everything written through it.
struct Tee<'a> {
    inner: &'a mut dyn Write,
    h: crate::hash::Hasher128,
}

impl Write for Tee<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.h.update(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Write `body` to `path` (see the module docs).
pub(crate) fn write_file(
    path: &Path,
    opts: &SaveOptions,
    body: &dyn Fn(&mut dyn Write) -> io::Result<()>,
) -> anyhow::Result<()> {
    write_file_hooked(path, opts, body, None)
}

/// [`write_file`] calling `hook` right before the new bytes become visible.
pub(crate) fn write_file_hooked(
    path: &Path,
    opts: &SaveOptions,
    body: &dyn Fn(&mut dyn Write) -> io::Result<()>,
    hook: Option<CommitHook<'_>>,
) -> anyhow::Result<()> {
    match hook {
        Some(h) => write_file_gated(path, opts, body, Some(&|w: &WrittenBytes| {
            h(w);
            true
        })),
        None => write_file_gated(path, opts, body, None),
    }
}

/// [`write_file`] calling `gate` right before the new bytes become visible; `false` aborts.
pub(crate) fn write_file_gated(
    path: &Path,
    opts: &SaveOptions,
    body: &dyn Fn(&mut dyn Write) -> io::Result<()>,
    hook: Option<CommitGate<'_>>,
) -> anyhow::Result<()> {
    write_file_on(&ferrum_platform::vfs::OsFs, path, opts, body, hook).map(|_| ())
}

/// The save itself, on the file system `fs`. Returns the stamp of the file WRITTEN, taken
/// from the handle the bytes went through (the temp file's handle after its sync, before
/// the rename; in place: the handle after the sync) — never from a later stat of the path,
/// which could already be another program's write.
pub fn write_file_on(
    fs: &dyn Vfs,
    path: &Path,
    opts: &SaveOptions,
    body: &dyn Fn(&mut dyn Write) -> io::Result<()>,
    hook: Option<CommitGate<'_>>,
) -> anyhow::Result<FileStamp> {
    let target = resolve_target(fs, path)?;
    let meta = match fs.metadata(&target) {
        Ok(m) => Some(m),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(io_err(&target, "reading metadata of", e)),
    };
    if meta.as_ref().is_some_and(Meta::is_dir) {
        return Err(io_err(&target, "writing", io::Error::other("is a directory")));
    }
    // The conflict check, against the file as it is now (before anything is written).
    let expect: Expect = match opts.guard {
        Guard::None => None,
        Guard::Check { believed, overwrite, only } => match save_check_of(believed, meta.as_ref().map(FileStamp::of_meta), overwrite, only) {
            Ok(e) => Some(e),
            Err(()) => return Err(SaveError::Changed { path: target, written: false, found: meta.as_ref().map(FileStamp::of_meta) }.into()),
        },
    };
    if let Some(m) = &meta {
        if !opts.overwrite_readonly && is_readonly(fs, &target, m) {
            return Err(SaveError::ReadOnly { path: target }.into());
        }
        if must_write_in_place(m) {
            return write_in_place(fs, &target, m, body, hook, expect);
        }
    }
    match write_atomic(fs, &target, meta.as_ref(), body, hook, expect) {
        Ok(s) => Ok(s),
        Err(Atomic::Fallback(e)) => match &meta {
            Some(m) => {
                log::info!("{}: atomic save not possible ({e:#}), writing in place", target.display());
                write_in_place(fs, &target, m, body, hook, expect)
            }
            None => Err(e),
        },
        Err(Atomic::Fatal(e)) => Err(e),
    }
}

/// Hard links (nlink > 1; Windows: an unreadable link count counts as linked) and
/// non-regular files keep their identity only when written in place.
fn must_write_in_place(m: &Meta) -> bool {
    !m.is_file() || m.nlink > 1
}

/// `None`: no identity check; `Some(e)`: what the rename into place must still find
/// ([`rename_allowed`]).
type Expect = Option<Option<FileStamp>>;

/// The file at `target` now (`Ok(None)`: none). A stat that FAILS says nothing about the
/// file — it is an error of the save, never "the file is gone" (found by the model test: a
/// stat denied for a moment was reported as "changed on disk").
fn stamp_now(fs: &dyn Vfs, target: &Path) -> anyhow::Result<Option<FileStamp>> {
    match fs.metadata(target) {
        Ok(m) => Ok(Some(FileStamp::of_meta(&m))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(target, "reading metadata of", e)),
    }
}

enum Atomic {
    /// The atomic path cannot preserve the file: write in place instead.
    Fallback(anyhow::Error),
    Fatal(anyhow::Error),
}

/// Removes the temp file on drop unless disarmed — through a handle on its folder taken
/// before the temp file was created, so it is removed even when the folder was renamed or
/// moved during the save (it was left there, with the user's text); by path
/// where the file system has no folder handles.
struct TempGuard<'a>(&'a dyn Vfs, Option<PathBuf>, Option<Box<dyn ferrum_platform::vfs::VDir>>);

impl Drop for TempGuard<'_> {
    fn drop(&mut self) {
        if let Some(p) = self.1.take() {
            let by_handle = match (&self.2, p.file_name()) {
                (Some(d), Some(n)) => d.remove_file(n).is_ok(),
                _ => false,
            };
            if !by_handle {
                self.0.remove_file(&p).ok();
            }
        }
    }
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// The name prefix of the temp files a save of a file named `base` creates next to it
/// (`.<base>.ferrum-save-`, followed by `<pid>-<n>-<nanos>`): lets a process sweep the
/// leftovers of a saver that was killed between writing and renaming.
pub fn save_temp_prefix(base: &str) -> String {
    // Keep the name well under NAME_MAX (255) whatever the original length.
    let mut short: String = base.chars().take(64).collect();
    while short.len() > 128 {
        short.pop();
    }
    format!(".{short}.ferrum-save-")
}

fn temp_name(base: &str) -> String {
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos() as u64 ^ d.as_secs().rotate_left(32));
    format!("{}{}-{n}-{nanos:x}", save_temp_prefix(base), std::process::id())
}

fn create_temp(fs: &dyn Vfs, dir: &Path, base: &str, mode: Option<u32>) -> Result<(Box<dyn VFile>, PathBuf), Atomic> {
    let mut last = None;
    for _ in 0..64 {
        let tmp = dir.join(temp_name(base));
        match fs.create_new(&tmp, mode) {
            Ok(f) => return Ok((f, tmp)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last = Some(e),
            Err(e) => {
                let fallback = matches!(e.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem);
                let err = io_err(&tmp, "creating", e);
                return Err(if fallback { Atomic::Fallback(err) } else { Atomic::Fatal(err) });
            }
        }
    }
    let e = last.unwrap_or_else(|| io::Error::other("temp name collision"));
    Err(Atomic::Fatal(io_err(dir, "creating temp file in", e)))
}

fn write_atomic(
    fs: &dyn Vfs,
    target: &Path,
    meta: Option<&Meta>,
    body: &dyn Fn(&mut dyn Write) -> io::Result<()>,
    hook: Option<CommitGate<'_>>,
    expect: Expect,
) -> Result<FileStamp, Atomic> {
    let dir = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let base = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mode = meta.map(|m| m.mode).filter(|m| *m != 0);
    let dir_handle = fs.open_dir(dir).ok();
    let (mut file, tmp) = create_temp(fs, dir, &base, mode)?;
    // (Dropped — the temp file removed — on every early return below.)
    let mut guard = TempGuard(fs, Some(tmp.clone()), dir_handle);

    let fatal = |op, e| Atomic::Fatal(io_err(&tmp, op, e));

    if let Some(m) = meta {
        match file.adopt_owner_and_mode(m) {
            Ok(true) => {}
            // Renaming would hand the file to us: keep its owner by writing in place.
            Ok(false) => return Err(Atomic::Fallback(io_err(&tmp, "restoring owner of", io::Error::from(io::ErrorKind::PermissionDenied)))),
            Err(e) => return Err(fatal("setting permissions of", e)),
        }
    }

    let mut w = io::BufWriter::with_capacity(1 << 16, file);
    let mut tee = Tee { inner: &mut w, h: crate::hash::Hasher128::new() };
    body(&mut tee).map_err(|e| fatal("writing", e))?;
    let written = WrittenBytes { len: tee.h.len(), hash: tee.h.finish(), in_place: false };
    let mut file = w.into_inner().map_err(|e| fatal("writing", e.into_error()))?;
    file.sync().map_err(|e| fatal("syncing", e))?;
    // The stamp of what THIS save wrote, from the handle it was written through (the
    // rename keeps the file: identity, length and time stay these).
    let stamp = file.meta().map(|m| FileStamp::of_meta(&m)).map_err(|e| fatal("reading metadata of", e))?;
    drop(file);
    // The target is no longer the file this save was prepared for: nothing is recorded,
    // nothing replaced, nothing left behind (the guard removes the temp file; the text is
    // still the document's own, protected by its recovery data).
    let changed = |found: Option<FileStamp>| Atomic::Fatal(SaveError::Changed { path: target.to_path_buf(), written: true, found }.into());
    if let Some(e) = expect {
        let now = stamp_now(fs, target).map_err(Atomic::Fatal)?;
        if !rename_allowed(e, now) {
            return Err(changed(now));
        }
    }
    if let Some(h) = hook
        && !h(&written)
    {
        // The guard removes the temp file; the target was never touched.
        return Err(Atomic::Fatal(SaveError::Aborted { path: target.to_path_buf() }.into()));
    }
    match expect {
        // No file was there when the save was prepared: the rename never replaces one.
        Some(None) => match fs.rename_noreplace(&tmp, target) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(changed(stamp_now(fs, target).ok().flatten())),
            Err(e) => return Err(Atomic::Fatal(io_err(target, "renaming into", e))),
        },
        // The file checked then: replaced only while it is still that file, unchanged.
        Some(e) => {
            let now = stamp_now(fs, target).map_err(Atomic::Fatal)?;
            if !rename_allowed(e, now) {
                return Err(changed(now));
            }
            replace(fs, &tmp, target)?;
        }
        None => replace(fs, &tmp, target)?,
    }
    guard.1 = None;
    fs.sync_dir(dir);
    Ok(stamp)
}

/// The atomic replace; on Windows a busy or protected target falls back to writing in
/// place (the temp file is removed by its guard).
fn replace(fs: &dyn Vfs, tmp: &Path, target: &Path) -> Result<(), Atomic> {
    use ferrum_platform::fsx::ReplaceError;
    match fs.replace(tmp, target) {
        Ok(()) => Ok(()),
        Err(ReplaceError::Busy(e)) | Err(ReplaceError::Denied(e)) if cfg!(windows) && fs.metadata(target).is_ok() => {
            Err(Atomic::Fallback(io_err(target, "replacing", e)))
        }
        Err(e) => Err(Atomic::Fatal(io_err(target, "renaming into", e.into_io()))),
    }
}

/// Truncate and rewrite the existing file, keeping its inode, links, owner and mode.
fn write_in_place(
    fs: &dyn Vfs,
    target: &Path,
    meta: &Meta,
    body: &dyn Fn(&mut dyn Write) -> io::Result<()>,
    hook: Option<CommitGate<'_>>,
    expect: Expect,
) -> anyhow::Result<FileStamp> {
    if let Some(e) = expect {
        let now = stamp_now(fs, target)?;
        if !rename_allowed(e, now) {
            return Err(SaveError::Changed { path: target.to_path_buf(), written: false, found: now }.into());
        }
    }
    if let Some(h) = hook {
        // The bytes become visible as they are written: identify them first (one extra
        // encoding pass, on the saving thread).
        let mut sink = crate::hash::Hasher128::new();
        body(&mut sink).map_err(|e| io_err(target, "encoding", e))?;
        if !h(&WrittenBytes { len: sink.len(), hash: sink.finish(), in_place: true }) {
            return Err(SaveError::Aborted { path: target.to_path_buf() }.into());
        }
    }
    // Forced overwrite of a read-only file: temporarily grant ourselves write access.
    let mut restore = false;
    if meta.is_file() && meta.readonly {
        fs.set_writable(target, true, meta).map_err(|e| io_err(target, "making writable", e))?;
        restore = true;
    }
    let res = (|| {
        // Opened without truncating: the handle is checked to be the file this save was
        // prepared for before its contents are destroyed.
        let mut file = fs.open_write(target).map_err(|e| -> anyhow::Error {
            if e.kind() == io::ErrorKind::PermissionDenied {
                SaveError::ReadOnly { path: target.to_path_buf() }.into()
            } else {
                io_err(target, "opening", e)
            }
        })?;
        if let Some(e) = expect {
            let now = file.meta().ok().map(|m| FileStamp::of_meta(&m));
            if !rename_allowed(e, now) {
                return Err(SaveError::Changed { path: target.to_path_buf(), written: false, found: now }.into());
            }
        }
        // From here on the file's old bytes are being destroyed.
        let mut stamp = None;
        let written: anyhow::Result<()> = (|| {
            if meta.is_file() {
                file.set_len(0).map_err(|e| io_err(target, "truncating", e))?;
            }
            let mut w = io::BufWriter::with_capacity(1 << 16, &mut *file);
            body(&mut w).map_err(|e| io_err(target, "writing", e))?;
            w.flush().map_err(|e| io_err(target, "writing", e))?;
            drop(w);
            // The stamp of the handle written through, taken right after the LAST WRITE
            // and before the sync (which changes neither length nor time): a program that
            // writes the same file while it is being synced — the file is visible under its
            // name the whole time — makes the path's stamp differ from this one, and the
            // document reads the file again (found by the model test).
            stamp = file.meta().ok().map(|m| FileStamp::of_meta(&m));
            if meta.is_file() {
                file.sync().map_err(|e| io_err(target, "syncing", e))?;
            }
            Ok(())
        })();
        let now = stamp.or_else(|| file.meta().ok().map(|m| FileStamp::of_meta(&m)));
        match written {
            Ok(()) => now.ok_or_else(|| io_err(target, "reading metadata of", io::Error::other("no metadata"))),
            // The file is neither the old nor the new one: said so, with what it is now.
            Err(e) => Err(SaveError::PartialInPlace { path: target.to_path_buf(), why: format!("{e:#}"), now }.into()),
        }
    })();
    if restore && let Err(e) = fs.set_writable(target, false, meta) {
        log::warn!("{}: could not restore permissions: {e}", target.display());
    }
    res
}

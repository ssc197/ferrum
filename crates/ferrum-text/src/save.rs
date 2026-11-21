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

use std::fmt;
use std::fs::{self, File, OpenOptions};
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
    /// `kept`: the new bytes had already been written; they were kept in
    /// this file next to the target (never deleted silently).
    Changed { path: PathBuf, kept: Option<PathBuf> },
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
            SaveError::Changed { path, kept: None } => write!(f, "{} changed on disk; it was not replaced", path.display()),
            SaveError::Changed { path, kept: Some(k) } => write!(f, "{} changed on disk while it was being saved; it was not replaced (the text is in {})", path.display(), k.display()),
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
    match (believed, now) {
        (_, None) => Ok(None), // gone (deleted on disk) or new: the save creates it
        (_, Some(n)) if overwrite => Ok(Some(n)),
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
    Check { believed: Option<FileStamp>, overwrite: bool },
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
        self.guard = Guard::Check { believed, overwrite };
        self
    }
}

fn io_err(path: &Path, op: &'static str, source: io::Error) -> anyhow::Error {
    SaveError::Io { path: path.to_path_buf(), op, source }.into()
}

/// Follow symlinks of the last path component (also dangling ones, so saving
/// through a dangling link creates its target instead of replacing the link).
pub(crate) fn resolve_target(path: &Path) -> anyhow::Result<PathBuf> {
    let mut p = path.to_path_buf();
    for _ in 0..40 {
        match fs::symlink_metadata(&p) {
            Ok(m) if m.file_type().is_symlink() => {
                let link = fs::read_link(&p).map_err(|e| io_err(&p, "reading link", e))?;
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

fn is_readonly(target: &Path, meta: &fs::Metadata) -> bool {
    if meta.permissions().readonly() {
        return true;
    }
    // Write bits may be set for someone else only (e.g. 0644 owned by another user).
    meta.is_file()
        && matches!(
            OpenOptions::new().write(true).open(target),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied
        )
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
/// here for the client's commit.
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
    let target = resolve_target(path)?;
    let meta = match fs::metadata(&target) {
        Ok(m) => Some(m),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(io_err(&target, "reading metadata of", e)),
    };
    if meta.as_ref().is_some_and(fs::Metadata::is_dir) {
        return Err(io_err(&target, "writing", io::Error::other("is a directory")));
    }
    // The conflict check, against the file as it is now (before anything is written).
    let expect: Expect = match opts.guard {
        Guard::None => None,
        Guard::Check { believed, overwrite } => match save_check(believed, meta.as_ref().map(FileStamp::of), overwrite) {
            Ok(e) => Some(e),
            Err(()) => return Err(SaveError::Changed { path: target, kept: None }.into()),
        },
    };
    if let Some(m) = &meta {
        if !opts.overwrite_readonly && is_readonly(&target, m) {
            return Err(SaveError::ReadOnly { path: target }.into());
        }
        if must_write_in_place(&target, m) {
            return write_in_place(&target, m, body, hook, expect);
        }
    }
    match write_atomic(&target, meta.as_ref(), body, hook, expect) {
        Ok(()) => Ok(()),
        Err(Atomic::Fallback(e)) => match &meta {
            Some(m) => {
                log::info!("{}: atomic save not possible ({e:#}), writing in place", target.display());
                write_in_place(&target, m, body, hook, expect)
            }
            None => Err(e),
        },
        Err(Atomic::Fatal(e)) => Err(e),
    }
}

#[cfg(unix)]
fn must_write_in_place(_target: &Path, m: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    !m.is_file() || m.nlink() > 1
}

#[cfg(windows)]
fn must_write_in_place(target: &Path, m: &fs::Metadata) -> bool {
    // An unreadable link count counts as "linked": in place is the safe choice.
    !m.is_file() || ferrum_platform::fsid::link_count(target).map_or(true, |n| n > 1)
}

#[cfg(not(any(unix, windows)))]
fn must_write_in_place(_target: &Path, m: &fs::Metadata) -> bool {
    !m.is_file()
}

/// `None`: no identity check; `Some(e)`: what the rename into place must still find
/// ([`rename_allowed`]).
type Expect = Option<Option<FileStamp>>;

fn stamp_now(target: &Path) -> Option<FileStamp> {
    fs::metadata(target).ok().map(|m| FileStamp::of(&m))
}

/// The bytes of a save that must not replace its target: moved to a visible name next to it
/// (`<name>.ferrum-kept`, `-2`, ...; never over an existing file). Returns where they are.
fn keep_temp(tmp: &Path, target: &Path) -> PathBuf {
    let base = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let dir = target.parent().unwrap_or(Path::new("."));
    for i in 1..100 {
        let name = if i == 1 { format!("{base}.ferrum-kept") } else { format!("{base}.ferrum-kept-{i}") };
        let p = dir.join(name);
        if ferrum_platform::fsx::rename_noreplace(tmp, &p).is_ok() {
            return p;
        }
    }
    tmp.to_path_buf()
}

enum Atomic {
    /// The atomic path cannot preserve the file: write in place instead.
    Fallback(anyhow::Error),
    Fatal(anyhow::Error),
}

/// Removes the temp file on drop unless disarmed.
struct TempGuard(Option<PathBuf>);

impl Drop for TempGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            fs::remove_file(&p).ok();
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

fn create_temp(dir: &Path, base: &str, mode: Option<u32>) -> Result<(File, PathBuf), Atomic> {
    let mut last = None;
    for _ in 0..64 {
        let tmp = dir.join(temp_name(base));
        let mut oo = OpenOptions::new();
        oo.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Never more permissive than the original (umask can only remove bits).
            oo.mode(mode.unwrap_or(0o666) & 0o777);
        }
        #[cfg(not(unix))]
        let _ = mode;
        match oo.open(&tmp) {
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
    target: &Path,
    meta: Option<&fs::Metadata>,
    body: &dyn Fn(&mut dyn Write) -> io::Result<()>,
    hook: Option<CommitGate<'_>>,
    expect: Expect,
) -> Result<(), Atomic> {
    let dir = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let base = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    #[cfg(unix)]
    let mode = meta.map(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o7777);
    #[cfg(not(unix))]
    let mode: Option<u32> = None;
    let (file, tmp) = create_temp(dir, &base, mode)?;
    let mut guard = TempGuard(Some(tmp.clone()));
    let fatal = |op, e| Atomic::Fatal(io_err(&tmp, op, e));

    #[cfg(unix)]
    if let Some(m) = meta {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let mine = file.metadata().map_err(|e| fatal("reading metadata of", e))?;
        if (mine.uid(), mine.gid()) != (m.uid(), m.gid())
            && let Err(e) = std::os::unix::fs::fchown(&file, Some(m.uid()), Some(m.gid()))
        {
            // Renaming would hand the file to us: keep its owner by writing in place.
            return Err(Atomic::Fallback(io_err(&tmp, "restoring owner of", e)));
        }
        // Exact original mode (umask-independent; chown may have cleared setuid).
        file.set_permissions(fs::Permissions::from_mode(m.mode() & 0o7777))
            .map_err(|e| fatal("setting permissions of", e))?;
    }
    // Windows: ReplaceFileW carries the target's attributes (read-only included) and ACL
    // over; nothing to copy onto the temp file.
    #[cfg(windows)]
    let _ = meta;
    #[cfg(not(any(unix, windows)))]
    if let Some(m) = meta {
        file.set_permissions(m.permissions()).ok();
    }

    let mut w = io::BufWriter::with_capacity(1 << 16, file);
    let mut tee = Tee { inner: &mut w, h: crate::hash::Hasher128::new() };
    body(&mut tee).map_err(|e| fatal("writing", e))?;
    let written = WrittenBytes { len: tee.h.len(), hash: tee.h.finish(), in_place: false };
    let file = w.into_inner().map_err(|e| fatal("writing", e.into_error()))?;
    sync(&file).map_err(|e| fatal("syncing", e))?;
    drop(file);
    // The target is no longer the file this save was prepared for: nothing is recorded,
    // nothing replaced; the bytes written are kept next to it.
    let changed = |guard: &mut TempGuard| {
        guard.0 = None;
        let kept = keep_temp(&tmp, target);
        sync_dir(dir);
        Atomic::Fatal(SaveError::Changed { path: target.to_path_buf(), kept: Some(kept) }.into())
    };
    if let Some(e) = expect
        && !rename_allowed(e, stamp_now(target))
    {
        return Err(changed(&mut guard));
    }
    if let Some(h) = hook
        && !h(&written)
    {
        // The guard removes the temp file; the target was never touched.
        return Err(Atomic::Fatal(SaveError::Aborted { path: target.to_path_buf() }.into()));
    }
    match expect {
        // No file was there when the save was prepared: the rename never replaces one.
        Some(None) => match ferrum_platform::fsx::rename_noreplace(&tmp, target) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(changed(&mut guard)),
            Err(e) => return Err(Atomic::Fatal(io_err(target, "renaming into", e))),
        },
        // The file checked then: replaced only while it is still that file, unchanged.
        Some(e) => {
            if !rename_allowed(e, stamp_now(target)) {
                return Err(changed(&mut guard));
            }
            replace(&tmp, target)?;
        }
        None => replace(&tmp, target)?,
    }
    guard.0 = None;
    sync_dir(dir);
    Ok(())
}

#[cfg(not(windows))]
fn replace(tmp: &Path, target: &Path) -> Result<(), Atomic> {
    fs::rename(tmp, target).map_err(|e| Atomic::Fatal(io_err(target, "renaming into", e)))
}

/// `ReplaceFileW` / `MoveFileExW`; a busy or protected target falls back to writing in
/// place (the temp file is removed by its guard).
#[cfg(windows)]
fn replace(tmp: &Path, target: &Path) -> Result<(), Atomic> {
    use ferrum_platform::fsx::{ReplaceError, replace};
    match replace(tmp, target) {
        Ok(()) => Ok(()),
        Err(ReplaceError::Busy(e)) | Err(ReplaceError::Denied(e)) if target.exists() => {
            Err(Atomic::Fallback(io_err(target, "replacing", e)))
        }
        Err(e) => Err(Atomic::Fatal(io_err(target, "replacing", e.into_io()))),
    }
}

/// Truncate and rewrite the existing file, keeping its inode, links, owner and mode.
fn write_in_place(
    target: &Path,
    meta: &fs::Metadata,
    body: &dyn Fn(&mut dyn Write) -> io::Result<()>,
    hook: Option<CommitGate<'_>>,
    expect: Expect,
) -> anyhow::Result<()> {
    if let Some(e) = expect
        && !rename_allowed(e, stamp_now(target))
    {
        return Err(SaveError::Changed { path: target.to_path_buf(), kept: None }.into());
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
    let mut restore = None;
    if meta.is_file() && meta.permissions().readonly() {
        let mut p = meta.permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            p.set_mode(p.mode() | 0o200);
        }
        #[cfg(not(unix))]
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(false);
        fs::set_permissions(target, p).map_err(|e| io_err(target, "making writable", e))?;
        restore = Some(meta.permissions());
    }
    let res = (|| {
        // Opened without truncating: the handle is checked to be the file this save was
        // prepared for before its contents are destroyed.
        let file = OpenOptions::new().write(true).open(target).map_err(|e| -> anyhow::Error {
            if e.kind() == io::ErrorKind::PermissionDenied {
                SaveError::ReadOnly { path: target.to_path_buf() }.into()
            } else {
                io_err(target, "opening", e)
            }
        })?;
        if let Some(e) = expect {
            let now = file.metadata().ok().map(|m| FileStamp::of(&m));
            if !rename_allowed(e, now) {
                return Err(SaveError::Changed { path: target.to_path_buf(), kept: None }.into());
            }
        }
        if meta.is_file() {
            file.set_len(0).map_err(|e| io_err(target, "truncating", e))?;
        }
        let mut w = io::BufWriter::with_capacity(1 << 16, file);
        body(&mut w).map_err(|e| io_err(target, "writing", e))?;
        let file = w.into_inner().map_err(|e| io_err(target, "writing", e.into_error()))?;
        if meta.is_file() {
            sync(&file).map_err(|e| io_err(target, "syncing", e))?;
        }
        Ok(())
    })();
    if let Some(p) = restore
        && let Err(e) = fs::set_permissions(target, p)
    {
        log::warn!("{}: could not restore permissions: {e}", target.display());
    }
    res
}

/// fsync; filesystems that do not support it are not an error.
fn sync(f: &File) -> io::Result<()> {
    match f.sync_all() {
        Err(e) if matches!(e.kind(), io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput) => Ok(()),
        r => r,
    }
}

#[cfg(unix)]
fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        d.sync_all().ok();
    }
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) {}

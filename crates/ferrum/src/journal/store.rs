//! The journal's file-system layer: owner-only directories (created with an explicit mode,
//! their parent entries fsynced), segment files (create-new, locked), and the ONE function
//! that removes recovery data, [`remove`], which takes a typed [`Reason`].
//!
//! **The invariant**: recovery data for
//! durable unsaved work is removed or declared void ONLY when (a) the user pressed the
//! button for exactly that work ([`Reason::User`], [`UserProof`]), (b) the work was saved
//! and that save is durable ([`Reason::Saved`]), (c) another durable journal provably holds
//! the same work ([`Reason::Covered`]), the file holds no unsaved work at all
//! ([`Reason::Nothing`]: closed clean, nothing after its base, the recovered text equals
//! the file — each concluded only from a complete read with no loss but a torn tail — or
//! an empty / all-zero file), or (d) an automated run created it in its own private state
//! folder and never adopted anything into it ([`Reason::OwnRun`]). Each proof type can only be
//! made from its evidence (see the constructors); nothing else in the journal code calls
//! `std::fs::remove_file` / `remove_dir` on recovery data.

use super::writer::Stats;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

/// What the user explicitly chose (the label of a [`UserProof`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// "Discard" on a restore notification or in the leftover list (confirmed there when it
    /// is the entry's only action).
    Discard,
    /// "Discard All" in the leftover list (confirmed).
    DiscardAll,
    /// "Don't Save" in the close / close-all / quit prompt, for the documents it listed;
    /// "Replace" over a document open with unsaved changes (Save As).
    DontSave,
    /// Developer: Delete Recovery Data (confirmed), or Retry on its result notice.
    DeleteRecoveryData,
    /// "Keep" on the notification of a restore from damaged recovery data, or an explicit
    /// save of that document: the damaged original journal it was rebuilt from goes.
    Keep,
}

/// (a) Evidence that the user pressed a button about exactly these documents / files: the
/// only proof behind [`Reason::User`]. It can only be made inside `journal` (the private
/// field), by the code that received the press: the notification / list / dialog handlers
/// of `journal::ui`, or [`super::Journal`] from a press the workbench's close / quit prompt
/// registered for one document (`Journal::dont_save_pressed`). A timer, the end of a script,
/// a settings change or a closed window has no such press and cannot make one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(clippy::manual_non_exhaustive)] // the private field is the point: only `pressed` makes one
pub struct UserProof {
    pub choice: Choice,
    _p: (),
}

impl UserProof {
    /// The user pressed the button `choice` names (see [`Choice`] for which buttons).
    pub(in crate::journal) fn pressed(choice: Choice) -> UserProof {
        UserProof { choice, _p: () }
    }
}

/// Evidence that a journal belongs to an automated run and to nobody's work: the run is
/// not an interactive window (`--script`, `--no-render`, `--screenshot`, a windowed
/// script, `FERRUM_EXIT_AFTER`), it uses a PRIVATE state folder (`FERRUM_STATE_DIR` /
/// `FERRUM_CONFIG_DIR` set), and the journal was created by this run and never adopted
/// recovered work. Only [`OwnRunProof::of_run`] makes one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnRunProof {
    _p: (),
}

impl OwnRunProof {
    /// Some only for a non-interactive run with a private state folder.
    pub(in crate::journal) fn of_run(unattended: bool, private_state: bool) -> Option<OwnRunProof> {
        (unattended && private_state).then_some(OwnRunProof { _p: () })
    }
}

/// (b) Evidence that the document's text is on disk durably: the save worker reported
/// success (temp file fsynced + renamed + folder fsynced, or written in place + fsynced),
/// and the document is clean at that state.
#[derive(Clone, Copy, Debug)]
pub struct SavedProof {
    _p: (),
}

impl SavedProof {
    /// Only after `StoreEvent::Saved` (a completed, synced save) left the document clean;
    /// or after the document was made identical to the file on disk by the user (Reload /
    /// Discard: then the reason is a user choice instead, see [`Reason::User`]).
    pub(crate) fn after_durable_save() -> SavedProof {
        SavedProof { _p: () }
    }
}

/// (c) Evidence that another journal holds the same work and is durable.
#[derive(Clone, Debug)]
#[allow(clippy::manual_non_exhaustive)] // the private field is the point: only the constructors make one
pub struct CoverProof {
    /// The covering journal.
    pub by: PathBuf,
    _p: (),
}

impl CoverProof {
    /// The writer fsynced `by` (file and directory entry) and `by` starts from a snapshot
    /// of the covered journal's whole text (rotation / rebind), or its first batch — the
    /// re-journaled recovered work — is durable (adoption).
    pub(crate) fn durable_successor(by: &Path) -> CoverProof {
        CoverProof { by: by.to_path_buf(), _p: () }
    }
    /// Recovery read `by` from disk: the covered journal's close record names it as its
    /// successor (written only after `by` was durable), its salt matches and its base text
    pub(crate) fn verified_successor(by: &Path) -> CoverProof {
        CoverProof { by: by.to_path_buf(), _p: () }
    }
}

/// Evidence that a file holds no unsaved work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nothing {
    /// The document was clean (its text equals the file) when its journal was closed.
    CleanDocument,
    /// Recovery: closed Clean / Discarded, no op after its base, or the recovered text
    /// equals the file on disk now.
    NothingToRecover,
    /// Not a journal at all (no valid header: an empty file from a create-new that never got
    /// its header, garbage) — it cannot hold recoverable work.
    NotAJournal,
    /// An empty journal directory.
    EmptyDirectory,
    /// A segment that never finished starting (`*.fjl.part`: its header / base were never
    /// acknowledged; the work is in the journal it was to continue, or in the editor).
    UnfinishedStart,
}

/// Why recovery data may go (see the module docs).
#[derive(Clone, Debug)]
pub enum Reason {
    /// (a)
    User(UserProof),
    /// (b)
    Saved(SavedProof),
    /// (c)
    Covered(CoverProof),
    /// No unsaved work in it.
    Nothing(Nothing),
    /// (d) A journal of an automated run in its private state folder ([`OwnRunProof`]).
    OwnRun(OwnRunProof),
}

impl Reason {
    /// The close record a live journal gets before it is removed for this reason.
    pub fn close_reason(&self) -> ferrum_text::oplog::CloseReason {
        use ferrum_text::oplog::CloseReason;
        match self {
            Reason::User(_) | Reason::OwnRun(_) => CloseReason::Discarded,
            Reason::Saved(_) | Reason::Nothing(_) => CloseReason::Clean,
            Reason::Covered(_) => CloseReason::Superseded,
        }
    }

    pub fn label(&self) -> String {
        match self {
            Reason::User(c) => format!("user:{:?}", c.choice),
            Reason::OwnRun(_) => "own-run".into(),
            Reason::Saved(_) => "saved".into(),
            Reason::Covered(p) => format!("covered:{}", p.by.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
            Reason::Nothing(n) => format!("nothing:{n:?}"),
        }
    }
}

/// A journal file to remove, with the handle (and lock) we may still hold on it: the
/// handle is closed right before the unlink (Windows cannot delete an open file without
/// share-delete, and a delete-pending file keeps its folder from being removed).
pub struct Target {
    pub path: PathBuf,
    pub handle: Option<File>,
}

impl Target {
    pub fn path(p: &Path) -> Target {
        Target { path: p.to_path_buf(), handle: None }
    }
}

/// What happened to one removal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removal {
    Gone,
    /// Already gone (somebody else removed it).
    Missing,
    /// Windows: delete pending (another handle is open) or a sharing violation: it goes when
    /// the last handle closes; its folder is removed by a later scan.
    Pending,
    Failed,
}

/// Classify a removal error (pure: unit-tested on every platform). `raw` is the OS error
/// code, `windows` says which code table it is from.
pub fn classify_removal(kind: io::ErrorKind, raw: Option<i32>, windows: bool) -> Removal {
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    const ERROR_DIR_NOT_EMPTY: i32 = 145;
    const ERROR_DELETE_PENDING: i32 = 303;
    if kind == io::ErrorKind::NotFound {
        return Removal::Missing;
    }
    if windows && matches!(raw, Some(ERROR_DELETE_PENDING | ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION | ERROR_DIR_NOT_EMPTY)) {
        return Removal::Pending;
    }
    // ACCESS_DENIED (a read-only attribute, an ACL...) never goes by itself: a failure, and
    // reported as one (never "pending").
    if windows && raw == Some(ERROR_ACCESS_DENIED) {
        return Removal::Failed;
    }
    if kind == io::ErrorKind::DirectoryNotEmpty {
        return Removal::Pending;
    }
    Removal::Failed
}

fn classify(e: &io::Error) -> Removal {
    classify_removal(e.kind(), e.raw_os_error(), cfg!(windows))
}

/// THE removal of recovery data: every journal file and journal directory that goes, goes
/// through here, with the reason that allows it (logged; counted in the stats). Empty
/// parent directories go too (best effort; a folder still holding a delete-pending file is
/// left for a later scan). The directory entries are fsynced afterwards.
pub fn remove(targets: Vec<Target>, reason: &Reason, stats: &Stats) -> Vec<(PathBuf, Removal)> {
    let mut out = Vec::with_capacity(targets.len());
    let mut dirs: Vec<PathBuf> = Vec::new();
    for t in targets {
        drop(t.handle);
        let r = match std::fs::remove_file(&t.path) {
            Ok(()) => {
                stats.segments_deleted.fetch_add(1, Ordering::Relaxed);
                Removal::Gone
            }
            Err(e) => {
                let r = classify(&e);
                if r == Removal::Failed {
                    log::warn!("journal: cannot delete {}: {e}", t.path.display());
                }
                r
            }
        };
        log::debug!("journal: remove {} ({}): {r:?}", t.path.display(), reason.label());
        if let Some(d) = t.path.parent()
            && !dirs.iter().any(|x| x == d)
        {
            dirs.push(d.to_path_buf());
        }
        out.push((t.path, r));
    }
    for d in dirs {
        remove_dir_if_empty(&d);
    }
    out
}

/// Remove an empty journal directory (it holds nothing: [`Nothing::EmptyDirectory`]); a
/// directory that still has entries stays. Its parent's entry is fsynced.
pub fn remove_dir_if_empty(d: &Path) {
    sync_dir(d);
    match std::fs::remove_dir(d) {
        Ok(()) => {
            if let Some(p) = d.parent() {
                sync_dir(p);
            }
        }
        // Not empty (another segment, a delete-pending file): it stays.
        Err(e) => log::debug!("journal: keeping {}: {e} ({:?})", d.display(), classify(&e)),
    }
}

/// fsync a directory's entries (Unix; NTFS journals metadata itself).
pub fn sync_dir(d: &Path) {
    ferrum_platform::private::sync_dir(d);
}

// ---------------------------------------------------------------- directories

/// What creating the journal directories found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirReport {
    /// Directories this call created (each with mode 0700, its parent fsynced).
    pub created: Vec<PathBuf>,
    /// An existing directory of ours that others can read or enter (never chmodded: we
    /// did not create it): the user is told once.
    pub exposed: Option<PathBuf>,
}

/// Make `dir` and every missing ancestor: each created one gets mode 0700 explicitly
/// (umask-independent) and its parent's entry is fsynced, so a power loss cannot lose a
/// journal's directory chain. Existing directories are checked (a real directory, never a
/// link; on Unix owned by us) and never chmodded. `own_from`: the first directory that is
/// Ferrum's own (the state directory): from there down an existing directory open to
/// others is reported in [`DirReport::exposed`].
pub fn make_dirs(dir: &Path, own_from: &Path) -> io::Result<DirReport> {
    let mut chain: Vec<&Path> = Vec::new();
    let mut p = Some(dir);
    while let Some(d) = p {
        if d.as_os_str().is_empty() {
            break;
        }
        match std::fs::symlink_metadata(d) {
            Ok(m) => {
                if m.file_type().is_symlink() || !m.is_dir() {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not a plain folder", d.display())));
                }
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => chain.push(d),
            Err(e) => return Err(e),
        }
        p = d.parent();
    }
    let mut rep = DirReport::default();
    for d in chain.into_iter().rev() {
        match mkdir_private(d) {
            Ok(()) => {
                if let Some(parent) = d.parent() {
                    sync_dir(parent);
                }
                rep.created.push(d.to_path_buf());
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    // Check ours from the state directory down (existing ones included).
    let mut d = Some(dir);
    while let Some(x) = d {
        check_dir(x, &mut rep)?;
        if x == own_from {
            break;
        }
        d = x.parent();
        if d.is_some_and(|p| !p.starts_with(own_from)) {
            break;
        }
    }
    Ok(rep)
}

#[cfg(unix)]
fn mkdir_private(d: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new().mode(0o700).create(d)?;
    // We created it: set the mode exactly (a umask can only have removed bits, but one that
    // removed the user's own bits would leave a directory we cannot use).
    std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn mkdir_private(d: &Path) -> io::Result<()> {
    // Windows: inherits the per-user profile's ACL (see `exposure_warning` for overrides).
    std::fs::create_dir(d)
}

#[cfg(unix)]
fn check_dir(d: &Path, rep: &mut DirReport) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(d)?;
    if m.file_type().is_symlink() || !m.is_dir() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not a plain folder", d.display())));
    }
    if !ferrum_platform::private::owned_by_me(&m) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{} belongs to another user", d.display())));
    }
    if m.mode() & 0o077 != 0 && rep.exposed.is_none() {
        rep.exposed = Some(d.to_path_buf());
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_dir(d: &Path, _rep: &mut DirReport) -> io::Result<()> {
    let m = std::fs::symlink_metadata(d)?;
    if m.file_type().is_symlink() || !m.is_dir() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not a plain folder", d.display())));
    }
    Ok(())
}

/// Should the user be told that recovery data may be readable by others? Windows: the
/// journals inherit their folder's ACL, which is owner-only only inside the user profile;
/// an overridden state directory (`FERRUM_STATE_DIR` / `FERRUM_CONFIG_DIR`) outside it may
/// not be. Pure (the inputs are what the caller read from the environment).
pub fn exposure_warning(state: &str, overridden: bool, profile_dirs: &[String], windows: bool) -> bool {
    if !windows || !overridden {
        return false;
    }
    !profile_dirs.iter().filter(|p| !p.is_empty()).any(|p| ferrum_platform::winpath::starts_with(state, p))
}

/// The Windows path key of a journal directory: NTFS compares names through its upcase
/// table (a 1:1 map of UTF-16 code units), so the key upper-cases each char that has a
/// single-char simple uppercase form and keeps every other char — never `to_lowercase()`,
/// whose multi-char expansions (`İ` -> `i̇`) would give one file two keys. Pure.
pub fn ntfs_key(path: &str) -> String {
    let shown = ferrum_platform::winpath::display(&ferrum_platform::winpath::parse(path));
    shown
        .chars()
        .map(|c| {
            let mut up = c.to_uppercase();
            match (up.next(), up.next()) {
                (Some(u), None) if (u as u32) < 0x1_0000 && (c as u32) < 0x1_0000 => u,
                _ => c,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removal_errors_are_classified() {
        use io::ErrorKind as K;
        assert_eq!(classify_removal(K::NotFound, Some(2), true), Removal::Missing);
        assert_eq!(classify_removal(K::PermissionDenied, Some(303), true), Removal::Pending, "delete pending");
        assert_eq!(classify_removal(K::Other, Some(32), true), Removal::Pending, "sharing violation");
        assert_eq!(classify_removal(K::Other, Some(145), true), Removal::Pending, "folder not empty");
        assert_eq!(classify_removal(K::PermissionDenied, Some(13), false), Removal::Failed);
        assert_eq!(classify_removal(K::PermissionDenied, Some(5), true), Removal::Failed, "ACCESS_DENIED is a reported failure, never 'pending'");
        assert_eq!(classify_removal(K::Other, Some(33), true), Removal::Pending, "lock violation");
        assert_eq!(classify_removal(K::DirectoryNotEmpty, Some(39), false), Removal::Pending);
    }

    #[test]
    fn windows_exposure_only_outside_the_profile_when_overridden() {
        let prof = vec!["C:\\Users\\ann".to_string(), "C:\\Users\\ann\\AppData\\Local".to_string()];
        assert!(!exposure_warning("C:\\Users\\ann\\AppData\\Local\\ferrum", false, &prof, true));
        assert!(!exposure_warning("c:\\users\\ANN\\state", true, &prof, true), "case-insensitive");
        assert!(exposure_warning("D:\\shared\\ferrum", true, &prof, true));
        assert!(exposure_warning("\\\\server\\share\\ferrum", true, &prof, true));
        assert!(!exposure_warning("/tmp/x", true, &[], false), "not on Unix (modes are checked instead)");
    }

    #[test]
    fn ntfs_keys_are_one_per_file() {
        assert_eq!(ntfs_key("C:/Work/a.TXT"), ntfs_key("c:\\work\\A.txt"));
        assert_eq!(ntfs_key("C:\\x\\straße"), "C:\\X\\STRAßE", "ß has no single-char uppercase: kept");
        // `İ` lowercases to two chars ("i" + U+0307): a lowercase key would differ from the
        // key of the same name spelt `i̇`; NTFS upcases both units 1:1.
        assert_eq!(ntfs_key("C:\\İ"), "C:\\İ");
        assert_eq!(ntfs_key("C:\\ǆ"), "C:\\Ǆ");
        assert_ne!(ntfs_key("C:\\i\u{307}"), ntfs_key("C:\\İ"), "distinct names on NTFS stay distinct");
    }

    #[cfg(unix)]
    #[test]
    fn dirs_are_created_0700_whatever_the_umask_and_existing_ones_are_never_chmodded() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let state = t.path().join("st");
        let dir = state.join("journals").join("k");
        // (Restored right away; no other unit test depends on the umask.)
        // umask 000: `create_dir_all` would have made the ancestors 0777.
        let old = ferrum_platform::private::set_umask(0);
        let rep = make_dirs(&dir, &state);
        ferrum_platform::private::set_umask(old);
        let rep = rep.unwrap();
        assert_eq!(rep.created, vec![state.clone(), state.join("journals"), dir.clone()]);
        for d in &rep.created {
            assert_eq!(std::fs::metadata(d).unwrap().permissions().mode() & 0o777, 0o700, "{}", d.display());
        }
        assert_eq!(rep.exposed, None);
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).unwrap();
        let rep = make_dirs(&dir, &state).unwrap();
        assert!(rep.created.is_empty());
        assert_eq!(rep.exposed.as_deref(), Some(state.as_path()));
        assert_eq!(std::fs::metadata(&state).unwrap().permissions().mode() & 0o777, 0o755, "never chmodded");
        let f = t.path().join("file");
        std::fs::write(&f, "x").unwrap();
        assert!(make_dirs(&f.join("j"), &f).is_err(), "a file in the way is an error");
    }
}

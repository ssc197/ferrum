//! The files under `<config>/vault/`: the directory is
//! private (0700 / the profile's ACL), every file is written as a new private file (0600)
//! and renamed over the old one. `connections.json` and `folders.json` hold no secret;
//! `vault.bin` is [`crate::vault_file`]'s. Before the rename to Vault the directory was
//! `<config>/connections/`: [`VaultDir::open`] moves it ([`choose_dir`]).

use std::fmt;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::keystore::{KeyStore, KeyStoreError, LEGACY_SERVICE, SERVICE};
use crate::model::{Connections, Folders, ModelError};
use crate::vault_file::{KeyCheck, KeyKind, VaultFile};

pub const DIR_NAME: &str = "vault";
/// The directory of the builds before the rename to Vault ([`choose_dir`]).
pub const LEGACY_DIR_NAME: &str = "connections";
pub const CONNECTIONS_FILE: &str = "connections.json";
pub const FOLDERS_FILE: &str = "folders.json";
const MAX_JSON: u64 = 16 * 1024 * 1024;
/// Where Restore moves the files it replaces.
pub const DISCARDED_DIR: &str = "discarded";
/// The backups of each file Restore keeps.
const KEEP_DISCARDED: usize = 5;

#[derive(Debug)]
pub enum StoreError {
    Io(io::Error),
    /// The file does not read as JSON of the expected shape; it is left as it is.
    Damaged { file: &'static str, why: String },
    Invalid(ModelError),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Io(e) => write!(f, "{e}"),
            StoreError::Damaged { file, why } => write!(f, "{file} could not be read: {why}"),
            StoreError::Invalid(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<io::Error> for StoreError {
    fn from(e: io::Error) -> Self {
        StoreError::Io(e)
    }
}

/// What is at a path, not following a link.
enum Entry {
    Absent,
    Dir,
    Link,
    Other,
    Unknown(io::Error),
}

fn entry(p: &Path) -> Entry {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.file_type().is_symlink() => Entry::Link,
        Ok(m) if m.is_dir() => Entry::Dir,
        Ok(_) => Entry::Other,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Entry::Absent,
        Err(e) => Entry::Unknown(e),
    }
}

/// Log `n` as a warning once per process (a `VaultDir::open` that fails is tried again at
/// every command).
fn warn_once(n: &str) {
    static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.iter().any(|s| s == n) {
        log::warn!("vault: {n}");
        seen.push(n.to_string());
    }
}

/// The directory [`VaultDir::open`] uses ([`choose_dir`]).
#[derive(Debug)]
pub struct Choice {
    pub root: PathBuf,
    /// `root` is the legacy directory (it was not moved).
    pub legacy: bool,
    /// The warning to log, naming the paths; None when all went as planned.
    pub notice: Option<String>,
    /// `vault` was a directory when the choice was made (then a run on the legacy folder
    /// does not take it for a move by another process: [`VaultDir::moved_away`]).
    pub new_existed: bool,
}

/// Pick the vault directory in `config_dir`, moving the legacy one:
///
/// * `vault` absent, `connections` a directory: first the key ([`secure_the_key`]): when
///   `connections` holds a key-store vault (or a file whose header does not read) and the
///   item under [`LEGACY_SERVICE`] exists, the key must be safe under [`SERVICE`] before
///   the directory can be seen as moved. If it is not, or the answer is unknown (a file
///   that could not be read), the directory stays and is used for this run. Then ONE rename
///   in the same parent (no copy, no merge). It fails (a file held open on Windows,
///   permissions): the legacy directory this run, tried again next start. It fails because
///   `vault` exists now (another process moved it first): `vault`.
/// * `vault` a directory with no content but an empty `log/` and a zero-length lock file,
///   beside a legacy directory: after the key step, and when its lock is not held, those
///   and `vault` are removed (`remove_file`, `remove_dir`), then the rename. Anything else
///   in it, or a held lock: nothing removed.
/// * `connections` an empty directory beside a used `vault`: removed (`remove_dir`), silently.
/// * Both exist otherwise: `vault`; `connections` is left as it is, with a notice naming
///   both, and saying so when the vault file is in the old one.
/// * Either is a symbolic link, or `vault` is not a directory: nothing is moved; the path
///   is used as before the rename (then refused by [`VaultDir::open`], as it always was).
/// * Neither: `vault` (made by the caller).
///
/// Reads names, metadata, the legacy vault file and the two key items; nothing in either
/// directory is written, and nothing is left open, before the rename.
pub fn choose_dir(config_dir: &Path, ks: &dyn KeyStore) -> Choice {
    let new = config_dir.join(DIR_NAME);
    let old = config_dir.join(LEGACY_DIR_NAME);
    let (n, o) = (new.display().to_string(), old.display().to_string());
    let new_existed = matches!(entry(&new), Entry::Dir);
    let use_new = |notice: Option<String>| Choice { root: new.clone(), legacy: false, notice, new_existed };
    let use_old = |notice: String| Choice { root: old.clone(), legacy: true, notice: Some(notice), new_existed };
    let both = || {
        match entry(&old) {
            Entry::Absent | Entry::Other => return None,
            Entry::Link => return Some(format!("{o} is a symbolic link, not a vault folder; it is left as it is. Ferrum uses {n}.")),
            Entry::Dir if is_empty_dir(&old) && std::fs::remove_dir(&old).is_ok() => {
                log::info!("vault: removed the empty {o}");
                return None;
            }
            _ => {}
        }
        let file = old.join(crate::vault_file::VAULT_FILE);
        let restart = if clearable(&new) { format!(" Restart Ferrum to finish moving the vault to {n}.") } else { String::new() };
        let keep = format!("If you move one of them away, keep the system keyring entries \"Ferrum Vault\" and \"Ferrum Connections\" as they are: each folder's vault may need its own.{restart}");
        if std::fs::symlink_metadata(new.join(crate::vault_file::VAULT_FILE)).is_err() && std::fs::symlink_metadata(&file).is_ok() {
            return Some(format!(
                "Two vault folders exist: this build uses {n}, which has no vault file, and an older build of Ferrum uses {o}, whose vault file is {}. {keep}",
                file.display()
            ));
        }
        Some(format!("Two vault folders exist: this build uses {n}, and an older build of Ferrum uses {o}. {keep}"))
    };
    // A `vault` holding only leftovers is cleared, but only after the key step (below).
    let mut clear_new = false;
    match entry(&new) {
        Entry::Absent => {}
        Entry::Link => return use_new(Some(format!("The vault folder {n} is a symbolic link, which Ferrum does not use. Nothing was moved."))),
        Entry::Other => return use_new(Some(format!("{n} is not a directory, so the vault cannot be opened. Nothing was moved; move that file away."))),
        Entry::Dir if matches!(entry(&old), Entry::Dir) && clearable(&new) => clear_new = true,
        _ => return use_new(both()),
    }
    match entry(&old) {
        Entry::Absent | Entry::Other => use_new(None),
        Entry::Link => use_old(format!("The vault folder {o} is a symbolic link, which Ferrum does not use. It was not moved to {n}.")),
        // Making `vault` beside a directory that may hold the vault would hide it.
        Entry::Unknown(e) => use_old(format!("The vault folder {o} could not be checked ({e}). It was not moved to {n}.")),
        Entry::Dir => {
            if let Err(why) = secure_the_key(&old, ks) {
                return use_old(match why {
                    NotMoved::Mismatch => crate::keystore::mismatch_notice(),
                    NotMoved::Because(why) => format!("The vault folder {o} was not moved to {n}: {why}. It is used as it is for now; the move is tried again at the next start."),
                });
            }
            if clear_new {
                if !remove_leftovers(&new) {
                    return use_new(both());
                }
                log::info!("vault: removed the empty {n} to move {o} in its place");
            }
            match rename_dir(&old, &new) {
                Ok(()) => {
                    ferrum_platform::private::sync_dir(config_dir);
                    log::info!("vault: moved {o} to {n}");
                    use_new(None)
                }
                Err(e) => match entry(&new) {
                    Entry::Absent => use_old(format!("The vault folder {o} could not be moved to {n} ({e}). It is used as it is for now; the move is tried again at the next start.")),
                    // Another process moved it first.
                    _ => use_new(both()),
                },
            }
        }
    }
}

fn is_empty_dir(p: &Path) -> bool {
    std::fs::read_dir(p).is_ok_and(|mut d| d.next().is_none())
}

/// `dir` holds nothing but an empty `log/` directory and a `vault.lock` that is a regular
/// file of length 0 (what a run that never made a vault leaves). Checks only.
pub fn clearable(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else { return false };
    for e in rd {
        let Ok(e) = e else { return false };
        let (name, p) = (e.file_name(), e.path());
        let ok = if name == std::ffi::OsStr::new(crate::vault_file::LOCK_FILE) {
            std::fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_file() && m.len() == 0)
        } else if name == std::ffi::OsStr::new("log") {
            matches!(entry(&p), Entry::Dir) && is_empty_dir(&p)
        } else {
            false
        };
        if !ok {
            return false;
        }
    }
    true
}

/// Remove a [`clearable`] `dir`: first its lock is taken, and if the path no longer names
/// the locked file it is left alone. The lock is held only while a Ferrum writes the vault
/// file (not by an idle Ferrum, not while it writes templates), so it keeps this from
/// racing a vault write; a folder another run has written anything else to is protected by
/// the last step, `remove_dir`, which removes only an empty directory. Then the lock file,
/// the empty `log/`, and `dir` itself. When a removal fails part-way, at most the
/// zero-length lock file and the empty `log/` can have been removed, and `dir` stays.
/// True: `dir` is gone.
fn remove_leftovers(dir: &Path) -> bool {
    remove_leftovers_between(dir, || {})
}

/// [`remove_leftovers`], running `between` after the checks and before the removals (tests).
fn remove_leftovers_between(dir: &Path, between: impl FnOnce()) -> bool {
    if !clearable(dir) {
        return false;
    }
    let lock = dir.join(crate::vault_file::LOCK_FILE);
    let held = if std::fs::symlink_metadata(&lock).is_ok() {
        let mut o = std::fs::OpenOptions::new();
        o.read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        match o.open(&lock) {
            Ok(f) if f.try_lock().is_ok() && crate::vault_file::names_same_file(&f, &lock) => Some(f),
            _ => return false,
        }
    } else {
        None
    };
    between();
    // On Windows the clearing drops its own handle before removing the file (a file opened
    // without delete sharing cannot be removed). A Ferrum waiting for the lock could take it
    // in that moment on the file being removed; a vault it then wrote would be in a folder
    // that is next moved over, which the refusal to make a vault while the other folder
    // holds a vault file covers. A Windows check.
    #[cfg(windows)]
    drop(held);
    if std::fs::symlink_metadata(&lock).is_ok() && std::fs::remove_file(&lock).is_err() {
        return false;
    }
    #[cfg(not(windows))]
    drop(held);
    let log = dir.join("log");
    if std::fs::symlink_metadata(&log).is_ok() && std::fs::remove_dir(&log).is_err() {
        return false;
    }
    std::fs::remove_dir(dir).is_ok()
}

/// With a new item that differs from the legacy one: move only on a definite answer.
/// `cur`: what the new item does with the vault files; `old`: the same for the legacy item,
/// asked only when needed.
fn decide(cur: KeyCheck, old: impl FnOnce() -> KeyCheck) -> Result<(), NotMoved> {
    let unreadable = || NotMoved::Because("its vault file could not be read".into());
    match cur {
        KeyCheck::Opens => Ok(()),
        KeyCheck::Unreadable => Err(unreadable()),
        KeyCheck::DoesNotOpen => match old() {
            KeyCheck::DoesNotOpen => Ok(()),
            KeyCheck::Unreadable => Err(unreadable()),
            KeyCheck::Opens => Err(NotMoved::Mismatch),
        },
    }
}

/// Why [`secure_the_key`] keeps the legacy directory.
enum NotMoved {
    /// The vault opens only with the legacy item and the new item differs: the user is told
    /// which entry to remove ([`crate::keystore::mismatch_notice`]).
    Mismatch,
    Because(String),
}

/// Before the legacy directory `old` moves: make sure the key of its vault is under
/// [`SERVICE`]. A copy only: the legacy item is deleted later, once a key opened the vault
/// in the new folder. Err: the reason not to move (no key material in it).
fn secure_the_key(old: &Path, ks: &dyn KeyStore) -> Result<(), NotMoved> {
    let Some(legacy) = ks.legacy() else { return Ok(()) };
    if matches!(VaultFile::probe(old), Ok(None) | Ok(Some(KeyKind::Passphrase))) {
        return Ok(());
    }
    let unreadable = || NotMoved::Because("its vault file could not be read".into());
    let item = match legacy.load() {
        Ok(item) => item,
        // No key store under that name (a Linux build): there is no legacy item. A present
        // new item and a file that cannot be read still keep the folder.
        Err(KeyStoreError::Unavailable(_)) => {
            if let Ok(Some(cur)) = ks.load()
                && VaultFile::check_key_item(old, &cur) == KeyCheck::Unreadable
            {
                return Err(unreadable());
            }
            return Ok(());
        }
        Err(e) => return Err(NotMoved::Because(format!("the key under \"{LEGACY_SERVICE}\" could not be read ({e})"))),
    };
    let Some(item) = item else { return Ok(()) };
    match ks.load().map_err(|e| NotMoved::Because(format!("the key under \"{SERVICE}\" could not be read ({e})")))? {
        Some(cur) if cur[..] == item[..] => Ok(()),
        // Never overwritten here. It moves only on a definite answer: the new item opens
        // the vault, or the file was read and the legacy item does not open it either.
        Some(cur) => decide(VaultFile::check_key_item(old, &cur), || VaultFile::check_key_item(old, &item)),
        None => {
            // Under `vault.lock`, and only while `old` is still a key-store vault with no item under
            // the new name: never a key item beside a passphrase vault.
            match crate::vault_file::store_key_item_for(old, ks, &item) {
                Ok(true) => {}
                Ok(false) => {
                    // Not written: the vault is no longer a key-store vault (it needs no item), or
                    // another process put an item there first (judged as one found before).
                    if matches!(VaultFile::probe(old), Ok(None | Some(KeyKind::Passphrase))) {
                        return Ok(());
                    }
                    return match ks.load() {
                        Ok(Some(cur)) if cur[..] == item[..] => Ok(()),
                        Ok(Some(cur)) => decide(VaultFile::check_key_item(old, &cur), || VaultFile::check_key_item(old, &item)),
                        _ => Err(NotMoved::Because(format!("its key could not be copied to \"{SERVICE}\" (the vault changed meanwhile); Ferrum tries again next time"))),
                    };
                }
                Err(e) => return Err(NotMoved::Because(format!("its key could not be copied to \"{SERVICE}\" ({e})"))),
            }
            match ks.load() {
                Ok(Some(back)) if back[..] == item[..] => Ok(()),
                Ok(_) => Err(NotMoved::Because(format!("its key copied to \"{SERVICE}\" did not read back the same"))),
                Err(e) => Err(NotMoved::Because(format!("its key copied to \"{SERVICE}\" could not be read back ({e})"))),
            }
        }
    }
}

/// Rename the directory `from` to `to` in one step, never replacing an existing `to`
/// where the system can say so (Linux `RENAME_NOREPLACE`, Windows `MoveFileExW` without
/// `MOVEFILE_REPLACE_EXISTING`). Elsewhere `rename(2)`, which replaces at most an EMPTY
/// directory and fails on any other. Never the copy fallbacks of
/// `ferrum_platform::fsx::rename_noreplace`: a directory is moved whole or not at all.
fn rename_dir(from: &Path, to: &Path) -> io::Result<()> {
    match ferrum_platform::fsx::rename_noreplace_native(from, to) {
        Err(e) if e.kind() == io::ErrorKind::Unsupported => std::fs::rename(from, to),
        r => r,
    }
}

/// `<config>/vault/` (or, for a run whose move failed, `<config>/connections/`).
#[derive(Debug, Clone)]
pub struct VaultDir {
    root: PathBuf,
    config: PathBuf,
    legacy: bool,
    notice: Option<String>,
    new_existed: bool,
}

impl VaultDir {
    /// Pick the directory ([`choose_dir`]: the legacy one is moved first, before anything
    /// in it is opened), log its warning, and make (or check) it as a private directory.
    /// Blocks on file IO: the vault service thread only.
    pub fn open(config_dir: &Path, ks: &dyn KeyStore) -> io::Result<Self> {
        std::fs::create_dir_all(config_dir)?;
        let c = choose_dir(config_dir, ks);
        Self::open_chosen(config_dir, c, ks)
    }

    /// The second half of [`VaultDir::open`] (public for tests of the race below): log the
    /// choice's warning, then make (or check) the directory. The legacy directory is only
    /// checked, never made: when another process moved it away between the failed rename
    /// and this check, the choice is made again (it then finds `vault`).
    pub fn open_chosen(config_dir: &Path, mut c: Choice, ks: &dyn KeyStore) -> io::Result<Self> {
        if c.legacy {
            match ferrum_platform::private::check_private_dir(&c.root) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => c = choose_dir(config_dir, ks),
                r => r?,
            }
        }
        if let Some(n) = &c.notice {
            warn_once(n);
        }
        if c.legacy {
            ferrum_platform::private::check_private_dir(&c.root)?;
        } else {
            ferrum_platform::private::ensure_private_dir(&c.root)?;
        }
        Ok(VaultDir { root: c.root, config: config_dir.to_path_buf(), legacy: c.legacy, notice: c.notice, new_existed: c.new_existed })
    }

    /// The warning [`VaultDir::open`] logged, if any.
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// This run uses the legacy directory (its move failed, or it is a link).
    pub fn is_legacy(&self) -> bool {
        self.legacy
    }

    /// This run uses the legacy directory and `<config>/vault` is a directory now: another
    /// process moved it. The caller opens the directory again. (Anything else at that name
    /// is not taken for a move: a link, a file, a name that is not there. A name that cannot
    /// be checked is not a directory here either, so it is not taken for a move.)
    pub fn moved_away(&self) -> bool {
        // A `vault` that was there at the choice (a refused key step beside leftovers) is a
        // move once the legacy folder is gone, or once it holds more than those leftovers
        // (an old build may have made the legacy folder again after the move).
        let new = self.config.join(DIR_NAME);
        self.legacy && matches!(entry(&new), Entry::Dir) && (!self.new_existed || matches!(entry(&self.root), Entry::Absent) || !clearable(&new))
    }

    /// This run uses `<config>/vault` and `<config>/connections/vault.bin` exists beside it
    /// (both folders exist): no new vault is made then.
    pub fn legacy_vault_beside(&self) -> Option<PathBuf> {
        let p = self.config.join(LEGACY_DIR_NAME).join(crate::vault_file::VAULT_FILE);
        (!self.legacy && std::fs::symlink_metadata(&p).is_ok()).then_some(p)
    }

    /// This run uses the legacy directory and `<config>/vault/vault.bin` exists (another
    /// Ferrum moved the vault there): no new vault is made here then, whatever made this
    /// run stale (the mirror of [`VaultDir::legacy_vault_beside`]).
    pub fn new_vault_beside(&self) -> Option<PathBuf> {
        let p = self.config.join(DIR_NAME).join(crate::vault_file::VAULT_FILE);
        (self.legacy && std::fs::symlink_metadata(&p).is_ok()).then_some(p)
    }

    /// The directory (the vault lives here too: [`crate::vault_file::VaultFile::open`]).
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn read_json<T: serde::de::DeserializeOwned + Default>(&self, file: &'static str) -> Result<T, StoreError> {
        let f = match ferrum_platform::private::open_private_read(&self.root.join(file)) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
            Err(e) => return Err(e.into()),
        };
        let mut b = Vec::new();
        f.take(MAX_JSON + 1).read_to_end(&mut b)?;
        if b.len() as u64 > MAX_JSON {
            return Err(StoreError::Damaged { file, why: "larger than 16 MiB".into() });
        }
        serde_json::from_slice(&b).map_err(|e| StoreError::Damaged { file, why: e.to_string() })
    }

    fn write_json<T: serde::Serialize>(&self, file: &str, v: &T) -> Result<(), StoreError> {
        let mut b = serde_json::to_vec_pretty(v).map_err(|e| StoreError::Io(io::Error::other(e)))?;
        b.push(b'\n');
        crate::vault_file::write_atomic(&self.root, file, &b)?;
        Ok(())
    }

    /// `connections.json`; an empty model when there is none.
    pub fn load_connections(&self) -> Result<Connections, StoreError> {
        let c: Connections = self.read_json(CONNECTIONS_FILE)?;
        // the item counts first, the file refused whole over one
        if let Some(why) = c.over_a_count() {
            return Err(StoreError::Damaged { file: CONNECTIONS_FILE, why: format!("it is over a limit: {why}") });
        }
        c.validate().map_err(StoreError::Invalid)?;
        Ok(c)
    }

    /// Validate and write `connections.json`.
    pub fn save_connections(&self, c: &Connections) -> Result<(), StoreError> {
        c.validate().map_err(StoreError::Invalid)?;
        self.write_json(CONNECTIONS_FILE, c)
    }

    /// `folders.json`; refused whole over an item count.
    pub fn load_folders(&self) -> Result<Folders, StoreError> {
        let f: Folders = self.read_json(FOLDERS_FILE)?;
        if let Some(why) = f.over_a_count() {
            return Err(StoreError::Damaged { file: FOLDERS_FILE, why: format!("it is over a limit: {why}") });
        }
        Ok(f)
    }

    /// Restore's backup of `connections.json` and `folders.json`, both or
    /// neither, into `discarded/` as `<kind>-<stamp>-<n>.json` (`n` one more than the largest
    /// counter of that kind and stamp already there, so a pruned name is never used again; each
    /// name taken exclusively). Nothing is read or followed:
    /// * a regular file, on Unix: a hard link of it is made under its backup name (the file stays
    ///   in place until the new one replaces it in one rename: the name never goes missing);
    /// * anything else at the name (a directory, a FIFO, a link, a device), a regular file where
    ///   links are not used (Windows), and one whose link fails (another device, a file system
    ///   without links): it is renamed into `discarded/`, and its name is missing until placed.
    ///
    /// A name that is not there is left alone. `discarded/` is made 0700; one that is a link or
    /// not a directory is refused before anything is done. A failure on the second undoes the
    /// first (the link removed, or the entry renamed back): Err then says "Nothing was changed."
    /// (or where an entry that could not go back is). Blocks: the vault service thread only.
    pub fn move_to_discarded(&self, stamp: &str) -> Result<Vec<Moved>, String> {
        let dir = self.root.join(DISCARDED_DIR);
        ferrum_platform::private::ensure_private_dir(&dir).map_err(|e| format!("The {DISCARDED_DIR} folder could not be used ({e}). Nothing was changed."))?;
        let mut moved: Vec<Moved> = Vec::new();
        for file in [CONNECTIONS_FILE, FOLDERS_FILE] {
            let from = self.root.join(file);
            let step = match std::fs::symlink_metadata(&from) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => Err(e),
                Ok(m) => {
                    let kind = file.trim_end_matches(".json");
                    let regular = m.file_type().is_file();
                    let mut link = regular && cfg!(unix);
                    injected(&self.root, &format!("move {file}"))
                        .and_then(|()| {
                            if link {
                                // no link here (another device, a file system without links):
                                // this file is moved aside instead, and placed with undo
                                match injected(&self.root, &format!("link {file}")).and_then(|()| link_exclusive(&from, &dir, kind, stamp)) {
                                    Ok(x) => return Ok(x),
                                    Err(e) => {
                                        log::info!("vault: Restore moves {file} aside: no hard link ({e})");
                                        link = false;
                                    }
                                }
                            }
                            move_exclusive(&from, &dir, kind, stamp)
                        })
                        .map(|(n, name)| {
                            if regular {
                                private_mode(&dir.join(&name));
                            }
                            Moved { file, name, n, linked: link, regular }
                        })
                }
            };
            match step {
                Ok(m) => moved.push(m),
                Err(e) => {
                    let back = self.undo(&moved);
                    return Err(format!("{file} could not be moved to the {DISCARDED_DIR} folder ({e}). {back}"));
                }
            }
        }
        ferrum_platform::private::sync_dir(&dir);
        ferrum_platform::private::sync_dir(&self.root);
        Ok(moved)
    }

    /// Undo backups whose new file was not placed: a link is removed (its file never left its
    /// place), a moved entry is renamed back without replacing anything. The sentence that says
    /// where things are now ("Nothing was changed." when all are back).
    fn undo(&self, moved: &[Moved]) -> String {
        let dir = self.root.join(DISCARDED_DIR);
        let mut lost = Vec::new();
        for m in moved {
            if m.linked {
                let _ = std::fs::remove_file(dir.join(&m.name));
                continue;
            }
            if ferrum_platform::fsx::rename_noreplace_native(&dir.join(&m.name), &self.root.join(m.file)).or_else(|e| if e.kind() == io::ErrorKind::Unsupported { std::fs::rename(dir.join(&m.name), self.root.join(m.file)) } else { Err(e) }).is_err() {
                lost.push(format!("what was at {} is in the {DISCARDED_DIR} folder as {}", m.file, m.name));
            }
        }
        ferrum_platform::private::sync_dir(&self.root);
        ferrum_platform::private::sync_dir(&dir);
        if lost.is_empty() { "Nothing was changed.".into() } else { format!("Nothing was written, but {}.", lost.join(" and ")) }
    }

    /// Restore: put `conns` and `folders` in place of the two files, the
    /// files as they were kept in `discarded/` (never read). In order: both new files are
    /// written to temporary names in the vault folder and synced (a failure: nothing changed);
    /// both old ones are backed up ([`VaultDir::move_to_discarded`]: a hard link of a regular
    /// file on Unix, else moved aside), both or neither; the temporaries are renamed to
    /// `connections.json`, then `folders.json` (over a linked file: one atomic replace; into a
    /// name moved aside: never replacing what appeared there). When one cannot be placed, every
    /// backup whose new file was not placed is undone, and the Err says which file was written,
    /// which was not, and where anything that could not go back is. Then the oldest of Restore's
    /// own backups are pruned.
    pub fn restore_files(&self, stamp: &str, conns: &Connections, folders: &Folders) -> Result<Vec<Moved>, String> {
        conns.validate().map_err(|e| format!("{CONNECTIONS_FILE} would not be valid ({e}). Nothing was changed."))?;
        if let Some(why) = folders.over_a_count() {
            return Err(format!("{FOLDERS_FILE} would be over a limit: {why}. Nothing was changed."));
        }
        let mut temps: Vec<(&'static str, PathBuf)> = Vec::new();
        let drop_temps = |temps: &[(&'static str, PathBuf)]| {
            for (_, t) in temps {
                let _ = std::fs::remove_file(t);
            }
        };
        for (file, bytes) in [(CONNECTIONS_FILE, json_bytes(conns)), (FOLDERS_FILE, json_bytes(folders))] {
            match bytes.and_then(|b| injected(&self.root, "temporaries").and_then(|()| self.temporary(file, &b))) {
                Ok(t) => temps.push((file, t)),
                Err(e) => {
                    drop_temps(&temps);
                    return Err(format!("{file} could not be written ({e}). Nothing was changed."));
                }
            }
        }
        let moved = match self.move_to_discarded(stamp) {
            Ok(m) => m,
            Err(e) => {
                drop_temps(&temps);
                return Err(e);
            }
        };
        // Tests: Ferrum stopped here (a kill): no undo, no place.
        if injected(&self.root, "stop after backups").is_err() {
            drop_temps(&temps);
            return Err("stopped by the test".into());
        }
        let mut written: Vec<&str> = Vec::new();
        for (i, (file, t)) in temps.iter().enumerate() {
            let live = self.root.join(file);
            let linked = moved.iter().any(|m| m.file == *file && m.linked);
            #[cfg(feature = "test-hooks")]
            if FAIL_RESTORE.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(r, s)| *r == self.root && s.strip_prefix("plant ") == Some(file)) {
                let _ = std::fs::write(&live, b"{}");
            }
            let placed = injected(&self.root, &format!("place {file}")).and_then(|()| {
                if linked {
                    // one rename over the old file: its name is never missing (the backup is its link)
                    std::fs::rename(t, &live)
                } else {
                    match ferrum_platform::fsx::rename_noreplace_native(t, &live) {
                        Err(e) if e.kind() == io::ErrorKind::Unsupported => {
                            if std::fs::symlink_metadata(&live).is_ok() { Err(io::Error::from(io::ErrorKind::AlreadyExists)) } else { std::fs::rename(t, &live) }
                        }
                        r => r,
                    }
                }
            });
            if let Err(e) = placed {
                drop_temps(&temps[i..]);
                let not_placed: Vec<Moved> = moved.iter().filter(|m| !written.contains(&m.file)).cloned().collect();
                let back = self.undo(&not_placed);
                let kept: Vec<String> = moved.iter().filter(|m| written.contains(&m.file)).map(|m| format!("{} as {}", m.file, m.name)).collect();
                let was = written.iter().map(|w| format!("{w} was written; ")).collect::<String>();
                let rest: Vec<&str> = temps[i + 1..].iter().map(|(f, _)| *f).collect();
                let not = if rest.is_empty() { String::new() } else { format!(" {} was not written either.", rest.join(", ")) };
                let state = if written.is_empty() {
                    format!(" {back}")
                } else {
                    let back = if back == "Nothing was changed." { String::new() } else { format!(" {back}") };
                    format!(" The rest is as it was.{back} What was replaced is in the {DISCARDED_DIR} folder: {}.", kept.join(", "))
                };
                return Err(format!("{was}{file} could not be written ({e}).{not}{state}"));
            }
            written.push(file);
        }
        ferrum_platform::private::sync_dir(&self.root);
        let dir = self.root.join(DISCARDED_DIR);
        for m in &moved {
            prune(&dir, m.file.trim_end_matches(".json"), stamp, m.n);
        }
        Ok(moved)
    }

    /// A new private file `.<file>.restore-<pid>-<n>` in the vault folder holding `bytes`, synced.
    fn temporary(&self, file: &str, bytes: &[u8]) -> io::Result<PathBuf> {
        use std::io::Write;
        for n in 0..64u32 {
            let p = self.root.join(format!(".{file}.restore-{}-{n}", std::process::id()));
            match ferrum_platform::private::create_new_private(&p) {
                Ok(mut f) => {
                    let r = f.write_all(bytes).and_then(|()| f.sync_all());
                    if r.is_err() {
                        let _ = std::fs::remove_file(&p);
                    }
                    return r.map(|()| p);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, "no free temporary name"))
    }

    /// Write `folders.json`; refused over an item count (the next load would refuse it).
    pub fn save_folders(&self, f: &Folders) -> Result<(), StoreError> {
        if let Some(why) = f.over_a_count() {
            return Err(StoreError::Invalid(crate::model::ModelError(format!("{FOLDERS_FILE} would be over a limit: {why}"))));
        }
        self.write_json(FOLDERS_FILE, f)
    }
}

/// Tests (`test-hooks` only): make Restore's step `step` fail in the vault folder `root`
/// (`"temporaries"`, `"move folders.json"`, `"place connections.json"`, `"place folders.json"`;
/// `"plant <file>"` writes a file at that name just before it is placed, as an agent could;
/// `"link <file>"` makes its hard link fail; `"stop after backups"` returns right after the
/// backups with no undo and no place, as a kill would;
/// None: no failure). For the failure paths no fixture can reach reliably.
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub fn test_fail_restore(root: &Path, step: Option<&'static str>) {
    let mut g = FAIL_RESTORE.lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|(r, _)| r != root);
    if let Some(st) = step {
        g.push((root.to_path_buf(), st));
    }
}

#[cfg(feature = "test-hooks")]
static FAIL_RESTORE: std::sync::Mutex<Vec<(PathBuf, &'static str)>> = std::sync::Mutex::new(Vec::new());

/// Err when the test hook names `step` for `root`.
#[allow(unused_variables)]
fn injected(root: &Path, step: &str) -> io::Result<()> {
    #[cfg(feature = "test-hooks")]
    if FAIL_RESTORE.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(r, s)| r == root && *s == step) {
        return Err(io::Error::other("refused by the test"));
    }
    Ok(())
}

/// One file Restore moved aside: its name in the vault folder, its name in `discarded/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Moved {
    pub file: &'static str,
    pub name: String,
    /// The counter in `name`.
    pub n: u32,
    /// The backup is a hard link of the file, which stays in place until the new one replaces it.
    pub linked: bool,
    /// It was a regular file (else a directory, FIFO, link or device, moved unread).
    pub regular: bool,
}

/// A model as its file holds it.
fn json_bytes<T: serde::Serialize>(v: &T) -> io::Result<Vec<u8>> {
    let mut b = serde_json::to_vec_pretty(v).map_err(io::Error::other)?;
    b.push(b'\n');
    Ok(b)
}

/// The counters tried after the first free one.
const MAX_TRIES: u32 = 10_000;

/// Rename `from` to `<dir>/<kind>-<stamp>-<n>.json`, `n` from one more than the largest counter
/// of that kind and stamp in `dir`, never replacing a name (the platform's no-replace rename;
/// where it has none, a name checked absent: a regular file gets an exclusive empty file first,
/// renamed over). Never a copy, never a read. Returns (`n`, the name).
fn move_exclusive(from: &Path, dir: &Path, kind: &str, stamp: &str) -> io::Result<(u32, String)> {
    let first = first_counter(dir, kind, stamp)?;
    let regular = std::fs::symlink_metadata(from).is_ok_and(|m| m.file_type().is_file());
    for n in (first..=u32::MAX).take(MAX_TRIES as usize) {
        let name = format!("{kind}-{stamp}-{n}.json");
        let to = dir.join(&name);
        let r = match ferrum_platform::fsx::rename_noreplace_native(from, &to) {
            Err(e) if e.kind() == io::ErrorKind::Unsupported => {
                if regular {
                    ferrum_platform::private::create_new_private(&to).and_then(|_| std::fs::rename(from, &to))
                } else if std::fs::symlink_metadata(&to).is_ok() {
                    Err(io::Error::from(io::ErrorKind::AlreadyExists))
                } else {
                    std::fs::rename(from, &to)
                }
            }
            r => r,
        };
        match r {
            Ok(()) => return Ok((n, name)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "no free backup name"))
}

/// One more than the largest counter of `kind` and `stamp` in `dir` (0 when none).
fn first_counter(dir: &Path, kind: &str, stamp: &str) -> io::Result<u32> {
    let first = std::fs::read_dir(dir)?
        .flatten()
        .filter_map(|e| e.file_name().to_str().and_then(|s| backup_key(s, kind)))
        .filter(|(st, _)| st == stamp)
        .map(|(_, n)| n)
        .max()
        .map_or(Some(0), |n| n.checked_add(1));
    first.ok_or_else(|| io::Error::new(io::ErrorKind::AlreadyExists, "no free backup name"))
}

/// Hard-link the regular file `from` as `<dir>/<kind>-<stamp>-<n>.json` (`link(2)` never
/// replaces a name and does not follow a link at `from`); `n` as [`move_exclusive`]. Nothing is
/// read. Returns (`n`, the name).
fn link_exclusive(from: &Path, dir: &Path, kind: &str, stamp: &str) -> io::Result<(u32, String)> {
    let first = first_counter(dir, kind, stamp)?;
    for n in (first..=u32::MAX).take(MAX_TRIES as usize) {
        let name = format!("{kind}-{stamp}-{n}.json");
        match std::fs::hard_link(from, dir.join(&name)) {
            Ok(()) => return Ok((n, name)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "no free backup name"))
}

/// Make the moved file 0600 (Unix), through a handle: never follows a link, never waits.
fn private_mode(p: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        if let Ok(f) = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC).open(p)
            && f.metadata().is_ok_and(|m| m.is_file())
        {
            let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
    }
    #[cfg(not(unix))]
    let _ = p;
}

/// `<kind>-<YYYYMMDD>-<HHMMSS>-<n>.json` → (stamp, n); None for any other name.
fn backup_key(name: &str, kind: &str) -> Option<(String, u32)> {
    let rest = name.strip_prefix(kind)?.strip_prefix('-')?.strip_suffix(".json")?;
    let (stamp, n) = rest.rsplit_once('-')?;
    let ok = stamp.len() == 15 && stamp.bytes().enumerate().all(|(i, b)| if i == 8 { b == b'-' } else { b.is_ascii_digit() });
    let n = (!n.is_empty() && n.len() <= 10 && n.bytes().all(|b| b.is_ascii_digit())).then(|| n.parse().ok()).flatten()?;
    ok.then(|| (stamp.to_string(), n))
}

/// Keep the newest [`KEEP_DISCARDED`] of Restore's own backups of `kind`: the one just written
/// (`stamp`, `n`) and the newest others written before it, by their stamp and counter. Names
/// later than the one just written are not Restore's (left alone, not counted). Only regular
/// files are removed. Best effort: a failure keeps a backup, never removes another file.
fn prune(dir: &Path, kind: &str, stamp: &str, n: u32) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let now = (stamp.to_string(), n);
    let mut older: Vec<((String, u32), PathBuf)> = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name();
        let Some(key) = name.to_str().and_then(|s| backup_key(s, kind)) else { continue };
        if key < now && e.file_type().is_ok_and(|t| t.is_file()) {
            older.push((key, e.path()));
        }
    }
    older.sort();
    let excess = older.len().saturating_sub(KEEP_DISCARDED - 1);
    for (_, p) in older.into_iter().take(excess) {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Auth, Environment, Instance, Reference, Template};

    fn template() -> Template {
        serde_json::from_value(serde_json::json!({
            "name": "stripe", "base_url": "https://api.stripe.com",
            "environments": [{"name": "test"}, {"name": "live", "protected": true}],
            "auth": {"scheme": "bearer"}
        }))
        .unwrap()
    }

    #[test]
    fn round_trip_and_private_files() {
        let d = tempfile::tempdir().unwrap();
        let cd = VaultDir::open(&d.path().join("config"), &crate::keystore::MemoryKeyStore::new()).unwrap();
        assert_eq!(cd.load_connections().unwrap(), Connections::default());
        let mut c = Connections::default();
        c.add_template(template()).unwrap();
        c.upsert_instance(Instance::new(&Reference::parse("stripe/live").unwrap())).unwrap();
        cd.save_connections(&c).unwrap();
        assert_eq!(cd.load_connections().unwrap(), c);
        let mut f = Folders::default();
        f.set_on("/w", "stripe", true);
        cd.save_folders(&f).unwrap();
        assert_eq!(cd.load_folders().unwrap(), f);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(cd.root()), 0o700);
            assert_eq!(mode(&cd.root().join(CONNECTIONS_FILE)), 0o600);
            assert_eq!(mode(&cd.root().join(FOLDERS_FILE)), 0o600);
        }
        // No temporary file is left.
        let mut names: Vec<_> = std::fs::read_dir(cd.root()).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, vec![CONNECTIONS_FILE, FOLDERS_FILE]);
    }

    /// The decision after the new item did not open the vault: the legacy check could not
    /// read the file (it read fine for the new item a moment before): no answer, no move.
    #[test]
    fn an_unreadable_legacy_check_after_a_definite_new_one_keeps_the_folder() {
        use crate::vault_file::KeyCheck::*;
        assert!(matches!(decide(Unreadable, || DoesNotOpen), Err(NotMoved::Because(_))));
        assert!(matches!(decide(DoesNotOpen, || Unreadable), Err(NotMoved::Because(_))));
        assert!(matches!(decide(DoesNotOpen, || Opens), Err(NotMoved::Mismatch)));
        assert!(decide(DoesNotOpen, || DoesNotOpen).is_ok());
        assert!(decide(Opens, || panic!("not asked")).is_ok());
    }

    /// A file appears in `vault/` between the listing and the removal: the directory is not
    /// removed; at most the checked zero-length lock file and the empty `log/` are.
    #[test]
    fn a_file_appearing_during_the_clearing_stops_it() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("vault");
        ferrum_platform::private::ensure_private_dir(&dir).unwrap();
        ferrum_platform::private::ensure_private_dir(&dir.join("log")).unwrap();
        std::fs::write(dir.join(crate::vault_file::LOCK_FILE), b"").unwrap();
        let cleared = remove_leftovers_between(&dir, || std::fs::write(dir.join("connections.json"), b"{}").unwrap());
        assert!(!cleared);
        assert!(dir.is_dir() && dir.join("connections.json").exists(), "the new file and its folder stay");
    }

    #[test]
    fn invalid_model_is_not_written_and_damaged_file_is_reported() {
        let d = tempfile::tempdir().unwrap();
        let cd = VaultDir::open(d.path(), &crate::keystore::MemoryKeyStore::new()).unwrap();
        let mut c = Connections::default();
        let mut t = template();
        t.auth = Auth::None;
        t.environments.push(Environment::new("test"));
        c.templates.push(t);
        assert!(cd.save_connections(&c).is_err());
        assert!(!cd.root().join(CONNECTIONS_FILE).exists());
        std::fs::write(cd.root().join(CONNECTIONS_FILE), b"{not json").unwrap();
        assert!(matches!(cd.load_connections(), Err(StoreError::Damaged { .. })));
        assert_eq!(std::fs::read(cd.root().join(CONNECTIONS_FILE)).unwrap(), b"{not json");
    }
}

//! The pieces of the optional passphrase unlock that live in the vault
//! file: the leftover mark (`store_leftover`, a set of at most [`MAX_MARKS`] fingerprints of
//! store items this vault is responsible for deleting) and its settling, and the removal of
//! stale temporary files. The mark lives only inside the ciphertext; no log line, error or
//! `Debug` output carries a fingerprint or an item's value: items are named by
//! [`KeyStore::name`].
//!
//! # Turning the passphrase on ([`VaultFile::require_passphrase`])
//!
//! `vault.lock` is held from step 1 to step 6. K is the store's key (the handle's), P the key
//! derived from the new passphrase. What opens the vault if Ferrum stops at each point (a
//! crash or a kill; each row is a stop point of `tests/protection.rs`, and each failure has a
//! test that injects it):
//!
//! | Step | Done | Stops here: what opens `vault.bin` | Fails here (not a crash) |
//! |---|---|---|---|
//! | 1 | reload; derive P (new salt); seal the next generation, K's fingerprint added to the mark; write `vault.bin.rekey` | the store (K); that open removes the pending file (`OnPending`) | a full mark or any error: nothing written, `Err` |
//! | 2 | verify: read the pending file from disk, derive again from **its** header, decrypt, compare everything | the store (K), as 1 (`OnVerified`) | the pending file removed, `Err`; nothing changed |
//! | 3 | commit: [`ferrum_platform::fsx::replace_durable`] | the passphrase only; the mark makes its first Unlock do 5 and 6 (`OnCommitted`) | `vault.bin` is read back: if it is the new file the commit happened and 4 to 6 follow; else the pending file is removed, `Err`, nothing changed |
//! | 4 | read `vault.bin` back (refusing a link) and decrypt it with P: three tries, 100 ms apart; the handle becomes kind 2 | the passphrase only, as 3 (`OnReadBack`) | `Ok(Switched::Reopen)`: nothing deleted, the handle refuses writes, the passphrase opens the vault and its Unlock settles |
//! | 5 | delete each store item matching the mark (current, then legacy), read each back; remove `vault.bin.passphrase-kept` and stale temporary files | the passphrase only (`OnDeleted`); the mark is still there and the next settle clears it | a failed delete: `Done(Kept(why))`, the mark stays |
//! | 6 | clear the fingerprints whose items are gone: one write under P | the passphrase only | logged; the mark stays on disk and the next settle clears it; the answer of 5 stands |
//!
//! Before 3 only the store opens the vault; from 3 only the passphrase; never neither. A store
//! item is deleted only after the new file was verified by opening (2), is in place (3) and was
//! read back from there (4). The passphrase and P live only in wiped buffers (`SecretValue`,
//! `Zeroizing`); no log line, error or `Debug` output carries them. The KDF runs on the
//! caller's thread (the vault service thread), never the UI thread.
//!
//! `vault.lock`: the functions that run under it take `&WriteLock` (proof the caller holds
//! it); [`VaultFile::settle_leftover`] takes it itself, so it must not be called while it is
//! held (debug builds panic, see `WriteLock`). For the conversions: the
//! "verify by opening" step reads the pending file with `read_file`, `Header::parse` and
//! `unseal` under the lock; it never calls `VaultFile::open` or `open_with`, which take it.

use std::io;
use std::path::Path;

use std::io::Read;
use std::time::Duration;

use super::{
    Header, Key, KeyKind, KdfParams, MAGIC, PENDING_REKEY_FILE, Plain, SALT_LEN, Stamp, VAULT_FILE, VaultFile, VaultFileError, WriteLock, derive, key_to_item, new_id, random, read_file, seal, unseal,
    write_atomic,
};
use crate::engine::Clock;
use crate::keystore::KeyStore;
use crate::secret::SecretValue;

/// The passphrase form kept past the commit of "off".
pub const KEPT_PASSPHRASE_FILE: &str = "vault.bin.passphrase-kept";

/// How a conversion ended when the file is already in its new form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Switched {
    /// Done; what became of the old store items.
    Done(Leftover),
    /// The commit is in place but the file could not be read back (three tries): the handle must be dropped and the
    /// vault opened again by its new means; nothing was deleted.
    Reopen,
}

/// The read-back of a commit: this many tries, this far apart (a scanner may hold a new file).
const READ_BACK_TRIES: u32 = 3;
const READ_BACK_PAUSE: Duration = Duration::from_millis(100);

/// What the test hooks' stop points answer (a crash of Ferrum at that point).
#[cfg(feature = "test-hooks")]
const STOPPED: &str = "stopped by the test";

/// Return as a crash at this point would leave things (`test-hooks` only).
macro_rules! stop_point {
    ($s:ident) => {
        #[cfg(feature = "test-hooks")]
        if test_hooks::take_stop(test_hooks::Stop::$s) {
            return Err(VaultFileError::Refused(STOPPED.into()));
        }
    };
}

/// Are the two plaintexts the same in everything a conversion must keep: id, generation,
/// `created`, every entry (value, previous value, date), the sealed copy, the mark and the
/// members this build does not know?
fn same_plain(a: &Plain, b: &Plain) -> bool {
    let entries = a.secrets.len() == b.secrets.len()
        && a.secrets.iter().zip(&b.secrets).all(|((ka, ea), (kb, eb))| {
            ka == kb
                && ea.v.expose() == eb.v.expose()
                && ea.prev.as_ref().map(|p| p.expose()) == eb.prev.as_ref().map(|p| p.expose())
                && ea.changed == eb.changed
        });
    entries && a.generation == b.generation && a.id == b.id && a.created == b.created && a.sealed == b.sealed && a.store_leftover == b.store_leftover && a.other == b.other
}

/// Step 2: read `pending` from disk, derive the key again from the passphrase and **its**
/// header's salt and parameters (never the key in hand), decrypt, compare with `next`.
/// Returns that key and header.
fn verify_pending(pending: &Path, pass: &SecretValue, next: &Plain) -> Result<(Key, Header), VaultFileError> {
    let refused = || VaultFileError::Refused("the new vault file did not verify; nothing was changed".into());
    let (bytes, _) = read_file(pending).map_err(|_| refused())?;
    let (header, hlen) = Header::parse(&bytes).map_err(|_| refused())?;
    let Some((salt, p)) = header.kdf else { return Err(refused()) };
    let key = derive(pass, &salt, p)?;
    let plain = unseal(&key, &bytes, hlen).map_err(|_| refused())?;
    if !same_plain(&plain, next) {
        return Err(refused());
    }
    Ok((key, header))
}

/// Step 4: read `vault.bin` back (no link followed: `read_file` opens with
/// `open_private_read`), check that it is `header`'s file, decrypt it with `key`, compare.
fn read_back(dir: &Path, key: &Key, header: &Header, next: &Plain) -> Result<Stamp, VaultFileError> {
    #[cfg(feature = "test-hooks")]
    if test_hooks::take_read_back_failure() {
        return Err(VaultFileError::Refused("read back failed by the test".into()));
    }
    let (bytes, stamp) = read_file(&dir.join(VAULT_FILE))?;
    let (h, hlen) = Header::parse(&bytes)?;
    if h != *header {
        return Err(VaultFileError::WrongKey);
    }
    let plain = unseal(key, &bytes, hlen)?;
    if !same_plain(&plain, next) {
        return Err(VaultFileError::WrongKey);
    }
    Ok(stamp)
}

/// Step 3: the commit. On the vault service thread only: on Windows `replace_durable` may
/// retry for about 375 ms.
fn commit(pending: &Path, target: &Path) -> std::io::Result<()> {
    #[cfg(feature = "test-hooks")]
    {
        if test_hooks::take_fail_commit() {
            return Err(std::io::Error::other("the commit failed (test)"));
        }
        if test_hooks::take_commit_reports_failure() {
            ferrum_platform::fsx::replace_durable(pending, target)?;
            return Err(std::io::Error::other("the commit answered a failure after it happened (test)"));
        }
    }
    ferrum_platform::fsx::replace_durable(pending, target)
}

/// Store `item` as the key of the vault in
/// `dir` only while `dir/vault.bin` is a key-store vault, checked under `vault.lock`. A
/// passphrase vault, no vault, or a header that does not read: nothing is stored, `Ok(false)`.
/// For the copy of a legacy item before a folder move (`store::secure_the_key`), which today
/// probes without the lock.
#[cfg_attr(not(feature = "test-hooks"), allow(dead_code))] // store::secure_the_key's guard
pub(crate) fn store_key_item_for(dir: &Path, ks: &dyn KeyStore, item: &[u8]) -> Result<bool, VaultFileError> {
    let _held = WriteLock::take(dir)?;
    if !matches!(VaultFile::probe(dir), Ok(Some(KeyKind::KeyStore))) {
        log::info!("vault: {} is not a key-store vault; no keyring item is written for it", dir.join(VAULT_FILE).display());
        return Ok(false);
    }
    ks.store(item).map_err(VaultFileError::KeyStore)?;
    match ks.load() {
        Ok(Some(back)) if same(&back, item) => Ok(true),
        Ok(_) => Err(VaultFileError::Refused(format!("the keyring item {} did not read back the same", ks.name()))),
        Err(e) => Err(VaultFileError::KeyStore(e)),
    }
}

/// The most fingerprints a mark holds: an earlier one and the one "off" adds.
pub(crate) const MAX_MARKS: usize = 2;

/// What became of the store items a vault is responsible for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Leftover {
    /// The vault carries no mark.
    None,
    /// Every marked item was deleted and read back absent, or none was there; the mark is cleared.
    Removed,
    /// The mark is cleared; an item that matches no fingerprint is in the store and was left as it is.
    Foreign,
    /// A marked item is still there, or an item could not be read: why (the store's error; never a value). The mark stays.
    Kept(String),
}

/// Hex SHA-256 of a store item's bytes.
pub(crate) fn fingerprint(item: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, item).as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// Equal bytes, compared without an early exit (the lengths are not secret).
fn same(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Does `fp` equal a fingerprint of `marks`? Every one is compared.
fn marked(marks: &[String], fp: &str) -> bool {
    marks.iter().fold(false, |hit, m| hit | same(m.as_bytes(), fp.as_bytes()))
}

/// Add `fp` to `marks` (a set): already there, no change; a third is refused, never
/// dropped.
pub(crate) fn add_mark(marks: &mut Vec<String>, fp: String) -> Result<(), VaultFileError> {
    if marked(marks, &fp) {
        return Ok(());
    }
    if marks.len() >= MAX_MARKS {
        return Err(VaultFileError::Refused("the vault already records two old keys to remove; remove them first".into()));
    }
    marks.push(fp);
    Ok(())
}

/// One item's state at the end of a settle.
enum End {
    /// Read without error: absent.
    Absent,
    /// Read without error: this value's fingerprint.
    Present(String),
    /// Could not be read.
    Unread,
}

impl VaultFile {
    /// Is a mark recorded (an old store item may still be there)?
    pub fn has_leftover(&self) -> bool {
        !self.plain.store_leftover.is_empty()
    }

    /// "Turning it on", steps 1 to 6. `self` must be a key-store vault (else `WrongKind`).
    ///
    /// See the module docs for the steps and what opens the vault after each. Blocks (Argon2
    /// twice, file IO, store calls, up to 200 ms of read-back pauses on `clock`): the vault
    /// service thread only. `ks` must reach both names of the key (the service's
    /// `MigratingKeyStore`, or `BothItems` over it): a store without [`KeyStore::legacy`]
    /// leaves the name of before the rename unchecked.
    pub fn require_passphrase(&mut self, new: &SecretValue, kdf: KdfParams, ks: &dyn KeyStore, clock: &dyn Clock) -> Result<Switched, VaultFileError> {
        if self.header.kind != KeyKind::KeyStore {
            return Err(VaultFileError::WrongKind);
        }
        kdf.check()?;
        let held = WriteLock::take(&self.dir)?;
        #[cfg(feature = "test-hooks")]
        test_hooks::run_after_lock();
        // 1. The next generation under P, K's fingerprint added to the mark, as the pending file.
        self.reload_if_changed()?;
        if self.header.kind != KeyKind::KeyStore {
            return Err(VaultFileError::WrongKind);
        }
        let mut next = self.plain.clone();
        next.generation += 1;
        if next.id.is_none() {
            next.id = Some(new_id()?);
        }
        add_mark(&mut next.store_leftover, fingerprint(key_to_item(&self.key).as_bytes()))?;
        let salt: [u8; SALT_LEN] = random()?;
        let key = derive(new, &salt, kdf)?;
        let header = Header { kind: KeyKind::Passphrase, kdf: Some((salt, kdf)) };
        #[cfg(feature = "test-hooks")]
        let header = if test_hooks::take_resalt() { Header { kind: KeyKind::Passphrase, kdf: Some((random()?, kdf)) } } else { header };
        let bytes = seal(&key, &header, &next)?;
        drop(key);
        write_atomic(&self.dir, PENDING_REKEY_FILE, &bytes)?;
        let pending = self.dir.join(PENDING_REKEY_FILE);
        stop_point!(OnPending);
        #[cfg(feature = "test-hooks")]
        test_hooks::run_after_pending(&pending);
        // 2. Verify by opening, with what the user typed and the file's own header.
        let (key, header) = match verify_pending(&pending, new, &next) {
            Ok(v) => v,
            Err(e) => {
                remove_pending(&pending);
                return Err(e);
            }
        };
        stop_point!(OnVerified);
        // 3. The commit. After a failure, the disk says whether it happened.
        let mut read = None;
        if let Err(e) = commit(&pending, &self.dir.join(VAULT_FILE)) {
            match read_back(&self.dir, &key, &header, &next) {
                Ok(stamp) => {
                    log::warn!("vault: the new vault file is in place although its commit answered an error ({e})");
                    read = Some(stamp);
                }
                Err(_) => {
                    remove_pending(&pending);
                    return Err(VaultFileError::Io(e));
                }
            }
        }
        stop_point!(OnCommitted);
        // 4. Read back, three tries; nothing is deleted unless it worked.
        for i in 0..READ_BACK_TRIES {
            if read.is_some() {
                break;
            }
            if i > 0 {
                clock.sleep(READ_BACK_PAUSE);
            }
            read = read_back(&self.dir, &key, &header, &next).ok();
        }
        let Some(stamp) = read else {
            log::warn!("vault: the vault now needs its passphrase, but the new file could not be read back; it must be unlocked again");
            self.stale = true;
            return Ok(Switched::Reopen);
        };
        self.key = key;
        self.header = header;
        self.plain = next;
        self.stamp = stamp;
        self.writes += 1;
        stop_point!(OnReadBack);
        // 5. The old items, the kept file, stale temporary files.
        let (keep, answer) = self.delete_marked(ks);
        remove_kept(&self.dir);
        remove_stale_temporaries(&self.dir, &held);
        #[cfg(feature = "test-hooks")]
        test_hooks::run_after_deleted(&self.dir);
        stop_point!(OnDeleted);
        // 6. The cleared fingerprints, one write. A failure leaves the mark for the next settle.
        if let Err(e) = self.write_marks(keep) {
            log::warn!("vault: the record of the removed keyring items could not be written ({e}); the next Unlock writes it");
        }
        Ok(Switched::Done(answer))
    }

    /// Delete the items (`ks`, then `ks.legacy()`) matching a fingerprint of the mark, read each back, clear the
    /// fingerprints no item matches any more with one write. Without a mark: nothing read, nothing written.
    ///
    /// Under `vault.lock`, after reading back what another window wrote: the mark is the one
    /// on disk, and no conversion of another process runs meanwhile. A fingerprint is cleared
    /// only when both items were read without error and neither matches it. An item that
    /// matches none is never touched. In a key-store vault, the item that opens it is never
    /// deleted, whatever the mark says.
    pub fn settle_leftover(&mut self, ks: &dyn KeyStore) -> Result<Leftover, VaultFileError> {
        if !self.has_leftover() {
            return Ok(Leftover::None);
        }
        let held = WriteLock::take(&self.dir)?;
        self.settle_locked(&held, ks)
    }

    /// [`VaultFile::settle_leftover`] with `vault.lock` held by the caller (a conversion):
    /// `_held` is the proof.
    pub(crate) fn settle_locked(&mut self, _held: &WriteLock, ks: &dyn KeyStore) -> Result<Leftover, VaultFileError> {
        self.reload_if_changed()?;
        if !self.has_leftover() {
            return Ok(Leftover::None);
        }
        let (keep, answer) = self.delete_marked(ks);
        self.write_marks(keep)?;
        Ok(answer)
    }

    /// Write `keep` as the mark when it differs from the handle's (one write; the lock is
    /// held by the caller).
    fn write_marks(&mut self, keep: Vec<String>) -> Result<(), VaultFileError> {
        if keep.len() != self.plain.store_leftover.len() {
            let mut next = self.plain.clone();
            next.store_leftover = keep;
            self.write_next(next)?;
        }
        Ok(())
    }

    /// The store half of a settle (the lock is held by the caller, the handle is current):
    /// delete the marked items and read them back. Returns the fingerprints to keep and the
    /// answer; writes nothing.
    fn delete_marked(&self, ks: &dyn KeyStore) -> (Vec<String>, Leftover) {
        let marks = self.plain.store_leftover.clone();
        let own = (self.header.kind == KeyKind::KeyStore).then(|| fingerprint(key_to_item(&self.key).as_bytes()));
        let mut why: Option<String> = None;
        let mut foreign = false;
        let mut ends = Vec::with_capacity(2);
        let items: Vec<&dyn KeyStore> = std::iter::once(ks).chain(ks.legacy()).collect();
        for item in items {
            let end = match item.load() {
                Err(e) => {
                    log::warn!("vault: the keyring item {} could not be read to remove an old key ({e})", item.name());
                    why.get_or_insert_with(|| format!("the keyring item {} could not be read ({e})", item.name()));
                    End::Unread
                }
                Ok(None) => End::Absent,
                Ok(Some(value)) => {
                    let fp = fingerprint(&value);
                    if !marked(&marks, &fp) {
                        foreign = true;
                        log::info!("vault: the keyring item {} holds a key this vault does not record; it is left as it is", item.name());
                        End::Present(fp)
                    } else if own.as_ref().is_some_and(|o| same(o.as_bytes(), fp.as_bytes())) {
                        log::warn!("vault: the keyring item {} is recorded as an old key but opens this vault; it is kept", item.name());
                        why.get_or_insert_with(|| format!("the keyring item {} opens this vault", item.name()));
                        End::Present(fp)
                    } else {
                        Self::delete_and_read_back(item, fp, &mut why)
                    }
                }
            };
            ends.push(end);
        }
        let all_read = ends.iter().all(|e| !matches!(e, End::Unread));
        let keep: Vec<String> = marks
            .iter()
            .filter(|m| !all_read || ends.iter().fold(false, |hit, e| hit | matches!(e, End::Present(fp) if same(fp.as_bytes(), m.as_bytes()))))
            .cloned()
            .collect();
        let answer = match why {
            Some(why) => Leftover::Kept(why),
            None if foreign => Leftover::Foreign,
            None => Leftover::Removed,
        };
        (keep, answer)
    }

    /// Delete `item` (its value's fingerprint `fp` is marked) and read it back. A delete that
    /// fails is not read back: the item counts as still there.
    fn delete_and_read_back(item: &dyn KeyStore, fp: String, why: &mut Option<String>) -> End {
        if let Err(e) = item.delete() {
            log::warn!("vault: the keyring item {} could not be deleted ({e})", item.name());
            why.get_or_insert_with(|| format!("the keyring item {} could not be deleted ({e})", item.name()));
            return End::Present(fp);
        }
        match item.load() {
            Ok(None) => {
                log::info!("vault: deleted the old key's keyring item {}", item.name());
                End::Absent
            }
            Ok(Some(value)) => {
                log::warn!("vault: the keyring item {} is still there after its deletion", item.name());
                why.get_or_insert_with(|| format!("the keyring item {} is still there after its deletion", item.name()));
                End::Present(fingerprint(&value))
            }
            Err(e) => {
                log::warn!("vault: the keyring item {} could not be read back after its deletion ({e})", item.name());
                why.get_or_insert_with(|| format!("the keyring item {} could not be read back ({e})", item.name()));
                End::Unread
            }
        }
    }
}

/// Remove this conversion's pending file (the lock is held). A failure is logged.
fn remove_pending(pending: &Path) {
    match std::fs::remove_file(pending) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("vault: the pending file {} could not be removed ({e}); the next open removes it", pending.display()),
    }
}

/// Remove `vault.bin.passphrase-kept` (the lock is held; the name, never followed).
fn remove_kept(dir: &Path) {
    match std::fs::remove_file(dir.join(KEPT_PASSPHRASE_FILE)) {
        Ok(()) => log::info!("vault: removed {KEPT_PASSPHRASE_FILE}"),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("vault: {KEPT_PASSPHRASE_FILE} could not be removed ({e})"),
    }
}

/// Does the regular file at `path` (opened without following a link, checked on the open
/// handle) begin with the vault file's magic? Only those four bytes are read.
fn starts_with_magic(path: &Path) -> bool {
    let Ok(f) = ferrum_platform::private::open_private_read(path) else { return false };
    let mut b = Vec::with_capacity(MAGIC.len());
    f.take(MAGIC.len() as u64).read_to_end(&mut b).is_ok() && b == MAGIC
}

/// Is `name` one of Ferrum's own temporary names: `.vault.bin<.suffix>?.tmp-<pid>-<hex>`
/// ([`super::write_atomic`]) or `~RF<hex>.TMP` (`ReplaceFileW`'s backup)?
fn is_stale_name(name: &str) -> bool {
    fn digits(s: &str, ok: impl Fn(u8) -> bool) -> bool {
        !s.is_empty() && s.bytes().all(ok)
    }
    if let Some(mid) = name.strip_prefix("~RF").and_then(|r| r.strip_suffix(".TMP")) {
        return digits(mid, |b| b.is_ascii_hexdigit());
    }
    let Some(rest) = name.strip_prefix(".vault.bin") else { return false };
    let Some(at) = rest.find(".tmp-") else { return false };
    let (suffix, tail) = (&rest[..at], &rest[at + ".tmp-".len()..]);
    if !(suffix.is_empty() || (suffix.starts_with('.') && digits(&suffix[1..], |b| b.is_ascii_lowercase() || b == b'-'))) {
        return false;
    }
    let Some((pid, rnd)) = tail.split_once('-') else { return false };
    digits(pid, |b| b.is_ascii_digit()) && digits(rnd, |b| b.is_ascii_hexdigit())
}

/// Under `vault.lock` (`_held`: the caller holds it): remove `.vault.bin*.tmp-*` and `~RF*.TMP` regular files in `dir`
/// (not followed, not recursive) whose first four bytes are the vault file's magic. Returns how many. One written before "on" is an older
/// copy under the old key. Any other file with such a name is kept: `connections.json`
/// and `folders.json` are written without this lock, and a half-failed `ReplaceFileW` can
/// leave the only copy of one under a `~RF` name. A file that cannot be removed is logged and left.
pub(crate) fn remove_stale_temporaries(dir: &Path, _held: &WriteLock) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let mut n = 0;
    for e in rd.flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        if !is_stale_name(name) {
            continue;
        }
        let path = dir.join(name);
        match std::fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_file() => {}
            _ => continue,
        }
        if !starts_with_magic(&path) {
            log::info!("vault: {name} has a temporary file's name but is not a vault file; it is kept");
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => n += 1,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("vault: the stale temporary file {name} could not be removed ({e})"),
        }
    }
    if n > 0 {
        log::info!("vault: removed {n} stale temporary file(s)");
    }
    n
}

/// Tests only (`test-hooks`): reach the mark and the plaintext from outside the crate.
#[cfg(feature = "test-hooks")]
pub mod test_hooks {
    use std::cell::{Cell, RefCell};
    use std::path::Path;

    use super::super::{Header, VaultFile, VaultFileError, WriteLock, read_file, unseal};

    /// Add the fingerprints of `items` to the mark (as the conversions do), one write.
    pub fn set_mark(v: &mut VaultFile, items: &[&[u8]]) -> Result<(), VaultFileError> {
        let _lock = WriteLock::take(&v.dir)?;
        v.reload_if_changed()?;
        let mut next = v.plain.clone();
        for item in items {
            super::add_mark(&mut next.store_leftover, super::fingerprint(item))?;
        }
        v.write_next(next)
    }

    pub fn mark_len(v: &VaultFile) -> usize {
        v.plain.store_leftover.len()
    }

    /// Is `item`'s fingerprint in the handle's mark?
    pub fn is_marked(v: &VaultFile, item: &[u8]) -> bool {
        super::marked(&v.plain.store_leftover, &super::fingerprint(item))
    }

    /// Write `value` as the plaintext member `name` (what a newer build would write). A
    /// known member's name is refused: the file would hold it twice and open by no means.
    pub fn write_member(v: &mut VaultFile, name: &str, value: serde_json::Value) -> Result<(), VaultFileError> {
        if super::super::KNOWN_MEMBERS.contains(&name) {
            return Err(VaultFileError::Refused(format!("{name} is a known member")));
        }
        let _lock = WriteLock::take(&v.dir)?;
        v.reload_if_changed()?;
        let mut next = v.plain.clone();
        next.other.insert(name.to_string(), value);
        v.write_next(next)
    }

    /// `vault.bin` on disk, decrypted with the handle's key, as JSON.
    pub fn plaintext_on_disk(v: &VaultFile) -> serde_json::Value {
        let (bytes, _) = read_file(&v.dir.join(super::super::VAULT_FILE)).expect("read");
        let (_, hlen) = Header::parse(&bytes).expect("header");
        let plain = unseal(&v.key, &bytes, hlen).expect("open");
        serde_json::to_value(&plain).expect("json")
    }

    /// [`super::store_key_item_for`].
    pub fn store_key_item_for(dir: &Path, ks: &dyn crate::keystore::KeyStore, item: &[u8]) -> Result<bool, VaultFileError> {
        super::store_key_item_for(dir, ks, item)
    }

    /// The points a conversion can be stopped at, as a crash there would leave things: the
    /// conversion returns `Refused("stopped by the test")` and runs none of its cleanup. The
    /// `Off*` points are turning off's.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Stop {
        OnPending,
        OnVerified,
        OnCommitted,
        OnReadBack,
        OnDeleted,
        OffMarked,
        OffKept,
        OffPending,
        OffStored,
        OffVerified,
        OffCommitted,
    }

    type PathHook = Box<dyn FnOnce(&Path)>;

    thread_local! {
        static STOP: Cell<Option<Stop>> = const { Cell::new(None) };
        static AFTER_PENDING: RefCell<Option<PathHook>> = const { RefCell::new(None) };
        static AFTER_DELETED: RefCell<Option<PathHook>> = const { RefCell::new(None) };
        static AFTER_LOCK: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
        static FAIL_COMMIT: Cell<bool> = const { Cell::new(false) };
        static COMMIT_REPORTS_FAILURE: Cell<bool> = const { Cell::new(false) };
        static READ_BACK_FAILURES: Cell<u32> = const { Cell::new(0) };
        static RESALT: Cell<bool> = const { Cell::new(false) };
    }

    /// Stop the next conversion of this thread at `s` (one shot).
    pub fn stop_at(s: Option<Stop>) {
        STOP.with(|c| c.set(s));
    }

    /// Run `f` (given the pending file's path) between the pending write and the verify (one shot).
    pub fn after_pending(f: Option<PathHook>) {
        AFTER_PENDING.with(|c| *c.borrow_mut() = f);
    }

    /// Run `f` (given the vault folder) after step 5's deletions, before the stop point (one shot).
    pub fn after_deleted(f: Option<PathHook>) {
        AFTER_DELETED.with(|c| *c.borrow_mut() = f);
    }

    /// Run `f` once the conversion holds `vault.lock` (one shot).
    pub fn after_lock(f: Option<Box<dyn FnOnce()>>) {
        AFTER_LOCK.with(|c| *c.borrow_mut() = f);
    }

    /// The next commit fails without renaming anything (one shot).
    pub fn fail_commit(on: bool) {
        FAIL_COMMIT.with(|c| c.set(on));
    }

    /// The next commit renames, then answers an error (one shot).
    pub fn commit_reports_failure(on: bool) {
        COMMIT_REPORTS_FAILURE.with(|c| c.set(on));
    }

    /// The next `times` read-backs fail.
    pub fn fail_read_back(times: u32) {
        READ_BACK_FAILURES.with(|c| c.set(times));
    }

    /// The next pending file gets a header with another salt, sealed under the key in hand
    /// (what only a verify that derives again from the file's header refuses; one shot).
    pub fn resalt_pending(on: bool) {
        RESALT.with(|c| c.set(on));
    }

    pub(super) fn take_stop(s: Stop) -> bool {
        STOP.with(|c| if c.get() == Some(s) { c.set(None); true } else { false })
    }

    pub(super) fn run_after_pending(p: &Path) {
        if let Some(f) = AFTER_PENDING.with(|c| c.borrow_mut().take()) {
            f(p);
        }
    }

    pub(super) fn run_after_deleted(p: &Path) {
        if let Some(f) = AFTER_DELETED.with(|c| c.borrow_mut().take()) {
            f(p);
        }
    }

    pub(super) fn run_after_lock() {
        if let Some(f) = AFTER_LOCK.with(|c| c.borrow_mut().take()) {
            f();
        }
    }

    pub(super) fn take_fail_commit() -> bool {
        FAIL_COMMIT.with(|c| c.replace(false))
    }

    pub(super) fn take_commit_reports_failure() -> bool {
        COMMIT_REPORTS_FAILURE.with(|c| c.replace(false))
    }

    pub(super) fn take_read_back_failure() -> bool {
        READ_BACK_FAILURES.with(|c| {
            let n = c.get();
            if n > 0 {
                c.set(n - 1);
            }
            n > 0
        })
    }

    pub(super) fn take_resalt() -> bool {
        RESALT.with(|c| c.replace(false))
    }

    /// [`super::remove_stale_temporaries`] under `vault.lock`.
    pub fn remove_stale_temporaries(dir: &Path) -> usize {
        let held = WriteLock::take(dir).expect("lock");
        super::remove_stale_temporaries(dir, &held)
    }
}

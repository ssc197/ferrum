//! Windows Hello (`key_kind` 3): turning it on from the OS store, from a passphrase, or
//! again on a Windows Hello vault (a new credential and recovery key), and turning it off to
//! the OS store or a passphrase. Built on the steps of `protect`: the new form is written as
//! the pending file, verified by opening it from disk, committed with `replace_durable`, read
//! back; only then is the old means removed (the old store item through the leftover mark, the
//! old credential with one delete).
//!
//! # Turning Windows Hello on ([`VaultFile::require_user_key`])
//!
//! `vault.lock` is held throughout. F is a new random key; the new credential C is made (the
//! user is asked) and signs a new challenge (asked again). What opens `vault.bin` if Ferrum
//! stops at each point (each row is a stop point of `tests/hello.rs`):
//!
//! | Step | Done | Stops here: what opens `vault.bin` |
//! |---|---|---|
//! | 1 | reload; the old form checked (a passphrase vault: the passphrase typed now must open the file on disk); the next generation (Lock When Idle 15 minutes where it was Never) under F, wrapped under C's signature and under the recovery key; from the store, the old item's fingerprint added to the mark; written as `vault.bin.rekey` | the old means; its next open removes the pending file. C is left on Windows (a later Windows Hello vault never uses it) |
//! | 2 | verify: the pending file read from disk; its header the one written; F unwrapped by both wraps (the signature's wrap key and the recovery key) and equal; decrypted; compared | the old means, as 1 |
//! | 3 | commit | Windows Hello (C) or the recovery key; from the store, the mark makes the next Unlock delete the old item |
//! | 4 | read back, three tries | as 3 (`Reopen` when it could not be read: nothing deleted) |
//! | 5 | the old means removed: the store item (mark settled), the old credential (one delete, logged when it fails), stale temporary files | as 3 |
//!
//! Before 3 only the old means opens the vault; from 3 Windows Hello and the recovery key, never
//! neither. Nothing of the old means is removed before the new file was verified, is in place and
//! was read back.
//!
//! # Turning Windows Hello off ([`VaultFile::stop_requiring_user_key`])
//!
//! The user shows they are there first: a new signature of the vault's credential, or the
//! recovery key, must unwrap the key in hand from the file on disk. To a passphrase: as "on"
//! with a passphrase file as the pending file; the credential is deleted after the read-back.
//! To the OS store: `protect`'s "off" steps 1 and 3 to 7 (no kept file: before the commit
//! `vault.bin` is the Windows Hello vault, which opens as before): K2's fingerprint marked under
//! F, the key-store pending file, K2 stored and read back, verified with the key read from the
//! store, committed (undone only while `vault.bin` is still the Windows Hello vault), read back;
//! then the credential is deleted. A stop before the commit leaves K2 in the store and in the
//! mark: the next Windows Hello Unlock deletes it.
//!
//! Residual, stated: a credential whose delete fails, or that a stop leaves, stays in Windows; it
//! opens only older copies of `vault.bin` (with their own challenge), never this one.

use super::*;
use crate::recovery::RecoveryKey;
use crate::user_key::{Hardware, UserKey};
use crate::vault_file::{drop_credential, key_from_recovery, key_from_user_key, new_user_header, unwrap_key, wrap_aad};

/// Lock When Idle (minutes) a vault gets when it turns Windows Hello on with none set.
pub const HELLO_AUTO_LOCK_MINUTES: u32 = 15;

/// How the user shows they are there when Windows Hello is turned off.
pub enum Presence<'a> {
    /// A new signature of the vault's credential (asks the user).
    UserKey(&'a dyn UserKey),
    /// The recovery key (Windows Hello is gone).
    Recovery(&'a RecoveryKey),
}

/// The form Windows Hello is turned off to.
pub enum Leave<'a> {
    /// A new key in the OS store (`both_names`: the folder in use is the one of before the rename).
    KeyStore { ks: &'a dyn KeyStore, both_names: bool },
    /// A new passphrase.
    Passphrase(&'a SecretValue, KdfParams),
}

/// Step 2 of "on": read `pending` from disk; refuse unless its header is `written`; unwrap F with
/// the signature's wrap key `hk` and with the recovery key, require both equal; decrypt; compare.
fn verify_user_pending(pending: &Path, written: &Header, hk: &Key, rk: &RecoveryKey, next: &Plain) -> Result<(Key, Header), VaultFileError> {
    let refused = || VaultFileError::Refused("the new vault file did not verify; nothing was changed".into());
    let (bytes, _) = read_file(pending).map_err(|_| refused())?;
    let (header, hlen) = Header::parse(&bytes).map_err(|_| refused())?;
    if header != *written {
        return Err(refused());
    }
    let Some(u) = header.user else { return Err(refused()) };
    let a = unwrap_key(hk, &u.hello_nonce, &u.hello_wrap, &wrap_aad(b"hello", &u.cred)).map_err(|_| refused())?;
    let b = key_from_recovery(&u, rk).map_err(|_| refused())?;
    if !same(&a[..], &b[..]) {
        return Err(refused());
    }
    let plain = unseal(&a, &bytes, hlen).map_err(|_| refused())?;
    if !same_plain(&plain, next) {
        return Err(refused());
    }
    Ok((a, header))
}

impl VaultFile {
    /// Where the user key of this Windows Hello vault lives, as Windows reported it when it was
    /// made; None for another kind.
    pub fn user_key_hardware(&self) -> Option<Hardware> {
        self.header.user.and_then(|u| Hardware::from_byte(u.hardware))
    }

    /// [`VaultFile::user_key_hardware`] of the vault in `dir` without opening it (the header
    /// only). `Ok(None)`: no vault, or not a Windows Hello vault.
    pub fn probe_user_key(dir: &Path) -> Result<Option<Hardware>, VaultFileError> {
        Ok(header_at(&dir.join(VAULT_FILE))?.and_then(|h| h.user).and_then(|u| Hardware::from_byte(u.hardware)))
    }

    /// "On" (see the module docs). From a key-store vault, from a passphrase vault
    /// (`current`: the passphrase, checked against the file on disk; needed), or again on a
    /// Windows Hello vault (a new credential and recovery key; the old credential is deleted).
    /// `rk` is the recovery key the user has confirmed. `ks` must reach both names of the key
    /// (as for [`VaultFile::require_passphrase`]). Blocks (Windows prompts, file IO, store calls,
    /// up to 200 ms of read-back pauses on `clock`): the vault service thread only.
    pub fn require_user_key(&mut self, uk: &dyn UserKey, rk: &RecoveryKey, current: Option<&SecretValue>, ks: &dyn KeyStore, clock: &dyn Clock) -> Result<Switched, VaultFileError> {
        let from = self.header.kind;
        if from == KeyKind::Passphrase && current.is_none() {
            return Err(VaultFileError::Refused("the current passphrase is needed".into()));
        }
        let held = WriteLock::take(&self.dir)?;
        #[cfg(feature = "test-hooks")]
        test_hooks::run_after_lock();
        // 1.
        self.reload_if_changed()?;
        if self.header.kind != from {
            return Err(VaultFileError::WrongKind);
        }
        if let (KeyKind::Passphrase, Some(pass)) = (from, current) {
            self.check_passphrase(pass)?;
        }
        let old_cred = self.header.user.map(|u| u.cred);
        let mut next = self.plain.clone();
        next.generation += 1;
        if next.id.is_none() {
            next.id = Some(new_id()?);
        }
        // Lock When Idle starts at 15 minutes where it was Never (a key-store vault's time is not
        // used: it counts as Never); a passphrase vault's time and Set Up Again keep theirs. In
        // `next`, so it is in the one verified write of the new form.
        if from == KeyKind::KeyStore || (from == KeyKind::Passphrase && next.auto_lock_minutes.is_none()) {
            next.auto_lock_minutes = Some(HELLO_AUTO_LOCK_MINUTES);
        }
        if from == KeyKind::KeyStore {
            add_mark(&mut next.store_leftover, fingerprint(key_to_item(&self.key).as_bytes()))?;
        }
        // The own item stays recorded: step 5 and every later settle read it.
        if let Some(id) = self.header.item {
            next.key_item = Some(crate::vault_file::hex(&id));
        }
        // An interrupted move's item may hold this key too.
        self.record_interrupted_move(&mut next);
        let f: Key = Zeroizing::new(random()?);
        let (written, hk) = new_user_header(&f, uk, rk)?;
        let Some(new_cred) = written.user.map(|u| u.cred) else { return Err(VaultFileError::Refused("no credential".into())) };
        let bytes = match seal(&f, &written, &next) {
            Ok(b) => b,
            Err(e) => {
                drop_credential(uk, &new_cred);
                return Err(e);
            }
        };
        drop(f);
        let pending = self.dir.join(PENDING_REKEY_FILE);
        if let Err(e) = write_atomic(&self.dir, PENDING_REKEY_FILE, &bytes) {
            drop_credential(uk, &new_cred);
            return Err(e.into());
        }
        stop_point!(OnPending);
        // 2.
        let (key, header) = match verify_user_pending(&pending, &written, &hk, rk, &next) {
            Ok(v) => v,
            Err(e) => {
                remove_pending(&pending);
                drop_credential(uk, &new_cred);
                return Err(e);
            }
        };
        drop(hk);
        stop_point!(OnVerified);
        // 3.
        if let Err(e) = commit(&pending, &self.dir.join(VAULT_FILE)) {
            if std::fs::symlink_metadata(&pending).is_ok() {
                remove_pending(&pending);
                drop_credential(uk, &new_cred);
                return Err(VaultFileError::Io(e));
            }
            log::warn!("vault: the commit answered an error ({e}) but the new file left its pending name; it is read back");
        }
        stop_point!(OnCommitted);
        // 4.
        let Some(stamp) = read_back_tries(&self.dir, &key, &header, &next, clock) else {
            log::warn!("vault: the vault now opens with Windows Hello, but the new file could not be read back; it must be unlocked again");
            self.stale = true;
            return Ok(Switched::Reopen);
        };
        self.key = key;
        self.header = header;
        self.plain = next;
        self.stamp = stamp;
        self.writes += 1;
        stop_point!(OnReadBack);
        // 5.
        let answer = match from {
            KeyKind::KeyStore => {
                let (keep, answer) = self.delete_marked(ks);
                remove_kept(&self.dir);
                remove_stale_temporaries(&self.dir, &held);
                stop_point!(OnDeleted);
                if let Err(e) = self.write_marks(keep) {
                    log::warn!("vault: the record of the removed keyring items could not be written ({e}); the next Unlock writes it");
                }
                answer
            }
            KeyKind::Passphrase => {
                remove_kept(&self.dir);
                remove_stale_temporaries(&self.dir, &held);
                Leftover::None
            }
            KeyKind::UserKey => {
                if let Some(c) = old_cred.filter(|c| *c != new_cred) {
                    drop_credential(uk, &c);
                }
                remove_stale_temporaries(&self.dir, &held);
                Leftover::None
            }
        };
        log::info!("vault: the vault now opens with Windows Hello {}", uk.name(&new_cred));
        Ok(Switched::Done(answer))
    }

    /// Does `p` open this Windows Hello vault as it is on disk: the key it unwraps from the file's
    /// header equals the key in hand and decrypts the file? `WrongKey` otherwise; a user key that
    /// did not sign: its error.
    pub fn check_presence(&self, p: &Presence) -> Result<(), VaultFileError> {
        let (bytes, _) = read_file(&self.dir.join(VAULT_FILE))?;
        let (header, hlen) = Header::parse(&bytes)?;
        let Some(u) = header.user else { return Err(VaultFileError::WrongKind) };
        if header != self.header {
            return Err(VaultFileError::WrongKey);
        }
        let key = match p {
            Presence::UserKey(uk) => key_from_user_key(&u, *uk)?,
            Presence::Recovery(rk) => key_from_recovery(&u, rk)?,
        };
        if !same(&key[..], &self.key[..]) || unseal(&key, &bytes, hlen).is_err() {
            return Err(VaultFileError::WrongKey);
        }
        Ok(())
    }

    /// "Off" (see the module docs). `self` must be a Windows Hello vault (else `WrongKind`).
    /// `presence` is checked first, before anything is read from the store or written. `uk`
    /// deletes the vault's credential at the end. Blocks: the vault service thread only.
    pub fn stop_requiring_user_key(&mut self, presence: &Presence, to: Leave, uk: &dyn UserKey, clock: &dyn Clock) -> Result<Switched, VaultFileError> {
        if self.header.kind != KeyKind::UserKey {
            return Err(VaultFileError::WrongKind);
        }
        if let Leave::Passphrase(new, kdf) = &to {
            if new.is_empty() {
                return Err(VaultFileError::Refused("the passphrase is empty".into()));
            }
            kdf.check()?;
        }
        let held = WriteLock::take(&self.dir)?;
        #[cfg(feature = "test-hooks")]
        test_hooks::run_after_lock();
        self.reload_if_changed()?;
        if self.header.kind != KeyKind::UserKey {
            return Err(VaultFileError::WrongKind);
        }
        self.check_presence(presence)?;
        let old_cred = self.header.user.map(|u| u.cred);
        let answer = match to {
            Leave::Passphrase(new, kdf) => self.user_key_to_passphrase(new, kdf, clock)?,
            Leave::KeyStore { ks, both_names } => self.user_key_to_store(ks, both_names, clock)?,
        };
        if answer == Switched::Reopen {
            return Ok(answer);
        }
        if let Some(c) = old_cred {
            drop_credential(uk, &c);
        }
        remove_stale_temporaries(&self.dir, &held);
        log::info!("vault: Windows Hello was turned off; the vault opens with {}", if self.header.kind == KeyKind::Passphrase { "its passphrase" } else { "the keyring" });
        Ok(answer)
    }

    /// "Off" to a passphrase (the lock is held, presence checked).
    fn user_key_to_passphrase(&mut self, new: &SecretValue, kdf: KdfParams, clock: &dyn Clock) -> Result<Switched, VaultFileError> {
        let mut next = self.plain.clone();
        next.generation += 1;
        if next.id.is_none() {
            next.id = Some(new_id()?);
        }
        let salt: [u8; SALT_LEN] = random()?;
        let key = derive(new, &salt, kdf)?;
        let written = Header::passphrase(salt, kdf);
        let bytes = seal(&key, &written, &next)?;
        drop(key);
        write_atomic(&self.dir, PENDING_REKEY_FILE, &bytes)?;
        let pending = self.dir.join(PENDING_REKEY_FILE);
        stop_point!(OnPending);
        let (key, header) = match verify_pending(&pending, new, &written, &next) {
            Ok(v) => v,
            Err(e) => {
                remove_pending(&pending);
                return Err(e);
            }
        };
        stop_point!(OnVerified);
        if let Err(e) = commit(&pending, &self.dir.join(VAULT_FILE)) {
            if std::fs::symlink_metadata(&pending).is_ok() {
                remove_pending(&pending);
                return Err(VaultFileError::Io(e));
            }
            log::warn!("vault: the commit answered an error ({e}) but the new file left its pending name; it is read back");
        }
        stop_point!(OnCommitted);
        let Some(stamp) = read_back_tries(&self.dir, &key, &header, &next, clock) else {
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
        Ok(Switched::Done(Leftover::None))
    }

    /// "Off" to the OS store (the lock is held, presence checked): `protect`'s "off" without the kept file.
    fn user_key_to_store(&mut self, ks: &dyn KeyStore, both_names: bool, clock: &dyn Clock) -> Result<Switched, VaultFileError> {
        // The item K2 goes to: the vault's own (the one it records, else a new empty one), or
        // with both names (or a store of one item) the shared one.
        let mut recorded = self.plain.clone();
        let (written, target) = if both_names { (Header::KEY_STORE, ItemRef::Shared(ks)) } else { new_key_item(ks, &mut recorded)? };
        let target_ks = target.get();
        // The items: absent, or one this vault marked.
        let cur = target_ks.load().map_err(VaultFileError::KeyStore)?;
        if cur.as_ref().is_some_and(|v| !marked(&self.plain.store_leftover, &fingerprint(v))) {
            log::warn!("vault: the keyring item {} holds a key that is not this vault's; Windows Hello stays", target_ks.name());
            return Err(VaultFileError::ForeignItem { legacy: false });
        }
        let mut held_now: Vec<String> = cur.as_ref().map(|v| fingerprint(v)).into_iter().collect();
        drop(cur);
        let legacy = if both_names { ks.legacy() } else { None };
        if let Some(l) = legacy {
            let old = l.load().map_err(VaultFileError::KeyStore)?;
            if old.as_ref().is_some_and(|v| !marked(&self.plain.store_leftover, &fingerprint(v))) {
                log::warn!("vault: the keyring item {} holds a key that is not this vault's; Windows Hello stays", l.name());
                return Err(VaultFileError::ForeignItem { legacy: true });
            }
            held_now.extend(old.as_ref().map(|v| fingerprint(v)));
        }
        // K2's fingerprint marked, under F, with the own item recorded.
        let every_name_read = both_names || (ks.legacy().is_none() && !target.is_own());
        let k2: Key = Zeroizing::new(random()?);
        let item = key_to_item(&k2);
        let fp2 = fingerprint(item.as_bytes());
        let mut marked_plain = self.plain.clone();
        marked_plain.key_item = recorded.key_item.clone();
        if every_name_read {
            marked_plain.store_leftover.retain(|m| held_now.iter().fold(false, |hit, h| hit | same(h.as_bytes(), m.as_bytes())));
        }
        add_mark(&mut marked_plain.store_leftover, fp2.clone()).map_err(|_| {
            VaultFileError::Refused("the vault still records two old keyring entries to remove; Unlock the vault again to clear the record, then try again".into())
        })?;
        self.write_next(marked_plain)?;
        stop_point!(OffMarked);
        // The key-store pending file under K2.
        let mut next = self.plain.clone();
        next.generation += 1;
        next.store_leftover.retain(|m| !same(m.as_bytes(), fp2.as_bytes()));
        if every_name_read {
            next.store_leftover.clear();
        }
        let bytes = seal(&k2, &written, &next)?;
        drop(k2);
        let pending = self.dir.join(PENDING_REKEY_FILE);
        write_atomic(&self.dir, PENDING_REKEY_FILE, &bytes)?;
        stop_point!(OffPending);
        // K2 stored and read back.
        let both = both_names.then(|| BothItems::new(ks));
        let store: &dyn KeyStore = match &both {
            Some(b) => b,
            None => target_ks,
        };
        let undo = |back: Option<&[u8]>| undo_off(&self.dir, target_ks, both.as_ref(), item.as_bytes(), back);
        if let Err(e) = store.store(item.as_bytes()) {
            undo(None);
            return Err(VaultFileError::KeyStore(e));
        }
        match store.load() {
            Ok(Some(back)) if same(&back, item.as_bytes()) => {}
            Ok(back) => {
                undo(back.as_deref().map(|b| &b[..]));
                if back.as_ref().is_some_and(|b| key_from_item(b).is_ok()) {
                    return Err(VaultFileError::ForeignItem { legacy: false });
                }
                return Err(VaultFileError::Refused(format!("the new key did not read back the same from the keyring item {}", target_ks.name())));
            }
            Err(e) => {
                undo(None);
                return Err(VaultFileError::KeyStore(e));
            }
        }
        stop_point!(OffStored);
        // Verified with the key read from the store again.
        let (key, header) = match store.load() {
            Ok(Some(again)) => match key_from_item(&again).and_then(|k| verify_with(&pending, k, &written, &next)) {
                Ok(v) => v,
                Err(e) => {
                    undo(None);
                    return Err(e);
                }
            },
            Ok(None) => {
                undo(None);
                return Err(VaultFileError::Refused(format!("the keyring item {} was gone before the new vault file was verified", target_ks.name())));
            }
            Err(e) => {
                undo(None);
                return Err(VaultFileError::KeyStore(e));
            }
        };
        stop_point!(OffVerified);
        if let Err(e) = commit(&pending, &self.dir.join(VAULT_FILE)) {
            let still_user_key = matches!(VaultFile::probe(&self.dir), Ok(Some(KeyKind::UserKey)));
            if std::fs::symlink_metadata(&pending).is_ok() && still_user_key {
                undo(None);
                return Err(VaultFileError::Io(e));
            }
            log::warn!("vault: the commit answered an error ({e}) but the new file left its pending name; it is read back");
        }
        stop_point!(OffCommitted);
        let Some(stamp) = read_back_tries(&self.dir, &key, &header, &next, clock) else {
            log::warn!("vault: the vault's key is now in the keyring, but the new file could not be read back; it must be opened again");
            self.stale = true;
            return Ok(Switched::Reopen);
        };
        self.key = key;
        self.header = header;
        self.plain = next;
        self.stamp = stamp;
        self.writes += 1;
        Ok(Switched::Done(Leftover::None))
    }
}

/// Step 4 of every conversion: read back, [`READ_BACK_TRIES`] tries [`READ_BACK_PAUSE`] apart.
fn read_back_tries(dir: &Path, key: &Key, header: &Header, next: &Plain, clock: &dyn Clock) -> Option<Stamp> {
    for i in 0..READ_BACK_TRIES {
        if i > 0 {
            clock.sleep(READ_BACK_PAUSE);
        }
        if let Ok(s) = read_back(dir, key, header, next) {
            return Some(s);
        }
    }
    None
}

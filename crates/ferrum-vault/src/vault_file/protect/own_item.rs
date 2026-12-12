//! A key-store vault's own store item (`vault-key-v2-<id>`, the id in the
//! header) and the move of a vault of before (no id, its key in the shared item `vault-key-v1`)
//! to one, at its first open from a store that has own items.
//!
//! # The move ([`VaultFile::move_to_own_item`])
//!
//! `vault.lock` is held throughout. K is the vault's key (the handle's, the shared item's value
//! that opened it). The rules of `protect`: the new form is written as the pending file, verified from disk,
//! committed with `replace_durable`, read back; only then is the shared item deleted, and only
//! while it still holds the value that opened this vault. What opens `vault.bin` if Ferrum stops
//! at each point (each row is a stop point of `tests/own_item.rs`):
//!
//! | Step | Done | Stops here: what opens `vault.bin` |
//! |---|---|---|
//! | 1 | reload; still a vault without an id; an id whose item is absent (or the id of an interrupted move, whose item is absent or holds K); the next generation under K with that id in the header and in the plaintext, and the shared value's fingerprint recorded (`shared_key_left`); written as `vault.bin.rekey` | the shared item (K); its next open keeps the pending file (its key opens it) and the move reuses its id |
//! | 2 | K stored in the own item (unless it holds K already); read back; compared | as 1 (`MoveOnStored`) |
//! | 3 | verify: the pending file read from disk, its header the one written, decrypted with the key read from the own item again, compared | as 1 (`MoveOnVerified`) |
//! | 4 | commit | the own item (K), and the shared item (K) until 6 (`MoveOnCommitted`) |
//! | 5 | read back, three tries; the handle takes the new header | as 4 |
//! | 6 | the shared item (and the item of before the rename) deleted and read back, only while it holds the recorded value and opens no other vault's file in the folder; the record cleared with one write | the own item; a stop before the record is cleared: every later open of the vault finishes 6 |
//!
//! A failure (not a crash) in 1 to 3, or of the commit, removes the pending file and deletes the
//! own item only while it holds K (the shared item still opens `vault.bin`); the vault stays open
//! as it was and the next open tries again. Before 4 the shared item opens the vault, from 4 the
//! own item: never neither. An item that holds another value is never written or deleted.

use super::*;
use crate::keystore::ItemId;
use crate::vault_file::{UNKNOWN_STAMP, hex};

/// The id of an interrupted move's pending file: a key-store pending file with an id, which
/// `key` (the vault's own key) opens.
fn interrupted_move(pending: &Path, key: &Key) -> Option<ItemId> {
    let (bytes, _) = read_file(pending).ok()?;
    let (h, hlen) = Header::parse(&bytes).ok()?;
    if h.kind != KeyKind::KeyStore {
        return None;
    }
    let id = h.item?;
    unseal(key, &bytes, hlen).ok().map(|_| id)
}

/// Is `pending` an interrupted move's file that `key` opens? The open keeps it for the move.
pub(crate) fn opens_as_move(pending: &Path, key: &Key) -> bool {
    interrupted_move(pending, key).is_some()
}

impl VaultFile {
    /// Move this vault of before to an item of its own (see the module docs). `value` is the
    /// shared item's value that opened it. Nothing happens unless `ks` has own items and the
    /// vault on disk still has no id. An error leaves a vault that the shared item opens; the
    /// next open tries again.
    pub(crate) fn move_to_own_item(&mut self, ks: &dyn KeyStore, value: &[u8]) -> Result<(), VaultFileError> {
        if !ks.has_vault_items() {
            return Ok(());
        }
        let held = WriteLock::take(&self.dir)?;
        // 1.
        self.reload_if_changed()?;
        if self.header.kind != KeyKind::KeyStore || self.header.item.is_some() {
            // moved, or turned to another form, by another process meanwhile
            return Ok(());
        }
        let mine = key_to_item(&self.key);
        let pending = self.dir.join(PENDING_REKEY_FILE);
        let mut next = self.plain.clone();
        next.generation += 1;
        if next.id.is_none() {
            next.id = Some(new_id()?);
        }
        // An interrupted move's id is reused while its item is empty or holds this key: no item
        // is left behind by a stop between the store and the commit.
        let reusable = |id: &ItemId| {
            ks.vault_item(id).is_some_and(|it| match it.load() {
                Ok(None) => true,
                Ok(Some(v)) => same(&v, mine.as_bytes()),
                Err(_) => false,
            })
        };
        // So is an id the plaintext records (a vault that had its own item before, then the
        // shared form in the folder of before the rename).
        next.key_item = interrupted_move(&pending, &self.key)
            .filter(|id| reusable(id))
            .or_else(|| next.key_item.as_deref().and_then(item_id_from_hex).filter(|id| reusable(id)))
            .map(|id| hex(&id));
        let (written, item) = new_key_item(ks, &mut next)?;
        let ItemRef::Own(item) = item else { return Ok(()) };
        next.shared_key_left = Some(fingerprint(value));
        let bytes = seal(&self.key, &written, &next)?;
        write_atomic(&self.dir, PENDING_REKEY_FILE, &bytes)?;
        stop_point!(MoveOnPending);
        let undo = || {
            remove_pending(&pending);
            match item.load() {
                Ok(Some(now)) if same(&now, mine.as_bytes()) => match item.delete() {
                    Ok(_) => log::info!("vault: the keyring item {} written by the refused move was deleted", item.name()),
                    Err(e) => log::warn!("vault: the keyring item {} written by the refused move could not be deleted ({e})", item.name()),
                },
                _ => {}
            }
        };
        // 2. K in the own item: written only while it is empty (a new id's item was read empty,
        // an interrupted move's holds K already), read back, compared.
        let before = match item.load() {
            Ok(v) => v,
            Err(e) => {
                remove_pending(&pending);
                return Err(VaultFileError::KeyStore(e));
            }
        };
        match before {
            Some(v) if same(&v, mine.as_bytes()) => {}
            Some(_) => {
                remove_pending(&pending);
                return Err(VaultFileError::Refused(format!("the keyring item {} holds another key; it is left as it is", item.name())));
            }
            None => {
                if let Err(e) = item.store(mine.as_bytes()) {
                    undo();
                    return Err(VaultFileError::KeyStore(e));
                }
            }
        }
        match item.load() {
            Ok(Some(back)) if same(&back, mine.as_bytes()) => {}
            Ok(_) => {
                undo();
                return Err(VaultFileError::Refused(format!("the key did not read back the same from the keyring item {}", item.name())));
            }
            Err(e) => {
                undo();
                return Err(VaultFileError::KeyStore(e));
            }
        }
        stop_point!(MoveOnStored);
        // 3. Verify with the key read from the own item again (never the key in hand).
        let (key, header) = match item.load() {
            Ok(Some(again)) => match key_from_item(&again).and_then(|k| verify_with(&pending, k, &written, &next)) {
                Ok(v) => v,
                Err(e) => {
                    undo();
                    return Err(e);
                }
            },
            Ok(None) => {
                undo();
                return Err(VaultFileError::Refused(format!("the keyring item {} was gone before the new vault file was verified", item.name())));
            }
            Err(e) => {
                undo();
                return Err(VaultFileError::KeyStore(e));
            }
        };
        stop_point!(MoveOnVerified);
        // 4. The commit; after an error, the pending file says whether it happened.
        if let Err(e) = commit(&pending, &self.dir.join(VAULT_FILE)) {
            if std::fs::symlink_metadata(&pending).is_ok() && self.header_on_disk_is(&Header::KEY_STORE) {
                undo();
                return Err(VaultFileError::Io(e));
            }
            log::warn!("vault: the commit answered an error ({e}) but the new file left its pending name; it is read back");
        }
        stop_point!(MoveOnCommitted);
        // 5. Read back; the key is the same, so the handle goes on either way.
        let mut stamp = None;
        for i in 0..READ_BACK_TRIES {
            if i > 0 {
                std::thread::sleep(READ_BACK_PAUSE);
            }
            if let Ok(s) = read_back(&self.dir, &key, &header, &next) {
                stamp = Some(s);
                break;
            }
        }
        self.header = header;
        self.plain = next;
        self.stamp = stamp.unwrap_or(UNKNOWN_STAMP);
        self.writes += 1;
        log::info!("vault: the vault's key moved from the shared keyring item {} to its own item {}", ks.name(), item.name());
        if stamp.is_none() {
            log::warn!("vault: the moved vault file could not be read back; the shared keyring item is kept until a later open");
            return Ok(());
        }
        // 6.
        self.drop_shared_copy_locked(ks, &held)
    }

    /// Is `vault.bin`'s header on disk `h`? (False when it cannot be read.)
    fn header_on_disk_is(&self, h: &Header) -> bool {
        matches!(header_at(&self.dir.join(VAULT_FILE)), Ok(Some(now)) if now == *h)
    }

    /// Step 6 of the move, for a vault that opens from its own item and records the shared
    /// value it moved from: delete the shared item and the item of before the rename where
    /// each still holds that value (and it opens no other vault's file in the folder), read
    /// each back, then clear the record with one write. An item with another value is another
    /// vault's and is left; a failure keeps the record for the next open. The lock is held.
    pub(crate) fn drop_shared_copy_locked(&mut self, ks: &dyn KeyStore, _held: &WriteLock) -> Result<(), VaultFileError> {
        let Some(fp) = self.plain.shared_key_left.clone() else { return Ok(()) };
        if self.header.kind != KeyKind::KeyStore || self.header.item.is_none() {
            return Ok(());
        }
        let mut done = true;
        let mut why = None;
        for it in std::iter::once(ks).chain(ks.legacy()) {
            match it.load() {
                Ok(None) => {}
                Ok(Some(v)) if !same(fingerprint(&v).as_bytes(), fp.as_bytes()) => {
                    log::info!("vault: the keyring item {} holds another vault's key; it is left as it is", it.name());
                }
                Ok(Some(v)) => {
                    if let Some(reason) = another_vault_here(&self.dir, &v, self.plain.id.as_deref()) {
                        log::warn!("vault: the keyring item {} is kept: {reason}", it.name());
                        done = false;
                        continue;
                    }
                    if !matches!(Self::delete_and_read_back(it, fp.clone(), &mut why), End::Absent) {
                        done = false;
                    }
                }
                Err(e) => {
                    log::warn!("vault: the keyring item {} could not be read to remove the vault's old copy of its key ({e}); a later open tries again", it.name());
                    done = false;
                }
            }
        }
        if !done {
            return Ok(());
        }
        let mut next = self.plain.clone();
        next.shared_key_left = None;
        self.write_next(next)
    }
}

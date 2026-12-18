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
//! | 2 | verify: read the pending file from disk; its header must be the one written (checked before any derivation); derive again from the passphrase and that header, decrypt, compare everything (id, generation, `created`, every entry, the sealed copy, the mark, unknown members) | the store (K), as 1 (`OnVerified`) | the pending file removed, `Err`; nothing changed |
//! | 3 | commit: [`ferrum_platform::fsx::replace_durable`] | the passphrase only; the mark makes its first Unlock do 5 and 6 (`OnCommitted`) | the pending file still there: it is removed, `Err`, nothing changed; gone: the commit is in place, and 4 confirms it or answers `Reopen` |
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
//! # Turning the passphrase off ([`VaultFile::stop_requiring_passphrase`])
//!
//! `vault.lock` is held from step 0 to step 7. P is the passphrase's key (the handle's), K2 a
//! new random key from the OS random source. What opens the vault if Ferrum stops at each
//! point (each row is a stop point of `tests/protection.rs` that tries both means; each failure
//! has a test that injects it):
//!
//! | Step | Done | Stops here: what opens `vault.bin` | Fails here (not a crash) |
//! |---|---|---|---|
//! | 0 | reload; the passphrase derived with the file's own salt and parameters must equal the key in hand and decrypt the file on disk; then the current item (and with both names the legacy one) must be absent or match the mark | the passphrase (nothing written) | `WrongKey` before any store read; a store that does not answer: `KeyStore`; a foreign item: `ForeignItem { legacy }`, nothing written, the item untouched |
//! | 1 | K2's fingerprint **added** to the mark, one write under P | the passphrase; its settle finds no item and clears the mark (`OffMarked`) | a full mark: `Refused`, nothing written |
//! | 2 | the kept file `vault.bin.passphrase-kept`: this vault under P, its mark without K2's fingerprint | the passphrase (`OffKept`) | `Err`; the mark stays (cleared by the next settle) |
//! | 3 | the next generation under K2 (kind 1) as `vault.bin.rekey`: the mark without K2's fingerprint, and without earlier ones when step 4 writes over every name that could hold their items | the passphrase; its open removes the pending file (`OffPending`) | the kept file removed, `Err` |
//! | 4 | store K2 (with both names through `BothItems`); read it back; compare | the passphrase; its open removes the pending file; K2's item opens nothing (the file's kind decides) and is removed by that Unlock's settle, the mark naming it (`OffStored`) | the undo below, `Err` |
//! | 5 | verify: read the pending file from disk, its header the one written; load the item again and decrypt with that value (never K2 in hand); compare everything | as 4 (`OffVerified`) | the undo below, `Err` |
//! | 6 | commit: [`ferrum_platform::fsx::replace_durable`] | the store only; the passphrase gives `WrongKind` (`OffCommitted`) | the pending file still there: the undo below, `Err`; gone: step 7 confirms it or answers `Reopen` |
//! | 7 | read `vault.bin` back and decrypt it with the key read from the store (three tries, 100 ms apart); the handle becomes kind 1; remove stale temporary files; the kept file stays | the store only | `Ok(Switched::Reopen)`: the handle refuses writes; the store opens the vault |
//!
//! The undo (a failure in 4, 5 or of the commit): the store item is deleted only while it
//! still holds K2 or what the store gave back right after this switch's write (a store that
//! changed the value; with both names `BothItems::abandon`, which puts each name back as it
//! was, only while it still holds K2). An item another program changed meanwhile is left and
//! named in the log. Reading the item and deleting it are two calls to the OS store, not one
//! atomic step: another program can change it in between (a stated residual). Then the
//! pending and the kept file are removed; the mark (K2's fingerprint) stays in `vault.bin`, so
//! the next settle removes an item the undo could not, and finds nothing otherwise. The handle
//! stays a usable passphrase handle. The passphrase opens the vault until the commit, the
//! store after it; never neither. A kind-1 pending file beside a kind-2 `vault.bin` is never
//! promoted by an open from the store (the file's kind decides: `WrongKind`); the
//! passphrase's open removes it (any other load).
//!
//! **The kept file.** The kept copy's mark never holds K2's fingerprint, so
//! a kept file restored as `vault.bin` (recovery of a lost store write) never asks for the
//! store key of "off" to be deleted, even if that key now opens another vault. It may hold an
//! earlier mark (a key of before "on" whose deletion failed). Recovery must also never
//! settle a restored or recovered file's mark against an item that opens a `vault.bin` it can
//! read (the live one, or one moved aside): before deleting a marked item, check it opens no
//! such file (`check_key_item`), and keep it otherwise. The kept file is removed by the next
//! "on" and at the first store open of a later run.
//!
//! # Every state a crash or a lost write leaves (crash, kill, power loss)
//!
//! Mirrored row by row by `every_state_and_what_each_entry_point_does` in
//! `tests/protection.rs`. "Store" is an open with the store's item, "passphrase" an open with
//! the passphrase; "load rule" is [`VaultFile::clear_pending_beside_passphrase`], which every
//! open of a kind-2 `vault.bin` also runs; "recovery" is [`VaultFile::recover_with_passphrase`].
//!
//! | State: `vault.bin` / pending / kept / store item | How it arises | Store | Passphrase | Load rule | Recovery |
//! |---|---|---|---|---|---|
//! | kind 2 / none / none / none | a passphrase vault | `WrongKind` | opens | nothing | `Refused` |
//! | kind 1 / none / none / K | a key-store vault | opens | `WrongKind` | nothing | `Refused` (the store opens it) |
//! | kind 1 / kind 2 / none / K | "on" stopped before its commit | opens; that open removes the pending file | `WrongKind` | nothing | `Refused`: never promoted while the store opens the vault |
//! | kind 1 / kind 2 / none / none | "on": the store delete reached the disk, the commit did not | `NoKey` | `WrongKind` | nothing | the pending file becomes `vault.bin`, the old one `vault.bin.damaged-<date>` |
//! | kind 2 / kind 1 / kept / K2 | "off" stopped before its commit, or its commit lost | `WrongKind` | opens; removes the pending file and the (stale) kept file | removes the pending file (K2 then opens nothing; the mark removes its item at the Unlock) | `Refused` |
//! | kind 1 / none / kept / K2 | "off" done | opens | `WrongKind` | nothing | `Refused` |
//! | kind 1 / none / kept / none | "off": the commit reached the disk, K2's item did not | `NoKey` | `WrongKind` | nothing | the kept file becomes `vault.bin` (the vault as at the switch: keys saved after it are lost), the old one moved aside |
//! | absent / kind 2 / none / any | a kill inside "on"'s replace | "no vault file" | "no vault file" | nothing | the pending file becomes `vault.bin`; no new vault is made meanwhile |
//! | absent / none / kept / any | the kept file left alone (vault.bin lost) | "no vault file" | "no vault file" | nothing | the kept file becomes `vault.bin`; no new vault is made meanwhile |
//! | kind 2 / kind 1 (planted) / none / X | a same-user program | `WrongKind` | opens; removes the planted file | removes it | `Refused` |
//! | kind 1 / kind 1 / none / K' | a key rotation stopped after the store write | opens; finishes the rotation | `WrongKind` | nothing | `Refused` (the store opens the pending file) |
//!
//! Start Over ([`VaultFile::start_new`]) moves `vault.bin`, the pending and the kept file aside
//! (`<name>.damaged-<date>`, one counter); it never deletes or reads them, and the caller asks
//! [`VaultFile::unfinished`] first so that recovery is offered before it. `create_sealed`
//! refuses while a passphrase pending file or a kept file is there.
//!
//! **When the kept file goes.** It is the only copy the passphrase opens after an "off" whose
//! store write was lost, so it stays until one of these: (1) a store open of the new file
//! succeeded in a **later run** (the service calls [`VaultFile::drop_kept`] then: by then the
//! store write is known to have survived a restart); (2) a later "on" (its step 5); (3) a
//! passphrase open of a kind-2 `vault.bin` of which it is an older copy (same header and key,
//! same id, generation no higher: what a crash of "off" before its commit leaves); (4) Start
//! Over moves it aside; (5) recovery makes it `vault.bin`. A kept file that is anything else
//! (another vault's, another key, newer) is never removed by an open.
//!
//! ## Notes for callers
//!
//! * Recovery:
//!   * It is the user's command only, never an agent's. Offer it when `vault.bin`
//!     is absent, damaged, or failed with `NoKey` or `WrongKey`, and [`VaultFile::unfinished`]
//!     shows a passphrase pending file or a kept file. Before running it, say which copy will
//!     be restored; afterwards [`Recovered`] says which (`from`, `generation`) and where the
//!     replaced `vault.bin` went (`moved_aside`): keys saved after the copy stay there.
//!   * Call [`VaultFile::drop_kept`] only after a store open of a key-store `vault.bin`
//!     in a later run than the "off" (it cannot check the kept file's identity).
//!   * An open can still fail with `Io` when `vault.lock` cannot be taken by a write;
//!     the open's own cleanups skip a lock they cannot take. Map an `Io` error to a readable
//!     text.
//!   * `create_sealed`'s "unfinished change" refusal can be caused by a planted kept
//!     file: the dialog offers Unlock (recovery) and Start Over, which moves it aside.
//!   * Settle before "off" when `has_leftover()`; pass [`KdfParams::DEFAULT`] and pin it with a
//!     test; after `Reopen` the probed header decides how to open; the service's `start_over`
//!     calls `start_new` whenever `unfinished()` reports something (today only when
//!     `vault.bin` exists).
//!
//! * The service, for "off": run `settle_leftover` before "off" when
//!   `has_leftover()` (it clears records of items that are gone, which "off" itself can do
//!   only when it reads every name); map `ForeignItem { legacy }` and a wrong passphrase
//!   (`WrongKey` from step 0) to the app's texts; on `Reopen` after "off", open again from the
//!   store (the file's header decides); pass `both_names` exactly when the folder in use is
//!   `connections/`.
//! * Turning it off: reuse this structure: the lock token held throughout, the
//!   verify of `verify_pending` with its header check, the pending-file test after a commit
//!   error, the read-back with `Reopen`. Its cleanup deletes the store item the command wrote
//!   only after reading that it still holds K2; that read and the delete are two calls to the
//!   OS store, not one atomic step: another program can change the item between them (a
//!   stated residual).
//! * The service: on [`Switched::Reopen`] drop the handle at once (no agent read
//!   is served from it), show the vault locked with a passphrase; the user's next Unlock settles.
//! * The service: pass [`KdfParams::DEFAULT`] and check the new passphrase
//!   (`check_secret_value`, the length rules) before calling. This library refuses only an
//!   empty passphrase; it accepts key derivation settings down to the minimum a header may
//!   carry (the tests use them), so a floor for a new passphrase vault is the service's.
//! * Deriving P before taking the lock (it does not depend on the file) would halve the
//!   time other windows wait; optional. The verify's derivation stays under the lock.
//! * Recovery: a kind-2 pending file beside a kind-1 `vault.bin` that the store
//!   opens is what a crash in steps 1 and 2 leaves: the store open removes it, and passphrase
//!   recovery never promotes it. Recovery from a kind-2 pending file applies only when no
//!   store item opens `vault.bin`, or `vault.bin` is absent.
//! * `store_key_item_for` is wired into `store::secure_the_key`.
//!
//! # The vault's own store item
//!
//! With a store that has own items (the OS store), each key-store vault's key is in its own item,
//! named by the id in its header and recorded in its plaintext (`key_item`) in every form. A
//! switch to the store writes that item (a vault that never had one gets a new id, recorded in
//! the mark's write of step 1, so a stop after the store write leaves an item the next settle
//! finds); a switch away from the store, and every settle, reads that item, then the shared item
//! `vault-key-v1` and the item of before the rename, and deletes only those holding a marked old
//! key of this vault. An item holding any other value is another vault's and is never written or
//! deleted. A store of one item (the tests' `MemoryKeyStore`, `BothItems` in the folder of before
//! the rename) works as before: that item, and the header without an id. The move of a vault of
//! before to its own item is in `own_item`.
//!
//! `vault.lock`: the functions that run under it take `&WriteLock` (proof the caller holds
//! it); [`VaultFile::settle_leftover`] takes it itself, so it must not be called while it is
//! held (debug builds panic, see `WriteLock`). For the conversions: the
//! "verify by opening" step reads the pending file with `read_file`, `Header::parse` and
//! `unseal` under the lock; it never calls `VaultFile::open` or `open_with`, which take it.

use std::io;
use std::path::Path;

use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use super::{
    Entry, Header, ItemRef, Key, KeyKind, KdfParams, item_id_from_hex, key_from_item, new_key_item, MAGIC, MAX_HEADER, PENDING_REKEY_FILE, Plain, SALT_LEN, Stamp, VAULT_FILE, VaultFile, VaultFileError, WriteLock, derive, key_to_item, new_id, random, read_file, seal, unseal,
    write_atomic,
};
use zeroize::Zeroizing;

use crate::engine::Clock;
use crate::keystore::{BothItems, KeyStore, KeyStoreError};
use crate::secret::SecretValue;

/// The passphrase form kept past the commit of "off".
pub const KEPT_PASSPHRASE_FILE: &str = "vault.bin.passphrase-kept";

/// Which copy [`VaultFile::recover_with_passphrase`] made `vault.bin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveredFrom {
    /// The pending file of "on" (`vault.bin.rekey`).
    Pending,
    /// The kept file of "off" (`vault.bin.passphrase-kept`): the vault as at that switch.
    Kept,
}

/// The caller's replay floor for [`VaultFile::recover_with_passphrase`]: given which file a copy
/// is, its id, generation and creation time, false for a copy that must not be taken.
pub type RecoveryFloor<'a> = dyn Fn(RecoveredFrom, Option<&str>, u64, Option<u64>) -> bool + 'a;

/// What [`VaultFile::recover_with_passphrase`] did, for the user's text: the copy taken, its
/// generation, and where the `vault.bin` it replaced went (keys saved after the copy stay there).
#[derive(Debug)]
pub struct Recovered {
    pub vault: VaultFile,
    pub from: RecoveredFrom,
    pub generation: u64,
    pub moved_aside: Option<PathBuf>,
}

/// `create_sealed`'s refusal beside an unfinished switch.
pub(crate) const UNFINISHED: &str = "An unfinished change of the vault's protection is in the vault folder. Unlock with your passphrase to finish it, or choose Start Over.";

/// Files of an unfinished switch beside `vault.bin` (headers only; no key, no store).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Unfinished {
    /// `vault.bin.rekey` is there and is a passphrase file.
    pub pending_passphrase: bool,
    /// `vault.bin.rekey` is there and is a key-store file.
    pub pending_key_store: bool,
    /// `vault.bin.passphrase-kept` is there.
    pub kept: bool,
}

/// The header of the vault-like file at `path` (no link followed; only the header's bytes
/// read). `Ok(None)`: no such file; `Damaged`: not a vault header.
fn header_at(path: &Path) -> Result<Option<Header>, VaultFileError> {
    let mut f = match ferrum_platform::private::open_private_read(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut b = Vec::with_capacity(64);
    (&mut f).take(MAX_HEADER as u64).read_to_end(&mut b)?;
    Header::parse(&b).map(|(h, _)| Some(h))
}

/// Move each of `names` (present in `dir`) aside as `<name>.damaged-<today>`, with one
/// counter for all (`-2`, `-3`, ...) chosen so that no target exists; never replacing,
/// never reading. Returns the new paths in the order of `names`. The lock is held.
pub(crate) fn move_aside(dir: &Path, names: &[&str], today: &str, _held: &WriteLock) -> Result<Vec<PathBuf>, VaultFileError> {
    for n in 1..1000 {
        let suffix = if n == 1 { format!(".damaged-{today}") } else { format!(".damaged-{today}-{n}") };
        let targets: Vec<PathBuf> = names.iter().map(|f| dir.join(format!("{f}{suffix}"))).collect();
        if targets.iter().any(|t| std::fs::symlink_metadata(t).is_ok()) {
            continue;
        }
        for (f, t) in names.iter().zip(&targets) {
            ferrum_platform::fsx::rename_noreplace(&dir.join(f), t)?;
            log::info!("vault: {f} moved aside as {}", t.display());
        }
        ferrum_platform::private::sync_dir(dir);
        return Ok(targets);
    }
    Err(VaultFileError::Refused("too many damaged vault files are kept; remove some".into()))
}

/// Does the store item `item` open `vault.bin` or a key-store pending file in `dir`?
/// Absent files do not; one that cannot be read is an error (no answer).
fn item_opens_here(dir: &Path, item: &[u8]) -> Result<bool, VaultFileError> {
    let Ok(key) = key_from_item(item) else { return Ok(false) };
    for f in [VAULT_FILE, PENDING_REKEY_FILE] {
        match read_file(&dir.join(f)) {
            Ok((b, _)) => {
                if let Ok((h, hlen)) = Header::parse(&b)
                    && h.kind == KeyKind::KeyStore
                    && unseal(&key, &b, hlen).is_ok()
                {
                    return Ok(true);
                }
            }
            Err(VaultFileError::Io(e)) if e.kind() == io::ErrorKind::NotFound => {}
            Err(VaultFileError::Damaged(_)) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(false)
}

/// The most `vault.bin*` files [`another_vault_here`] reads in one settle (each up to 64 MiB):
/// more than that keeps the item.
const OTHER_VAULT_FILES_CAP: usize = 64;

/// Why the store item `item` must be kept because it may be the only key of another
/// vault: it opens a key-store vault file in `dir` (one moved aside included) of another
/// vault than `id`. An older copy of this same vault does not count. Fails closed: a folder
/// that cannot be listed, or holding more than [`OTHER_VAULT_FILES_CAP`] such files, keeps it.
fn another_vault_here(dir: &Path, item: &[u8], id: Option<&str>) -> Option<&'static str> {
    let Ok(key) = key_from_item(item) else { return None };
    let Ok(rd) = std::fs::read_dir(dir) else { return Some("the vault folder could not be listed to check it opens no other vault's file") };
    let mut names = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with(VAULT_FILE) || !std::fs::symlink_metadata(dir.join(name)).is_ok_and(|m| m.file_type().is_file()) {
            continue;
        }
        if names.len() == OTHER_VAULT_FILES_CAP {
            return Some("the vault folder holds too many vault files to check it opens no other vault's file");
        }
        names.push(name.to_string());
    }
    for name in names {
        let Ok((b, _)) = read_file(&dir.join(&name)) else { continue };
        if let Ok((h, hlen)) = Header::parse(&b)
            && h.kind == KeyKind::KeyStore
            && let Ok(p) = unseal(&key, &b, hlen)
            && p.id.as_deref() != id
        {
            return Some("it opens another vault's file in the vault folder");
        }
    }
    None
}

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
/// `created`, every entry (value, previous value, date), the sealed copy, the mark, Lock When
/// Idle, the count of the keys' budgets and the members this build does not know?
///
/// Both structs are taken apart whole (no `..`): a member added later does not compile here
/// until it is compared.
fn same_plain(a: &Plain, b: &Plain) -> bool {
    let Plain { generation, id, created, store_leftover, auto_lock_minutes, sealed, key_item, shared_key_left, usage, budgets: _, other, secrets } = a;
    let Plain {
        generation: generation_b,
        id: id_b,
        created: created_b,
        store_leftover: store_leftover_b,
        auto_lock_minutes: auto_lock_minutes_b,
        sealed: sealed_b,
        key_item: key_item_b,
        shared_key_left: shared_key_left_b,
        usage: usage_b,
        // (in memory the budgets are in the copy, compared below: this member is None)
        budgets: _,
        other: other_b,
        secrets: secrets_b,
    } = b;
    let entries = secrets.len() == secrets_b.len()
        && secrets.iter().zip(secrets_b).all(|((ka, ea), (kb, eb))| {
            let Entry { v, prev, changed } = ea;
            let Entry { v: v_b, prev: prev_b, changed: changed_b } = eb;
            ka == kb && v.expose() == v_b.expose() && prev.as_ref().map(|p| p.expose()) == prev_b.as_ref().map(|p| p.expose()) && changed == changed_b
        });
    entries
        && generation == generation_b
        && id == id_b
        && created == created_b
        && sealed == sealed_b
        && store_leftover == store_leftover_b
        && auto_lock_minutes == auto_lock_minutes_b
        && key_item == key_item_b
        && shared_key_left == shared_key_left_b
        && usage == usage_b
        && other == other_b
}

/// Step 2: read `pending` from disk; refuse unless its header is `written` (the one this
/// switch wrote), before any derivation, so a planted header cannot make Argon2 run with
/// settings of its choosing under the lock; derive the key again from the passphrase and the
/// file's header (never the key in hand), decrypt, compare with `next`. Returns that key and
/// header.
fn verify_pending(pending: &Path, pass: &SecretValue, written: &Header, next: &Plain) -> Result<(Key, Header), VaultFileError> {
    let refused = || VaultFileError::Refused("the new vault file did not verify; nothing was changed".into());
    let (bytes, _) = read_file(pending).map_err(|_| refused())?;
    let (header, hlen) = Header::parse(&bytes).map_err(|_| refused())?;
    if header != *written {
        return Err(refused());
    }
    let Some((salt, p)) = header.kdf else { return Err(refused()) };
    let key = derive(pass, &salt, p)?;
    let plain = unseal(&key, &bytes, hlen).map_err(|_| refused())?;
    if !same_plain(&plain, next) {
        return Err(refused());
    }
    Ok((key, header))
}

/// "Off" step 5: read `pending` from disk; refuse unless its header is `written`; decrypt it
/// with `key` (read from the store, never the key in hand); compare with `next`.
fn verify_with(pending: &Path, key: Key, written: &Header, next: &Plain) -> Result<(Key, Header), VaultFileError> {
    let refused = || VaultFileError::Refused("the new vault file did not verify; nothing was changed".into());
    let (bytes, _) = read_file(pending).map_err(|_| refused())?;
    let (header, hlen) = Header::parse(&bytes).map_err(|_| refused())?;
    if header != *written {
        return Err(refused());
    }
    let plain = unseal(&key, &bytes, hlen).map_err(|_| refused())?;
    if !same_plain(&plain, next) {
        return Err(refused());
    }
    Ok((key, header))
}

/// After a failure of "off" in step 4, 5 or the commit: the store item this switch wrote is
/// deleted only while it still holds K2 (`item`) or what the store gave back right after
/// this switch's write (`back`, a store that changed the value) when that is not a valid
/// vault key (a garbled write; a valid key is another vault's and is left). An item another process
/// changed meanwhile is left and named in the log. Reading and deleting are two calls to the
/// store, not one atomic step (a stated residual). With both names, `BothItems::abandon`
/// puts each name back as it was, again only while it still holds K2. Then the pending and
/// the kept file are removed; the mark stays in `vault.bin` for the next Unlock.
fn undo_off(dir: &Path, ks: &dyn KeyStore, both: Option<&BothItems>, item: &[u8], back: Option<&[u8]>) {
    match both {
        Some(b) => b.abandon(),
        None => match ks.load() {
            Ok(Some(now)) if same(&now, item) || back.is_some_and(|b| same(&now, b) && key_from_item(b).is_err()) => match ks.delete() {
                Ok(_) => log::info!("vault: the keyring item {} written by the refused switch was deleted", ks.name()),
                Err(e) => log::warn!("vault: the keyring item {} written by the refused switch could not be deleted ({e}); the next Unlock deletes it", ks.name()),
            },
            Ok(Some(_)) => log::warn!("vault: the keyring item {} was changed by another program; it is left as it is", ks.name()),
            Ok(None) => {}
            Err(e) => log::warn!("vault: the keyring item {} could not be read to undo the refused switch ({e}); the next Unlock deletes it", ks.name()),
        },
    }
    remove_pending(&dir.join(PENDING_REKEY_FILE));
    remove_kept(dir);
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
        if test_hooks::take_commit_recreates_pending() {
            ferrum_platform::fsx::replace_durable(pending, target)?;
            std::fs::write(pending, b"not a vault file")?;
            return Err(std::io::Error::other("the commit answered a failure; a file took the pending name (test)"));
        }
    }
    ferrum_platform::fsx::replace_durable(pending, target)
}

/// Store `item` as the key of the vault in
/// `dir` only while `dir/vault.bin` is a key-store vault and the current item is absent, both
/// checked under `vault.lock`. A
/// passphrase vault, no vault, or a header that does not read: nothing is stored, `Ok(false)`.
/// For the copy of a legacy item before a folder move (`store::secure_the_key`), which today
/// probes without the lock.
pub(crate) fn store_key_item_for(dir: &Path, ks: &dyn KeyStore, item: &[u8]) -> Result<bool, VaultFileError> {
    let _held = WriteLock::take(dir)?;
    #[cfg(feature = "test-hooks")]
    test_hooks::run_after_lock();
    if !matches!(VaultFile::probe(dir), Ok(Some(KeyKind::KeyStore))) {
        log::info!("vault: {} is not a key-store vault; no keyring item is written for it", dir.join(VAULT_FILE).display());
        return Ok(false);
    }
    // The current name was read empty before the lock (by the caller): read it again under it,
    // and never write over an item that is there now (or that cannot be read).
    match ks.load() {
        Ok(None) => {}
        Ok(Some(_)) => {
            log::info!("vault: the keyring item {} is there already; it is left as it is", ks.name());
            return Ok(false);
        }
        Err(e) => return Err(VaultFileError::KeyStore(e)),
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
        return Err(VaultFileError::Refused("the vault already records two old keyring entries to remove; remove the old key first".into()));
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
    /// Files of an unfinished switch beside `vault.bin` (headers only; no key, no store). A
    /// pending file whose header does not read counts as neither kind.
    pub fn unfinished(dir: &Path) -> Result<Unfinished, VaultFileError> {
        let (pending_passphrase, pending_key_store) = match header_at(&dir.join(PENDING_REKEY_FILE)) {
            Ok(Some(h)) => (h.kind == KeyKind::Passphrase, h.kind == KeyKind::KeyStore),
            Ok(None) | Err(VaultFileError::Damaged(_)) => (false, false),
            Err(e) => return Err(e),
        };
        let kept = std::fs::symlink_metadata(dir.join(KEPT_PASSPHRASE_FILE)).is_ok();
        Ok(Unfinished { pending_passphrase, pending_key_store, kept })
    }

    /// The load rule: under `vault.lock`, read `vault.bin`'s header again; if it is kind 2 (or kind 3), remove a
    /// key-store pending file.
    /// No key, no store. True when one was removed.
    ///
    /// Only a key-store (kind 1) pending file is removed: what a crashed "off" or a planted
    /// file leaves, which must not stay readable through the store while the vault shows as
    /// locked. A passphrase pending file is never removed here (it may be the only copy that
    /// opens; Start Over moves it aside). The header is read only under the lock, so an "off"
    /// that another process finishes meanwhile is seen.
    pub fn clear_pending_beside_passphrase(dir: &Path) -> Result<bool, VaultFileError> {
        let _held = WriteLock::take(dir)?;
        #[cfg(feature = "test-hooks")]
        test_hooks::run_after_lock();
        if !matches!(header_at(&dir.join(VAULT_FILE)), Ok(Some(h)) if matches!(h.kind, KeyKind::Passphrase | KeyKind::UserKey)) {
            return Ok(false);
        }
        let pending = dir.join(PENDING_REKEY_FILE);
        if !matches!(header_at(&pending), Ok(Some(h)) if h.kind == KeyKind::KeyStore) {
            return Ok(false);
        }
        std::fs::remove_file(&pending)?;
        log::info!("vault: removed a key-store pending file beside a passphrase vault");
        Ok(true)
    }

    /// Recovery. Only when `vault.bin` is absent, does not parse, or is kind 1, and no
    /// store item (`ks`, and its legacy name) opens it or a key-store pending file (such a
    /// vault is the store's, and a passphrase pending file beside it is what a crash before
    /// "on"'s commit leaves; never promoted): open the kind-2 pending file, else the kept
    /// file, with `pass` (both open: the higher generation); move a `vault.bin` that is there
    /// aside as `vault.bin.damaged-<today>`; `replace_durable` the opened file to `vault.bin`;
    /// read it back. `WrongKey` when neither opens: nothing moved. A kind-2 `vault.bin`, or
    /// one the store opens: `Refused`.
    ///
    /// `floor` (the caller's replay floor): asked for each copy the
    /// passphrase opens, with which file it is, its id, generation and creation time; a copy it
    /// answers false for is never taken (an older copy of the vault, or an older vault, put
    /// back). When copies opened but every one was below the floor: `Replaced`, nothing moved.
    ///
    /// A file is taken only for what it is: a passphrase header (never a key-store file,
    /// whatever its name), key derivation settings no heavier than a new vault's (checked
    /// before deriving), and a decryption with the key derived from `pass`. Nothing is
    /// settled here: the recovered file's mark is settled by the user's next Unlock, which
    /// never deletes an item that opens another vault's file in the folder. Blocks
    /// (Argon2): the vault service thread only.
    pub fn recover_with_passphrase(dir: &Path, pass: &SecretValue, ks: &dyn KeyStore, today: &str, floor: &RecoveryFloor) -> Result<Recovered, VaultFileError> {
        let held = WriteLock::take(dir)?;
        let vault = dir.join(VAULT_FILE);
        match header_at(&vault) {
            Ok(Some(h)) if h.kind == KeyKind::Passphrase => return Err(VaultFileError::Refused("vault.bin is a passphrase vault: unlock it".into())),
            // A Windows Hello vault opens with Windows Hello or its recovery key: never replaced
            // by a passphrase copy here.
            Ok(Some(h)) if h.kind == KeyKind::UserKey => return Err(VaultFileError::Refused("vault.bin is a Windows Hello vault: unlock it with Windows Hello or its recovery key".into())),
            Ok(_) | Err(VaultFileError::Damaged(_)) => {}
            Err(e) => return Err(e),
        }
        // The own items `vault.bin` and a key-store pending file name, then the shared ones.
        let own: Vec<_> = [VAULT_FILE, PENDING_REKEY_FILE].iter().filter_map(|f| header_at(&dir.join(f)).ok().flatten().and_then(|h| h.item)).filter_map(|id| ks.vault_item(&id)).collect();
        let items = own.iter().map(|o| Some(o.load())).chain([Some(ks.load()), ks.legacy().map(|l| l.load())]);
        for item in items.flatten() {
            match item {
                Ok(Some(it)) => {
                    if !matches!(item_opens_here(dir, &it), Ok(false)) {
                        return Err(VaultFileError::Refused("the system keyring opens the vault: open it from there".into()));
                    }
                }
                Ok(None) | Err(KeyStoreError::Unavailable(_)) => {}
                Err(e) => {
                    // The store may be what opens a kind-1 vault.bin or pending file here: a
                    // store that does not answer is no proof that nothing does.
                    let kind_1 = |f: &str| matches!(header_at(&dir.join(f)), Ok(Some(h)) if h.kind == KeyKind::KeyStore);
                    if kind_1(VAULT_FILE) || kind_1(PENDING_REKEY_FILE) {
                        log::warn!("vault: the keyring did not answer ({e}); recovery is refused while it may open the vault");
                        return Err(VaultFileError::KeyStore(e));
                    }
                    log::info!("vault: the keyring did not answer ({e}); no key-store file is here for it to open");
                }
            }
        }
        let mut best: Option<(&str, Key, Header, Plain)> = None;
        let mut below = false;
        for name in [PENDING_REKEY_FILE, KEPT_PASSPHRASE_FILE] {
            let Ok((bytes, _)) = read_file(&dir.join(name)) else { continue };
            let Ok((header, hlen)) = Header::parse(&bytes) else { continue };
            let Some((salt, p)) = header.kdf else { continue };
            let d = KdfParams::DEFAULT;
            if p.m_kib > d.m_kib || p.t > d.t || p.p > d.p {
                log::warn!("vault: {name} asks for heavier key derivation than a new vault; it is not tried");
                continue;
            }
            let key = derive(pass, &salt, p)?;
            let Ok(plain) = unseal(&key, &bytes, hlen) else { continue };
            let from = if name == KEPT_PASSPHRASE_FILE { RecoveredFrom::Kept } else { RecoveredFrom::Pending };
            if !floor(from, plain.id.as_deref(), plain.generation, plain.created) {
                log::warn!("vault: {name} opens with the passphrase but is older than the vault this run had; it is not taken");
                below = true;
                continue;
            }
            if best.as_ref().is_none_or(|b| plain.generation > b.3.generation) {
                best = Some((name, key, header, plain));
            }
        }
        let Some((name, key, header, plain)) = best else { return Err(if below { VaultFileError::Replaced } else { VaultFileError::WrongKey }) };
        let moved_aside = if std::fs::symlink_metadata(&vault).is_ok() { move_aside(dir, &[VAULT_FILE], today, &held)?.pop() } else { None };
        ferrum_platform::fsx::replace_durable(&dir.join(name), &vault)?;
        let stamp = read_back(dir, &key, &header, &plain).map_err(|_| VaultFileError::Refused("the vault was recovered but could not be read back: unlock it again".into()))?;
        log::info!("vault: recovered {name} as vault.bin");
        if matches!(header_at(&dir.join(PENDING_REKEY_FILE)), Ok(Some(h)) if h.kind == KeyKind::KeyStore) {
            remove_pending(&dir.join(PENDING_REKEY_FILE));
        }
        let generation = plain.generation;
        let v = VaultFile { dir: dir.to_path_buf(), key, header, plain, stamp, writes: 0, stale: false, legacy: None };
        v.remove_stale_kept(&held);
        let from = if name == KEPT_PASSPHRASE_FILE { RecoveredFrom::Kept } else { RecoveredFrom::Pending };
        Ok(Recovered { vault: v, from, generation, moved_aside })
    }

    /// Remove the kept file (the first store open of a later run). True when it was there.
    pub fn drop_kept(dir: &Path) -> Result<bool, VaultFileError> {
        let _held = WriteLock::take(dir)?;
        match std::fs::remove_file(dir.join(KEPT_PASSPHRASE_FILE)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// After a passphrase open: remove a kept file that is an older copy of this vault (the
    /// same header, so the same key; the same id; a generation no higher). Any other kept
    /// file stays (logged). The lock is held.
    pub(crate) fn remove_stale_kept(&self, _held: &WriteLock) {
        let path = self.dir.join(KEPT_PASSPHRASE_FILE);
        let stale = match read_file(&path) {
            Ok((b, _)) => match Header::parse(&b) {
                Ok((h, hlen)) if h == self.header => unseal(&self.key, &b, hlen).is_ok_and(|p| p.id == self.plain.id && p.generation <= self.plain.generation),
                _ => false,
            },
            Err(_) => false,
        };
        if stale {
            remove_kept(&self.dir);
        } else {
            log::info!("vault: {KEPT_PASSPHRASE_FILE} is not an older copy of this vault; it is kept");
        }
    }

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
        if new.is_empty() {
            return Err(VaultFileError::Refused("the passphrase is empty".into()));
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
        // The own item stays recorded: step 5 and every later settle read it.
        if let Some(id) = self.header.item {
            next.key_item = Some(super::hex(&id));
        }
        // An interrupted move's item may hold this key too.
        self.record_interrupted_move(&mut next);
        add_mark(&mut next.store_leftover, fingerprint(key_to_item(&self.key).as_bytes()))?;
        let salt: [u8; SALT_LEN] = random()?;
        let key = derive(new, &salt, kdf)?;
        let header = Header::passphrase(salt, kdf);
        let written = header;
        #[cfg(feature = "test-hooks")]
        let header = if test_hooks::take_resalt() {
            Header::passphrase(random()?, kdf)
        } else if test_hooks::take_heavier() {
            Header::passphrase(salt, KdfParams { m_kib: kdf.m_kib * 2, ..kdf })
        } else {
            header
        };
        let bytes = seal(&key, &header, &next)?;
        #[cfg(feature = "test-hooks")]
        let bytes = match test_hooks::take_alter_pending() {
            Some(a) => seal(&key, &header, &test_hooks::altered(&next, a))?,
            None => bytes,
        };
        drop(key);
        write_atomic(&self.dir, PENDING_REKEY_FILE, &bytes)?;
        let pending = self.dir.join(PENDING_REKEY_FILE);
        stop_point!(OnPending);
        #[cfg(feature = "test-hooks")]
        test_hooks::run_after_pending(&pending);
        // 2. Verify by opening, with what the user typed and the file's own header.
        let (key, header) = match verify_pending(&pending, new, &written, &next) {
            Ok(v) => v,
            Err(e) => {
                remove_pending(&pending);
                return Err(e);
            }
        };
        stop_point!(OnVerified);
        // 3. The commit. After an error, the pending file says whether it happened: still
        // there, nothing changed; gone, the commit is in place and step 4 confirms it (or
        // answers `Reopen`, never "nothing changed").
        if let Err(e) = commit(&pending, &self.dir.join(VAULT_FILE)) {
            if std::fs::symlink_metadata(&pending).is_ok() {
                remove_pending(&pending);
                return Err(VaultFileError::Io(e));
            }
            log::warn!("vault: the commit answered an error ({e}) but the new file left its pending name; it is read back");
        }
        #[cfg(feature = "test-hooks")]
        if let Some(a) = test_hooks::take_alter_committed() {
            write_atomic(&self.dir, VAULT_FILE, &seal(&key, &header, &test_hooks::altered(&next, a))?)?;
        }
        stop_point!(OnCommitted);
        // 4. Read back, three tries; nothing is deleted unless it worked.
        let mut read = None;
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

    /// "Turning it off", steps 0 to 7. `self` must be a passphrase vault (else `WrongKind`). `current` must
    /// derive (with this file's salt and parameters) to the key in hand, else `WrongKey` before anything is read
    /// from the store or written. `both_names`: the folder in use is the one of before the rename.
    ///
    /// See the module docs for the steps and what opens the vault after each. Blocks (Argon2,
    /// file IO, store calls, up to 200 ms of read-back pauses on `clock`): the vault service
    /// thread only.
    pub fn stop_requiring_passphrase(&mut self, current: &SecretValue, ks: &dyn KeyStore, both_names: bool, clock: &dyn Clock) -> Result<Switched, VaultFileError> {
        if self.header.kind != KeyKind::Passphrase {
            return Err(VaultFileError::WrongKind);
        }
        let held = WriteLock::take(&self.dir)?;
        #[cfg(feature = "test-hooks")]
        test_hooks::run_after_lock();
        self.reload_if_changed()?;
        if self.header.kind != KeyKind::Passphrase {
            return Err(VaultFileError::WrongKind);
        }
        // 0. The passphrase against the file on disk, before any store read; then the items.
        self.check_passphrase(current)?;
        // The item K2 goes to: the vault's own (the one it records, else a new empty one), or
        // with both names (or a store of one item) the shared one, as before.
        let mut recorded = self.plain.clone();
        let (written, target) = if both_names { (Header::KEY_STORE, ItemRef::Shared(ks)) } else { new_key_item(ks, &mut recorded)? };
        let target_ks = target.get();
        let cur = target_ks.load().map_err(VaultFileError::KeyStore)?;
        if cur.as_ref().is_some_and(|v| !marked(&self.plain.store_leftover, &fingerprint(v))) {
            log::warn!("vault: the keyring item {} holds a key that is not this vault's; the passphrase stays", target_ks.name());
            return Err(VaultFileError::ForeignItem { legacy: false });
        }
        let mut held_now: Vec<String> = cur.as_ref().map(|v| fingerprint(v)).into_iter().collect();
        drop(cur);
        let legacy = if both_names { ks.legacy() } else { None };
        if let Some(l) = legacy {
            let old = l.load().map_err(VaultFileError::KeyStore)?;
            if old.as_ref().is_some_and(|v| !marked(&self.plain.store_leftover, &fingerprint(v))) {
                log::warn!("vault: the keyring item {} holds a key that is not this vault's; the passphrase stays", l.name());
                return Err(VaultFileError::ForeignItem { legacy: true });
            }
            held_now.extend(old.as_ref().map(|v| fingerprint(v)));
        }
        // 1. K2's fingerprint added to the mark (an earlier one stays), still under P, with the
        // own item recorded. When step 0 read every name that could hold a marked item (both
        // names, or one item and no legacy name), a fingerprint that no item read holds records
        // an item that is gone (settle's rule): it is dropped in this same write.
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
            VaultFileError::Refused("the vault still records two old keyring entries to remove; Unlock the vault again (or choose Try Again) to clear the record, then try again".into())
        })?;
        self.write_next(marked_plain)?;
        stop_point!(OffMarked);
        // 2. The kept copy: this passphrase vault, its mark without K2's fingerprint (a
        // restored kept file never asks for the new store key to be deleted).
        let mut kept = self.plain.clone();
        kept.store_leftover.retain(|m| !same(m.as_bytes(), fp2.as_bytes()));
        write_atomic(&self.dir, KEPT_PASSPHRASE_FILE, &seal(&self.key, &self.header, &kept)?)?;
        stop_point!(OffKept);
        // 3. The next generation under K2 as the pending file: the mark without K2's
        // fingerprint, and without the earlier ones when step 4 writes over every name
        // that could hold their items.
        let mut next = self.plain.clone();
        next.generation += 1;
        next.store_leftover.retain(|m| !same(m.as_bytes(), fp2.as_bytes()));
        if every_name_read {
            next.store_leftover.clear();
        }
        let bytes = seal(&k2, &written, &next)?;
        #[cfg(feature = "test-hooks")]
        let bytes = match test_hooks::take_alter_pending() {
            Some(a) => seal(&k2, &written, &test_hooks::altered(&next, a))?,
            None => bytes,
        };
        drop(k2);
        let pending = self.dir.join(PENDING_REKEY_FILE);
        if let Err(e) = write_atomic(&self.dir, PENDING_REKEY_FILE, &bytes) {
            remove_kept(&self.dir);
            return Err(e.into());
        }
        stop_point!(OffPending);
        #[cfg(feature = "test-hooks")]
        test_hooks::run_after_pending(&pending);
        // 4. Store K2 (both names in the folder of before the rename), read it back, compare.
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
                    // Another vault key, not a garbled copy of this switch's write: left alone.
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
        // 5. Verify by opening: the pending file from disk, its header the one written,
        // decrypted with the key read from the store again (never K2 in hand).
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
        // 6. The commit; after an error, the pending file says whether it happened.
        if let Err(e) = commit(&pending, &self.dir.join(VAULT_FILE)) {
            // Undo only while `vault.bin` is still this passphrase vault: if it is already the
            // new key-store file, deleting K2 would leave neither means (the read-back decides).
            let still_passphrase = matches!(VaultFile::probe(&self.dir), Ok(Some(KeyKind::Passphrase)));
            if std::fs::symlink_metadata(&pending).is_ok() && still_passphrase {
                undo(None);
                return Err(VaultFileError::Io(e));
            }
            log::warn!("vault: the commit answered an error ({e}) but the new file left its pending name; it is read back");
        }
        #[cfg(feature = "test-hooks")]
        if let Some(a) = test_hooks::take_alter_committed() {
            write_atomic(&self.dir, VAULT_FILE, &seal(&key, &header, &test_hooks::altered(&next, a))?)?;
        }
        stop_point!(OffCommitted);
        // 7. Read back, three tries; then the handle is a key-store vault's.
        let mut read = None;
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
            log::warn!("vault: the vault's key is now in the keyring, but the new file could not be read back; it must be opened again");
            self.stale = true;
            return Ok(Switched::Reopen);
        };
        self.key = key;
        self.header = header;
        self.plain = next;
        self.stamp = stamp;
        self.writes += 1;
        remove_stale_temporaries(&self.dir, &held);
        #[cfg(feature = "test-hooks")]
        test_hooks::run_after_deleted(&self.dir);
        Ok(Switched::Done(Leftover::None))
    }

    /// Does `current` open this passphrase vault as it is on disk: derived with the file's own
    /// salt and parameters, it equals the key in hand (no early exit) and decrypts the file?
    /// Reads no store item. `WrongKey` otherwise.
    fn check_passphrase(&self, current: &SecretValue) -> Result<(), VaultFileError> {
        let (bytes, _) = read_file(&self.dir.join(VAULT_FILE))?;
        let (header, hlen) = Header::parse(&bytes)?;
        let Some((salt, p)) = header.kdf else { return Err(VaultFileError::WrongKind) };
        if header != self.header {
            return Err(VaultFileError::WrongKey);
        }
        let key = derive(current, &salt, p)?;
        if !same(&key[..], &self.key[..]) || unseal(&key, &bytes, hlen).is_err() {
            return Err(VaultFileError::WrongKey);
        }
        Ok(())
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
        // The vault's own item (the header's, else the one recorded), then the shared ones.
        let own_id = self.header.item.or_else(|| self.plain.key_item.as_deref().and_then(item_id_from_hex));
        let own_item = own_id.and_then(|id| ks.vault_item(&id));
        let items: Vec<&dyn KeyStore> = own_item.as_deref().into_iter().chain(std::iter::once(ks)).chain(ks.legacy()).collect();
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
                    let is_own = own.as_ref().is_some_and(|o| same(o.as_bytes(), fp.as_bytes()));
                    if !marked(&marks, &fp) && is_own {
                        // This key-store vault's own key, not recorded as old: neither deleted
                        // nor foreign.
                        End::Present(fp)
                    } else if !marked(&marks, &fp) {
                        foreign = true;
                        log::info!("vault: the keyring item {} holds a key this vault does not record; it is left as it is", item.name());
                        End::Present(fp)
                    } else if let Some(reason) = another_vault_here(&self.dir, &value, self.plain.id.as_deref()) {
                        log::warn!("vault: the keyring item {} is recorded as an old key and is kept: {reason}", item.name());
                        why.get_or_insert_with(|| format!("the keyring item {} is kept: {reason}", item.name()));
                        End::Present(fp)
                    } else if is_own {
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
pub(crate) fn remove_stale_temporaries(dir: &Path, held: &WriteLock) -> usize {
    remove_stale_temporaries_older(dir, None, held)
}

/// The `~RF<hex>.TMP` regular files in `dir` that begin with the vault file's magic, by name,
/// sorted: what a replace that moved the vault file away and then stopped left behind.
pub(crate) fn replaced_copies(dir: &Path, _held: &WriteLock) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .filter(|n| n.starts_with("~RF") && is_stale_name(n))
        .filter(|n| std::fs::symlink_metadata(dir.join(n)).is_ok_and(|m| m.file_type().is_file()) && starts_with_magic(&dir.join(n)))
        .collect();
    names.sort();
    names
}

/// Does `dir` hold a name of one of Ferrum's temporary files (`replaced`: only `~RF<hex>.TMP`)?
/// Names only: nothing is opened.
pub(crate) fn has_temporary_name(dir: &Path, replaced: bool) -> bool {
    std::fs::read_dir(dir).is_ok_and(|rd| rd.flatten().any(|e| e.file_name().to_str().is_some_and(|n| is_stale_name(n) && (!replaced || n.starts_with("~RF")))))
}

/// The refusal of a missing vault file beside copies that may be it.
pub(crate) fn missing_with_copies(names: &[String]) -> String {
    format!("The vault file is missing, and the vault folder holds what an interrupted write left of it: {}. Nothing was changed. Rename the one to keep to {} and remove the others.", names.join(", "), super::VAULT_FILE)
}

/// [`remove_stale_temporaries`], only files last written more than `older` ago (None: all).
pub(crate) fn remove_stale_temporaries_older(dir: &Path, older: Option<std::time::Duration>, _held: &WriteLock) -> usize {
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
            // (a time that cannot be read, or one in the future, is not old)
            Ok(m) if m.file_type().is_file() && older.is_none_or(|d| m.modified().ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > d)) => {}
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
        /// The move of a vault of before to its own item (`own_item`).
        MoveOnPending,
        MoveOnStored,
        MoveOnVerified,
        MoveOnCommitted,
    }

    type PathHook = Box<dyn FnOnce(&Path)>;

    thread_local! {
        static STOP: Cell<Option<Stop>> = const { Cell::new(None) };
        static AFTER_PENDING: RefCell<Option<PathHook>> = const { RefCell::new(None) };
        static AFTER_DELETED: RefCell<Option<PathHook>> = const { RefCell::new(None) };
        static AFTER_LOCK: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
        static FAIL_COMMIT: Cell<bool> = const { Cell::new(false) };
        static COMMIT_REPORTS_FAILURE: Cell<bool> = const { Cell::new(false) };
        static COMMIT_RECREATES_PENDING: Cell<bool> = const { Cell::new(false) };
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

    /// The next commit renames, then a file takes the pending name and the commit answers an
    /// error (one shot).
    pub fn commit_recreates_pending(on: bool) {
        COMMIT_RECREATES_PENDING.with(|c| c.set(on));
    }

    pub(super) fn take_commit_recreates_pending() -> bool {
        COMMIT_RECREATES_PENDING.with(|c| c.replace(false))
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

    /// One part of a plaintext that the verify and the read-back compare.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Alter {
        Value,
        RenamedEntry,
        Previous,
        Changed,
        MissingEntry,
        Sealed,
        Mark,
        Other,
        Generation,
        Id,
        Created,
    }

    thread_local! {
        static ALTER_PENDING: Cell<Option<Alter>> = const { Cell::new(None) };
        static ALTER_COMMITTED: Cell<Option<Alter>> = const { Cell::new(None) };
        static HEAVIER: Cell<bool> = const { Cell::new(false) };
        static DERIVATIONS: Cell<u32> = const { Cell::new(0) };
    }

    /// The next pending file is sealed with the right key and header but `a` changed (one shot).
    pub fn alter_pending(a: Option<Alter>) {
        ALTER_PENDING.with(|c| c.set(a));
    }

    /// Right after the next commit, `vault.bin` is written again with the right key and header
    /// but `a` changed (one shot).
    pub fn alter_committed(a: Option<Alter>) {
        ALTER_COMMITTED.with(|c| c.set(a));
    }

    /// The next pending file's header asks for twice the memory (one shot).
    pub fn heavier_pending(on: bool) {
        HEAVIER.with(|c| c.set(on));
    }

    /// Key derivations (Argon2) run on this thread so far.
    pub fn derivations() -> u32 {
        DERIVATIONS.with(|c| c.get())
    }

    pub(in super::super) fn count_derivation() {
        DERIVATIONS.with(|c| c.set(c.get() + 1));
    }

    pub(super) fn take_heavier() -> bool {
        HEAVIER.with(|c| c.replace(false))
    }

    pub(super) fn take_alter_pending() -> Option<Alter> {
        ALTER_PENDING.with(|c| c.take())
    }

    pub(super) fn take_alter_committed() -> Option<Alter> {
        ALTER_COMMITTED.with(|c| c.take())
    }

    /// `p` with `a` changed.
    pub(super) fn altered(p: &super::Plain, a: Alter) -> super::Plain {
        let mut x = p.clone();
        match a {
            Alter::Value => {
                if let Some(e) = x.secrets.values_mut().next() {
                    e.v = crate::secret::SecretValue::from_str_copy("altered-0123456789");
                }
            }
            Alter::RenamedEntry => {
                if let Some((k, e)) = x.secrets.pop_first() {
                    x.secrets.insert(format!("{k}-renamed"), e);
                }
            }
            Alter::Previous => {
                if let Some(e) = x.secrets.values_mut().next() {
                    e.prev = Some(crate::secret::SecretValue::from_str_copy("altered-previous-0123456789"));
                }
            }
            Alter::Changed => {
                if let Some(e) = x.secrets.values_mut().next() {
                    e.changed = "1999-01-01".into();
                }
            }
            Alter::MissingEntry => {
                x.secrets.pop_first();
            }
            Alter::Sealed => x.sealed = Some(crate::seal::Sealed::default()),
            Alter::Mark => {
                if x.store_leftover.is_empty() {
                    x.store_leftover.push("0".repeat(64));
                } else {
                    x.store_leftover.clear();
                }
            }
            Alter::Other => {
                x.other.insert("future_member".into(), serde_json::json!(2));
            }
            Alter::Generation => x.generation += 1,
            Alter::Id => x.id = Some("0".repeat(32)),
            Alter::Created => x.created = x.created.map(|c| c + 1),
        }
        x
    }

    /// [`super::remove_stale_temporaries`] under `vault.lock`.
    pub fn remove_stale_temporaries(dir: &Path) -> usize {
        let held = WriteLock::take(dir).expect("lock");
        super::remove_stale_temporaries(dir, &held)
    }
}

mod hello;
pub use hello::{Leave, Presence};
mod own_item;
pub(crate) use own_item::opens_as_move;

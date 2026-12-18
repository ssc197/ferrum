//! The vault file: one encrypted file, `vault.bin`, with every secret
//! value.
//!
//! ```text
//! vault.bin = "FRVT" | version u8 = 1 | key_kind u8 | kdf params (key_kind 2 only: salt[16],
//!             m_kib u32, t u32, p u32; little endian) | user key fields (key_kind 3 only, below)
//!             | item_id[16] (key_kind 4 only) | nonce[24] | XChaCha20-Poly1305 ciphertext + tag
//!
//! key_kind 3 fields: cred_id[16] | hardware u8 | challenge[32] | hello_salt[16] | hello_nonce[24]
//!             | hello_wrap[48] | rec_salt[16] | rec_nonce[24] | rec_wrap[48]
//! ```
//!
//! * Everything before the nonce is the associated data; a new random nonce on every write.
//! * `key_kind` 4: the 32-byte key is the vault's own OS store item ([`crate::keystore`],
//!   account `vault-key-v2-<item_id hex>`), kept as base64; `item_id` is random, made with the
//!   item. `key_kind` 1 (the vaults of before): the key is the shared item `vault-key-v1`; the
//!   first open from a store with own items moves it to one ([`protect`]'s `own_item`). Both
//!   are [`KeyKind::KeyStore`]. `key_kind` 2: the key is `Argon2id(passphrase, salt, m, t, p)`; the parameters
//!   are bounded before any derivation, so a tampered header cannot make Ferrum allocate
//!   gigabytes.
//! * `key_kind` 3 (Windows Hello): the 32-byte key F is random and stored nowhere. The
//!   header carries it twice, each XChaCha20-Poly1305-wrapped: under HKDF-SHA256 of the user
//!   key's signature of `challenge` with the credential `cred_id` ([`crate::user_key`]), and
//!   under HKDF-SHA256 of the recovery key ([`crate::recovery`]). The header is the associated
//!   data of the content, so a changed field fails to decrypt. `hardware` is where the user key
//!   lives as Windows reported it when it was made (0 unknown, 1 TPM, 2 software).
//! * Plaintext: JSON `{"generation": n, "sealed": {...}?, "secrets": {"<id>": {"v": "<value>", "prev":
//!   "<value>"?, "changed": "<date>"}}}`. `sealed` is the copy of the security model
//!   ([`crate::seal`]); a vault written before the sealed copy existed has none (and opens unchanged). It lives only in wiped-on-drop buffers: the
//!   decrypted bytes, the parsed values ([`SecretValue`]), the serialised bytes before
//!   encryption (a buffer that wipes its old allocation whenever it grows). Residual, stated:
//!   `serde_json` copies a string that contains a JSON escape through its own scratch
//!   buffer, which is freed without wiping; values are printable text and are escaped
//!   only for `"` and `\`.
//! * Writes ([`VaultFile::apply`]): take `vault.lock` (an advisory lock: several Ferrum
//!   processes), reload when the file changed (size, modification time or file identity
//!   differ from what this handle loaded), apply, write a new file, rename it over the old
//!   one, release. A bulk import is one call, so one write.
//! * A vault that does not decrypt (wrong key, damaged file) is never overwritten: a handle
//!   exists only after a successful open, and a write first reloads a changed file and stops
//!   if that fails. [`VaultFile::start_new`] moves a damaged file aside.
//! * Key rotation ([`VaultFile::rekey`]): a new key (or passphrase, or a switch between the two
//!   forms) and one rewrite. With the OS store the order is: write the new file under
//!   [`PENDING_REKEY_FILE`], put the new key in the store, rename the new file over the
//!   vault. A crash between the last two steps is finished by the next [`VaultFile::open`]: the
//!   store's key no longer opens `vault.bin` but opens the pending file, which then replaces
//!   it.
//! * The plaintext may also hold `store_leftover` (the leftover mark: fingerprints of old store
//!   items this vault is responsible for deleting, [`Leftover`]),
//!   `auto_lock_minutes` (Lock When Idle, [`VaultFile::auto_lock_minutes`]) and members this
//!   build does not know (written back unchanged and never interpreted: a later build's, so
//!   they survive this build's writes); every write, rekey and conversion keeps all of them.
//!   None is written when empty, so an older build reads the file as before; one that writes
//!   it drops them. Residual, stated: an unknown member's value passes through
//!   `serde_json::Value`, which is not wiped, so a later build puts no secret material in a
//!   new top-level member; and a number outside the exact range of i64, u64 or f64 is not
//!   kept byte for byte (a later build keeps such values in strings). Stale temporary files of a write are removed
//!   only by name (`.vault.bin*.tmp-<pid>-<hex>`, `~RF<hex>.TMP`) and content (the vault
//!   file's magic), regular files only.
//! * The plaintext also records `key_item`, the hex id of the vault's own item, kept in every
//!   form (a switch back to the store reuses it; a settle finds an old key left there), and,
//!   after a move from the shared item until that item is deleted, `shared_key_left` (the
//!   fingerprint of the shared value it moved from).
//! * The key's item of before the rename to Vault ([`crate::keystore::MigratingKeyStore`]):
//!   [`VaultFile::open`] tries it when the current item is missing or does not open the
//!   vault, and moves it to the current item once it opened the vault.
//!
//! All of it blocks (file IO, Argon2 with 64 MiB, a key-store call): the vault service
//! thread only, never the UI thread.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use base64::Engine as _;
use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::keystore::{ItemId, KeyStore, KeyStoreError};
use crate::recovery::RecoveryKey;
use crate::user_key::{Challenge, CredId, Hardware, UserKey, UserKeyError};
use crate::seal::Sealed;
use crate::usage::Usage;
use crate::secret::{Bound, SecretId, SecretSource, SecretValue, check_secret_value};

mod protect;

pub use protect::{KEPT_PASSPHRASE_FILE, Leave, Leftover, Presence, Recovered, RecoveredFrom, RecoveryFloor, Switched, Unfinished};
pub(crate) use protect::store_key_item_for;
#[cfg(feature = "test-hooks")]
pub use protect::test_hooks;

pub const VAULT_FILE: &str = "vault.bin";
pub const LOCK_FILE: &str = "vault.lock";
/// The new file of an OS-store key rotation until it replaces `vault.bin`.
pub const PENDING_REKEY_FILE: &str = "vault.bin.rekey";

const MAGIC: &[u8; 4] = b"FRVT";
/// What a vault of a newer format says ([`VaultFileError::Newer`]): this build cannot open it,
/// and nothing here changes it.
pub const NEWER: &str = "This vault was made by a newer version of Ferrum. Update Ferrum to open it. Your keys are safe in the file.";
const VERSION: u8 = 1;
const KIND_KEYSTORE: u8 = 1;
const KIND_PASSPHRASE: u8 = 2;
const KIND_USER_KEY: u8 = 3;
const KIND_KEYSTORE_ITEM: u8 = 4;
/// The highest key kind this build knows; a higher one is a newer format.
const KIND_MAX: u8 = KIND_KEYSTORE_ITEM;
const ITEM_LEN: usize = 16;
/// A wrapped 32-byte key: the key and its tag.
const WRAP_LEN: usize = 32 + 16;
/// key_kind 3's fields after the kind byte.
const USER_FIELDS_LEN: usize = 16 + 1 + 32 + SALT_LEN + NONCE_LEN + WRAP_LEN + SALT_LEN + NONCE_LEN + WRAP_LEN;
/// The longest header of any kind (key_kind 3's); a probe reads this much.
const MAX_HEADER: usize = 6 + USER_FIELDS_LEN;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
/// 10 000 secrets of 4 KiB are 40 MiB at the very worst.
const MAX_FILE: u64 = 64 * 1024 * 1024;

/// How the vault key is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    /// The key is in the OS credential store: the vault's own item, or (a vault of before)
    /// the shared one.
    KeyStore,
    /// The key is derived from a passphrase typed once per run.
    Passphrase,
    /// The key is wrapped under the user's key (Windows Hello) and a recovery key.
    UserKey,
}

/// Argon2id cost (salt not included: a new one is drawn for every passphrase).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KdfParams {
    pub m_kib: u32,
    pub t: u32,
    pub p: u32,
}

impl KdfParams {
    /// M = 64 MiB, t = 3, p = 1.
    pub const DEFAULT: KdfParams = KdfParams { m_kib: 64 * 1024, t: 3, p: 1 };

    /// Accepted range when reading a header (and when creating): m 8*p KiB to 1 GiB, t 1 to
    /// 16, p 1 to 16.
    fn check(&self) -> Result<(), VaultFileError> {
        let ok = (1..=16).contains(&self.p) && (1..=16).contains(&self.t) && self.m_kib >= 8 * self.p && self.m_kib <= 1024 * 1024;
        if ok { Ok(()) } else { Err(VaultFileError::Damaged(format!("key derivation parameters out of range ({self:?})"))) }
    }
}

/// How to get the key of an existing vault.
pub enum Unlock<'a> {
    KeyStore(&'a dyn KeyStore),
    Passphrase(&'a SecretValue),
    /// A Windows Hello vault: asks the user (a signature of the vault's credential).
    UserKey(&'a dyn UserKey),
    /// A Windows Hello vault, opened with its recovery key.
    Recovery(&'a RecoveryKey),
}

/// The key of a new vault, or the new key of [`VaultFile::rekey`].
pub enum NewKey<'a> {
    /// A new random key, stored in this store.
    KeyStore(&'a dyn KeyStore),
    /// A key derived from this passphrase with a new salt.
    Passphrase(&'a SecretValue, KdfParams),
}

/// One change of [`VaultFile::apply`].
#[derive(Debug)]
pub enum Change {
    /// Set the value. With `keep_previous` the current value (if any) becomes the previous
    /// one (Replace Keys); without, the previous one is dropped.
    Set { id: SecretId, value: SecretValue, keep_previous: bool, changed: String },
    Remove(SecretId),
    /// Swap the current and the previous value (Restore Previous Keys). Refused when there
    /// is no previous value.
    RestorePrevious(SecretId),
    ForgetPrevious(SecretId),
}

#[derive(Debug)]
pub enum VaultFileError {
    /// The OS store has no vault key (deleted, or another user profile).
    NoKey,
    /// The vault's key kind is not the one the unlock offered (a passphrase for a
    /// key-store vault or the other way round).
    WrongKind,
    /// The key does not open the vault: a wrong passphrase, a replaced store item, or a
    /// damaged file (the cipher cannot tell these apart).
    WrongKey,
    /// Turning the passphrase off: the key store holds an item that is not this vault's
    /// (it matches no fingerprint of the mark), under the current name or, `legacy`, under
    /// the name of before the rename. Nothing was written; the item is left as it is.
    ForeignItem { legacy: bool },
    /// The file is not a vault of this version, is cut short, or has impossible values.
    Damaged(String),
    /// A vault header of a format this build does not know (a newer header version or key
    /// kind): made by a newer Ferrum. Never read further, never written, never moved aside;
    /// it says [`NEWER`]. The string is the detail, for the log only.
    Newer(String),
    /// The file on disk has a lower generation than the one this handle holds: an older
    /// copy was put back. Nothing is read from it.
    Replaced,
    KeyStore(KeyStoreError),
    /// Windows Hello did not sign (cancelled, not available, the credential is gone, failed).
    UserKey(UserKeyError),
    Io(io::Error),
    /// A change or an operation that is not allowed (a bad value, no previous value, a
    /// vault that exists already).
    Refused(String),
}

impl fmt::Display for VaultFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VaultFileError::NoKey => f.write_str("the vault key is not in the system keyring"),
            VaultFileError::WrongKind => f.write_str("the vault is protected another way"),
            VaultFileError::WrongKey => f.write_str("the key does not open the vault (a wrong passphrase or key, or a damaged file)"),
            VaultFileError::ForeignItem { .. } => f.write_str("the system keyring holds an entry that is not this vault's"),
            VaultFileError::Damaged(s) => write!(f, "the vault file is damaged: {s}"),
            VaultFileError::Newer(_) => f.write_str(NEWER),
            VaultFileError::Replaced => f.write_str("vault.bin was replaced by an older copy"),
            VaultFileError::KeyStore(e) => write!(f, "{e}"),
            VaultFileError::UserKey(e) => write!(f, "{e}"),
            VaultFileError::Io(e) => write!(f, "{e}"),
            VaultFileError::Refused(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for VaultFileError {}

impl From<io::Error> for VaultFileError {
    fn from(e: io::Error) -> Self {
        VaultFileError::Io(e)
    }
}

// ---------------------------------------------------------------------------------------
// Plaintext

mod sv_serde {
    use super::SecretValue;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &SecretValue, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(v.expose())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<SecretValue, D::Error> {
        String::deserialize(d).map(SecretValue::new)
    }

    pub mod opt {
        use super::SecretValue;
        use serde::{Deserialize, Deserializer, Serializer};

        pub fn serialize<S: Serializer>(v: &Option<SecretValue>, s: S) -> Result<S::Ok, S::Error> {
            match v {
                Some(v) => s.serialize_str(v.expose()),
                None => s.serialize_none(),
            }
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<SecretValue>, D::Error> {
            Option::<String>::deserialize(d).map(|o| o.map(SecretValue::new))
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    #[serde(with = "sv_serde")]
    v: SecretValue,
    #[serde(default, with = "sv_serde::opt", skip_serializing_if = "Option::is_none")]
    prev: Option<SecretValue>,
    #[serde(default)]
    changed: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Plain {
    generation: u64,
    /// This vault's random id (hex of 16 bytes from the OS RNG): made with the vault, kept by
    /// every write and rekey; a vault written before it has none until its first write.
    /// A window tells an older copy of its vault (same id) from a new vault (another id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    /// When this vault was made (nanoseconds since the Unix epoch, the system clock): set
    /// once by the create, kept by every write and rekey, never added later. Of two vaults
    /// with other ids, the one made later is the newer; a vault without it is the oldest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created: Option<u64>,
    /// The mark: hex SHA-256 fingerprints of the store items this vault
    /// is responsible for deleting, at most [`protect::MAX_MARKS`]. Absent when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    store_leftover: Vec<String>,
    /// Lock When Idle: the minutes without a use of the user's after which the
    /// service locks a passphrase vault; None: never (the default). Kept by every write, rekey,
    /// conversion and recovery; read nowhere else (no settings key, no plain file). Absent when
    /// None.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auto_lock_minutes: Option<u32>,
    /// The copy of the security model; None: written before the sealed copy existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sealed: Option<Sealed>,
    /// The hex id of this vault's own store item, once it has one: the header's id while the
    /// key is in it, kept in every other form (a switch back to the store reuses the item; a
    /// settle finds an old key left there). Absent when None.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key_item: Option<String>,
    /// After a move from the shared item `vault-key-v1`: the hex SHA-256 fingerprint of the
    /// value that opened the vault there, until that item (and the one of before the rename) is
    /// deleted or holds another value. Absent when None.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shared_key_left: Option<String>,
    /// Agents' calls of the keys with a daily budget, per hour, and what the user allowed past
    /// a budget on a card (`crate::usage`): what a budget is judged on. Kept by every write,
    /// rekey, conversion and recovery; changed only by [`VaultFile::edit_usage`]. Absent when empty.
    #[serde(default, skip_serializing_if = "usage_is_empty")]
    usage: Usage,
    /// The keys' daily budgets as the file holds them: key → calls in 24 hours, for the
    /// templates of the sealed copy; present (empty too) once the copy holds budgets. In
    /// memory they are part of the copy (`Sealed::budgets_to_take`, each template's
    /// `limits.per_day`) and this member is None: [`Plain::for_file`] moves them here for a
    /// write and [`Plain::from_file`] back after a read. So the templates inside the copy are
    /// written exactly as a build that does not know budgets writes and compares them, and
    /// such a build, for which this is an unknown member, writes it back unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    budgets: Option<BTreeMap<String, u32>>,
    /// Members this build does not know (a later build's), written back unchanged by every
    /// write, rekey and conversion and never interpreted. Absent when empty.
    #[serde(flatten)]
    other: BTreeMap<String, serde_json::Value>,
    secrets: BTreeMap<String, Entry>,
}

fn usage_is_empty(u: &Usage) -> bool {
    u.keys.is_empty()
}

impl Plain {
    /// This plaintext as it is written when its copy holds budgets: they are moved out of the
    /// copy's templates into `budgets`. None: nothing to move (written as it is).
    fn for_file(&self) -> Option<Plain> {
        let s = self.sealed.as_ref()?;
        if s.budgets_to_take && s.templates.values().all(|t| t.limits.per_day.is_none()) {
            return None;
        }
        let mut p = self.clone();
        let mut budgets = BTreeMap::new();
        for (name, t) in p.sealed.as_mut()?.templates.iter_mut() {
            if let Some(n) = t.limits.per_day.take() {
                budgets.insert(name.clone(), n);
            }
        }
        p.budgets = Some(budgets);
        Some(p)
    }

    /// After a read: the file's `budgets` go back into the copy's templates (an entry of a
    /// key the copy does not hold is dropped). A copy without the member has them to take.
    fn from_file(mut self) -> Plain {
        if self.sealed.is_none() {
            return self;
        }
        let budgets = self.budgets.take();
        if let Some(s) = self.sealed.as_mut() {
            s.budgets_to_take = budgets.is_none();
            for (name, n) in budgets.unwrap_or_default() {
                if let Some(t) = s.templates.get_mut(&name) {
                    t.limits.per_day = Some(n);
                }
            }
        }
        self
    }
}

/// `Plain`'s own member names: never a key of `Plain::other` (a name twice in the file makes
/// it open by no means).
const KNOWN_MEMBERS: [&str; 11] = ["generation", "id", "created", "store_leftover", "auto_lock_minutes", "sealed", "key_item", "shared_key_left", "usage", "budgets", "secrets"];

/// A byte buffer that is wiped on drop and wipes its old allocation whenever it grows.
struct ZBuf(Vec<u8>);

impl ZBuf {
    fn with_capacity(n: usize) -> Self {
        ZBuf(Vec::with_capacity(n))
    }

    fn reserve(&mut self, extra: usize) {
        if self.0.capacity() - self.0.len() < extra {
            let mut n = Vec::with_capacity((self.0.len() + extra).max(self.0.capacity() * 2));
            n.extend_from_slice(&self.0);
            self.0.zeroize();
            self.0 = n;
        }
    }
}

impl Write for ZBuf {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.reserve(b.len());
        self.0.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for ZBuf {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

// ---------------------------------------------------------------------------------------
// The file format

type Key = Zeroizing<[u8; 32]>;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Header {
    kind: KeyKind,
    kdf: Option<([u8; SALT_LEN], KdfParams)>,
    /// key_kind 3 only.
    user: Option<UserFields>,
    /// key_kind 4 only: the id of the vault's own store item.
    item: Option<ItemId>,
}

/// key_kind 3's header fields (see the module docs).
#[derive(Clone, Copy, PartialEq, Eq)]
struct UserFields {
    cred: CredId,
    hardware: u8,
    challenge: Challenge,
    hello_salt: [u8; SALT_LEN],
    hello_nonce: [u8; NONCE_LEN],
    hello_wrap: [u8; WRAP_LEN],
    rec_salt: [u8; SALT_LEN],
    rec_nonce: [u8; NONCE_LEN],
    rec_wrap: [u8; WRAP_LEN],
}

impl Header {
    /// key_kind 1: the shared item (a vault of before, or a store of one item).
    const KEY_STORE: Header = Header { kind: KeyKind::KeyStore, kdf: None, user: None, item: None };

    /// key_kind 4: the vault's own item `id`.
    fn key_store_item(id: ItemId) -> Header {
        Header { kind: KeyKind::KeyStore, kdf: None, user: None, item: Some(id) }
    }

    fn passphrase(salt: [u8; SALT_LEN], p: KdfParams) -> Header {
        Header { kind: KeyKind::Passphrase, kdf: Some((salt, p)), user: None, item: None }
    }

    fn user_key(u: UserFields) -> Header {
        Header { kind: KeyKind::UserKey, kdf: None, user: Some(u), item: None }
    }
}

impl Header {
    fn encode(&self) -> Vec<u8> {
        let mut h = Vec::with_capacity(34);
        h.extend_from_slice(MAGIC);
        h.push(VERSION);
        if let Some(u) = &self.user {
            h.push(KIND_USER_KEY);
            h.extend_from_slice(&u.cred);
            h.push(u.hardware);
            h.extend_from_slice(&u.challenge);
            h.extend_from_slice(&u.hello_salt);
            h.extend_from_slice(&u.hello_nonce);
            h.extend_from_slice(&u.hello_wrap);
            h.extend_from_slice(&u.rec_salt);
            h.extend_from_slice(&u.rec_nonce);
            h.extend_from_slice(&u.rec_wrap);
            return h;
        }
        match self.kdf {
            None => match &self.item {
                None => h.push(KIND_KEYSTORE),
                Some(id) => {
                    h.push(KIND_KEYSTORE_ITEM);
                    h.extend_from_slice(id);
                }
            },
            Some((salt, p)) => {
                h.push(KIND_PASSPHRASE);
                h.extend_from_slice(&salt);
                h.extend_from_slice(&p.m_kib.to_le_bytes());
                h.extend_from_slice(&p.t.to_le_bytes());
                h.extend_from_slice(&p.p.to_le_bytes());
            }
        }
        h
    }

    /// Parse the header; returns it and its length.
    fn parse(b: &[u8]) -> Result<(Header, usize), VaultFileError> {
        if b.len() < 6 || &b[..4] != MAGIC {
            return Err(VaultFileError::Damaged("not a Ferrum vault file".into()));
        }
        // a version or a key kind above the known ones: a newer Ferrum's file, not a damaged one
        if b[4] > VERSION {
            return Err(VaultFileError::Newer(format!("vault file version {}", b[4])));
        }
        if b[4] != VERSION {
            return Err(VaultFileError::Damaged(format!("vault file version {} is not supported", b[4])));
        }
        match b[5] {
            KIND_KEYSTORE => Ok((Header::KEY_STORE, 6)),
            KIND_KEYSTORE_ITEM => {
                if b.len() < 6 + ITEM_LEN {
                    return Err(VaultFileError::Damaged("the header is cut short".into()));
                }
                let mut id: ItemId = [0; ITEM_LEN];
                id.copy_from_slice(&b[6..6 + ITEM_LEN]);
                Ok((Header::key_store_item(id), 6 + ITEM_LEN))
            }
            KIND_USER_KEY => {
                if b.len() < MAX_HEADER {
                    return Err(VaultFileError::Damaged("the header is cut short".into()));
                }
                let mut o = 6;
                let mut take = |n: usize| {
                    let s = &b[o..o + n];
                    o += n;
                    s
                };
                let mut u = UserFields {
                    cred: [0; 16],
                    hardware: 0,
                    challenge: [0; 32],
                    hello_salt: [0; SALT_LEN],
                    hello_nonce: [0; NONCE_LEN],
                    hello_wrap: [0; WRAP_LEN],
                    rec_salt: [0; SALT_LEN],
                    rec_nonce: [0; NONCE_LEN],
                    rec_wrap: [0; WRAP_LEN],
                };
                u.cred.copy_from_slice(take(16));
                u.hardware = take(1)[0];
                u.challenge.copy_from_slice(take(32));
                u.hello_salt.copy_from_slice(take(SALT_LEN));
                u.hello_nonce.copy_from_slice(take(NONCE_LEN));
                u.hello_wrap.copy_from_slice(take(WRAP_LEN));
                u.rec_salt.copy_from_slice(take(SALT_LEN));
                u.rec_nonce.copy_from_slice(take(NONCE_LEN));
                u.rec_wrap.copy_from_slice(take(WRAP_LEN));
                if Hardware::from_byte(u.hardware).is_none() {
                    return Err(VaultFileError::Damaged(format!("unknown hardware value {}", u.hardware)));
                }
                Ok((Header::user_key(u), o))
            }
            KIND_PASSPHRASE => {
                if b.len() < 6 + SALT_LEN + 12 {
                    return Err(VaultFileError::Damaged("the header is cut short".into()));
                }
                let mut salt = [0u8; SALT_LEN];
                salt.copy_from_slice(&b[6..6 + SALT_LEN]);
                let u = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
                let o = 6 + SALT_LEN;
                let p = KdfParams { m_kib: u(o), t: u(o + 4), p: u(o + 8) };
                p.check()?;
                Ok((Header::passphrase(salt, p), o + 12))
            }
            k if k > KIND_MAX => Err(VaultFileError::Newer(format!("key kind {k}"))),
            k => Err(VaultFileError::Damaged(format!("unknown key kind {k}"))),
        }
    }
}

fn random<const N: usize>() -> Result<[u8; N], VaultFileError> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).map_err(|e| VaultFileError::Io(io::Error::other(format!("no random numbers: {e}"))))?;
    Ok(b)
}

fn derive(pass: &SecretValue, salt: &[u8; SALT_LEN], p: KdfParams) -> Result<Key, VaultFileError> {
    p.check()?;
    #[cfg(feature = "test-hooks")]
    protect::test_hooks::count_derivation();
    let params = argon2::Params::new(p.m_kib, p.t, p.p, Some(32)).map_err(|e| VaultFileError::Damaged(format!("key derivation parameters: {e}")))?;
    let a = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut key: Key = Zeroizing::new([0u8; 32]);
    a.hash_password_into(pass.expose().as_bytes(), salt, &mut key[..])
        .map_err(|e| VaultFileError::Refused(format!("key derivation failed: {e}")))?;
    Ok(key)
}

fn key_to_item(key: &Key) -> Zeroizing<String> {
    Zeroizing::new(base64::engine::general_purpose::STANDARD.encode(&key[..]))
}

fn key_from_item(item: &[u8]) -> Result<Key, VaultFileError> {
    let mut out = Zeroizing::new([0u8; 33]);
    let n = base64::engine::general_purpose::STANDARD
        .decode_slice(item, &mut out[..])
        .map_err(|_| VaultFileError::KeyStore(KeyStoreError::Failed("the keyring item is not a vault key".into())))?;
    if n != 32 {
        return Err(VaultFileError::KeyStore(KeyStoreError::Failed("the keyring item is not a vault key".into())));
    }
    let mut key: Key = Zeroizing::new([0u8; 32]);
    key.copy_from_slice(&out[..32]);
    Ok(key)
}

/// The store item a key-store vault's key is in: the vault's own item, or the store's one
/// item (a vault of before, or a store without own items).
enum ItemRef<'a> {
    Shared(&'a dyn KeyStore),
    Own(Arc<dyn KeyStore>),
}

impl ItemRef<'_> {
    fn get(&self) -> &dyn KeyStore {
        match self {
            ItemRef::Shared(k) => *k,
            ItemRef::Own(k) => &**k,
        }
    }

    fn is_own(&self) -> bool {
        matches!(self, ItemRef::Own(_))
    }
}

/// The item of a key-store vault whose header carries `id` (None: the shared item).
fn item_of<'a>(ks: &'a dyn KeyStore, id: Option<&ItemId>) -> ItemRef<'a> {
    match id.and_then(|i| ks.vault_item(i)) {
        Some(it) => ItemRef::Own(it),
        None => ItemRef::Shared(ks),
    }
}

/// Lowercase hex.
fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// An item id from [`hex`]; None when it is not 32 hex digits.
fn item_id_from_hex(s: &str) -> Option<ItemId> {
    if s.len() != 2 * ITEM_LEN || !s.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut id: ItemId = [0; ITEM_LEN];
    for (i, b) in id.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(id)
}

/// New ids drawn before giving up: an id whose item is there already is never used.
const NEW_ITEM_TRIES: usize = 4;

/// Where a new store key of the vault whose plaintext is `plain` goes, with the header it is
/// written under. A store with own items: the vault's own item, the id `plain` records (an
/// item that may hold an old key of this vault: the caller checks it against the mark), else
/// a new id whose item is absent, then recorded in `plain`. A store of one item: that item and
/// the header without an id, as before. Never an item that holds a value under a new id.
fn new_key_item<'a>(ks: &'a dyn KeyStore, plain: &mut Plain) -> Result<(Header, ItemRef<'a>), VaultFileError> {
    if !ks.has_vault_items() {
        return Ok((Header::KEY_STORE, ItemRef::Shared(ks)));
    }
    if let Some(id) = plain.key_item.as_deref().and_then(item_id_from_hex)
        && let Some(it) = ks.vault_item(&id)
    {
        return Ok((Header::key_store_item(id), ItemRef::Own(it)));
    }
    for _ in 0..NEW_ITEM_TRIES {
        let id: ItemId = random()?;
        let Some(it) = ks.vault_item(&id) else { return Ok((Header::KEY_STORE, ItemRef::Shared(ks))) };
        match it.load().map_err(VaultFileError::KeyStore)? {
            None => {
                plain.key_item = Some(hex(&id));
                return Ok((Header::key_store_item(id), ItemRef::Own(it)));
            }
            Some(_) => log::warn!("vault: the keyring item {} is there already; it is left as it is and another name is drawn", it.name()),
        }
    }
    Err(VaultFileError::Refused("the system keyring holds an entry under every name drawn for the vault's key; nothing was written".into()))
}

/// HKDF-SHA256 of `ikm` with `salt` and `info`: a 32-byte key.
fn hkdf32(ikm: &[u8], salt: &[u8; SALT_LEN], info: &[u8]) -> Result<Key, VaultFileError> {
    struct Len32;
    impl ring::hkdf::KeyType for Len32 {
        fn len(&self) -> usize {
            32
        }
    }
    let prk = ring::hkdf::Salt::new(ring::hkdf::HKDF_SHA256, salt).extract(ikm);
    let mut out: Key = Zeroizing::new([0u8; 32]);
    prk.expand(&[info], Len32).and_then(|okm| okm.fill(&mut out[..])).map_err(|_| VaultFileError::Refused("key derivation failed".into()))?;
    Ok(out)
}

const HELLO_INFO: &[u8] = b"ferrum-vault hello v1";
const RECOVERY_INFO: &[u8] = b"ferrum-vault recovery v1";

/// The associated data of a wrap: what it is for and the credential.
fn wrap_aad(what: &[u8], cred: &CredId) -> Vec<u8> {
    let mut a = Vec::with_capacity(32 + what.len());
    a.extend_from_slice(b"ferrum-vault wrap: ");
    a.extend_from_slice(what);
    a.extend_from_slice(cred);
    a
}

/// Wrap `f` under `kek`: a new nonce and the 48 wrapped bytes.
fn wrap_key(kek: &Key, f: &Key, aad: &[u8]) -> Result<([u8; NONCE_LEN], [u8; WRAP_LEN]), VaultFileError> {
    let nonce: [u8; NONCE_LEN] = random()?;
    let mut buf = Zeroizing::new(Vec::with_capacity(WRAP_LEN));
    buf.extend_from_slice(&f[..]);
    XChaCha20Poly1305::new(chacha20poly1305::Key::from_slice(&kek[..]))
        .encrypt_in_place(XNonce::from_slice(&nonce), aad, &mut *buf)
        .map_err(|_| VaultFileError::Refused("encryption failed".into()))?;
    let mut out = [0u8; WRAP_LEN];
    out.copy_from_slice(&buf);
    Ok((nonce, out))
}

/// Unwrap a key wrapped by [`wrap_key`]; `WrongKey` when `kek` is not the one.
fn unwrap_key(kek: &Key, nonce: &[u8; NONCE_LEN], wrapped: &[u8; WRAP_LEN], aad: &[u8]) -> Result<Key, VaultFileError> {
    let mut buf = Zeroizing::new(wrapped.to_vec());
    XChaCha20Poly1305::new(chacha20poly1305::Key::from_slice(&kek[..]))
        .decrypt_in_place(XNonce::from_slice(nonce), aad, &mut *buf)
        .map_err(|_| VaultFileError::WrongKey)?;
    let mut f: Key = Zeroizing::new([0u8; 32]);
    f.copy_from_slice(&buf[..32]);
    Ok(f)
}

/// The Windows Hello wrap key: from the user key's signature of the header's challenge.
fn hello_kek(signature: &[u8], u: &UserFields) -> Result<Key, VaultFileError> {
    hkdf32(signature, &u.hello_salt, HELLO_INFO)
}

/// The recovery wrap key.
fn recovery_kek(rk: &RecoveryKey, u: &UserFields) -> Result<Key, VaultFileError> {
    hkdf32(rk.bytes(), &u.rec_salt, RECOVERY_INFO)
}

/// F of a key_kind 3 header from the user key (asks the user).
fn key_from_user_key(u: &UserFields, uk: &dyn UserKey) -> Result<Key, VaultFileError> {
    let sig = uk.sign(&u.cred, &u.challenge).map_err(VaultFileError::UserKey)?;
    let kek = hello_kek(&sig, u)?;
    unwrap_key(&kek, &u.hello_nonce, &u.hello_wrap, &wrap_aad(b"hello", &u.cred))
}

/// F of a key_kind 3 header from the recovery key.
fn key_from_recovery(u: &UserFields, rk: &RecoveryKey) -> Result<Key, VaultFileError> {
    let kek = recovery_kek(rk, u)?;
    unwrap_key(&kek, &u.rec_nonce, &u.rec_wrap, &wrap_aad(b"recovery", &u.cred))
}

/// A new key_kind 3 header for the key `f`: a new credential `cred` made with `uk` (asks the
/// user), its signature of a new challenge (asks again), and both wraps. The credential is
/// deleted again when anything after its making fails. Returns the header and the signature's
/// wrap key (for the verify step, so it needs no third prompt).
fn new_user_header(f: &Key, uk: &dyn UserKey, rk: &RecoveryKey) -> Result<(Header, Key), VaultFileError> {
    let cred: CredId = random()?;
    let hardware = uk.create(&cred).map_err(VaultFileError::UserKey)?;
    let built = (|| {
        let challenge: Challenge = random()?;
        let sig = uk.sign(&cred, &challenge).map_err(VaultFileError::UserKey)?;
        let mut u = UserFields {
            cred,
            hardware: hardware.to_byte(),
            challenge,
            hello_salt: random()?,
            hello_nonce: [0; NONCE_LEN],
            hello_wrap: [0; WRAP_LEN],
            rec_salt: random()?,
            rec_nonce: [0; NONCE_LEN],
            rec_wrap: [0; WRAP_LEN],
        };
        let hk = hello_kek(&sig, &u)?;
        (u.hello_nonce, u.hello_wrap) = wrap_key(&hk, f, &wrap_aad(b"hello", &cred))?;
        let rkek = recovery_kek(rk, &u)?;
        (u.rec_nonce, u.rec_wrap) = wrap_key(&rkek, f, &wrap_aad(b"recovery", &cred))?;
        Ok((Header::user_key(u), hk))
    })();
    if built.is_err() {
        drop_credential(uk, &cred);
    }
    built
}

/// Delete the credential `cred`, best effort (logged).
fn drop_credential(uk: &dyn UserKey, cred: &CredId) {
    match uk.delete(cred) {
        Ok(_) => {}
        Err(e) => log::warn!("vault: the Windows Hello key {} could not be removed ({e})", uk.name(cred)),
    }
}

/// Encrypt `plain` under `key` with `header`: the whole file's bytes.
fn seal(key: &Key, header: &Header, plain: &Plain) -> Result<Vec<u8>, VaultFileError> {
    debug_assert!(!KNOWN_MEMBERS.iter().any(|k| plain.other.contains_key(*k)), "an unknown member with a known name");
    let moved = plain.for_file();
    let plain = moved.as_ref().unwrap_or(plain);
    let est = 64 + plain.secrets.iter().map(|(k, e)| k.len() + 2 * (e.v.len() + e.prev.as_ref().map_or(0, |p| p.len())) + 64).sum::<usize>();
    let mut buf = ZBuf::with_capacity(est + TAG_LEN);
    serde_json::to_writer(&mut buf, plain).map_err(|e| VaultFileError::Refused(format!("could not encode the vault file: {e}")))?;
    buf.reserve(TAG_LEN);
    let aad = header.encode();
    let nonce: [u8; NONCE_LEN] = random()?;
    let cipher = XChaCha20Poly1305::new(chacha20poly1305::Key::from_slice(&key[..]));
    cipher
        .encrypt_in_place(XNonce::from_slice(&nonce), &aad, &mut buf.0)
        .map_err(|_| VaultFileError::Refused("encryption failed".into()))?;
    let mut out = Vec::with_capacity(aad.len() + NONCE_LEN + buf.0.len());
    out.extend_from_slice(&aad);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&buf.0);
    Ok(out)
}

/// Decrypt a whole file's bytes whose header was parsed as `header` (`hlen` bytes).
fn unseal(key: &Key, bytes: &[u8], hlen: usize) -> Result<Plain, VaultFileError> {
    if bytes.len() < hlen + NONCE_LEN + TAG_LEN {
        return Err(VaultFileError::Damaged("the file is cut short".into()));
    }
    let (aad, rest) = bytes.split_at(hlen);
    let (nonce, ct) = rest.split_at(NONCE_LEN);
    let mut buf = ZBuf::with_capacity(ct.len());
    buf.0.extend_from_slice(ct);
    let cipher = XChaCha20Poly1305::new(chacha20poly1305::Key::from_slice(&key[..]));
    cipher.decrypt_in_place(XNonce::from_slice(nonce), aad, &mut buf.0).map_err(|_| VaultFileError::WrongKey)?;
    let plain: Plain = serde_json::from_slice(&buf.0).map_err(|e| VaultFileError::Damaged(format!("the content does not read: {e}")))?;
    Ok(plain.from_file())
}

/// What a handle loaded: a change in any of these means another process wrote the file.
/// `head` changes with EVERY write of a vault file, whatever the file system records: it
/// covers the write's random nonce. Length, time and file id alone do not tell two writes of
/// one length apart where times are coarse or ids are not stable.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    id: Option<ferrum_platform::fsid::FileId>,
    /// SHA-256 of the file's first [`STAMP_HEAD`] bytes (the header and the nonce).
    head: [u8; 32],
}

/// How much of a file its stamp's `head` covers: the longest header and the nonce after it.
const STAMP_HEAD: usize = MAX_HEADER + NONCE_LEN;

/// A stamp no file has: set when the stamp of this handle's own write could not
/// be read, so the next use reads the file again (never taken as unchanged).
const UNKNOWN_STAMP: Stamp = Stamp { len: u64::MAX, modified: None, id: None, head: [0; 32] };

/// Tests (`test-hooks` only): what the next write in `dir` meets once its file has landed.
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AfterLanding {
    /// The stamp of the new file cannot be read.
    StampUnreadable,
    /// The write reports a failure (this handle keeps what it had before the write). A write
    /// of the vault's entries only: [`VaultFile::rekey`] takes the hook and ignores this.
    ReportFailure,
}

/// Tests (`test-hooks` only): set what the next write in the vault folder `dir` meets once its
/// file has landed, or nothing (`None`). A rekey is such a write too.
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub fn test_after_landing(dir: &Path, what: Option<AfterLanding>) {
    let mut g = AFTER_LANDING.lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|(d, _)| d != dir);
    if let Some(w) = what {
        g.push((dir.to_path_buf(), w));
    }
}

#[cfg(feature = "test-hooks")]
static AFTER_LANDING: std::sync::Mutex<Vec<(PathBuf, AfterLanding)>> = std::sync::Mutex::new(Vec::new());

/// The stamp of the open file `f`, read from its start; `f` is left at its start.
fn stamp_of(f: &File) -> io::Result<Stamp> {
    use std::io::Seek;
    let m = f.metadata()?;
    let mut r = f;
    r.seek(io::SeekFrom::Start(0))?;
    let mut b = Vec::with_capacity(STAMP_HEAD);
    r.take(STAMP_HEAD as u64).read_to_end(&mut b)?;
    r.seek(io::SeekFrom::Start(0))?;
    let mut head = [0u8; 32];
    head.copy_from_slice(ring::digest::digest(&ring::digest::SHA256, &b).as_ref());
    Ok(Stamp { len: m.len(), modified: m.modified().ok(), id: ferrum_platform::fsid::file_id(f).ok(), head })
}

/// Read a vault-like file whole (bounded), with its stamp.
fn read_file(path: &Path) -> Result<(Vec<u8>, Stamp), VaultFileError> {
    let f = ferrum_platform::private::open_private_read(path)?;
    let st = stamp_of(&f)?;
    if st.len > MAX_FILE {
        return Err(VaultFileError::Damaged("the file is larger than any vault file".into()));
    }
    let mut b = Vec::with_capacity(st.len as usize);
    f.take(MAX_FILE + 1).read_to_end(&mut b)?;
    if b.len() as u64 > MAX_FILE {
        return Err(VaultFileError::Damaged("the file is larger than any vault file".into()));
    }
    Ok((b, st))
}

/// Put the fully written `tmp` in place of the vault file `target` in ONE step that is written
/// through ([`ferrum_platform::fsx::replace_durable`]): a process that dies in the middle
/// leaves the old file or the new one under the vault's name, never neither. (The several
/// steps of a replace that keeps the old file's attributes can stop between moving the old
/// file away and moving the new one in.) The new file has what the vault folder gives a new
/// file, as the vault file had when it was made.
fn replace_vault_file(tmp: &Path, target: &Path) -> io::Result<()> {
    ferrum_platform::fsx::replace_durable(tmp, target)
}

/// Write `bytes` as a new private file in `dir` and rename it to `name` (replacing it). The
/// vault file itself is replaced by [`replace_vault_file`].
pub(crate) fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let rnd: [u8; 8] = random().map_err(|e| io::Error::other(e.to_string()))?;
    let tmp = dir.join(format!(".{name}.tmp-{}-{}", std::process::id(), rnd.iter().map(|b| format!("{b:02x}")).collect::<String>()));
    let res = (|| {
        let mut f = ferrum_platform::private::create_new_private(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        if name == VAULT_FILE {
            return replace_vault_file(&tmp, &dir.join(name));
        }
        ferrum_platform::fsx::replace(&tmp, &dir.join(name)).map_err(|e| e.into_io())?;
        ferrum_platform::private::sync_dir(dir);
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// The advisory lock taken around every write (`vault.lock`), released on drop. A function
/// that must run under it takes `&WriteLock` (a proof the caller holds it). Taking it again
/// on the thread that holds it would block for ever (a second open file of one process):
/// debug builds panic instead ([`WriteLock::take`]). So, while holding it, never call
/// [`VaultFile::open`], `open_with_legacy`, [`VaultFile::settle_leftover`] or anything else
/// that takes it; the conversions verify a pending
/// file by `read_file`, `Header::parse` and `unseal`, not by opening it.
pub(crate) struct WriteLock {
    file: File,
    #[cfg(debug_assertions)]
    dir: PathBuf,
}

#[cfg(debug_assertions)]
thread_local! {
    /// The directories whose `vault.lock` this thread holds (debug builds: the guard above).
    static HELD: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

impl WriteLock {
    fn take(dir: &Path) -> io::Result<WriteLock> {
        Self::take_until(dir, None).map(|l| l.expect("a wait without an end takes the lock or fails"))
    }

    /// [`WriteLock::take`] that gives up after `wait` (None: the lock is still held by
    /// another window, for instance one that is asking for its vault's key). Never blocks
    /// longer; `Duration::ZERO` is one try.
    pub(crate) fn take_within(dir: &Path, wait: std::time::Duration) -> io::Result<Option<WriteLock>> {
        Self::take_until(dir, Some(std::time::Instant::now() + wait))
    }

    fn take_until(dir: &Path, until: Option<std::time::Instant>) -> io::Result<Option<WriteLock>> {
        #[cfg(debug_assertions)]
        assert!(!HELD.with(|h| h.borrow().iter().any(|d| d == dir)), "vault.lock taken twice on one thread: it would block for ever");
        let mut o = std::fs::OpenOptions::new();
        o.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // O_NOFOLLOW: the lock file must not be a link planted elsewhere.
            o.mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        // The file can be unlinked while held (the clearing of an empty `vault/`):
        // a lock that waited on it would be on a file no one else opens. Take it again
        // on the file the path names.
        let path = dir.join(LOCK_FILE);
        for _ in 0..16 {
            let f = o.open(&path)?;
            match until {
                None => f.lock()?,
                Some(end) => loop {
                    match f.try_lock() {
                        Ok(()) => break,
                        Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < end => std::thread::sleep(std::time::Duration::from_millis(10)),
                        Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
                        Err(std::fs::TryLockError::Error(e)) => return Err(e),
                    }
                },
            }
            if names_same_file(&f, &path) {
                #[cfg(debug_assertions)]
                HELD.with(|h| h.borrow_mut().push(dir.to_path_buf()));
                return Ok(Some(WriteLock {
                    file: f,
                    #[cfg(debug_assertions)]
                    dir: dir.to_path_buf(),
                }));
            }
        }
        Err(io::Error::other("the vault lock file keeps being replaced"))
    }
}

/// After a failed write of a new vault: when no vault file is there, let the key store put
/// back what it replaced ([`KeyStore::abandon`]); a file that is there keeps the items.
fn abandon_if_absent(dir: &Path, ks: &dyn KeyStore) {
    match std::fs::symlink_metadata(dir.join(VAULT_FILE)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => ks.abandon(),
        _ => log::warn!("vault: a new vault's file write failed but a vault file is there; the keyring items are kept"),
    }
}

/// After a failed write of a new vault: when no vault file is there, put back what storing its
/// key changed: the shared item as [`abandon_if_absent`]; the vault's own item (new, empty
/// before) deleted while it still holds `value`. A file that is there keeps the item.
fn abandon_new_key(dir: &Path, item: &ItemRef, value: &[u8]) {
    match item {
        ItemRef::Shared(ks) => abandon_if_absent(dir, *ks),
        ItemRef::Own(it) => match std::fs::symlink_metadata(dir.join(VAULT_FILE)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => match it.load() {
                Ok(Some(now)) if now[..] == value[..] => {
                    if let Err(e) = it.delete() {
                        log::warn!("vault: the keyring item {} of a vault that was not written could not be deleted ({e})", it.name());
                    }
                }
                _ => log::warn!("vault: the keyring item {} changed since the new vault's key was written; it is left as it is", it.name()),
            },
            _ => log::warn!("vault: a new vault's file write failed but a vault file is there; the keyring item is kept"),
        },
    }
}

/// Does `path` (not followed) still name the open file `f`? Unix: device and inode. Elsewhere
/// true: on Windows a file held without delete sharing is not removed, and the clearing of
/// `vault/` drops its own handle before removing the lock file (see `store`).
pub(crate) fn names_same_file(f: &File, path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (f.metadata(), std::fs::symlink_metadata(path)) {
            (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (f, path);
        true
    }
}

impl Drop for WriteLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
        #[cfg(debug_assertions)]
        HELD.with(|h| {
            let mut h = h.borrow_mut();
            if let Some(i) = h.iter().position(|d| *d == self.dir) {
                h.swap_remove(i);
            }
        });
    }
}

// ---------------------------------------------------------------------------------------
// The vault

/// [`VaultFile::check_key_item`]'s answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCheck {
    /// The item's key opens the vault file or its pending rotation.
    Opens,
    /// Every file there was read, and the key opens none of them.
    DoesNotOpen,
    /// A file could not be read (a sharing violation, permissions, an IO error): no answer.
    Unreadable,
}

/// How a key-store vault was opened with the item of before the rename.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyKey {
    /// It opened the vault, was copied under the new service, read back, and deleted.
    Moved,
    /// It opened the vault in the folder of before the rename and was copied under the new
    /// service and read back; it is kept while that folder is in use.
    Copied,
    /// It opened the vault; the copy under the new service failed and it was kept.
    NotCopied,
    /// It opened the vault; the item under the new service exists, does not open it, and
    /// was left as it is (so was the legacy one).
    Mismatch,
}

/// [`VaultFile::on_disk_now`]'s answer.
enum OnDisk {
    /// The file this handle loaded.
    Same,
    /// Written since, still a key-store vault.
    Written,
    /// Another kind, gone, or unreadable.
    Other,
}

/// A vault file as read by [`VaultFile::open`]: its bytes, parsed header and stamp.
#[derive(Clone, Copy)]
struct Loaded<'a> {
    bytes: &'a [u8],
    header: Header,
    hlen: usize,
    stamp: Stamp,
    /// The open moves a vault of before to its own item: an interrupted move's pending file
    /// is kept for it.
    keep_move: bool,
}

/// An unlocked vault file: its key and its secrets in wiped-on-drop memory. Dropping it
/// locks the vault.
pub struct VaultFile {
    dir: PathBuf,
    key: Key,
    header: Header,
    plain: Plain,
    stamp: Stamp,
    writes: u64,
    /// A conversion committed a new form that could not be read back ([`Switched::Reopen`]):
    /// this handle's key is not the file's any more; every write refuses.
    stale: bool,
    legacy: Option<LegacyKey>,
}

impl fmt::Debug for VaultFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "VaultFile {{ dir: {:?}, kind: {:?}, generation: {}, secrets: {} }}", self.dir, self.header.kind, self.plain.generation, self.plain.secrets.len())
    }
}

impl VaultFile {
    /// How the vault in `dir` is protected, or `None` when there is none. Reads only the
    /// header.
    pub fn probe(dir: &Path) -> Result<Option<KeyKind>, VaultFileError> {
        Self::probe_header(dir).map(|h| h.map(|h| h.kind))
    }

    /// The account of the own store item of the key-store vault in `dir` (header only), or
    /// `None`: no vault, another form, or a vault of before (the shared item).
    pub fn probe_item(dir: &Path) -> Result<Option<String>, VaultFileError> {
        Self::probe_header(dir).map(|h| h.and_then(|h| h.item).map(|id| crate::keystore::item_account(&id)))
    }

    fn probe_header(dir: &Path) -> Result<Option<Header>, VaultFileError> {
        let path = dir.join(VAULT_FILE);
        let mut f = match ferrum_platform::private::open_private_read(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut b = Vec::with_capacity(64);
        (&mut f).take(MAX_HEADER as u64).read_to_end(&mut b)?;
        Header::parse(&b).map(|(h, _)| Some(h))
    }

    /// `vault.bin` is not there, and ONE file an interrupted replace left behind holds a vault
    /// file (`~RF<hex>.TMP` beginning with the vault file's magic: the file that was
    /// `vault.bin` until the replace moved it away): it is put back under the vault's name
    /// (never over a file that is there), and its name is returned. It is the last file that
    /// was the vault: at most the interrupted write is lost, and the open that follows checks
    /// it with the vault's key like any vault file. Several such files: refused, naming them,
    /// nothing changed (which one is the vault cannot be told without its key). None, a
    /// `vault.bin` that is there, or `vault.lock` held by a writer right now: `Ok(None)`.
    /// No key, no store; never waits for the lock.
    pub fn recover_missing(dir: &Path) -> Result<Option<String>, VaultFileError> {
        let target = dir.join(VAULT_FILE);
        let absent = |p: &Path| matches!(std::fs::symlink_metadata(p), Err(e) if e.kind() == io::ErrorKind::NotFound);
        // (names only, before the lock: a folder without such a file is not touched, and no
        // lock file is made in it)
        if !absent(&target) || !absent(&dir.join(PENDING_REKEY_FILE)) || !protect::has_temporary_name(dir, true) {
            return Ok(None);
        }
        let Some(held) = WriteLock::take_within(dir, std::time::Duration::ZERO)? else { return Ok(None) };
        if !absent(&target) {
            return Ok(None);
        }
        let mut left = protect::replaced_copies(dir, &held);
        match left.len() {
            0 => Ok(None),
            1 => {
                let name = left.remove(0);
                ferrum_platform::fsx::rename_noreplace(&dir.join(&name), &target)?;
                ferrum_platform::private::sync_dir(dir);
                log::warn!("vault: {VAULT_FILE} was missing; {name}, left by an interrupted write, was put back as the vault file");
                Ok(Some(name))
            }
            _ => Err(VaultFileError::Refused(protect::missing_with_copies(&left))),
        }
    }

    /// Remove the temporary files a write of the vault file left behind in `dir`
    /// (`.vault.bin*.tmp-*`, `~RF*.TMP`; regular files beginning with the vault file's magic)
    /// that are older than a minute. Only while `vault.lock` is free (every write of a vault
    /// file holds it from before its temporary file is made until it is renamed: none taken
    /// here belongs to a write in progress); never waits for it. Returns how many.
    pub fn remove_stale_temporaries(dir: &Path) -> usize {
        if !protect::has_temporary_name(dir, false) {
            return 0;
        }
        match WriteLock::take_within(dir, std::time::Duration::ZERO) {
            Ok(Some(held)) => protect::remove_stale_temporaries_older(dir, Some(std::time::Duration::from_secs(60)), &held),
            _ => 0,
        }
    }

    /// Create a new, empty vault in `dir` (which [`crate::store`] made private; it must
    /// exist). Refused when one exists. With the OS store the key goes into the store
    /// first, under a new item of the vault's own (never one that is there already); if that
    /// fails nothing is written.
    pub fn create(dir: &Path, key: NewKey) -> Result<VaultFile, VaultFileError> {
        Self::create_sealed(dir, key, Sealed::default())
    }

    /// [`VaultFile::create`] with `sealed` as the new vault's copy, in its first write.
    pub fn create_sealed(dir: &Path, key: NewKey, sealed: Sealed) -> Result<VaultFile, VaultFileError> {
        // Never made here: a directory that is gone was moved by another process,
        // and a vault made in its place would take the key's item.
        // Checked with a call that cannot make it.
        match std::fs::symlink_metadata(dir) {
            Ok(m) if m.is_dir() && !m.file_type().is_symlink() && ferrum_platform::private::owned_by_me(&m) => {}
            Ok(_) => return Err(VaultFileError::Io(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not a plain directory of this user", dir.display())))),
            Err(e) => return Err(VaultFileError::Io(io::Error::new(e.kind(), format!("the vault directory {} is gone: {e}", dir.display())))),
        }
        let held = WriteLock::take(dir)?;
        if dir.join(VAULT_FILE).exists() {
            return Err(VaultFileError::Refused("a vault file exists already".into()));
        }
        // A vault file an interrupted write moved away is a vault: no new one beside it.
        let left = protect::replaced_copies(dir, &held);
        if !left.is_empty() {
            return Err(VaultFileError::Refused(protect::missing_with_copies(&left)));
        }
        // A pending or kept passphrase file may be the only copy that opens:
        // no new vault beside it; a new vault's first open would remove it.
        let u = Self::unfinished(dir)?;
        if u.pending_passphrase || u.kept {
            return Err(VaultFileError::Refused(protect::UNFINISHED.into()));
        }
        let mut plain = Plain { id: Some(new_id()?), created: Some(now_nanos()), sealed: Some(sealed), ..Plain::default() };
        let mut stored: Option<ItemRef> = None;
        let (k, header) = match key {
            NewKey::KeyStore(ks) => {
                let k: Key = Zeroizing::new(random()?);
                let (header, item) = new_key_item(ks, &mut plain)?;
                item.get().store(key_to_item(&k).as_bytes()).map_err(VaultFileError::KeyStore)?;
                stored = Some(item);
                (k, header)
            }
            NewKey::Passphrase(pass, p) => {
                let salt: [u8; SALT_LEN] = random()?;
                (derive(pass, &salt, p)?, Header::passphrase(salt, p))
            }
        };
        let written = seal(&k, &header, &plain).and_then(|bytes| Ok(write_atomic(dir, VAULT_FILE, &bytes)?));
        if let Err(e) = written {
            // The key was stored for a file that does not exist: put back what storing it
            // changed, where it can (`keystore::BothItems`; the vault's own item is deleted).
            if let Some(item) = &stored {
                abandon_new_key(dir, item, key_to_item(&k).as_bytes());
            }
            return Err(e);
        }
        let (_, stamp) = read_file(&dir.join(VAULT_FILE))?;
        Ok(VaultFile { dir: dir.to_path_buf(), key: k, header, plain, stamp, writes: 1, stale: false, legacy: None })
    }

    /// Open the vault in `dir`. With the key store: the current item's key, then (when it
    /// is missing or does not open the vault) the legacy item's, which is then moved to the
    /// current item if there is none. Nothing is written unless a key
    /// opened the vault or its pending rotation.
    pub fn open(dir: &Path, unlock: Unlock) -> Result<VaultFile, VaultFileError> {
        Self::open_with_legacy(dir, unlock, false)
    }

    /// [`VaultFile::open`], keeping the legacy key item whatever happens when
    /// `keep_legacy` (the folder in use is still the one of before the rename: an old
    /// build that finds its vault there needs that item). The legacy
    /// key may still be copied to the current item then; it is never deleted.
    pub fn open_with_legacy(dir: &Path, unlock: Unlock, keep_legacy: bool) -> Result<VaultFile, VaultFileError> {
        let path = dir.join(VAULT_FILE);
        let (bytes, stamp) = match read_file(&path) {
            Err(VaultFileError::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Err(VaultFileError::Refused("there is no vault file".into())),
            r => r?,
        };
        let (header, hlen) = Header::parse(&bytes)?;
        if header.kind == KeyKind::Passphrase && std::fs::symlink_metadata(dir.join(PENDING_REKEY_FILE)).is_ok() {
            // The load rule: a key-store pending file beside a passphrase
            // vault goes at any load, whatever the key offered; the header is read again under
            // the lock. Without a pending file no lock is taken (an open never needs one). The
            // cleanup is optional here: when it cannot run (a lock that cannot be taken), the
            // open goes on and a later load tries again.
            if let Err(e) = Self::clear_pending_beside_passphrase(dir) {
                log::warn!("vault: the pending file beside the passphrase vault was left for a later load ({e})");
            }
        }
        let file = Loaded { bytes: &bytes, header, hlen, stamp, keep_move: false };
        if header.kind == KeyKind::UserKey && std::fs::symlink_metadata(dir.join(PENDING_REKEY_FILE)).is_ok() {
            // The same load rule beside a Windows Hello vault.
            if let Err(e) = Self::clear_pending_beside_passphrase(dir) {
                log::warn!("vault: the pending file beside the Windows Hello vault was left for a later load ({e})");
            }
        }
        match (&unlock, header.kind, header.kdf, header.user) {
            (Unlock::KeyStore(ks), KeyKind::KeyStore, None, None) => match Self::open_keystore(dir, *ks, &file, keep_legacy) {
                // A vault of before that another window moved to its own item after this open
                // read the file (and whose shared item it then deleted): the moved file is
                // opened, once (its header has an id, so this arm is not taken again).
                Err(VaultFileError::NoKey | VaultFileError::WrongKey)
                    if header.item.is_none() && ks.has_vault_items() && matches!(Self::probe_header(dir), Ok(Some(h)) if h.kind == KeyKind::KeyStore && h.item.is_some()) =>
                {
                    log::info!("vault: the vault was moved to its own keyring item by another window meanwhile; it is opened from there");
                    Self::open_with_legacy(dir, unlock, keep_legacy)
                }
                r => r,
            },
            (Unlock::Passphrase(pass), KeyKind::Passphrase, Some((salt, p)), None) => Self::open_with(dir, derive(pass, &salt, p)?, &file),
            (Unlock::UserKey(uk), KeyKind::UserKey, None, Some(u)) => Self::open_with(dir, key_from_user_key(&u, *uk)?, &file),
            (Unlock::Recovery(rk), KeyKind::UserKey, None, Some(u)) => Self::open_with(dir, key_from_recovery(&u, rk)?, &file),
            _ => Err(VaultFileError::WrongKind),
        }
    }

    /// [`VaultFile::open`] of a key-store vault (see there). A vault with its own item opens
    /// from that item only; a vault of before from the shared item (or the item of before the
    /// rename), and is then moved to an item of its own unless `keep_legacy` (the folder of
    /// before the rename: an older build opens it there) or the store has no own items.
    fn open_keystore(dir: &Path, ks: &dyn KeyStore, file: &Loaded, keep_legacy: bool) -> Result<VaultFile, VaultFileError> {
        if let Some(id) = file.header.item {
            return Self::open_own_item(dir, ks, &id, file, keep_legacy);
        }
        let moving = !keep_legacy && ks.has_vault_items();
        let file = &Loaded { keep_move: moving, ..*file };
        // A vault opened with the shared item's `value`: moved to its own item now.
        let moved = |mut v: VaultFile, value: &[u8]| {
            if moving && let Err(e) = v.move_to_own_item(ks, value) {
                log::warn!("vault: the vault's key could not be moved to a keyring item of its own ({e}); it stays in {} and the next open tries again", ks.name());
            }
            v
        };
        let current = ks.load().map_err(VaultFileError::KeyStore)?;
        let mut first = None;
        if let Some(item) = &current {
            match key_from_item(item).and_then(|key| Self::open_with(dir, key, file)) {
                Ok(v) => {
                    if let Some(legacy) = ks.legacy()
                        && !keep_legacy
                    {
                        crate::keystore::drop_legacy_copy(legacy, item);
                    }
                    return Ok(moved(v, &item[..]));
                }
                Err(e @ VaultFileError::Io(_)) => return Err(e),
                Err(e) => first = Some(e),
            }
        }
        let Some(legacy) = ks.legacy() else { return Err(first.unwrap_or(VaultFileError::NoKey)) };
        let old = match legacy.load() {
            Ok(Some(old)) if current.as_ref().is_none_or(|c| c[..] != old[..]) => old,
            Ok(Some(_)) => return Err(first.unwrap_or(VaultFileError::NoKey)),
            Ok(None) if current.is_none() => {
                // Another Ferrum may have moved the key between the two reads (it copied,
                // read back and deleted the legacy item): read the current item once more.
                return match ks.load().map_err(VaultFileError::KeyStore)? {
                    Some(item) => {
                        let v = key_from_item(&item).and_then(|key| Self::open_with(dir, key, file))?;
                        if !keep_legacy {
                            crate::keystore::drop_legacy_copy(legacy, &item);
                        }
                        Ok(moved(v, &item[..]))
                    }
                    None => Err(VaultFileError::NoKey),
                };
            }
            Ok(None) => return Err(first.unwrap_or(VaultFileError::NoKey)),
            Err(e) => return Err(first.unwrap_or(VaultFileError::KeyStore(e))),
        };
        match key_from_item(&old).and_then(|key| Self::open_with(dir, key, file)) {
            Ok(mut v) => {
                if current.is_some() {
                    log::warn!(
                        "vault: the keyring item \"{}\" does not open the vault and \"{}\" does: it is used, and both are kept",
                        crate::keystore::SERVICE,
                        crate::keystore::LEGACY_SERVICE
                    );
                    v.legacy = Some(LegacyKey::Mismatch);
                    return Ok(v);
                }
                // Under the lock, the file and the current item read again:
                // another process may have turned this vault into a passphrase vault (and
                // deleted the old items) since it was read: fail closed. Another write that
                // left it a key-store vault, or an item now under the current name (the folder
                // move writes it without this lock): open, copy nothing; a later open moves it.
                let lock = WriteLock::take(dir)?;
                match v.on_disk_now() {
                    OnDisk::Same => {}
                    OnDisk::Written => {
                        log::info!("vault: the vault file was written by another process while it was opened with the keyring item \"{}\"; the key is copied at a later open", crate::keystore::LEGACY_SERVICE);
                        v.legacy = Some(LegacyKey::NotCopied);
                        return Ok(v);
                    }
                    OnDisk::Other => {
                        log::info!("vault: the vault file changed while it was opened with the keyring item \"{}\"; nothing is copied", crate::keystore::LEGACY_SERVICE);
                        return Err(VaultFileError::WrongKey);
                    }
                }
                if !matches!(ks.load(), Ok(None)) {
                    log::info!("vault: the keyring item \"{}\" was written or could not be read while the vault was opened with \"{}\"; nothing is copied", crate::keystore::SERVICE, crate::keystore::LEGACY_SERVICE);
                    v.legacy = Some(LegacyKey::NotCopied);
                    return Ok(v);
                }
                v.legacy = Some(if crate::keystore::move_legacy(ks, legacy, &old, !keep_legacy) {
                    if keep_legacy { LegacyKey::Copied } else { LegacyKey::Moved }
                } else {
                    LegacyKey::NotCopied
                });
                drop(lock);
                // Under the shared name now: on to an item of its own.
                Ok(if v.legacy == Some(LegacyKey::Moved) { moved(v, &old[..]) } else { v })
            }
            Err(e) => Err(first.unwrap_or(e)),
        }
    }

    /// [`VaultFile::open`] of a vault with its own item `id`: that item's key, nothing else.
    /// Then, outside the folder of before the rename, a shared copy its move left is deleted
    /// ([`VaultFile::drop_shared_copy_locked`]).
    fn open_own_item(dir: &Path, ks: &dyn KeyStore, id: &ItemId, file: &Loaded, keep_legacy: bool) -> Result<VaultFile, VaultFileError> {
        let item = item_of(ks, Some(id));
        let value = item.get().load().map_err(VaultFileError::KeyStore)?.ok_or(VaultFileError::NoKey)?;
        let mut v = key_from_item(&value).and_then(|key| Self::open_with(dir, key, file))?;
        if !keep_legacy && item.is_own() && v.plain.shared_key_left.is_some() {
            match WriteLock::take(dir) {
                Ok(held) => {
                    if let Err(e) = v.reload_if_changed().and_then(|_| v.drop_shared_copy_locked(ks, &held)) {
                        log::warn!("vault: the shared keyring item was left for a later open ({e})");
                    }
                }
                Err(e) => log::warn!("vault: the shared keyring item was left for a later open; vault.lock could not be taken ({e})"),
            }
        }
        Ok(v)
    }

    /// `vault.bin` now, against what this key-store handle loaded. Any doubt (gone,
    /// unreadable, another header) is [`OnDisk::Other`].
    fn on_disk_now(&self) -> OnDisk {
        let Ok(mut f) = ferrum_platform::private::open_private_read(&self.dir.join(VAULT_FILE)) else { return OnDisk::Other };
        let Ok(stamp) = stamp_of(&f) else { return OnDisk::Other };
        let mut b = Vec::with_capacity(64);
        if (&mut f).take(MAX_HEADER as u64).read_to_end(&mut b).is_err() {
            return OnDisk::Other;
        }
        match Header::parse(&b) {
            Ok((h, _)) if h.kind == KeyKind::KeyStore && h == self.header => {
                if stamp == self.stamp { OnDisk::Same } else { OnDisk::Written }
            }
            _ => OnDisk::Other,
        }
    }

    /// Does the key-store item `item` open the vault file in `dir`, or its pending
    /// rotation? Reads only: nothing is written, locked or left open. A file that could not
    /// be read gives no answer ([`KeyCheck::Unreadable`]) unless another file opened.
    pub fn check_key_item(dir: &Path, item: &[u8]) -> KeyCheck {
        let key = key_from_item(item).ok();
        let mut unreadable = false;
        for f in [VAULT_FILE, PENDING_REKEY_FILE] {
            match read_file(&dir.join(f)) {
                Ok((b, _)) => {
                    if let (Some(key), Ok((h, hlen))) = (&key, Header::parse(&b))
                        && h.kind == KeyKind::KeyStore
                        && unseal(key, &b, hlen).is_ok()
                    {
                        return KeyCheck::Opens;
                    }
                }
                Err(VaultFileError::Io(e)) if e.kind() == io::ErrorKind::NotFound && f == PENDING_REKEY_FILE => {}
                Err(VaultFileError::Damaged(_)) => {}
                Err(_) => unreadable = true,
            }
        }
        if unreadable { KeyCheck::Unreadable } else { KeyCheck::DoesNotOpen }
    }

    /// Open `file` (read from `dir`) with `key`; a key-store vault whose rotation stopped
    /// after the store got the new key is finished here (the module docs).
    fn open_with(dir: &Path, key: Key, file: &Loaded) -> Result<VaultFile, VaultFileError> {
        let (header, stamp) = (file.header, file.stamp);
        let path = dir.join(VAULT_FILE);
        let pending = dir.join(PENDING_REKEY_FILE);
        match unseal(&key, file.bytes, file.hlen) {
            Ok(plain) => {
                if pending.exists() && file.keep_move && header.kind == KeyKind::KeyStore && header.item.is_none() && protect::opens_as_move(&pending, &key) {
                    // An interrupted move to the vault's own item: kept for the move, which
                    // reuses its item.
                } else if pending.exists() {
                    // A rotation that stopped before its key reached the store. Optional at
                    // open: a lock that cannot be taken leaves it for a later open.
                    match WriteLock::take(dir) {
                        Ok(_lock) => {
                            let _ = std::fs::remove_file(&pending);
                        }
                        Err(e) => log::warn!("vault: the pending file was left for a later open; vault.lock could not be taken ({e})"),
                    }
                }
                let v = VaultFile { dir: dir.to_path_buf(), key, header, plain, stamp, writes: 0, stale: false, legacy: None };
                if header.kind == KeyKind::Passphrase && std::fs::symlink_metadata(dir.join(protect::KEPT_PASSPHRASE_FILE)).is_ok() {
                    match WriteLock::take(dir) {
                        Ok(held) => v.remove_stale_kept(&held),
                        Err(e) => log::warn!("vault: the kept file was left for a later open; vault.lock could not be taken ({e})"),
                    }
                }
                Ok(v)
            }
            Err(VaultFileError::WrongKey) if header.kind == KeyKind::KeyStore && pending.exists() => {
                // A rotation that stopped after the store got the new key: finish it.
                let _lock = WriteLock::take(dir)?;
                let (pb, _) = read_file(&pending)?;
                let (ph, plen) = Header::parse(&pb)?;
                // Only a rotation under the same item: the key came from the item `vault.bin`
                // names, and must stay there.
                if ph.kind != KeyKind::KeyStore || ph.item != header.item {
                    return Err(VaultFileError::WrongKey);
                }
                let plain = unseal(&key, &pb, plen).map_err(|_| VaultFileError::WrongKey)?;
                replace_vault_file(&pending, &path)?;
                log::info!("vault: finished an interrupted key rotation");
                let (_, stamp) = read_file(&path)?;
                Ok(VaultFile { dir: dir.to_path_buf(), key, header: ph, plain, stamp, writes: 0, stale: false, legacy: None })
            }
            Err(e) => Err(e),
        }
    }

    /// Start Over...: move `vault.bin`, and a pending (`vault.bin.rekey`) or kept
    /// (`vault.bin.passphrase-kept`) file of an unfinished switch, aside as
    /// `<name>.damaged-<date>` (one counter for all, added when a name exists). None of them is
    /// deleted or read: a pending or kept file may be the only copy the passphrase opens,
    /// and the caller offers recovery first ([`VaultFile::unfinished`]).
    /// Works when only a pending or kept file is there. Returns the new path of `vault.bin`, or
    /// of the first file moved when there was none.
    pub fn start_new(dir: &Path, today: &str) -> Result<PathBuf, VaultFileError> {
        let held = WriteLock::take(dir)?;
        // a newer Ferrum's vault is not damaged: never moved aside
        if let Err(e @ VaultFileError::Newer(_)) = Self::probe_header(dir) {
            return Err(e);
        }
        let present: Vec<&str> = [VAULT_FILE, PENDING_REKEY_FILE, protect::KEPT_PASSPHRASE_FILE].into_iter().filter(|f| std::fs::symlink_metadata(dir.join(f)).is_ok()).collect();
        if present.is_empty() {
            return Err(VaultFileError::Io(io::Error::new(io::ErrorKind::NotFound, "there is no vault file to move aside")));
        }
        let moved = protect::move_aside(dir, &present, today, &held)?;
        // An older copy a write left behind goes with the vault it was of: it is never taken
        // for the vault file later ([`VaultFile::recover_missing`]).
        protect::remove_stale_temporaries(dir, &held);
        Ok(moved[0].clone())
    }

    /// Whether, and how, this vault was opened with the key of before the rename.
    pub fn legacy_key(&self) -> Option<LegacyKey> {
        self.legacy
    }

    /// The account of this key-store vault's own store item (service `Ferrum Vault`); None for
    /// another form or a vault of before (the shared item). A name, never a value.
    pub fn key_item(&self) -> Option<String> {
        self.header.item.map(|id| crate::keystore::item_account(&id))
    }

    pub fn kind(&self) -> KeyKind {
        self.header.kind
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn get(&self, id: &SecretId) -> Option<&SecretValue> {
        self.plain.secrets.get(id.as_str()).map(|e| &e.v)
    }

    pub fn previous(&self, id: &SecretId) -> Option<&SecretValue> {
        self.plain.secrets.get(id.as_str()).and_then(|e| e.prev.as_ref())
    }

    /// The date the value was last set.
    pub fn changed(&self, id: &SecretId) -> Option<&str> {
        self.plain.secrets.get(id.as_str()).map(|e| e.changed.as_str())
    }

    pub fn ids(&self) -> impl Iterator<Item = SecretId> + '_ {
        self.plain.secrets.keys().map(|k| SecretId::from_stored(k.clone()))
    }

    pub fn len(&self) -> usize {
        self.plain.secrets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.plain.secrets.is_empty()
    }

    /// Files this handle wrote (tests: a bulk import is one write).
    pub fn writes(&self) -> u64 {
        self.writes
    }

    /// Reload when another process wrote the file since this handle loaded it. A file
    /// that no longer opens with this handle's key is an error and changes nothing.
    pub fn reload_if_changed(&mut self) -> Result<bool, VaultFileError> {
        if self.stale {
            // A conversion's commit is in place but was not read back: open the vault again.
            return Err(VaultFileError::WrongKey);
        }
        let path = self.dir.join(VAULT_FILE);
        let f = ferrum_platform::private::open_private_read(&path)?;
        if stamp_of(&f)? == self.stamp {
            return Ok(false);
        }
        drop(f);
        let (bytes, stamp) = read_file(&path)?;
        let (header, hlen) = Header::parse(&bytes)?;
        // The one header change taken under the same key: a vault of before moved to its own
        // item. A header that drops or changes the item id is never taken.
        let moved = header.kind == KeyKind::KeyStore && self.header.item.is_none() && header.item.is_some();
        if header.kind != self.header.kind || (header != self.header && !moved) {
            // Rotated or re-protected by another process: this handle's key is stale.
            return Err(VaultFileError::WrongKey);
        }
        let plain = unseal(&self.key, &bytes, hlen)?;
        if plain.generation < self.plain.generation {
            // An older vault.bin put back: never read, never written over by this handle.
            return Err(VaultFileError::Replaced);
        }
        // A key-store vault moved to its own item by another process (same key, its header
        // now names the item): this handle writes that header from now on.
        self.header = header;
        self.plain = plain;
        self.stamp = stamp;
        Ok(true)
    }

    /// Apply `changes` as ONE write (see the module docs). Either all apply or none.
    pub fn apply(&mut self, changes: Vec<Change>) -> Result<(), VaultFileError> {
        self.apply_sealed(changes, None)
    }

    /// The copy of the security model; None: a vault written before the sealed copy existed (no member).
    pub fn sealed(&self) -> Option<&Sealed> {
        self.plain.sealed.as_ref()
    }

    /// This vault's id (None: written before ids, until its first write).
    pub fn id(&self) -> Option<&str> {
        self.plain.id.as_deref()
    }

    /// When this vault was made (nanoseconds since the Unix epoch); None: made before the sealed copy existed
    /// recorded it (the oldest).
    pub fn created(&self) -> Option<u64> {
        self.plain.created
    }

    /// Lock When Idle as this vault holds it (minutes; None: never). The service uses it for a
    /// passphrase vault only.
    pub fn auto_lock_minutes(&self) -> Option<u32> {
        self.plain.auto_lock_minutes
    }

    /// Set Lock When Idle: one write under the lock, after reading back what another window wrote
    /// (none when the file holds this value already). The caller checks the value and the form.
    pub fn set_auto_lock_minutes(&mut self, minutes: Option<u32>) -> Result<(), VaultFileError> {
        let _lock = WriteLock::take(&self.dir)?;
        self.reload_if_changed()?;
        if self.plain.auto_lock_minutes == minutes {
            return Ok(());
        }
        let mut next = self.plain.clone();
        next.auto_lock_minutes = minutes;
        self.write_next(next)
    }

    /// Replace the copy: written like [`VaultFile::apply`] (a new generation, the same AEAD).
    pub fn set_sealed(&mut self, s: Sealed) -> Result<(), VaultFileError> {
        self.apply_sealed(Vec::new(), Some(s))
    }

    /// Change the copy as it is in `vault.bin` NOW: under the write lock, after reading back
    /// what another window wrote since this handle loaded it, `f` edits that copy, and the
    /// result is written (one write; none when `f` changed nothing). A vault written before the sealed copy existed
    /// (no copy) is left as it is. A change another window made meanwhile is kept, unlike
    /// [`VaultFile::set_sealed`] of a copy taken earlier.
    pub fn edit_sealed(&mut self, f: impl FnOnce(&mut Sealed)) -> Result<(), VaultFileError> {
        let _lock = WriteLock::take(&self.dir)?;
        self.reload_if_changed()?;
        let Some(mut s) = self.plain.sealed.clone() else { return Ok(()) };
        f(&mut s);
        if self.plain.sealed.as_ref() == Some(&s) {
            return Ok(());
        }
        let mut next = self.plain.clone();
        next.sealed = Some(s);
        self.write_next(next)
    }

    /// The count of agents' calls against the keys' daily budgets, as this handle read it last.
    pub fn usage(&self) -> &Usage {
        &self.plain.usage
    }

    /// Change the count as it is in `vault.bin` NOW: under the write lock, after reading back
    /// what another window wrote since this handle loaded it (one write; none when `f` changed
    /// nothing). A call another window counted meanwhile is kept.
    pub fn edit_usage(&mut self, f: impl FnOnce(&mut Usage)) -> Result<(), VaultFileError> {
        let held = WriteLock::take(&self.dir)?;
        self.edit_usage_locked(f, &held)
    }

    /// The vault folder's write lock, waited for no longer than `wait` (None: still held, for
    /// instance by a window that is asking the user for its vault's key). For
    /// [`VaultFile::edit_usage_locked`]: taken before anything else is held, so nothing waits
    /// behind a count that waits.
    pub(crate) fn lock_within(dir: &Path, wait: std::time::Duration) -> io::Result<Option<WriteLock>> {
        WriteLock::take_within(dir, wait)
    }

    /// [`VaultFile::edit_usage`] under the write lock the caller holds. `f` sees the count as
    /// the file holds it now, whatever this handle had read.
    pub(crate) fn edit_usage_locked(&mut self, f: impl FnOnce(&mut Usage), _held: &WriteLock) -> Result<(), VaultFileError> {
        self.reload_if_changed()?;
        let mut u = self.plain.usage.clone();
        f(&mut u);
        if self.plain.usage == u {
            return Ok(());
        }
        let mut next = self.plain.clone();
        next.usage = u;
        self.write_next(next)
    }

    /// [`VaultFile::apply`] and, with `sealed`, the new copy, in ONE write.
    pub fn apply_sealed(&mut self, changes: Vec<Change>, sealed: Option<Sealed>) -> Result<(), VaultFileError> {
        for c in &changes {
            if let Change::Set { value, id, .. } = c {
                check_secret_value(value.expose()).map_err(|e| VaultFileError::Refused(format!("{id}: {e}")))?;
            }
        }
        let _lock = WriteLock::take(&self.dir)?;
        self.reload_if_changed()?;
        let mut next = self.plain.clone();
        for c in changes {
            match c {
                Change::Set { id, value, keep_previous, changed } => {
                    let prev = match next.secrets.remove(id.as_str()) {
                        Some(old) if keep_previous => Some(old.v),
                        _ => None,
                    };
                    next.secrets.insert(id.as_str().to_string(), Entry { v: value, prev, changed });
                }
                Change::Remove(id) => {
                    next.secrets.remove(id.as_str());
                }
                Change::RestorePrevious(id) => {
                    let e = next.secrets.get_mut(id.as_str()).ok_or_else(|| VaultFileError::Refused(format!("{id} is not set")))?;
                    let Some(prev) = e.prev.take() else {
                        return Err(VaultFileError::Refused(format!("{id} has no previous value")));
                    };
                    let cur = std::mem::replace(&mut e.v, prev);
                    e.prev = Some(cur);
                }
                Change::ForgetPrevious(id) => {
                    if let Some(e) = next.secrets.get_mut(id.as_str()) {
                        e.prev = None;
                    }
                }
            }
        }
        if let Some(s) = sealed {
            next.sealed = Some(s);
        }
        self.write_next(next)
    }

    /// Write `next` as the next generation (the write lock is held by the caller).
    fn write_next(&mut self, mut next: Plain) -> Result<(), VaultFileError> {
        if next.id.is_none() {
            next.id = Some(new_id()?);
        }
        next.generation = self.plain.generation + 1;
        let bytes = seal(&self.key, &self.header, &next)?;
        write_atomic(&self.dir, VAULT_FILE, &bytes)?;
        #[cfg(feature = "test-hooks")]
        let hook = take_after_landing(&self.dir);
        #[cfg(feature = "test-hooks")]
        if hook == Some(AfterLanding::ReportFailure) {
            return Err(VaultFileError::Io(io::Error::other("refused by the test after the write landed")));
        }
        // The file landed: the write succeeded. A stamp that cannot be read is unknown, so the
        // next use reads the file again (an error here would report a written
        // file as not written, and leave this handle with the old contents).
        let stamp = read_file(&self.dir.join(VAULT_FILE)).map(|r| r.1);
        #[cfg(feature = "test-hooks")]
        let stamp = if hook == Some(AfterLanding::StampUnreadable) { Err(VaultFileError::Io(io::Error::other("refused by the test"))) } else { stamp };
        self.stamp = stamp.unwrap_or(UNKNOWN_STAMP);
        self.plain = next;
        self.writes += 1;
        Ok(())
    }

    /// Rotate the key: a new random key in the store, a new passphrase, or a switch between
    /// the two (see the module docs). When the vault leaves the OS store, the old item is
    /// left for the caller to delete ([`KeyStore::delete`]).
    pub fn rekey(&mut self, new: NewKey) -> Result<(), VaultFileError> {
        let _lock = WriteLock::take(&self.dir)?;
        self.reload_if_changed()?;
        let mut next = self.plain.clone();
        next.generation += 1;
        if next.id.is_none() {
            next.id = Some(new_id()?);
        }
        match new {
            NewKey::Passphrase(pass, p) => {
                let salt: [u8; SALT_LEN] = random()?;
                let key = derive(pass, &salt, p)?;
                let header = Header::passphrase(salt, p);
                let bytes = seal(&key, &header, &next)?;
                write_atomic(&self.dir, VAULT_FILE, &bytes)?;
                self.key = key;
                self.header = header;
            }
            NewKey::KeyStore(ks) => {
                let key: Key = Zeroizing::new(random()?);
                // The vault's own item (the one it has, else a new one), or a store's one item.
                let (header, item) = new_key_item(ks, &mut next)?;
                let item = item.get();
                let bytes = seal(&key, &header, &next)?;
                write_atomic(&self.dir, PENDING_REKEY_FILE, &bytes)?;
                let pending = self.dir.join(PENDING_REKEY_FILE);
                if let Err(e) = item.store(key_to_item(&key).as_bytes()) {
                    let _ = std::fs::remove_file(&pending);
                    return Err(VaultFileError::KeyStore(e));
                }
                if let Err(e) = replace_vault_file(&pending, &self.dir.join(VAULT_FILE)) {
                    if self.header.kind == KeyKind::KeyStore && self.header.item == header.item {
                        // Put the old key back so the old file stays readable.
                        if item.store(key_to_item(&self.key).as_bytes()).is_ok() {
                            let _ = std::fs::remove_file(&pending);
                        }
                    } else {
                        // Another item than the old file's: that one is unchanged; the new one goes.
                        let _ = std::fs::remove_file(&pending);
                        if matches!(item.load(), Ok(Some(v)) if v[..] == key_to_item(&key).as_bytes()[..]) {
                            let _ = item.delete();
                        }
                    }
                    return Err(VaultFileError::Io(e));
                }
                ferrum_platform::private::sync_dir(&self.dir);
                self.key = key;
                self.header = header;
            }
        }
        // The new file landed and this handle's key and header are the new ones: the rekey
        // succeeded. As in `write_next`, a stamp that cannot be read is
        // unknown, so the next use reads the file again; an error here would report a landed
        // change of key as failed (the caller would keep the old passphrase in mind).
        let stamp = read_file(&self.dir.join(VAULT_FILE)).map(|r| r.1);
        #[cfg(feature = "test-hooks")]
        let stamp = if take_after_landing(&self.dir) == Some(AfterLanding::StampUnreadable) { Err(VaultFileError::Io(io::Error::other("refused by the test"))) } else { stamp };
        self.stamp = stamp.unwrap_or(UNKNOWN_STAMP);
        self.plain = next;
        self.writes += 1;
        Ok(())
    }
}

/// Tests (`test-hooks` only): what the write that just landed in `dir` meets, taken once
/// ([`test_after_landing`]).
#[cfg(feature = "test-hooks")]
fn take_after_landing(dir: &Path) -> Option<AfterLanding> {
    let mut g = AFTER_LANDING.lock().unwrap_or_else(|e| e.into_inner());
    let w = g.iter().find(|(d, _)| d == dir).map(|(_, w)| *w);
    g.retain(|(d, _)| d != dir);
    w
}

/// Now, in nanoseconds since the Unix epoch (0 before it).
fn now_nanos() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

/// A new vault id: 16 bytes from the OS RNG, as hex.
fn new_id() -> Result<String, VaultFileError> {
    let b: [u8; 16] = random()?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

impl SecretSource for VaultFile {
    fn generation(&self) -> u64 {
        self.plain.generation
    }

    fn secret(&self, id: &SecretId) -> Option<SecretValue> {
        self.get(id).cloned()
    }

    fn bound(&self, reference: &str) -> Bound {
        match self.sealed() {
            Some(s) => s.bound(reference),
            None => Bound::Unsealed,
        }
    }

    fn for_each_secret(&self, f: &mut dyn FnMut(&SecretId, &SecretValue)) {
        for (k, e) in &self.plain.secrets {
            let id = SecretId::from_stored(k.clone());
            f(&id, &e.v);
            if let Some(p) = &e.prev {
                f(&id, p);
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    /// m-4: a lock taken on a lock file that was unlinked meanwhile (the clearing of an
    /// empty `vault/` removes it while holding it) is taken again on the file the path names.
    /// flock locks of two open files of one process exclude each other, so one process can
    /// show it.
    #[test]
    fn a_lock_on_an_unlinked_lock_file_is_taken_again_on_the_path() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join(LOCK_FILE);
        let first = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path).unwrap();
        first.lock().unwrap();
        let dir = d.path().to_path_buf();
        let waiter = std::thread::spawn(move || {
            let l = WriteLock::take(&dir).unwrap();
            let held = l.file.metadata().unwrap(); // The field is named now
            let now = std::fs::symlink_metadata(dir.join(LOCK_FILE));
            now.is_ok_and(|m| (m.dev(), m.ino()) == (held.dev(), held.ino()))
        });
        // let the waiter block on the lock, then unlink the file and let go
        std::thread::sleep(std::time::Duration::from_millis(300));
        std::fs::remove_file(&path).unwrap();
        drop(first);
        assert!(waiter.join().unwrap(), "the lock held is the one on the file the path names");
    }
}

#[cfg(test)]
mod stamp_tests {
    use super::*;
    use crate::keystore::MemoryKeyStore;

    /// Two handles on one vault, on a file system whose length, time and file id cannot tell
    /// two writes apart: the second handle still sees the first one's write, and writes on it.
    #[test]
    fn a_write_the_file_system_cannot_tell_apart_is_still_seen() {
        let d = tempfile::tempdir().unwrap();
        let ks = MemoryKeyStore::new();
        let mut a = VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
        let mut b = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
        a.edit_usage(|u| u.count("k", 7)).unwrap();
        b.edit_usage(|u| u.count("k", 7)).unwrap();
        // what such a file system shows `a`: everything as it loaded it, but the content
        let now = stamp_of(&File::open(d.path().join(VAULT_FILE)).unwrap()).unwrap();
        assert_ne!(now.head, a.stamp.head, "every write changes the head");
        a.stamp = Stamp { head: a.stamp.head, ..now };
        assert!(a.reload_if_changed().unwrap(), "seen as changed");
        a.stamp = Stamp { head: [9; 32], ..a.stamp };
        a.edit_usage(|u| u.count("k", 7)).unwrap();
        assert_eq!(a.usage().used("k", 7), 3, "the other handle's count was kept");
        assert_eq!(a.generation(), b.generation() + 1);
        // and a file read again leaves the handle where it reads from the start
        let (bytes, st) = read_file(&d.path().join(VAULT_FILE)).unwrap();
        assert_eq!((bytes.len() as u64, &bytes[..4]), (st.len, &MAGIC[..]));
    }
}

#[cfg(test)]
mod budget_file_tests {
    use super::*;
    use crate::keystore::MemoryKeyStore;
    use crate::model::{Limits, Template};
    use serde_json::{Value, json};

    fn template(per_day: Option<u32>) -> Template {
        let mut t: Template = serde_json::from_value(json!({
            "name": "catalogs",
            "base_url": "https://api.example/{env}",
            "environments": [{"name": "stage"}],
            "auth": {"scheme": "bearer", "token": "token"},
            "limits": {"per_second": 9, "concurrent": 2}
        }))
        .unwrap();
        t.limits.per_day = per_day;
        t
    }

    /// A template as a build that does not keep budgets in the copy seals it, and compares
    /// a file's template with the copy's: every limit cleared.
    fn sealed_without_budgets(t: &Template) -> Template {
        let mut s = crate::seal::sealable(t);
        s.limits = Limits::default();
        s
    }

    /// The vault file as such a build reads and writes it: the copy's members it knows, the
    /// members of the file it does not know passed through.
    #[derive(Serialize, Deserialize)]
    struct Before {
        generation: u64,
        sealed: Option<BeforeCopy>,
        #[serde(flatten)]
        other: BTreeMap<String, Value>,
        secrets: BTreeMap<String, Value>,
    }

    #[derive(Serialize, Deserialize)]
    struct BeforeCopy {
        templates: BTreeMap<String, Template>,
    }

    #[test]
    fn the_budgets_are_written_beside_a_copy_whose_templates_are_as_before() {
        let d = tempfile::tempdir().unwrap();
        let ks = MemoryKeyStore::new();
        let mut v = VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
        let t = template(Some(5));
        let mut copy = Sealed::default();
        copy.templates.insert("catalogs".into(), crate::seal::sealable(&t));
        v.set_sealed(copy).unwrap();
        // what is written
        let file = serde_json::to_value(v.plain.for_file().unwrap()).unwrap();
        assert_eq!(file["budgets"], json!({"catalogs": 5}));
        assert_eq!(file["sealed"]["templates"]["catalogs"], serde_json::to_value(sealed_without_budgets(&t)).unwrap(), "the template is written as before");
        assert!(file["sealed"].get("budgets").is_none());
        // a build that does not know the member: the key is not "changed" for it, and what
        // it writes back still holds the budgets
        let before: Before = serde_json::from_value(file).unwrap();
        assert_eq!(before.sealed.as_ref().unwrap().templates["catalogs"], sealed_without_budgets(&t));
        assert_eq!(before.other["budgets"], json!({"catalogs": 5}));
        let back: Plain = serde_json::from_value(serde_json::to_value(&before).unwrap()).unwrap();
        let back = back.from_file();
        let s = back.sealed.as_ref().unwrap();
        assert_eq!((s.templates["catalogs"].limits.per_day, s.budgets_to_take, &back.budgets), (Some(5), false, &None));
        // read again from the file itself, by a second handle
        let other = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
        assert_eq!(other.sealed(), v.sealed());
        // an entry of a key such a build removed meanwhile is dropped
        let mut gone: Plain = serde_json::from_value(serde_json::to_value(v.plain.for_file().unwrap()).unwrap()).unwrap();
        gone.sealed.as_mut().unwrap().templates.clear();
        let gone = gone.from_file();
        assert!(!gone.sealed.as_ref().unwrap().budgets_to_take && gone.for_file().unwrap().budgets == Some(BTreeMap::new()));
    }

    #[test]
    fn a_copy_read_without_budgets_is_written_without_them_until_it_takes_them() {
        let d = tempfile::tempdir().unwrap();
        let ks = MemoryKeyStore::new();
        let mut v = VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
        let mut copy = Sealed::default();
        copy.templates.insert("catalogs".into(), crate::seal::sealable(&template(None)));
        // a copy made here holds the budgets: an empty list says so
        v.set_sealed(copy).unwrap();
        assert_eq!(serde_json::to_value(v.plain.for_file().unwrap()).unwrap()["budgets"], json!({}));
        // as a file written before budgets were kept reads: none to write, and so after a
        // write and a read by another handle
        v.edit_sealed(|s| s.budgets_to_take = true).unwrap();
        assert!(v.plain.for_file().is_none());
        assert!(serde_json::to_value(&v.plain).unwrap().get("budgets").is_none());
        let mut other = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
        assert!(other.sealed().unwrap().budgets_to_take);
        other.edit_usage(|u| u.count("catalogs", 3)).unwrap();
        assert!(VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap().sealed().unwrap().budgets_to_take);
    }
}

#[cfg(test)]
mod abandon_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Default)]
    struct Records(AtomicBool);

    impl KeyStore for Records {
        fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
            Ok(None)
        }
        fn store(&self, _: &[u8]) -> Result<(), KeyStoreError> {
            Ok(())
        }
        fn delete(&self) -> Result<bool, KeyStoreError> {
            Ok(false)
        }
        fn abandon(&self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// After a failed write the items are put back only when the vault file
    /// is absent; a file that is there keeps them.
    #[test]
    fn abandon_only_when_the_vault_file_is_absent() {
        let d = tempfile::tempdir().unwrap();
        let ks = Records::default();
        abandon_if_absent(d.path(), &ks);
        assert!(ks.0.load(Ordering::SeqCst), "absent: put back");
        let ks = Records::default();
        std::fs::write(d.path().join(VAULT_FILE), b"x").unwrap();
        abandon_if_absent(d.path(), &ks);
        assert!(!ks.0.load(Ordering::SeqCst), "there: kept");
    }

    /// A handle on a vault with its own item never takes a header without that id (or with
    /// another id) at a reload, even under the same key: its writes would then name an item
    /// that is not the vault's. Only a vault of before takes the moved header.
    #[test]
    fn a_reload_never_takes_a_header_that_drops_or_changes_the_item_id() {
        let ring = crate::keystore::MemoryKeyRing::new();
        let ks = ring.store(crate::keystore::ACCOUNT);
        for other in [Header::KEY_STORE, Header::key_store_item([7; ITEM_LEN])] {
            let d = tempfile::tempdir().unwrap();
            let mut v = VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
            assert!(v.header.item.is_some());
            let mut next = v.plain.clone();
            next.generation += 1;
            let bytes = seal(&v.key, &other, &next).unwrap();
            write_atomic(d.path(), VAULT_FILE, &bytes).unwrap();
            assert!(matches!(v.reload_if_changed(), Err(VaultFileError::WrongKey)), "{:?}", other.item);
            assert!(v.header.item.is_some() && v.header != other);
        }
    }

    /// Taking `vault.lock` a second time on one thread (which would block for
    /// ever) is caught in debug builds instead.
    #[cfg(debug_assertions)]
    #[test]
    fn taking_the_vault_lock_twice_on_one_thread_is_caught() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _held = WriteLock::take(&dir).unwrap();
            let second = std::panic::catch_unwind(|| WriteLock::take(&dir).map(drop));
            let _ = tx.send(second.is_err());
        });
        let caught = rx.recv_timeout(std::time::Duration::from_secs(5));
        assert_eq!(caught, Ok(true), "a second take panics instead of blocking");
        // Another thread (another window, in tests) still takes it once the first is dropped.
        let _again = WriteLock::take(d.path()).unwrap();
    }
}

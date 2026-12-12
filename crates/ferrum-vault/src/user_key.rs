//! The user's key: a signing key that only the user can use (Windows Hello: a PIN, face or
//! fingerprint each time), so the vault key of a `key_kind` 3 vault ([`crate::vault_file`])
//! is never stored anywhere a program running as the user can read it. The vault key is
//! wrapped under a key derived from the signature of a random challenge
//! only a signature of the same credential over the same challenge unwraps
//! it, so the signature must be deterministic (an RSA PKCS#1 v1.5 signature is).
//!
//! [`WindowsHello`] (Windows only) is the real one, over `ferrum_platform::hello`.
//! [`FakeUserKey`] (every platform) signs with HMAC-SHA256 under a key it keeps per
//! credential: tests and scripted debug runs.
//!
//! Every call may block and show a Windows prompt: the vault service thread only. No error,
//! log line or `Debug` output carries a signature.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use zeroize::Zeroizing;

/// A credential's random id. Its name is `Ferrum Vault <32 hex digits>`.
pub type CredId = [u8; 16];
/// The challenge a credential signs to unwrap the vault key.
pub type Challenge = [u8; 32];

/// Where the user key lives, as Windows reports it when the credential is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hardware {
    /// In a TPM (Windows gave a key attestation).
    Tpm,
    /// Not in a TPM (Windows answered that attestation is not supported: a software key).
    Software,
    /// Windows did not say.
    Unknown,
}

impl Hardware {
    pub(crate) fn to_byte(self) -> u8 {
        match self {
            Hardware::Unknown => 0,
            Hardware::Tpm => 1,
            Hardware::Software => 2,
        }
    }

    pub(crate) fn from_byte(b: u8) -> Option<Hardware> {
        match b {
            0 => Some(Hardware::Unknown),
            1 => Some(Hardware::Tpm),
            2 => Some(Hardware::Software),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserKeyError {
    /// The user closed the prompt.
    Cancelled,
    /// Windows Hello is not set up or not offered here (why, in words).
    NotAvailable(String),
    /// The credential is gone (a PIN reset, another machine, deleted).
    NotFound,
    /// Anything else (in words, never a value).
    Failed(String),
}

impl fmt::Display for UserKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UserKeyError::Cancelled => f.write_str("Windows Hello was cancelled"),
            UserKeyError::NotAvailable(why) => write!(f, "Windows Hello is not available ({why})"),
            UserKeyError::NotFound => f.write_str("the vault's Windows Hello key is not on this computer any more"),
            UserKeyError::Failed(why) => write!(f, "Windows Hello failed ({why})"),
        }
    }
}

impl std::error::Error for UserKeyError {}

/// A key only the user can use. See the module docs.
pub trait UserKey: Send + Sync {
    /// Is it set up and offered here? `Ok(false)`: not set up (no PIN), or not offered.
    fn available(&self) -> Result<bool, UserKeyError>;
    /// Make a new credential named after `id` (refused when one exists). Asks the user.
    fn create(&self, id: &CredId) -> Result<Hardware, UserKeyError>;
    /// Sign `challenge` with the credential `id`. Asks the user.
    fn sign(&self, id: &CredId, challenge: &Challenge) -> Result<Zeroizing<Vec<u8>>, UserKeyError>;
    /// Delete the credential `id`. `Ok(false)`: there was none.
    fn delete(&self, id: &CredId) -> Result<bool, UserKeyError>;
    /// The credential's name for a log line.
    fn name(&self, id: &CredId) -> String {
        format!("\"{}\"", credential_name(id))
    }
}

/// `Ferrum Vault <32 hex digits of id>`.
pub fn credential_name(id: &CredId) -> String {
    let mut s = String::from("Ferrum Vault ");
    for b in id {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Windows Hello, through `ferrum_platform::hello` (Windows only).
#[cfg(windows)]
#[derive(Debug, Default)]
pub struct WindowsHello;

#[cfg(windows)]
impl UserKey for WindowsHello {
    fn available(&self) -> Result<bool, UserKeyError> {
        ferrum_platform::hello::available().map_err(from_platform)
    }
    fn create(&self, id: &CredId) -> Result<Hardware, UserKeyError> {
        ferrum_platform::hello::create(&credential_name(id))
            .map(|hw| match hw {
                ferrum_platform::hello::Hardware::Tpm => Hardware::Tpm,
                ferrum_platform::hello::Hardware::Software => Hardware::Software,
                ferrum_platform::hello::Hardware::Unknown => Hardware::Unknown,
            })
            .map_err(from_platform)
    }
    fn sign(&self, id: &CredId, challenge: &Challenge) -> Result<Zeroizing<Vec<u8>>, UserKeyError> {
        ferrum_platform::hello::sign(&credential_name(id), challenge).map_err(from_platform)
    }
    fn delete(&self, id: &CredId) -> Result<bool, UserKeyError> {
        ferrum_platform::hello::delete(&credential_name(id)).map_err(from_platform)
    }
}

#[cfg(windows)]
fn from_platform(e: ferrum_platform::hello::HelloError) -> UserKeyError {
    use ferrum_platform::hello::HelloError as H;
    match e {
        H::Cancelled => UserKeyError::Cancelled,
        H::NotAvailable(s) => UserKeyError::NotAvailable(s),
        H::NotFound => UserKeyError::NotFound,
        H::Failed(s) => UserKeyError::Failed(s),
    }
}

/// No user key on this platform: every call answers `NotAvailable`.
#[derive(Debug, Default)]
pub struct NoUserKey;

impl UserKey for NoUserKey {
    fn available(&self) -> Result<bool, UserKeyError> {
        Ok(false)
    }
    fn create(&self, _: &CredId) -> Result<Hardware, UserKeyError> {
        Err(UserKeyError::NotAvailable("Windows Hello is offered on Windows only".into()))
    }
    fn sign(&self, _: &CredId, _: &Challenge) -> Result<Zeroizing<Vec<u8>>, UserKeyError> {
        Err(UserKeyError::NotAvailable("Windows Hello is offered on Windows only".into()))
    }
    fn delete(&self, _: &CredId) -> Result<bool, UserKeyError> {
        Ok(false)
    }
}

/// A user key for tests and scripted debug runs: each credential is a random HMAC-SHA256 key
/// kept in memory; a signature is HMAC(key, challenge), so the same credential and challenge
/// always sign the same. Switches make the next calls fail as Windows would.
#[derive(Default)]
pub struct FakeUserKey {
    creds: Mutex<BTreeMap<CredId, [u8; 32]>>,
    state: Mutex<FakeState>,
    signs: AtomicUsize,
    creates: AtomicUsize,
}

#[derive(Default)]
struct FakeState {
    unavailable: bool,
    cancel_next: bool,
    fail_create: bool,
    fail_delete: bool,
    hardware: Option<Hardware>,
}

impl fmt::Debug for FakeUserKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FakeUserKey {{ credentials: {} }}", self.creds.lock().unwrap_or_else(|e| e.into_inner()).len())
    }
}

impl FakeUserKey {
    pub fn new() -> Self {
        Self::default()
    }
    fn st(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// Windows Hello is not set up.
    pub fn set_unavailable(&self, on: bool) {
        self.st().unavailable = on;
    }
    /// The next `create` or `sign` answers `Cancelled` (once).
    pub fn cancel_next(&self) {
        self.st().cancel_next = true;
    }
    pub fn fail_create(&self, on: bool) {
        self.st().fail_create = on;
    }
    pub fn fail_delete(&self, on: bool) {
        self.st().fail_delete = on;
    }
    /// What `create` reports (default: `Tpm`).
    pub fn set_hardware(&self, hw: Hardware) {
        self.st().hardware = Some(hw);
    }
    /// Lose every credential (a PIN reset, another machine).
    pub fn forget_all(&self) {
        self.creds.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    pub fn credentials(&self) -> usize {
        self.creds.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
    pub fn has(&self, id: &CredId) -> bool {
        self.creds.lock().unwrap_or_else(|e| e.into_inner()).contains_key(id)
    }
    /// The ids of the credentials there.
    pub fn ids(&self) -> Vec<CredId> {
        self.creds.lock().unwrap_or_else(|e| e.into_inner()).keys().copied().collect()
    }
    pub fn signs(&self) -> usize {
        self.signs.load(Ordering::SeqCst)
    }
    pub fn creates(&self) -> usize {
        self.creates.load(Ordering::SeqCst)
    }
    fn take_cancel(&self) -> bool {
        std::mem::take(&mut self.st().cancel_next)
    }
}

impl UserKey for FakeUserKey {
    fn available(&self) -> Result<bool, UserKeyError> {
        Ok(!self.st().unavailable)
    }
    fn create(&self, id: &CredId) -> Result<Hardware, UserKeyError> {
        if self.st().unavailable {
            return Err(UserKeyError::NotAvailable("not set up (fake)".into()));
        }
        if self.take_cancel() {
            return Err(UserKeyError::Cancelled);
        }
        if self.st().fail_create {
            return Err(UserKeyError::Failed("create failed (fake)".into()));
        }
        let mut creds = self.creds.lock().unwrap_or_else(|e| e.into_inner());
        if creds.contains_key(id) {
            return Err(UserKeyError::Failed("a credential of that name exists".into()));
        }
        let mut k = [0u8; 32];
        getrandom::fill(&mut k).map_err(|e| UserKeyError::Failed(format!("no random numbers: {e}")))?;
        creds.insert(*id, k);
        self.creates.fetch_add(1, Ordering::SeqCst);
        Ok(self.st().hardware.unwrap_or(Hardware::Tpm))
    }
    fn sign(&self, id: &CredId, challenge: &Challenge) -> Result<Zeroizing<Vec<u8>>, UserKeyError> {
        self.signs.fetch_add(1, Ordering::SeqCst);
        if self.st().unavailable {
            return Err(UserKeyError::NotAvailable("not set up (fake)".into()));
        }
        if self.take_cancel() {
            return Err(UserKeyError::Cancelled);
        }
        let creds = self.creds.lock().unwrap_or_else(|e| e.into_inner());
        let Some(k) = creds.get(id) else { return Err(UserKeyError::NotFound) };
        let tag = ring::hmac::sign(&ring::hmac::Key::new(ring::hmac::HMAC_SHA256, k), challenge);
        Ok(Zeroizing::new(tag.as_ref().to_vec()))
    }
    fn delete(&self, id: &CredId) -> Result<bool, UserKeyError> {
        if self.st().fail_delete {
            return Err(UserKeyError::Failed("delete failed (fake)".into()));
        }
        Ok(self.creds.lock().unwrap_or_else(|e| e.into_inner()).remove(id).is_some())
    }
}

/// The user key this build offers: Windows Hello on Windows, none elsewhere.
pub fn system() -> std::sync::Arc<dyn UserKey> {
    #[cfg(windows)]
    {
        std::sync::Arc::new(WindowsHello)
    }
    #[cfg(not(windows))]
    {
        std::sync::Arc::new(NoUserKey)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fake_signature_is_the_same_for_the_same_challenge_and_differs_by_credential() {
        let k = FakeUserKey::new();
        let (a, b) = ([1u8; 16], [2u8; 16]);
        k.create(&a).unwrap();
        k.create(&b).unwrap();
        let c = [7u8; 32];
        assert_eq!(&k.sign(&a, &c).unwrap()[..], &k.sign(&a, &c).unwrap()[..]);
        assert_ne!(&k.sign(&a, &c).unwrap()[..], &k.sign(&b, &c).unwrap()[..]);
        assert_ne!(&k.sign(&a, &c).unwrap()[..], &k.sign(&a, &[8u8; 32]).unwrap()[..]);
    }

    #[test]
    fn a_forgotten_credential_is_not_found_and_cancel_is_once() {
        let k = FakeUserKey::new();
        let a = [1u8; 16];
        k.create(&a).unwrap();
        k.cancel_next();
        assert_eq!(k.sign(&a, &[0; 32]).unwrap_err(), UserKeyError::Cancelled);
        assert!(k.sign(&a, &[0; 32]).is_ok());
        k.forget_all();
        assert_eq!(k.sign(&a, &[0; 32]).unwrap_err(), UserKeyError::NotFound);
        assert!(k.create(&a).is_ok(), "a new credential of the same name after the loss");
    }

    #[test]
    fn the_name_is_ferrum_vault_and_hex() {
        let id = [0xab; 16];
        assert_eq!(credential_name(&id), format!("Ferrum Vault {}", "ab".repeat(16)));
    }
}

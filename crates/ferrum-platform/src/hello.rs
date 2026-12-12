//! Windows Hello (the Vault's 5.7 user key): a key credential of the WinRT
//! `KeyCredentialManager`, made, used and deleted by name. Making one and signing with it show
//! the Windows Hello prompt (PIN, face or fingerprint). Every call blocks until Windows answers
//! (the prompt included): the vault service thread only, never the UI thread.
//!
//! The signature is RSA PKCS#1 v1.5 over SHA-256, so the same credential signing the same bytes
//! gives the same signature (the vault relies on it; `examples/hello_check.rs` checks it). No signature is
//! logged; errors carry Windows' text, never a value.
//!
//! Making and signing bring the prompt in front of Ferrum while it shows (Windows opens it under a
//! desktop program's window): `crate::hello_front`.

use windows::Security::Credentials::{KeyCredential, KeyCredentialAttestationStatus, KeyCredentialCreationOption, KeyCredentialManager, KeyCredentialStatus};
use windows::Security::Cryptography::CryptographicBuffer;
use windows::core::{Array, HSTRING};
use zeroize::Zeroizing;

use crate::hello_front;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hardware {
    Tpm,
    Software,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelloError {
    Cancelled,
    NotAvailable(String),
    NotFound,
    Failed(String),
}

fn failed(what: &str, e: windows::core::Error) -> HelloError {
    HelloError::Failed(format!("{what}: {}", e.message()))
}

fn from_status(what: &str, s: KeyCredentialStatus) -> HelloError {
    match s {
        KeyCredentialStatus::UserCanceled | KeyCredentialStatus::UserPrefersPassword => HelloError::Cancelled,
        KeyCredentialStatus::NotFound => HelloError::NotFound,
        KeyCredentialStatus::SecurityDeviceLocked => HelloError::Failed(format!("{what}: the security device is locked (too many tries); wait and try again")),
        KeyCredentialStatus::CredentialAlreadyExists => HelloError::Failed(format!("{what}: a Windows Hello key of that name exists")),
        other => HelloError::Failed(format!("{what}: Windows answered status {}", other.0)),
    }
}

/// Run `request` (one that shows the Windows Hello prompt and blocks until it is answered) while a
/// helper thread brings the prompt in front of Ferrum: Windows opens it under a desktop program's
/// window (see `crate::hello_front`). The helper stops as soon as `request` returns (or panics).
fn with_prompt_in_front<T>(request: impl FnOnce() -> T) -> T {
    let (done, rx) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|s| {
        // A failed spawn only loses the help: the request runs all the same.
        let _ = std::thread::Builder::new()
            .name("ferrum-hello-front".into())
            .spawn_scoped(s, move || hello_front::keep_in_front(&rx, hello_front::Schedule::PROMPT, prompt_window, raise));
        let out = request();
        drop(done);
        out
    })
}

/// The Windows Hello prompt's window, when one is showing. Its class is the one Windows gives the
/// credential prompt (Chromium's Windows Hello code looks for the same).
fn prompt_window() -> Option<windows_sys::Win32::Foundation::HWND> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, IsWindowVisible};
    let class: Vec<u16> = "Credential Dialog Xaml Host".encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `class` is a NUL-terminated UTF-16 string alive for the call; a null title matches any.
    let h = unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
    // SAFETY: a window handle found just now (the call fails harmlessly if it is gone).
    (!h.is_null() && unsafe { IsWindowVisible(h) } != 0).then_some(h)
}

/// Bring `h` to the front. Ferrum is the foreground program when the user starts the request,
/// which is what lets it hand the foreground to the prompt.
fn raise(h: windows_sys::Win32::Foundation::HWND) -> bool {
    // SAFETY: a window handle found just now (the call fails harmlessly if it is gone).
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(h) != 0 }
}

/// Is Windows Hello set up (a PIN at least)?
pub fn available() -> Result<bool, HelloError> {
    KeyCredentialManager::IsSupportedAsync().and_then(|op| op.join()).map_err(|e| failed("IsSupportedAsync", e))
}

fn hardware_of(cred: &KeyCredential) -> Hardware {
    // NotSupported: the key is not in a TPM (a software key). Anything else says nothing.
    match cred.GetAttestationAsync().and_then(|op| op.join()).and_then(|r| r.Status()) {
        Ok(KeyCredentialAttestationStatus::Success) => Hardware::Tpm,
        Ok(KeyCredentialAttestationStatus::NotSupported) => Hardware::Software,
        _ => Hardware::Unknown,
    }
}

/// Make the credential `name` (refused when it exists). Shows the Windows Hello prompt.
pub fn create(name: &str) -> Result<Hardware, HelloError> {
    if !available()? {
        return Err(HelloError::NotAvailable("Windows Hello is not set up".into()));
    }
    let r = with_prompt_in_front(|| KeyCredentialManager::RequestCreateAsync(&HSTRING::from(name), KeyCredentialCreationOption::FailIfExists).and_then(|op| op.join()))
        .map_err(|e| failed("RequestCreateAsync", e))?;
    let s = r.Status().map_err(|e| failed("RequestCreateAsync", e))?;
    if s != KeyCredentialStatus::Success {
        return Err(from_status("RequestCreateAsync", s));
    }
    let cred = r.Credential().map_err(|e| failed("RequestCreateAsync", e))?;
    Ok(hardware_of(&cred))
}

fn open(name: &str) -> Result<KeyCredential, HelloError> {
    let r = KeyCredentialManager::OpenAsync(&HSTRING::from(name)).and_then(|op| op.join()).map_err(|e| failed("OpenAsync", e))?;
    let s = r.Status().map_err(|e| failed("OpenAsync", e))?;
    if s != KeyCredentialStatus::Success {
        return Err(from_status("OpenAsync", s));
    }
    r.Credential().map_err(|e| failed("OpenAsync", e))
}

/// Sign `data` with the credential `name`. Shows the Windows Hello prompt.
pub fn sign(name: &str, data: &[u8]) -> Result<Zeroizing<Vec<u8>>, HelloError> {
    let cred = open(name)?;
    let buf = CryptographicBuffer::CreateFromByteArray(data).map_err(|e| failed("CreateFromByteArray", e))?;
    let r = with_prompt_in_front(|| cred.RequestSignAsync(&buf).and_then(|op| op.join())).map_err(|e| failed("RequestSignAsync", e))?;
    let s = r.Status().map_err(|e| failed("RequestSignAsync", e))?;
    if s != KeyCredentialStatus::Success {
        return Err(from_status("RequestSignAsync", s));
    }
    let out = r.Result().map_err(|e| failed("RequestSignAsync", e))?;
    let mut bytes = Array::<u8>::new();
    CryptographicBuffer::CopyToByteArray(&out, &mut bytes).map_err(|e| failed("CopyToByteArray", e))?;
    let sig = Zeroizing::new(bytes[..].to_vec());
    // the Array's copy: overwritten before it is freed
    for b in bytes.iter_mut() {
        *b = 0;
    }
    if sig.is_empty() {
        return Err(HelloError::Failed("RequestSignAsync: an empty signature".into()));
    }
    Ok(sig)
}

/// Delete the credential `name`. `Ok(false)`: there was none.
pub fn delete(name: &str) -> Result<bool, HelloError> {
    match open(name) {
        Err(HelloError::NotFound) => return Ok(false),
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    KeyCredentialManager::DeleteAsync(&HSTRING::from(name)).and_then(|op| op.join()).map_err(|e| failed("DeleteAsync", e))?;
    Ok(true)
}

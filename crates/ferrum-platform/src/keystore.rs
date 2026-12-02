//! The one item Ferrum keeps in the OS credential store: the key
//! of the vault file, service `Ferrum Vault`. Feature `keystore`. (A development build of
//! before the rename to Vault kept it under the service `Ferrum Connections`; the vault
//! moves it. This module only reads, writes and deletes by name.)
//!
//! * Windows: Credential Manager, `CredReadW` / `CredWriteW` / `CredDeleteW`, type
//!   `CRED_TYPE_GENERIC`, persist `CRED_PERSIST_LOCAL_MACHINE`, target name
//!   `<service>/<account>`. The blob the API hands back is wiped before `CredFree`.
//! * macOS: a generic password in the login keychain (`security-framework`).
//! * Linux and other Unix: the Secret Service (default collection, attributes `service` and
//!   `account`) only when the `keystore-secret-service` feature is on; it is off in every
//!   shipped build (the vendored libdbus is AFL-2.1 OR GPL-2.0-or-later), so these systems
//!   answer [`Error::Unavailable`] and the caller uses the passphrase vault.
//!
//! Every call blocks (a D-Bus round trip, a Keychain prompt): call it on a service thread,
//! never on the UI thread. The values handed back are plain `Vec<u8>`; the caller wipes them.

use std::fmt;

/// Why a key-store call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// There is no usable store on this system (no Secret Service, no session bus, a
    /// dismissed unlock prompt, a build without a backend). The caller falls back to the
    /// passphrase vault.
    Unavailable(String),
    /// The store answered with an error.
    Failed(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unavailable(s) => write!(f, "no system keyring: {s}"),
            Error::Failed(s) => write!(f, "the system keyring failed: {s}"),
        }
    }
}

impl std::error::Error for Error {}

/// The item's value, or `None` when there is no such item.
pub fn read(service: &str, account: &str) -> Result<Option<Vec<u8>>, Error> {
    imp::read(service, account)
}

/// Create or replace the item.
pub fn write(service: &str, account: &str, secret: &[u8]) -> Result<(), Error> {
    imp::write(service, account, secret)
}

/// Delete the item; `Ok(false)` when there was none.
pub fn delete(service: &str, account: &str) -> Result<bool, Error> {
    imp::delete(service, account)
}

/// Does this build have a key-store backend for this OS at all? (`false` on Linux without
/// the `keystore-secret-service` feature: the passphrase vault is the only form there.)
pub const HAS_BACKEND: bool = cfg!(any(windows, target_os = "macos", feature = "keystore-secret-service"));

#[cfg(windows)]
mod imp {
    use super::Error;
    use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, FILETIME, GetLastError};
    use windows_sys::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn target(service: &str, account: &str) -> Vec<u16> {
        wide(&format!("{service}/{account}"))
    }

    pub fn read(service: &str, account: &str) -> Result<Option<Vec<u8>>, Error> {
        let name = target(service, account);
        let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `name` is a NUL-terminated UTF-16 string that outlives the call; `cred`
        // receives a buffer the API allocates, freed below with CredFree.
        let ok = unsafe { CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred) };
        if ok == 0 {
            // SAFETY: no preconditions.
            let err = unsafe { GetLastError() };
            return if err == ERROR_NOT_FOUND { Ok(None) } else { Err(Error::Failed(format!("CredReadW failed (error {err})"))) };
        }
        // SAFETY: on success `cred` points to a valid CREDENTIALW whose blob holds
        // `CredentialBlobSize` bytes (or is null when the size is 0).
        let value = unsafe {
            let c = &*cred;
            let n = c.CredentialBlobSize as usize;
            let v = if n == 0 || c.CredentialBlob.is_null() {
                Vec::new()
            } else {
                let blob = std::slice::from_raw_parts_mut(c.CredentialBlob, n);
                let v = blob.to_vec();
                // Wipe the API's copy before it goes back to the heap.
                for b in blob.iter_mut() {
                    std::ptr::write_volatile(b, 0);
                }
                v
            };
            CredFree(cred as *const _);
            v
        };
        Ok(Some(value))
    }

    pub fn write(service: &str, account: &str, secret: &[u8]) -> Result<(), Error> {
        let name = target(service, account);
        let user = wide(account);
        let comment = wide("Key of Ferrum's vault");
        let mut blob = secret.to_vec();
        let cred = CREDENTIALW {
            Flags: 0,
            Type: CRED_TYPE_GENERIC,
            TargetName: name.as_ptr() as *mut u16,
            Comment: comment.as_ptr() as *mut u16,
            LastWritten: FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 },
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: std::ptr::null_mut(),
            TargetAlias: std::ptr::null_mut(),
            UserName: user.as_ptr() as *mut u16,
        };
        // SAFETY: every pointer in `cred` points to a live buffer of this frame; the API
        // copies what it needs and keeps no pointer.
        let ok = unsafe { CredWriteW(&cred, 0) };
        for b in blob.iter_mut() {
            // SAFETY: a valid, aligned byte of our own buffer.
            unsafe { std::ptr::write_volatile(b, 0) };
        }
        if ok == 0 {
            // SAFETY: no preconditions.
            let err = unsafe { GetLastError() };
            return Err(Error::Failed(format!("CredWriteW failed (error {err})")));
        }
        Ok(())
    }

    pub fn delete(service: &str, account: &str) -> Result<bool, Error> {
        let name = target(service, account);
        // SAFETY: `name` is a NUL-terminated UTF-16 string that outlives the call.
        let ok = unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok == 0 {
            // SAFETY: no preconditions.
            let err = unsafe { GetLastError() };
            return if err == ERROR_NOT_FOUND { Ok(false) } else { Err(Error::Failed(format!("CredDeleteW failed (error {err})"))) };
        }
        Ok(true)
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::Error;
    use security_framework::passwords::{delete_generic_password, get_generic_password, set_generic_password};

    // errSecItemNotFound
    const NOT_FOUND: i32 = -25300;
    // errSecNoSuchKeychain, errSecNotAvailable, errSecInteractionNotAllowed
    const UNAVAILABLE: [i32; 3] = [-25294, -25291, -25308];

    fn map(e: security_framework::base::Error) -> Error {
        if UNAVAILABLE.contains(&e.code()) {
            Error::Unavailable(e.to_string())
        } else {
            Error::Failed(e.to_string())
        }
    }

    pub fn read(service: &str, account: &str) -> Result<Option<Vec<u8>>, Error> {
        match get_generic_password(service, account) {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.code() == NOT_FOUND => Ok(None),
            Err(e) => Err(map(e)),
        }
    }

    pub fn write(service: &str, account: &str, secret: &[u8]) -> Result<(), Error> {
        set_generic_password(service, account, secret).map_err(map)
    }

    pub fn delete(service: &str, account: &str) -> Result<bool, Error> {
        match delete_generic_password(service, account) {
            Ok(()) => Ok(true),
            Err(e) if e.code() == NOT_FOUND => Ok(false),
            Err(e) => Err(map(e)),
        }
    }
}

#[cfg(all(unix, not(target_os = "macos"), feature = "keystore-secret-service"))]
mod imp {
    use super::Error;
    use dbus_secret_service::{EncryptionType, Error as SsError, SecretService};
    use std::collections::HashMap;
    use std::time::Duration;

    /// The Secret Service gets 5 s to answer.
    const LIMIT: Duration = Duration::from_secs(5);

    fn map(e: SsError) -> Error {
        match e {
            SsError::Unavailable | SsError::Prompt | SsError::Locked => Error::Unavailable(e.to_string()),
            SsError::Dbus(ref d) if d.name().is_some_and(|n| n.contains("ServiceUnknown") || n.contains("Timeout") || n.contains("NoServer") || n.contains("Disconnected")) => {
                Error::Unavailable(e.to_string())
            }
            other => Error::Failed(other.to_string()),
        }
    }

    fn connect() -> Result<SecretService, Error> {
        SecretService::connect_with_connection_timeout(EncryptionType::Dh, LIMIT).map_err(map)
    }

    fn attrs<'a>(service: &'a str, account: &'a str) -> HashMap<&'a str, &'a str> {
        HashMap::from([("service", service), ("account", account)])
    }

    pub fn read(service: &str, account: &str) -> Result<Option<Vec<u8>>, Error> {
        let ss = connect()?;
        let items = ss.search_items(attrs(service, account)).map_err(map)?;
        let item = match items.unlocked.first() {
            Some(i) => i,
            None => match items.locked.first() {
                Some(i) => {
                    i.unlock().map_err(map)?;
                    i
                }
                None => return Ok(None),
            },
        };
        item.get_secret().map(Some).map_err(map)
    }

    pub fn write(service: &str, account: &str, secret: &[u8]) -> Result<(), Error> {
        let ss = connect()?;
        let coll = ss.get_default_collection().map_err(map)?;
        coll.ensure_unlocked().map_err(map)?;
        coll.create_item(&format!("{service} ({account})"), attrs(service, account), secret, true, "text/plain")
            .map(|_| ())
            .map_err(map)
    }

    pub fn delete(service: &str, account: &str) -> Result<bool, Error> {
        let ss = connect()?;
        let items = ss.search_items(attrs(service, account)).map_err(map)?;
        let mut any = false;
        for i in items.unlocked.iter().chain(items.locked.iter()) {
            i.delete().map_err(map)?;
            any = true;
        }
        Ok(any)
    }
}

#[cfg(all(unix, not(target_os = "macos"), not(feature = "keystore-secret-service")))]
mod imp {
    use super::Error;

    const WHY: &str = "this build has no Secret Service client; protect the vault with a passphrase";

    pub fn read(_service: &str, _account: &str) -> Result<Option<Vec<u8>>, Error> {
        Err(Error::Unavailable(WHY.into()))
    }

    pub fn write(_service: &str, _account: &str, _secret: &[u8]) -> Result<(), Error> {
        Err(Error::Unavailable(WHY.into()))
    }

    pub fn delete(_service: &str, _account: &str) -> Result<bool, Error> {
        Err(Error::Unavailable(WHY.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(unix, not(target_os = "macos"), not(feature = "keystore-secret-service")))]
    #[test]
    fn linux_without_secret_service_is_unavailable() {
        const { assert!(!HAS_BACKEND) };
        assert!(matches!(read("Ferrum Vault test", "a"), Err(Error::Unavailable(_))));
        assert!(matches!(write("Ferrum Vault test", "a", b"x"), Err(Error::Unavailable(_))));
        assert!(matches!(delete("Ferrum Vault test", "a"), Err(Error::Unavailable(_))));
    }

    /// The real store of this OS: write, read back, replace, delete. Touches the user's
    /// credential store, so it runs only on request: `cargo test -p ferrum-platform
    /// --features keystore -- --ignored real_store`.
    #[test]
    #[ignore]
    fn real_store_round_trip() {
        let (svc, acc) = ("Ferrum Vault test", "round-trip-v1");
        let _ = delete(svc, acc);
        assert_eq!(read(svc, acc).unwrap(), None);
        write(svc, acc, b"first value").unwrap();
        assert_eq!(read(svc, acc).unwrap().as_deref(), Some(&b"first value"[..]));
        write(svc, acc, b"second value").unwrap();
        assert_eq!(read(svc, acc).unwrap().as_deref(), Some(&b"second value"[..]));
        assert!(delete(svc, acc).unwrap());
        assert_eq!(read(svc, acc).unwrap(), None);
        assert!(!delete(svc, acc).unwrap());
    }
}

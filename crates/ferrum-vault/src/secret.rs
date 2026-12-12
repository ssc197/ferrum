//! Secret values and the interface through which the rest of Vault reads them.
//!
//! This is the one interface between the vault and the request engine and
//! masker: the engine never sees the vault's file, its key or its JSON, only
//! [`SecretSource`].
//!
//! * [`SecretValue`]: one secret, held in a buffer that is wiped when dropped. It has no
//!   `Display` and no `Serialize`; its `Debug` prints the length only. [`SecretValue::expose`]
//!   is the single way to the bytes and is meant for the moment a request is built.
//! * [`SecretId`]: the vault id of a secret: `conn:<reference>#<field>`
//!   for a connection field, `mcp:<name>` for an MCP token. Not secret.
//! * [`SecretSource`]: what the engine and the masker need: one value by id, every value
//!   (current and previous) for the mask, and a generation that changes on every vault
//!   change (the masker is rebuilt when it does).

use std::collections::BTreeMap;
use std::fmt;

use zeroize::Zeroizing;

use crate::model::Reference;

/// One secret value; wiped on drop. See the module docs.
#[derive(Clone, Default)]
pub struct SecretValue(Zeroizing<String>);

impl SecretValue {
    /// Take ownership of `s` (no copy is made; the buffer is wiped when this is dropped).
    pub fn new(s: String) -> Self {
        SecretValue(Zeroizing::new(s))
    }

    /// Copy `s` into a new wiped-on-drop buffer.
    pub fn from_str_copy(s: &str) -> Self {
        let mut b = String::with_capacity(s.len());
        b.push_str(s);
        SecretValue::new(b)
    }

    /// The value itself. Use it only to build a request, an environment or a mask, and do
    /// not keep copies.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Length in bytes (shown in the UI as "set · 43 characters").
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Equality without an early exit on the first differing byte.
    pub fn ct_eq(&self, other: &SecretValue) -> bool {
        let (a, b) = (self.0.as_bytes(), other.0.as_bytes());
        if a.len() != b.len() {
            return false;
        }
        a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SecretValue(•••, {} bytes)", self.0.len())
    }
}

/// Why a value cannot be stored as a secret.
pub fn check_secret_value(v: &str) -> Result<(), String> {
    if v.len() < 8 {
        return Err("too short to be kept out of responses safely (at least 8 characters)".into());
    }
    if v.len() > 4096 {
        return Err("too long (at most 4096 bytes)".into());
    }
    if v.chars().any(|c| c.is_control()) {
        return Err("contains a control character".into());
    }
    Ok(())
}

/// The vault id of a secret. See the module docs.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SecretId(String);

impl SecretId {
    /// `conn:<reference>#<field>`.
    pub fn conn(reference: &Reference, field: &str) -> Self {
        SecretId(format!("conn:{reference}#{field}"))
    }

    /// `mcp:<name>` (`[a-z][a-z0-9-]{0,63}`).
    pub fn mcp(name: &str) -> Result<Self, String> {
        let ok = name.len() <= 64
            && name.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
            && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if ok { Ok(SecretId(format!("mcp:{name}"))) } else { Err(format!("'{name}' is not a valid token name")) }
    }

    /// Parse an id as stored in the vault.
    pub fn parse(s: &str) -> Result<Self, String> {
        if let Some(name) = s.strip_prefix("mcp:") {
            return SecretId::mcp(name);
        }
        if let Some(rest) = s.strip_prefix("conn:") {
            let (r, field) = rest.rsplit_once('#').ok_or_else(|| format!("'{s}' has no field"))?;
            let reference = Reference::parse(r).map_err(|e| e.to_string())?;
            crate::model::check_field_name(field).map_err(|e| e.to_string())?;
            return Ok(SecretId::conn(&reference, field));
        }
        Err(format!("'{s}' is not a vault id"))
    }

    /// An id read back from the vault file as it is: a newer Ferrum may have written a kind
    /// this one does not know, and it must survive a rewrite.
    pub(crate) fn from_stored(s: String) -> Self {
        SecretId(s)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The connection reference and field of a `conn:` id.
    pub fn conn_parts(&self) -> Option<(&str, &str)> {
        self.0.strip_prefix("conn:")?.rsplit_once('#')
    }

    /// What a masked occurrence is replaced by:
    /// `[masked:<reference>#<field>]` or `[masked:mcp:<name>]`.
    pub fn mask_label(&self) -> String {
        match self.0.strip_prefix("conn:") {
            Some(rest) => format!("[masked:{rest}]"),
            None => format!("[masked:{}]", self.0),
        }
    }
}

impl fmt::Display for SecretId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for SecretId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SecretId({})", self.0)
    }
}

/// Read access to the vault's secrets, for the request engine and the masker. See
/// the module docs. Implemented by [`crate::vault_file::VaultFile`] (an unlocked vault) and by
/// [`MemorySecrets`] (tests).
pub trait SecretSource {
    /// Changes whenever any secret changes (the vault's generation).
    fn generation(&self) -> u64;

    /// The current value of `id`.
    fn secret(&self, id: &SecretId) -> Option<SecretValue>;

    /// Every value the masker must catch: for each id its current value and, when kept, its
    /// previous one (a replaced key may still be valid at the service).
    fn for_each_secret(&self, f: &mut dyn FnMut(&SecretId, &SecretValue));

    /// Where the keys of `reference` may be sent: no default,
    /// every source decides.
    fn bound(&self, reference: &str) -> Bound;
}

/// [`SecretSource::bound`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Bound {
    /// The source does not bind keys to an address (a test source).
    NotBound,
    /// The keys go to this base URL only (normalised, `seal::normalise_base`): the sealed
    /// instance's effective base against the sealed template.
    Sealed { base: String },
    /// The copy is not readable or does not hold the instance: no key may be sent.
    Unsealed,
}

/// A [`SecretSource`] held in memory (tests, and the fakes).
#[derive(Default, Debug, Clone)]
pub struct MemorySecrets {
    pub generation: u64,
    pub values: BTreeMap<SecretId, SecretValue>,
}

impl MemorySecrets {
    pub fn insert(&mut self, id: SecretId, value: &str) {
        self.values.insert(id, SecretValue::from_str_copy(value));
        self.generation += 1;
    }
}

impl SecretSource for MemorySecrets {
    fn generation(&self) -> u64 {
        self.generation
    }
    fn secret(&self, id: &SecretId) -> Option<SecretValue> {
        self.values.get(id).cloned()
    }
    fn for_each_secret(&self, f: &mut dyn FnMut(&SecretId, &SecretValue)) {
        for (k, v) in &self.values {
            f(k, v);
        }
    }
    fn bound(&self, _reference: &str) -> Bound {
        Bound::NotBound
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_prints_the_value() {
        let v = SecretValue::from_str_copy("canary-7c1e-secret");
        let d = format!("{v:?}");
        assert!(!d.contains("canary"), "{d}");
        assert!(d.contains("18 bytes"), "{d}");
        let mut m = MemorySecrets::default();
        m.insert(SecretId::mcp("github").unwrap(), "canary-7c1e-secret");
        assert!(!format!("{m:?}").contains("canary"));
    }

    #[test]
    fn ids_and_mask_labels() {
        let r = Reference::parse("loremapi/catalog/stage").unwrap();
        let id = SecretId::conn(&r, "public_key");
        assert_eq!(id.as_str(), "conn:loremapi/catalog/stage#public_key");
        assert_eq!(id.mask_label(), "[masked:loremapi/catalog/stage#public_key]");
        assert_eq!(id.conn_parts(), Some(("loremapi/catalog/stage", "public_key")));
        assert_eq!(SecretId::parse(id.as_str()).unwrap(), id);
        let m = SecretId::mcp("github").unwrap();
        assert_eq!(m.mask_label(), "[masked:mcp:github]");
        assert!(SecretId::mcp("Git").is_err());
        assert!(SecretId::parse("conn:loremapi/Catalog/stage#k").is_err());
        assert!(SecretId::parse("other").is_err());
    }

    #[test]
    fn secret_value_rules() {
        assert!(check_secret_value("1234567").is_err());
        assert!(check_secret_value("12345678").is_ok());
        assert!(check_secret_value(&"a".repeat(4096)).is_ok());
        assert!(check_secret_value(&"a".repeat(4097)).is_err());
        assert!(check_secret_value("12345678\n").is_err());
        assert!(SecretValue::from_str_copy("abcdefgh").ct_eq(&SecretValue::from_str_copy("abcdefgh")));
        assert!(!SecretValue::from_str_copy("abcdefgh").ct_eq(&SecretValue::from_str_copy("abcdefgi")));
    }
}

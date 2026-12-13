//! Ferrum Vault, headless: API keys and MCP tokens, encrypted.
//!
//! The data: [`model`] (templates × projects × environments, names, rules, notes,
//! folder switches), [`secret`] (secret values and [`secret::SecretSource`], the interface
//! the request engine reads secrets through), [`vault_file`] (the encrypted file, its key in the
//! OS store or from a passphrase), [`keystore`] (the OS store behind a trait), [`store`]
//! (the JSON files under `<config>/vault/`), [`import`] (CSV / TSV, JSON and `.env`
//! parsers with a preview that never shows a value).
//!
//! The request engine: [`engine`] (the URL rule, the request, HTTP, masking, limits; it reads
//! secrets through [`secret::SecretSource`]), [`log`] (the per-connection call log) and
//! [`fake_http`] (the test server).
//!
//! The service: [`service`] (the background thread the app talks to: it owns the files,
//! the vault and the engine, takes commands and sends secret-free snapshots).
//!
//! The agent side: [`openapi`] (the reduced OpenAPI document: JSON only, bounded, `$ref`s
//! resolved within a byte budget, stored privately), [`hub`] (the `ferrum` MCP server as a
//! pure state machine: initialize, tools/list, strict argument checks), [`seal`] (the
//! copy of the security model sealed inside `vault.bin`, and the drift of the files from it),
//! [`hub_tools`] (`list_connections` and `describe_connection` against the sealed copy).

pub mod curl;
pub mod endpoint;
pub mod engine;
pub mod fake_http;
pub mod filter;
pub mod hub;
pub mod hub_tools;
pub mod import;
pub mod keystore;
pub mod log;
pub mod model;
pub mod openapi;
pub mod propose;
pub mod recovery;
pub mod seal;
pub mod secret;
pub mod service;
pub mod store;
pub mod usage;
pub mod user_key;
pub mod vault_file;

/// Today's date in UTC as `YYYY-MM-DD` (the "changed" dates of fields and secrets).
pub fn today_utc() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

/// The proleptic Gregorian date of a day number (days since 1970-01-01).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    #[test]
    fn civil_dates() {
        assert_eq!(super::civil_from_days(0), (1970, 1, 1));
        assert_eq!(super::civil_from_days(20_423), (2025, 12, 1));
        assert_eq!(super::civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(super::today_utc().len(), 10);
    }
}

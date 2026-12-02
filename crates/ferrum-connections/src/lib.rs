//! Ferrum Connections, headless: the API keys and MCP tokens vault.
//!
//! The data: [`model`] (templates × projects × environments, names, rules, notes,
//! folder switches), [`secret`] (secret values and [`secret::SecretSource`], the interface
//! the request engine reads secrets through), [`vault`] (the encrypted file, its key in the
//! OS store or from a passphrase), [`keystore`] (the OS store behind a trait), [`store`]
//! (the JSON files under `<config>/connections/`), [`import`] (CSV / TSV, JSON and `.env`
//! parsers with a preview that never shows a value).

pub mod keystore;
pub mod model;
pub mod secret;
pub mod vault;

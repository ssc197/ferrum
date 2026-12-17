//! Ferrum optional components, headless: the manifest of the files Ferrum may download and
//! then run or load, the streaming SHA-256 that checks them, the places they come from, the
//! store they are kept in and the thread that downloads them.

pub mod fake_release;
pub mod fetch;
pub mod hash;
pub mod install;
pub mod lsp;
pub mod manifest;
pub mod rules;
pub mod source;
pub mod store;

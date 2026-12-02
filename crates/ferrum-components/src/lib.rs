//! Ferrum optional components, headless: the manifest of the files Ferrum may download and
//! then run or load, the streaming SHA-256 that checks them, and the places they come from.

pub mod hash;
pub mod manifest;
pub mod source;
pub mod store;

//! Ferrum Connections, headless.
//!
//! [`engine`] (the URL rule, the request, HTTP, masking, limits)
//! and [`log`] (the per-connection call log). The vault, the model and the import parsers

pub mod engine;
pub mod fake_http;
pub mod log;

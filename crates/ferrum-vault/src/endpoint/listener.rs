//! The loopback listener of the local endpoint: one accept
//!
//! `http` sets no write deadline, so the listener sets
//! a write timeout on every accepted socket, and calls `read_body` once per request.

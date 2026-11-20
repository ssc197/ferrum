//! The native Claude Code bridge: state-machine unit tests (compiled from the module
//! itself) and end-to-end runs against the fake `claude` (`src/bin/fake_claude.rs`)
//! through a small in-test stand-in for the bridge seam.
//!
//! Until the seam's `bridge/mod.rs` exists the module is compiled here through `#[path]`.
#![allow(dead_code)]

#[path = "../src/bridge/claude.rs"]
mod claude;

//! The fake `claude` of `ferrum-agent` (`crates/ferrum-agent/src/bin/fake_claude.rs`), built
//! as a binary of this crate too so the app's integration tests can put it on PATH as
//! `claude` (`CARGO_BIN_EXE_ferrum-fake-claude`). Same source, not a copy.

#[path = "../../../ferrum-agent/src/bin/fake_claude.rs"]
mod fake;

fn main() {
    fake::main();
}

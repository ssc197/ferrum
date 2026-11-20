//! The fake `codex app-server` of `ferrum-agent` (`crates/ferrum-agent/src/bin/fake_codex.rs`),
//! built as a binary of this crate too so the app's integration tests can put it on PATH as
//! `codex` (`CARGO_BIN_EXE_ferrum-fake-codex`). Same source, not a copy.

#[path = "../../../ferrum-agent/src/bin/fake_codex.rs"]
mod fake;

fn main() {
    fake::main();
}

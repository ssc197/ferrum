//! The fake MCP stdio server of `ferrum-agent` (`crates/ferrum-agent/src/bin/fake_mcp.rs`),
//! built as a binary of this crate too for the app's integration tests
//! (`CARGO_BIN_EXE_ferrum-fake-mcp`). Same source, not a copy.

#[path = "../../../ferrum-agent/src/bin/fake_mcp.rs"]
mod fake;

fn main() {
    fake::main();
}

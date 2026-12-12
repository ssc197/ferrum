//! The scriptable fake ACP agent of `ferrum-agent` (`crates/ferrum-agent/src/bin/
//! fake_acp_agent.rs`), built as a binary of this crate too so the app's integration tests
//! can find it (`CARGO_BIN_EXE_ferrum-fake-acp-agent`). Same source, not a copy.

#[path = "../../../ferrum-agent/src/bin/fake_acp_agent.rs"]
mod fake;

fn main() {
    fake::main();
}

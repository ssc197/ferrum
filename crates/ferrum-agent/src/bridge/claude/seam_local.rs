//! LOCAL stand-in for the bridge seam's types (`bridge/mod.rs`, owned by the seam).
//! When the seam lands, `claude.rs`
//! switches its `use self::seam_local::*` to `use super::*` and this file goes away.

use std::ffi::OsString;
use std::path::PathBuf;

/// A child process of a bridge, named by the bridge.
pub type ChildId = u32;

#[derive(Clone, Debug, PartialEq)]
pub enum BridgeOut {
    /// A complete ACP JSON-RPC message for Ferrum's client.
    ToClient(serde_json::Value),
    /// One native line (no newline) for the single agent process.
    ToAgent(String),
    /// The connection cannot continue.
    Fatal(String),
    /// Start a child process.
    Spawn { child: ChildId, spec: LaunchSpec },
    /// One line (no newline) for a child's stdin.
    ToChild { child: ChildId, line: String },
    /// Close a child's stdin (it exits); the seam kills its tree after a grace period.
    CloseChild { child: ChildId },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// Variables set on top of the inherited environment.
    pub env: Vec<(OsString, OsString)>,
    pub cwd: Option<PathBuf>,
}

pub trait Bridge: Send {
    fn on_start(&mut self) -> Vec<BridgeOut>;
    /// One ACP JSON-RPC message from Ferrum's client.
    fn on_client(&mut self, msg: serde_json::Value) -> Vec<BridgeOut>;
    /// One stdout line of the single agent process.
    fn on_agent_line(&mut self, line: &str) -> Vec<BridgeOut>;
    fn on_agent_exit(&mut self, code: Option<i32>) -> Vec<BridgeOut>;
    fn on_child_line(&mut self, child: ChildId, line: &str) -> Vec<BridgeOut> {
        let _ = child;
        self.on_agent_line(line)
    }
    fn on_child_exit(&mut self, child: ChildId, code: Option<i32>) -> Vec<BridgeOut> {
        let _ = child;
        self.on_agent_exit(code)
    }
    fn on_child_spawn_failed(&mut self, child: ChildId, error: String) -> Vec<BridgeOut> {
        let _ = child;
        vec![BridgeOut::Fatal(error)]
    }
}

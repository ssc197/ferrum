//! The Codex bridge (`codex app-server`). Work in progress.

use std::path::Path;

use super::{Bridge, BridgeOptions, BridgeOut, LaunchSpec};

/// `codex app-server`.
pub fn launch(program: &Path) -> LaunchSpec {
    LaunchSpec { program: program.to_path_buf(), args: vec!["app-server".into()], env: vec![], cwd: None }
}

pub struct CodexBridge {
    inner: super::Unavailable,
}

impl CodexBridge {
    pub fn new(_opts: &BridgeOptions) -> CodexBridge {
        CodexBridge { inner: super::Unavailable("the Codex bridge is not finished".into()) }
    }
}

impl Bridge for CodexBridge {
    fn on_start(&mut self) -> Vec<BridgeOut> {
        self.inner.on_start()
    }
    fn on_client(&mut self, msg: serde_json::Value) -> Vec<BridgeOut> {
        self.inner.on_client(msg)
    }
    fn on_agent_line(&mut self, line: &str) -> Vec<BridgeOut> {
        self.inner.on_agent_line(line)
    }
    fn on_agent_exit(&mut self, code: Option<i32>) -> Vec<BridgeOut> {
        self.inner.on_agent_exit(code)
    }
}

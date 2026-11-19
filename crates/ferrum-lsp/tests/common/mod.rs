#![allow(dead_code)]
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use ferrum_lsp::lsp_types::Uri;
use ferrum_lsp::{LspClient, LspEvent, RequestId, ServerConfig, Waker};
use serde_json::{json, Value};

pub const TIMEOUT: Duration = Duration::from_secs(20);

pub fn fake_bin() -> String {
    env!("CARGO_BIN_EXE_fake-lsp-server").to_string()
}

pub fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

pub fn fake_config(env: &[(&str, &str)]) -> ServerConfig {
    ServerConfig {
        command: fake_bin(),
        env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<HashMap<_, _>>(),
        language_ids: vec!["fake".into()],
        ..Default::default()
    }
}

pub fn waker() -> (Waker, Receiver<()>) {
    let (tx, rx): (Sender<()>, Receiver<()>) = crossbeam_channel::unbounded();
    (Arc::new(move || {
        let _ = tx.send(());
    }), rx)
}

/// A `file://` URI for a Unix-style test path (`/tmp/a.rs`); on Windows the same path on
/// drive `C:` (`C:/tmp/a.rs`), which is never touched on disk by these tests.
pub fn uri(path: &str) -> Uri {
    let p = if cfg!(windows) && path.starts_with('/') { format!("C:{path}") } else { path.to_string() };
    ferrum_lsp::uri::path_to_uri(std::path::Path::new(&p)).unwrap()
}

pub struct Tc {
    pub client: LspClient,
    pub rx: Receiver<()>,
    pub buf: Vec<LspEvent>,
}

impl Tc {
    pub fn start(env: &[(&str, &str)]) -> Tc {
        Self::start_with(fake_config(env))
    }

    pub fn start_with(cfg: ServerConfig) -> Tc {
        let (w, rx) = waker();
        let client = LspClient::start(cfg, root(), w).expect("start");
        Tc { client, rx, buf: Vec::new() }
    }

    /// Wait (deadline, no fixed sleeps) for an event for which `f` returns Some.
    pub fn wait<T>(&mut self, mut f: impl FnMut(&LspEvent) -> Option<T>) -> T {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            self.buf.extend(self.client.poll());
            if let Some(i) = self.buf.iter().position(|e| f(e).is_some()) {
                let e = self.buf.remove(i);
                return f(&e).unwrap();
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            assert!(!rem.is_zero(), "timed out waiting for event; buffered: {:?}", self.buf);
            let _ = self.rx.recv_timeout(rem);
        }
    }

    pub fn wait_init(&mut self) {
        self.wait(|e| matches!(e, LspEvent::Initialized { .. }).then_some(()));
    }

    pub fn response(&mut self, id: RequestId) -> Result<Value, ferrum_lsp::ResponseError> {
        self.wait(|e| match e {
            LspEvent::Response { id: i, result, .. } if *i == id => Some(result.clone()),
            _ => None,
        })
    }

    pub fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.client.request_raw(method, params);
        self.response(id).expect("request failed")
    }

    pub fn script(&mut self, actions: Value) {
        let r = self.call("fake/script", json!({ "actions": actions }));
        assert_eq!(r, json!("done"));
    }

    pub fn received(&mut self) -> Vec<Value> {
        self.call("fake/received", Value::Null).as_array().unwrap().clone()
    }

    pub fn received_method(&mut self, method: &str) -> Vec<Value> {
        self.received().into_iter().filter(|m| m["method"] == method).collect()
    }
}

mod common;

#[allow(unused_imports)]
use ferrum_lsp::Requests as _;
use common::*;
use ferrum_lsp::client::{decode_result, is_not_found, range_change};
use ferrum_lsp::lsp_types::request::{Completion, HoverRequest};
use ferrum_lsp::lsp_types::{
    CompletionResponse, DiagnosticSeverity, Position, Range, TextDocumentSyncKind,
};
use ferrum_lsp::{error_codes, LspClient, LspEvent, PositionEncoding, ProgressUpdate, ServerConfig};
use serde_json::{json, Value};

#[test]
fn handshake_and_capabilities() {
    let mut t = Tc::start(&[]);
    let (caps, info) = t.wait(|e| match e {
        LspEvent::Initialized { capabilities, server_info } => Some((capabilities.clone(), server_info.clone())),
        _ => None,
    });
    assert!(caps.hover_provider.is_some());
    assert_eq!(info.unwrap().name, "fake");
    assert!(t.client.is_ready() && t.client.is_alive());
    assert_eq!(t.client.sync_kind(), TextDocumentSyncKind::INCREMENTAL);
    assert_eq!(t.client.position_encoding(), PositionEncoding::Utf16);

    let recv = t.received();
    assert_eq!(recv[0]["method"], "initialize");
    let p = &recv[0]["params"];
    assert_eq!(p["rootUri"], ferrum_lsp::uri::path_to_uri(&root()).unwrap().as_str());
    assert_eq!(p["workspaceFolders"][0]["uri"], p["rootUri"]);
    let c = &p["capabilities"];
    assert_eq!(c["textDocument"]["completion"]["completionItem"]["snippetSupport"], true);
    assert_eq!(c["workspace"]["didChangeWatchedFiles"]["dynamicRegistration"], true);
    assert_eq!(c["window"]["workDoneProgress"], true);
    assert_eq!(c["textDocument"]["publishDiagnostics"]["relatedInformation"], true);
    assert_eq!(c["general"]["positionEncodings"], json!(["utf-16"]));
    assert_eq!(recv[1]["method"], "initialized");
}

#[test]
fn utf8_encoding_negotiation() {
    let mut cfg = fake_config(&[("FAKE_LSP_CAPS", r#"{"positionEncoding":"utf-8"}"#)]);
    cfg.allow_utf8_positions = true;
    let mut t = Tc::start_with(cfg);
    t.wait_init();
    assert_eq!(t.client.position_encoding(), PositionEncoding::Utf8);
    let recv = t.received();
    assert_eq!(recv[0]["params"]["capabilities"]["general"]["positionEncodings"], json!(["utf-8", "utf-16"]));
}

#[test]
fn requests_are_queued_until_initialized_and_correlated() {
    let mut t = Tc::start(&[]);
    // issued immediately, before the handshake can possibly be complete
    let ids: Vec<_> = (0..20).map(|i| (i, t.client.request_raw("fake/echo", json!({"n": i})))).collect();
    // answers may only be consumed in any order; check each by id
    for (i, id) in ids.into_iter().rev() {
        assert_eq!(t.response(id).unwrap(), json!({"n": i}));
    }
    // the initialize request is always first on the wire
    let recv = t.received();
    assert_eq!(recv[0]["method"], "initialize");
    assert_eq!(recv[1]["method"], "initialized");
}

#[test]
fn typed_convenience_and_decode() {
    let mut t = Tc::start(&[]);
    let u = uri("/tmp/x.rs");
    let id = t.client.hover(&u, Position::new(3, 4));
    let r = t.response(id).unwrap();
    assert_eq!(r["method"], "textDocument/hover");
    assert_eq!(r["params"]["position"], json!({"line":3,"character":4}));
    assert_eq!(r["params"]["textDocument"]["uri"], u.as_str());
    // decode of an echo is not a Hover -> error, but must not panic
    let res: Result<Value, _> = Ok(json!({"contents": "hi"}));
    let hov = decode_result::<HoverRequest>(&res).unwrap().unwrap();
    assert!(matches!(hov.contents, ferrum_lsp::lsp_types::HoverContents::Scalar(_)));
    let res: Result<Value, _> = Ok(json!([{"label": "a"}]));
    assert!(matches!(decode_result::<Completion>(&res).unwrap(), Some(CompletionResponse::Array(_))));
    let err: Result<Value, _> = Err(ferrum_lsp::ResponseError { code: 1, message: "m".into(), data: None });
    assert!(decode_result::<HoverRequest>(&err).is_err());
    let _ = t.client.references(&u, Position::new(0, 0), true);
}

#[test]
fn cancel_sends_notification_and_emits_event() {
    let mut t = Tc::start(&[]);
    let id = t.client.request_raw("fake/hang", Value::Null);
    assert!(t.client.is_pending(id));
    assert!(t.client.cancel(id));
    assert!(!t.client.cancel(id));
    let got = t.wait(|e| match e {
        LspEvent::Cancelled { id: i, method } if *i == id => Some(method.clone()),
        _ => None,
    });
    assert_eq!(got, "fake/hang");
    let c = t.received_method("$/cancelRequest");
    assert_eq!(c.len(), 1);
    assert_eq!(c[0]["params"]["id"], id.0);
    // the server's late -32800 reply is swallowed
    assert!(!t.buf.iter().any(|e| matches!(e, LspEvent::Response { id: i, .. } if *i == id)));
}

#[test]
fn newer_request_supersedes_older_same_doc() {
    let mut t = Tc::start(&[]);
    let a = uri("/tmp/a.rs");
    let b = uri("/tmp/b.rs");
    let c1 = t.client.completion(&a, Position::new(0, 1));
    let other_doc = t.client.completion(&b, Position::new(0, 1));
    let c2 = t.client.completion(&a, Position::new(0, 2));
    let h = t.client.hover(&a, Position::new(0, 2)); // different kind: not superseded
    assert_ne!(c1, c2);
    t.wait(|e| matches!(e, LspEvent::Cancelled { id, .. } if *id == c1).then_some(()));
    assert_eq!(t.response(c2).unwrap()["params"]["position"]["character"], 2);
    assert!(t.response(other_doc).is_ok());
    assert!(t.response(h).is_ok());
    let cancels = t.received_method("$/cancelRequest");
    assert_eq!(cancels.len(), 1);
    assert_eq!(cancels[0]["params"]["id"], c1.0);
}

#[test]
fn diagnostics_event_and_store() {
    let mut t = Tc::start(&[]);
    let u = uri("/tmp/dir with space/é.rs");
    let diag = json!({
        "range": {"start": {"line": 1, "character": 2}, "end": {"line": 1, "character": 5}},
        "severity": 1, "message": "boom 日本語", "source": "fake", "tags": [1],
        "relatedInformation": [{"location": {"uri": "file:///tmp/r.rs",
            "range": {"start": {"line":0,"character":0},"end":{"line":0,"character":1}}}, "message": "related"}]
    });
    t.script(json!([{"send": {"jsonrpc":"2.0","method":"textDocument/publishDiagnostics",
        "params": {"uri": u.as_str(), "version": 7, "diagnostics": [diag]}}}]));
    let (ev_uri, version, ds) = t.wait(|e| match e {
        LspEvent::Diagnostics { uri, version, diagnostics } => Some((uri.clone(), *version, diagnostics.clone())),
        _ => None,
    });
    assert_eq!(ev_uri, u);
    assert_eq!(version, Some(7));
    assert_eq!(ds[0].severity, Some(DiagnosticSeverity::ERROR));
    assert_eq!(ds[0].message, "boom 日本語");
    assert_eq!(ds[0].related_information.as_ref().unwrap().len(), 1);
    assert_eq!(t.client.diagnostics(&u).len(), 1);
    // lookup tolerant to percent-encoding spelling
    let alt = ferrum_lsp::uri::parse_uri(if cfg!(windows) { "file:///C:/tmp/dir%20with%20space/%C3%A9.rs" } else { "file:///tmp/dir%20with%20space/%C3%A9.rs" }).unwrap();
    assert_eq!(t.client.diagnostics(&alt).len(), 1);
    assert_eq!(t.client.all_diagnostics().len(), 1);
    // clearing
    t.script(json!([{"send": {"jsonrpc":"2.0","method":"textDocument/publishDiagnostics",
        "params": {"uri": u.as_str(), "diagnostics": []}}}]));
    t.wait(|e| matches!(e, LspEvent::Diagnostics { diagnostics, .. } if diagnostics.is_empty()).then_some(()));
    assert!(t.client.diagnostics(&u).is_empty());
    assert!(t.client.all_diagnostics().is_empty());
}

#[test]
fn incremental_did_change_payload() {
    let mut t = Tc::start(&[]);
    let u = uri("/tmp/doc.rs");
    t.wait_init(); // once ready the full text is never requested for incremental servers
    t.client.did_open(&u, "rust", 1, "fn main() {}\n");
    let mut full_called = false;
    t.client.did_change(
        &u,
        2,
        vec![
            range_change(Range::new(Position::new(0, 3), Position::new(0, 7)), "start"),
            range_change(Range::new(Position::new(1, 0), Position::new(1, 0)), "😀"),
        ],
        || {
            full_called = true;
            String::new()
        },
    );
    assert!(!full_called);
    t.client.did_save(&u, Some("ignored"));
    t.client.did_close(&u);
    let recv = t.received();
    let methods: Vec<_> = recv.iter().map(|m| m["method"].as_str().unwrap_or("")).collect();
    assert_eq!(
        methods,
        ["initialize", "initialized", "textDocument/didOpen", "textDocument/didChange", "textDocument/didSave", "textDocument/didClose"]
    );
    let open = &recv[2]["params"]["textDocument"];
    assert_eq!(open["languageId"], "rust");
    assert_eq!(open["version"], 1);
    assert_eq!(open["text"], "fn main() {}\n");
    let ch = &recv[3]["params"];
    assert_eq!(ch["textDocument"], json!({"uri": uri("/tmp/doc.rs").as_str(), "version": 2}));
    assert_eq!(
        ch["contentChanges"],
        json!([
            {"range": {"start": {"line":0,"character":3}, "end": {"line":0,"character":7}}, "text": "start"},
            {"range": {"start": {"line":1,"character":0}, "end": {"line":1,"character":0}}, "text": "😀"}
        ])
    );
    // includeText false -> no text attached
    assert!(recv[4]["params"].get("text").is_none());
}

#[test]
fn full_sync_and_none_sync() {
    let mut t = Tc::start(&[("FAKE_LSP_CAPS", r#"{"textDocumentSync":1}"#)]);
    t.wait_init();
    assert_eq!(t.client.sync_kind(), TextDocumentSyncKind::FULL);
    let u = uri("/tmp/doc.rs");
    t.client.did_change(
        &u,
        3,
        vec![range_change(Range::new(Position::new(0, 0), Position::new(0, 1)), "x")],
        || "whole text".to_string(),
    );
    let c = t.received_method("textDocument/didChange");
    assert_eq!(c[0]["params"]["contentChanges"], json!([{"text": "whole text"}]));

    let mut t = Tc::start(&[("FAKE_LSP_CAPS", r#"{"textDocumentSync":0}"#)]);
    // sent while still starting: decided at flush time
    t.client.did_change(&u, 3, vec![], || "t".into());
    t.wait_init();
    assert!(t.received_method("textDocument/didChange").is_empty());
}

#[test]
fn full_sync_change_queued_before_init() {
    let mut t = Tc::start(&[("FAKE_LSP_CAPS", r#"{"textDocumentSync":1}"#)]);
    let u = uri("/tmp/q.rs");
    t.client.did_open(&u, "rust", 1, "a");
    t.client.did_change(&u, 2, vec![range_change(Range::default(), "b")], || "ab".into());
    t.wait_init();
    let c = t.received_method("textDocument/didChange");
    assert_eq!(c[0]["params"]["contentChanges"], json!([{"text": "ab"}]));
}

#[test]
fn crash_surfaces_event_and_fails_pending() {
    let mut t = Tc::start(&[]);
    t.wait_init();
    let hung = t.client.request_raw("fake/hang", Value::Null);
    let crash = t.client.request_raw("fake/crash", Value::Null);
    let code = t.wait(|e| match e {
        LspEvent::ServerExited { code, expected } => {
            assert!(!expected);
            Some(*code)
        }
        _ => None,
    });
    assert_eq!(code, Some(3));
    for id in [hung, crash] {
        let err = t.response(id).unwrap_err();
        assert_eq!(err.code, error_codes::SERVER_NOT_RUNNING);
    }
    assert!(!t.client.is_alive());
    // requests after death fail immediately, never panic or block
    let id = t.client.request_raw("fake/echo", Value::Null);
    assert_eq!(t.response(id).unwrap_err().code, error_codes::SERVER_NOT_RUNNING);
    t.client.did_open(&uri("/tmp/a"), "x", 1, "");
    t.client.did_change(&uri("/tmp/a"), 2, vec![], String::new);
}

#[test]
fn crash_during_initialize() {
    let mut t = Tc::start(&[("FAKE_LSP_ALWAYS_CRASH", "1")]);
    t.wait(|e| matches!(e, LspEvent::ServerExited { .. }).then_some(()));
    assert!(!t.client.is_alive());
}

#[test]
fn missing_binary_is_reported() {
    let (w, _rx) = waker();
    let cfg = ServerConfig { command: "definitely-not-a-real-binary-xyz".into(), ..Default::default() };
    let err = LspClient::start(cfg, root(), w).unwrap_err();
    assert!(is_not_found(&err), "{err:#}");
    // a bad root is a different error
    let (w, _rx) = waker();
    let err = LspClient::start(fake_config(&[]), "/definitely/not/a/dir".into(), w).unwrap_err();
    assert!(!is_not_found(&err));
}

#[test]
fn server_initiated_requests_are_answered() {
    let mut t = Tc::start(&[]);
    t.client.set_settings_silent(json!({"fake": {"opt": {"x": 1}, "name": "n"}, "other": true}));
    t.wait_init();
    let wf = json!({"globPattern": "**/*.rs", "kind": 7});
    t.script(json!([
        {"send": {"jsonrpc":"2.0","id":101,"method":"workspace/configuration",
            "params":{"items":[{"section":"fake.opt"},{"section":"fake.name"},{"section":"nope"},{}]}}},
        {"send": {"jsonrpc":"2.0","id":"s-102","method":"client/registerCapability",
            "params":{"registrations":[{"id":"w1","method":"workspace/didChangeWatchedFiles",
                "registerOptions":{"watchers":[wf]}}]}}},
        {"send": {"jsonrpc":"2.0","id":103,"method":"window/workDoneProgress/create","params":{"token":"t"}}},
        {"send": {"jsonrpc":"2.0","id":104,"method":"custom/unknown","params":{}}},
        {"send": {"jsonrpc":"2.0","method":"custom/unknownNotification","params":{}}},
        {"send": {"jsonrpc":"2.0","id":105,"method":"workspace/applyEdit",
            "params":{"label":"Rename","edit":{"changes":{"file:///tmp/a.rs":[
                {"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}},"newText":"z"}]}}}}},
        {"send": {"jsonrpc":"2.0","id":106,"method":"window/showMessageRequest",
            "params":{"type":3,"message":"pick","actions":[{"title":"Yes"},{"title":"No"}]}}},
        {"send": {"jsonrpc":"2.0","id":107,"method":"client/unregisterCapability",
            "params":{"unregisterations":[{"id":"w1","method":"workspace/didChangeWatchedFiles"}]}}}
    ]));
    let (id, watchers) = t.wait(|e| match e {
        LspEvent::WatchedFilesRegistered { id, watchers } => Some((id.clone(), watchers.clone())),
        _ => None,
    });
    assert_eq!(id, "w1");
    assert_eq!(watchers.len(), 1);
    t.wait(|e| matches!(e, LspEvent::WatchedFilesUnregistered { id } if id == "w1").then_some(()));
    let (req, label, edit) = t.wait(|e| match e {
        LspEvent::ApplyEdit { request, label, edit } => Some((request.clone(), label.clone(), edit.clone())),
        _ => None,
    });
    assert_eq!(label.as_deref(), Some("Rename"));
    assert_eq!(edit.changes.unwrap().len(), 1);
    t.client.respond_apply_edit(&req, true, None);
    let (req2, params) = t.wait(|e| match e {
        LspEvent::ShowMessageRequest { request, params } => Some((request.clone(), params.clone())),
        _ => None,
    });
    assert_eq!(params.actions.as_ref().unwrap().len(), 2);
    t.client.respond_show_message(&req2, params.actions.as_ref().unwrap().first());

    let recv = t.received();
    let reply = |id: Value| -> Value {
        recv.iter().find(|m| m.get("method").is_none() && m["id"] == id).cloned().unwrap_or_else(|| panic!("no reply to {id}"))
    };
    assert_eq!(reply(json!(101))["result"], json!([{"x": 1}, "n", null, {"fake": {"opt": {"x": 1}, "name": "n"}, "other": true}]));
    assert_eq!(reply(json!("s-102"))["result"], Value::Null);
    assert_eq!(reply(json!(103))["result"], Value::Null);
    assert_eq!(reply(json!(104))["error"]["code"], error_codes::METHOD_NOT_FOUND);
    assert_eq!(reply(json!(105))["result"], json!({"applied": true}));
    assert_eq!(reply(json!(106))["result"], json!({"title": "Yes"}));
    assert_eq!(reply(json!(107))["result"], Value::Null);
}

#[test]
fn progress_and_messages() {
    let mut t = Tc::start(&[]);
    t.wait_init();
    let n = |v: Value| json!({"jsonrpc":"2.0","method":"$/progress","params":v});
    t.script(json!([
        {"send": n(json!({"token":"tok","value":{"kind":"begin","title":"Indexing","message":"a","percentage":0,"cancellable":true}}))},
        {"send": n(json!({"token":"tok","value":{"kind":"report","message":"b","percentage":50}}))},
        {"send": n(json!({"token":7,"value":{"kind":"end","message":"done"}}))},
        {"send": {"jsonrpc":"2.0","method":"window/showMessage","params":{"type":2,"message":"careful"}}},
        {"send": {"jsonrpc":"2.0","method":"window/logMessage","params":{"type":4,"message":"dbg"}}}
    ]));
    let begin = t.wait(|e| match e {
        LspEvent::Progress { token, update } => Some((token.clone(), update.clone())),
        _ => None,
    });
    assert_eq!(
        begin,
        ("tok".into(), ProgressUpdate::Begin { title: "Indexing".into(), message: Some("a".into()), percentage: Some(0), cancellable: true })
    );
    let rep = t.wait(|e| match e {
        LspEvent::Progress { update: u @ ProgressUpdate::Report { .. }, .. } => Some(u.clone()),
        _ => None,
    });
    assert_eq!(rep, ProgressUpdate::Report { message: Some("b".into()), percentage: Some(50), cancellable: None });
    let (tok, end) = t.wait(|e| match e {
        LspEvent::Progress { token, update } => Some((token.clone(), update.clone())),
        _ => None,
    });
    assert_eq!((tok.as_str(), end), ("7", ProgressUpdate::End { message: Some("done".into()) }));
    let m = t.wait(|e| match e {
        LspEvent::ShowMessage { typ, message } => Some((*typ, message.clone())),
        _ => None,
    });
    assert_eq!(m, (ferrum_lsp::lsp_types::MessageType::WARNING, "careful".to_string()));
    t.wait(|e| matches!(e, LspEvent::LogMessage { message, .. } if message == "dbg").then_some(()));
}

fn diag_msg(text: &str) -> Value {
    json!({"jsonrpc":"2.0","method":"window/showMessage","params":{"type":3,"message":text}})
}

#[test]
fn framing_split_batched_unicode_and_extra_headers() {
    let mut t = Tc::start(&[]);
    t.wait_init();
    let text = "ünï 日本語 😀 end";
    let body = serde_json::to_string(&diag_msg("raw-header")).unwrap();
    t.script(json!([
        // header and body split into 3-byte pieces
        {"split": diag_msg(text), "chunk": 3},
        // three messages delivered in a single write
        {"batch": [diag_msg("b1"), diag_msg("b2"), diag_msg("b3 日本")]},
        // extra header, lower-case name, LF only line endings in a stray blank line before it
        {"raw": format!("\r\nContent-Type: application/vscode-jsonrpc; charset=utf-8\r\ncontent-length: {}\r\n\r\n{}", body.len(), body)}
    ]));
    let mut got = Vec::new();
    while got.len() < 5 {
        got.push(t.wait(|e| match e {
            LspEvent::ShowMessage { message, .. } => Some(message.clone()),
            _ => None,
        }));
    }
    assert_eq!(got, [text, "b1", "b2", "b3 日本", "raw-header"]);
    // connection still healthy afterwards
    assert_eq!(t.call("fake/echo", json!(1)), json!(1));
}

#[test]
fn slow_server_does_not_block_caller() {
    let t0 = std::time::Instant::now();
    let mut t = Tc::start(&[]);
    for i in 0..100 {
        t.client.request_raw("fake/echo", json!(i));
        t.client.notify_raw("custom/notify", json!({"i": i}));
    }
    assert!(t0.elapsed() < std::time::Duration::from_secs(2));
    t.wait_init();
}

#[test]
fn graceful_shutdown_runs_shutdown_then_exit() {
    let path = std::env::temp_dir().join(format!("ferrum-lsp-exit-{}-a", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut t = Tc::start(&[("FAKE_LSP_EXIT_FILE", path.to_str().unwrap())]);
    t.wait_init();
    t.client.shutdown_blocking(std::time::Duration::from_secs(10));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "clean");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn drop_shuts_down_in_background() {
    let path = std::env::temp_dir().join(format!("ferrum-lsp-exit-{}-b", std::process::id()));
    let _ = std::fs::remove_file(&path);
    {
        let mut t = Tc::start(&[("FAKE_LSP_EXIT_FILE", path.to_str().unwrap())]);
        t.wait_init();
    }
    let deadline = std::time::Instant::now() + TIMEOUT;
    while !path.exists() {
        assert!(std::time::Instant::now() < deadline, "server never exited");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // content is written before exit; allow the write to land
    while std::fs::read_to_string(&path).unwrap_or_default().is_empty() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "clean");
    let _ = std::fs::remove_file(&path);
}

#[cfg(unix)]
fn sh_config(script: &str) -> ServerConfig {
    ServerConfig {
        command: "sh".into(),
        args: vec!["-c".into(), script.into()],
        language_ids: vec!["fake".into()],
        ..Default::default()
    }
}

#[cfg(target_os = "linux")]
fn wait_for_pid_file(path: &std::path::Path) -> u32 {
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        if let Ok(s) = std::fs::read_to_string(path)
            && let Ok(pid) = s.trim().parse()
        {
            return pid;
        }
        assert!(std::time::Instant::now() < deadline, "pid file never written");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[cfg(unix)] // drives `sh`
#[test]
fn non_utf8_and_huge_stderr_lines_do_not_kill_the_server() {
    // The server dies of SIGPIPE (no exit code) if the client closes its stderr pipe.
    let script = "printf '\\377\\376\\n' >&2; sleep 0.2; \
        head -c 3000000 /dev/zero | tr '\\0' a >&2; echo >&2; \
        i=0; while [ $i -lt 500 ]; do printf '%080d\\n' 0 >&2 || exit 9; i=$((i+1)); done; exit 0";
    let mut t = Tc::start_with(sh_config(script));
    let code = t.wait(|e| match e {
        LspEvent::ServerExited { code, .. } => Some(*code),
        _ => None,
    });
    assert_eq!(code, Some(0), "server was killed by a closed stderr pipe");
}

#[cfg(target_os = "linux")]
#[test]
fn exit_detected_even_if_a_grandchild_holds_stdout() {
    let pidfile = std::env::temp_dir().join(format!("ferrum-lsp-gc-{}", std::process::id()));
    let _ = std::fs::remove_file(&pidfile);
    let script = format!("echo $$ > {}; sleep 8 & exit 3", pidfile.display());
    let mut t = Tc::start_with(sh_config(&script));
    // queued behind the (never answered) handshake; must fail once the server is gone
    let id = t.client.request_raw("x/y", Value::Null);
    let started = std::time::Instant::now();
    let (code, expected) = t.wait(|e| match e {
        LspEvent::ServerExited { code, expected } => Some((*code, *expected)),
        _ => None,
    });
    assert_eq!((code, expected), (Some(3), false));
    // the grandchild keeps stdout open for 8 s; exit must not wait for it
    assert!(started.elapsed() < std::time::Duration::from_secs(4), "exit detected late: {:?}", started.elapsed());
    assert_eq!(t.response(id).unwrap_err().code, error_codes::SERVER_NOT_RUNNING);
    assert!(!t.client.is_alive());
    // exactly one ServerExited
    std::thread::sleep(std::time::Duration::from_millis(700)); // negative check: let a duplicate surface
    t.buf.extend(t.client.poll());
    assert!(!t.buf.iter().any(|e| matches!(e, LspEvent::ServerExited { .. })), "{:?}", t.buf);
    // the child was reaped, not left as a zombie
    let pid = wait_for_pid_file(&pidfile);
    assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists(), "child not reaped");
    let _ = std::fs::remove_file(&pidfile);
}

#[test]
fn framing_violation_surfaces_error_and_kills_server() {
    for raw in ["Content-Length: 7x\r\n\r\n{\"a\":0}".to_string(), "a".repeat(200_000)] {
        let mut t = Tc::start(&[]);
        t.wait_init();
        let pending = t.client.request_raw("fake/script", json!({"actions": [{"raw": raw}]}));
        let msg = t.wait(|e| match e {
            LspEvent::Error(m) => Some(m.clone()),
            _ => None,
        });
        assert!(msg.contains("fake-lsp-server") || !msg.is_empty());
        let (code, expected) = t.wait(|e| match e {
            LspEvent::ServerExited { code, expected } => Some((*code, *expected)),
            _ => None,
        });
        assert!(!expected, "framing failure must count as a crash so the manager restarts");
        assert_ne!(code, Some(0));
        assert_eq!(t.response(pending).unwrap_err().code, error_codes::SERVER_NOT_RUNNING);
        assert!(!t.client.is_alive());
    }
}

/// Real server end-to-end; needs `rustup component add rust-analyzer`.
#[test]
#[ignore]
fn rust_analyzer_end_to_end() {
    let cfg = ServerConfig {
        command: "rust-analyzer".into(),
        language_ids: vec!["rust".into()],
        ..Default::default()
    };
    let mut t = Tc::start_with(cfg);
    t.wait_init();
    let p = root().join("src/lib.rs");
    let u = ferrum_lsp::uri::path_to_uri(&p).unwrap();
    let text = std::fs::read_to_string(&p).unwrap();
    t.client.did_open(&u, "rust", 1, &text);
    let id = t.client.document_symbol(&u);
    let r = t.response(id).unwrap();
    assert!(r.is_array());
}

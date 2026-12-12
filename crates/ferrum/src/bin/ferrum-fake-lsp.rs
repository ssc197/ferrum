//! Deterministic scripted language server for Ferrum's integration tests (not shipped
//! functionality; it only speaks enough LSP to drive the client).
//!
//! Configured by a JSON file named in `FERRUM_FAKE_LSP`:
//! ```json
//! { "caps": { ... merged into the default capabilities ... },
//!   "responses": { "textDocument/hover": {"result": ..., "delay_ms": 0} | [ ...one per call, last repeats ] },
//!   "on": { "textDocument/didOpen": [ {"send": <message>} | {"exit": 3} | {"exit_once": 3, "marker": "/tmp/x"} ] },
//!   "doc_dir": "/dir",   // reconstructed documents (from didOpen + didChange) are written here
//!   "log": "/file.jsonl" // every received message, one JSON per line
//! }
//! ```
//! In `send` messages and results, `$URI` becomes the triggering message's
//! `textDocument.uri`, `$ROOT` the workspace root URI and `"$VERSION"` (a JSON string)
//! the version the server has for that document (a number). Requests without a
//! configured response get `null`; a response `{"whole_document": {"trim": true} |
//! {"reindent": "  "} | {"replace": [[a, b]]}}` answers (formatting) with one edit replacing
//! the server's whole copy of the document by its transformed text. Documents are rebuilt by applying every `didChange`
//! exactly as the protocol says (UTF-16 ranges, sequential), so tests can compare them
//! with the editor buffer; protocol violations (non-increasing version, didOpen of an
//! open document, didChange / didClose of a document that is not open) are logged as
//! `{"fake_error": ...}`. A closed document's file is removed from `doc_dir`.
//!
//! Resource actions (entries of `on`), for the supervision tests: `{"alloc_mib": N}` allocates
//! and touches N MiB and holds it; `{"alloc_steps": {"mib", "steps", "interval_ms"}}` does so
//! step by step on a thread; `{"free": true}` releases everything held; `{"spin_ms": N}` burns
//! one core on a thread; `{"spawn_child_mib": N, "pid_file": path}` starts a child process of
//! this binary that holds N MiB (bounded to two minutes) and writes its pid. Any action may
//! carry `"once": path`: it runs only when that file does not exist yet, and creates it (so
//! a restarted server does not repeat it).

use ferrum_lsp::PositionEncoding;
use ferrum_lsp::edits::apply_edits;
use ferrum_lsp::lsp_types::{Range, TextEdit};
use ferrum_lsp::transport::{encode_message, read_message};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufReader, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Out = Arc<Mutex<std::io::Stdout>>;

static HELD: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

fn hold_mib(mib: usize) {
    let v = vec![0xA5u8; mib << 20]; // non-zero fill touches every page
    HELD.lock().unwrap_or_else(|e| e.into_inner()).push(v);
}

/// One log line, written with a single `write` (the log is opened append-only, so lines of
/// several servers sharing one log file never interleave).
fn log_line(f: &mut std::fs::File, line: &str) {
    let _ = f.write_all(format!("{line}\n").as_bytes());
}

fn write_msg(out: &Out, msg: &Value) {
    let bytes = encode_message(msg);
    if let Ok(mut o) = out.lock() {
        let _ = o.write_all(&bytes);
        let _ = o.flush();
    }
}

fn subst(v: &Value, uri: &str, root: &str, version: i64) -> Value {
    let s = v.to_string().replace("\"$VERSION\"", &version.to_string()).replace("$URI", uri).replace("$ROOT", root);
    serde_json::from_str(&s).unwrap_or(Value::Null)
}

fn default_caps() -> Value {
    json!({
        "textDocumentSync": {"openClose": true, "change": 2, "save": {"includeText": false}},
        "completionProvider": {"resolveProvider": true, "triggerCharacters": ["."]},
        "hoverProvider": true,
        "signatureHelpProvider": {"triggerCharacters": ["(", ","], "retriggerCharacters": [")"]},
        "definitionProvider": true,
        "typeDefinitionProvider": true,
        "implementationProvider": true,
        "declarationProvider": true,
        "referencesProvider": true,
        "documentSymbolProvider": true,
        "workspaceSymbolProvider": true,
        "renameProvider": {"prepareProvider": true},
        "documentFormattingProvider": true,
        "documentRangeFormattingProvider": true,
        "codeActionProvider": {"resolveProvider": true},
        "executeCommandProvider": {"commands": ["fake.command"]}
    })
}

fn uri_basename(uri: &str) -> String {
    let path = uri.rsplit('/').next().unwrap_or("doc");
    path.replace("%20", " ")
}

struct Doc {
    text: String,
    version: i64,
}

fn main() {
    if let Ok(m) = std::env::var("FAKE_LSP_CHILD_MIB") {
        hold_mib(m.parse().unwrap_or(1));
        // bounded so a failed test cannot leave it behind for long
        std::thread::sleep(Duration::from_secs(120));
        std::process::exit(0);
    }
    let cfg: Value = std::env::var("FERRUM_FAKE_LSP")
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}));
    let out: Out = Arc::new(Mutex::new(std::io::stdout()));
    let log_path = cfg["log"].as_str().map(str::to_owned);
    let doc_dir = cfg["doc_dir"].as_str().map(str::to_owned);
    let mut log = log_path.and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok());
    let mut counters: HashMap<String, usize> = HashMap::new();
    let mut docs: HashMap<String, Doc> = HashMap::new();
    let mut root = String::new();
    let mut next_id = 10_000i64;
    let stdin = std::io::stdin();
    let mut r = BufReader::new(stdin.lock());
    eprintln!("ferrum-fake-lsp started");
    loop {
        let msg = match read_message(&mut r) {
            Ok(Some(m)) => m,
            _ => std::process::exit(0),
        };
        if let Some(f) = log.as_mut() {
            log_line(f, &msg.to_string());
            let _ = f.flush();
        }
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("").to_string();
        let id = msg.get("id").cloned().filter(|v| !v.is_null());
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let uri = params["textDocument"]["uri"].as_str().unwrap_or("").to_string();
        match method.as_str() {
            "initialize" => {
                root = params["rootUri"].as_str().unwrap_or("").trim_end_matches('/').to_string();
                let mut caps = default_caps();
                if let Some(extra) = cfg["caps"].as_object() {
                    for (k, v) in extra {
                        caps[k] = v.clone();
                    }
                }
                write_msg(
                    &out,
                    &json!({"jsonrpc":"2.0","id":id,"result":{"capabilities":caps,"serverInfo":{"name":"ferrum-fake-lsp","version":"1"}}}),
                );
            }
            "shutdown" => write_msg(&out, &json!({"jsonrpc":"2.0","id":id,"result":null})),
            "exit" => std::process::exit(0),
            "textDocument/didOpen" => {
                let td = &params["textDocument"];
                if docs.contains_key(&uri)
                    && let Some(f) = log.as_mut()
                {
                    log_line(f, &json!({"fake_error": format!("didOpen of already open {uri}")}).to_string());
                }
                let d = Doc {
                    text: td["text"].as_str().unwrap_or("").to_string(),
                    version: td["version"].as_i64().unwrap_or(0),
                };
                if let Some(dir) = &doc_dir {
                    write_doc(dir, &uri, &d.text);
                }
                docs.insert(uri.clone(), d);
            }
            "textDocument/didChange" => {
                let version = params["textDocument"]["version"].as_i64().unwrap_or(0);
                if let Some(d) = docs.get_mut(&uri) {
                    if version <= d.version
                        && let Some(f) = log.as_mut()
                    {
                        log_line(f, &json!({"fake_error": format!("version {version} <= {}", d.version)}).to_string());
                    }
                    d.version = version;
                    for ch in params["contentChanges"].as_array().cloned().unwrap_or_default() {
                        let text = ch["text"].as_str().unwrap_or("").to_string();
                        match serde_json::from_value::<Range>(ch["range"].clone()) {
                            Ok(range) => {
                                let e = TextEdit { range, new_text: text };
                                match apply_edits(&d.text, &[e], PositionEncoding::Utf16) {
                                    Ok(t) => d.text = t,
                                    Err(err) => {
                                        if let Some(f) = log.as_mut() {
                                            log_line(f, &json!({"fake_error": err.to_string()}).to_string());
                                        }
                                    }
                                }
                            }
                            Err(_) => d.text = text,
                        }
                    }
                    if let Some(dir) = &doc_dir {
                        write_doc(dir, &uri, &d.text);
                    }
                } else if let Some(f) = log.as_mut() {
                    log_line(f, &json!({"fake_error": format!("didChange for unopened {uri}")}).to_string());
                }
            }
            "textDocument/didClose" => {
                if docs.remove(&uri).is_none() {
                    if let Some(f) = log.as_mut() {
                        log_line(f, &json!({"fake_error": format!("didClose of unopened {uri}")}).to_string());
                    }
                } else if let Some(dir) = &doc_dir {
                    let _ = std::fs::remove_file(format!("{dir}/{}", uri_basename(&uri)));
                }
            }
            _ => {}
        }
        let version = docs.get(&uri).map(|d| d.version).unwrap_or(0);
        // Scripted reactions.
        if let Some(actions) = cfg["on"][method.as_str()].as_array() {
            for a in actions {
                if let Some(marker) = a["once"].as_str() {
                    if std::path::Path::new(marker).exists() {
                        continue;
                    }
                    let _ = std::fs::write(marker, "ran");
                }
                resource_action(a);
                if let Some(ms) = a["delay_ms"].as_u64() {
                    std::thread::sleep(Duration::from_millis(ms));
                }
                if let Some(m) = a.get("send") {
                    let mut m = subst(m, &uri, &root, version);
                    if m.get("method").is_some() && m.get("id").is_some_and(|v| v == "auto") {
                        m["id"] = json!(next_id);
                        next_id += 1;
                    }
                    write_msg(&out, &m);
                }
                if let Some(c) = a["exit"].as_i64() {
                    std::process::exit(c as i32);
                }
                if let (Some(c), Some(marker)) = (a["exit_once"].as_i64(), a["marker"].as_str())
                    && !std::path::Path::new(marker).exists()
                {
                    let _ = std::fs::write(marker, "crashed");
                    std::process::exit(c as i32);
                }
            }
        }
        // Requests: scripted responses.
        if let Some(id) = id
            && !method.is_empty()
            && method != "initialize"
            && method != "shutdown"
        {
            let n = counters.entry(method.clone()).or_insert(0);
            let resp = match &cfg["responses"][method.as_str()] {
                Value::Array(list) if !list.is_empty() => list[(*n).min(list.len() - 1)].clone(),
                Value::Object(o) => Value::Object(o.clone()),
                _ => json!({"result": null}),
            };
            *n += 1;
            let mut reply = json!({"jsonrpc":"2.0","id":id});
            if let Some(e) = resp.get("error") {
                reply["error"] = e.clone();
            } else if let Some(mode) = resp.get("whole_document") {
                reply["result"] = whole_document(docs.get(&uri).map_or("", |d| d.text.as_str()), mode);
            } else {
                reply["result"] = subst(&resp["result"], &uri, &root, version);
            }
            match resp["delay_ms"].as_u64() {
                Some(ms) if ms > 0 => {
                    let out = out.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(ms));
                        write_msg(&out, &reply);
                    });
                }
                _ => write_msg(&out, &reply),
            }
        }
    }
}

fn resource_action(a: &Value) {
    if let Some(n) = a["alloc_mib"].as_u64() {
        hold_mib(n as usize);
    }
    if let Some(st) = a.get("alloc_steps") {
        let mib = st["mib"].as_u64().unwrap_or(1) as usize;
        let steps = st["steps"].as_u64().unwrap_or(1);
        let every = Duration::from_millis(st["interval_ms"].as_u64().unwrap_or(10));
        std::thread::spawn(move || {
            for _ in 0..steps {
                hold_mib(mib);
                std::thread::sleep(every);
            }
        });
    }
    if a["free"].as_bool() == Some(true) {
        HELD.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    if let Some(ms) = a["spin_ms"].as_u64() {
        std::thread::spawn(move || {
            let end = std::time::Instant::now() + Duration::from_millis(ms);
            let mut x = 1u64;
            while std::time::Instant::now() < end {
                for _ in 0..10_000 {
                    x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                }
                std::hint::black_box(x);
            }
        });
    }
    if let Some(n) = a["spawn_child_mib"].as_u64()
        && let Ok(exe) = std::env::current_exe()
    {
        let child = std::process::Command::new(exe)
            .env("FAKE_LSP_CHILD_MIB", n.to_string())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        if let Ok(child) = child {
            if let Some(f) = a["pid_file"].as_str() {
                let _ = std::fs::write(f, child.id().to_string());
            }
            std::mem::forget(child); // never waited: the tree owner kills it
        }
    }
}

/// A formatter that answers with ONE edit replacing the whole document (as many real
/// formatters do) with `text` transformed by `mode`: `{"trim": true}` strips trailing
/// spaces / tabs of every line, `{"reindent": "  "}` prefixes every non-empty line,
/// `{"replace": [[from, to], ...]}` replaces substrings (applied in order, after the rest).
fn whole_document(text: &str, mode: &Value) -> Value {
    let mut out: String = text
        .split_inclusive('\n')
        .map(|l| {
            let (body, nl) = l.strip_suffix('\n').map_or((l, ""), |b| (b, "\n"));
            let body = if mode["trim"].as_bool() == Some(true) { body.trim_end_matches([' ', '\t']) } else { body };
            match mode["reindent"].as_str() {
                Some(ind) if !body.is_empty() => format!("{ind}{body}{nl}"),
                _ => format!("{body}{nl}"),
            }
        })
        .collect();
    for pair in mode["replace"].as_array().into_iter().flatten() {
        if let (Some(a), Some(b)) = (pair[0].as_str(), pair[1].as_str()) {
            out = out.replace(a, b);
        }
    }
    let line = text.matches('\n').count();
    let last = text.rsplit('\n').next().unwrap_or("");
    let character: usize = last.chars().map(char::len_utf16).sum();
    json!([{ "range": {"start": {"line": 0, "character": 0}, "end": {"line": line, "character": character}}, "newText": out }])
}

fn write_doc(dir: &str, uri: &str, text: &str) {
    let name = uri_basename(uri);
    let tmp = format!("{dir}/.{name}.tmp");
    let dst = format!("{dir}/{name}");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, &dst);
    }
}

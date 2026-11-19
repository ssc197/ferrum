//! Scripted fake language server used by the integration tests.
//!
//! Behaviour:
//! * `initialize` -> capabilities (default sync: incremental; `FAKE_LSP_CAPS` JSON is merged in)
//! * `FAKE_LSP_ALWAYS_CRASH=1`: exit(3) on `initialize`
//! * `fake/echo` -> params; `fake/received` -> every message received so far
//! * `fake/hang` -> never answers, except `$/cancelRequest` makes it answer with -32800
//! * `fake/script {actions:[..]}` -> runs actions then answers `"done"`:
//!   `{send: msg}`, `{batch: [msg..]}` (one write), `{split: msg, chunk: n}` (byte-wise
//!   drip), `{raw: "bytes"}`, `{exit: code}`
//! * `fake/crash` -> exit(3)
//! * `FAKE_LSP_EXIT_FILE=path`: on `exit`, writes `clean` (after shutdown) or `dirty`
//! * any other request -> `{method, params}`
//!
//! Resource modes (for the supervision tests):
//! * `fake/alloc {mib}` -> allocates and touches `mib` MiB, holds it, answers `"ok"`
//! * `fake/alloc_steps {mib, steps, interval_ms}` -> same in a background thread, step by step
//! * `fake/free` -> releases everything held
//! * `fake/spin {ms}` -> burns one core in a background thread for `ms` (answers at once)
//! * `fake/spawn_child {mib, detach}` -> spawns a child process of this binary that allocates
//!   `mib` MiB and sleeps (at most 120 s); `detach` puts it in its own process group so only a
//!   walk of the process tree finds it; answers `{pid}`
//! * `fake/pid` -> `{pid}`
//! * `FAKE_LSP_CHILD_EXE=path`: `fake/spawn_child` runs that executable (a copy of this binary
//!   under another name, e.g. `rustc`) instead of itself, to test build-tool classification
//! * `FAKE_LSP_CHILD_MIB=n` (internal): run as the allocating child described above

use std::io::{self, BufReader, Write};

use ferrum_lsp::transport::{encode_message, read_message};
use serde_json::{json, Value};

fn write_raw<W: Write + ?Sized>(out: &mut W, bytes: &[u8]) {
    let _ = out.write_all(bytes);
    let _ = out.flush();
}

fn send(out: &mut impl Write, msg: &Value) {
    write_raw(out, &encode_message(msg));
}

static HELD: std::sync::Mutex<Vec<Vec<u8>>> = std::sync::Mutex::new(Vec::new());

fn hold_mib(mib: usize) {
    let v = vec![0xA5u8; mib << 20]; // non-zero fill touches every page
    HELD.lock().unwrap_or_else(|e| e.into_inner()).push(v);
}

fn child_main(mib: usize) -> ! {
    hold_mib(mib);
    // bounded so a failed test cannot leave it behind for long
    std::thread::sleep(std::time::Duration::from_secs(120));
    std::process::exit(0)
}

fn main() {
    if let Ok(m) = std::env::var("FAKE_LSP_CHILD_MIB") {
        child_main(m.parse().unwrap_or(1));
    }
    let stdin = io::stdin();
    let mut r = BufReader::new(stdin.lock());
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut received: Vec<Value> = Vec::new();
    let mut hung: Vec<Value> = Vec::new();
    let mut shutdown = false;

    eprintln!("fake-lsp-server started");
    loop {
        let msg = match read_message(&mut r) {
            Ok(Some(m)) => m,
            _ => std::process::exit(if shutdown { 0 } else { 2 }),
        };
        received.push(msg.clone());
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("").to_string();
        let id = msg.get("id").cloned();
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let reply = |out: &mut dyn Write, result: Value| {
            if let Some(id) = &id {
                write_raw(out, &encode_message(&json!({"jsonrpc":"2.0","id":id,"result":result})));
            }
        };
        match method.as_str() {
            "initialize" => {
                if std::env::var("FAKE_LSP_ALWAYS_CRASH").is_ok() {
                    std::process::exit(3);
                }
                let mut caps = json!({
                    "textDocumentSync": {"openClose": true, "change": 2, "save": {"includeText": false}},
                    "completionProvider": {"resolveProvider": true, "triggerCharacters": ["."]},
                    "hoverProvider": true
                });
                if let Ok(extra) = std::env::var("FAKE_LSP_CAPS")
                    && let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&extra)
                {
                    for (k, v) in m {
                        caps[k] = v;
                    }
                }
                reply(&mut out, json!({"capabilities": caps, "serverInfo": {"name": "fake", "version": "1.0"}}));
            }
            "shutdown" => {
                shutdown = true;
                reply(&mut out, Value::Null);
            }
            "exit" => {
                if let Ok(path) = std::env::var("FAKE_LSP_EXIT_FILE") {
                    let _ = std::fs::write(path, if shutdown { "clean" } else { "dirty" });
                }
                std::process::exit(if shutdown { 0 } else { 1 })
            }
            "fake/echo" => reply(&mut out, params),
            "fake/received" => {
                // exclude this very request
                let n = received.len() - 1;
                reply(&mut out, Value::Array(received[..n].to_vec()));
            }
            "fake/hang" => hung.push(id.clone().unwrap_or(Value::Null)),
            "fake/crash" => std::process::exit(3),
            "fake/alloc" => {
                hold_mib(params["mib"].as_u64().unwrap_or(1) as usize);
                reply(&mut out, json!("ok"));
            }
            "fake/alloc_steps" => {
                let mib = params["mib"].as_u64().unwrap_or(1) as usize;
                let steps = params["steps"].as_u64().unwrap_or(1);
                let every = std::time::Duration::from_millis(params["interval_ms"].as_u64().unwrap_or(10));
                std::thread::spawn(move || {
                    for _ in 0..steps {
                        hold_mib(mib);
                        std::thread::sleep(every);
                    }
                });
                reply(&mut out, json!("started"));
            }
            "fake/free" => {
                HELD.lock().unwrap_or_else(|e| e.into_inner()).clear();
                reply(&mut out, json!("ok"));
            }
            "fake/spin" => {
                let ms = params["ms"].as_u64().unwrap_or(100);
                std::thread::spawn(move || {
                    let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
                    let mut x = 1u64;
                    while std::time::Instant::now() < end {
                        for _ in 0..10_000 {
                            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        }
                        std::hint::black_box(x);
                    }
                });
                reply(&mut out, json!("spinning"));
            }
            "fake/pid" => reply(&mut out, json!({"pid": std::process::id()})),
            "fake/spawn_child" => {
                let exe = std::env::var_os("FAKE_LSP_CHILD_EXE").map(std::path::PathBuf::from).unwrap_or_else(|| std::env::current_exe().expect("exe"));
                let mut cmd = std::process::Command::new(exe);
                cmd.env("FAKE_LSP_CHILD_MIB", params["mib"].as_u64().unwrap_or(1).to_string())
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                #[cfg(unix)]
                if params["detach"].as_bool().unwrap_or(false) {
                    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
                }
                let child = cmd.spawn().expect("spawn child");
                let pid = child.id();
                std::mem::forget(child); // never waited: the tree owner kills it
                reply(&mut out, json!({"pid": pid}));
            }
            "$/cancelRequest" => {
                if let Some(pos) = hung.iter().position(|h| Some(h) == params.get("id")) {
                    let h = hung.remove(pos);
                    send(
                        &mut out,
                        &json!({"jsonrpc":"2.0","id":h,"error":{"code":-32800,"message":"cancelled"}}),
                    );
                }
            }
            "fake/script" => {
                for a in params["actions"].as_array().cloned().unwrap_or_default() {
                    if let Some(m) = a.get("send") {
                        send(&mut out, m);
                    } else if let Some(b) = a.get("batch").and_then(Value::as_array) {
                        let mut buf = Vec::new();
                        for m in b {
                            buf.extend(encode_message(m));
                        }
                        write_raw(&mut out, &buf);
                    } else if let Some(m) = a.get("split") {
                        let chunk = a["chunk"].as_u64().unwrap_or(1).max(1) as usize;
                        for c in encode_message(m).chunks(chunk) {
                            write_raw(&mut out, c);
                            std::thread::sleep(std::time::Duration::from_millis(1));
                        }
                    } else if let Some(s) = a.get("raw").and_then(Value::as_str) {
                        write_raw(&mut out, s.as_bytes());
                    } else if let Some(c) = a.get("exit").and_then(Value::as_i64) {
                        std::process::exit(c as i32);
                    }
                }
                reply(&mut out, json!("done"));
            }
            "" => {} // a response from the client: only recorded
            _ => {
                if id.is_some() {
                    reply(&mut out, json!({"method": method, "params": params}));
                }
            }
        }
    }
}

//! Language-server resource supervision in the app: soft warning, hard limit, repeated kills,
//! live settings, trust, idle shutdown, commands, exit. The real `ferrum` binary in scripted
//! headless mode against `ferrum-fake-lsp`, whose resource actions (`alloc_mib`, `free`,
//! `spawn_child_mib`, ...) are in its `on` table. Total allocation stays under ~160 MiB at any
//! time and the limits are small. Waits are `wait-for <deadline>` steps, never fixed sleeps.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

const FAKE: &str = env!("CARGO_BIN_EXE_ferrum-fake-lsp");
const READY: &str = "wait-for 10000 /lsp/servers/0/status == \"Ready\"";
const NAME: &str = "ferrum-fake-lsp";

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
    docs: PathBuf,
    log: PathBuf,
    fake_cfg: PathBuf,
    fake: Value,
}

fn p(path: &Path) -> String {
    let s = path.to_string_lossy().into_owned();
    if cfg!(windows) { s.replace('/', "\\") } else { s }
}

/// JSON text for a script's `write-file` step. The script runner turns the two characters
/// `\n` / `\t` into a newline / tab, which also hits a Windows path JSON-encoded as
/// `C:\\target\\...` (`\t` inside `\\target`) and corrupts it. So the escapes the runner would
/// touch are written as `\uXXXX` (the same JSON value, nothing left for it to rewrite).
fn script_json(v: &Value) -> String {
    v.to_string().replace("\\\\", "\\u005c").replace("\\n", "\\u000a").replace("\\t", "\\u0009")
}

/// A workspace with `src/main.rs`, a Rust server that is the fake (configured by `fake`),
/// and user `settings` merged over the server table.
fn env(trusted: bool, fake: Value, settings: Value) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).expect("tempdir");
    let (ws, cfg, docs) = (root.join("ws"), root.join("cfg"), root.join("docs"));
    for d in [ws.join("src"), cfg.clone(), docs.clone()] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(ws.join("src/main.rs"), "fn main() {}\n").unwrap();
    let log = root.join("fake.jsonl");
    let mut fake = fake;
    fake["doc_dir"] = json!(docs.to_string_lossy());
    fake["log"] = json!(log.to_string_lossy());
    let fake_cfg = root.join("fake.json");
    std::fs::write(&fake_cfg, fake.to_string()).unwrap();
    let mut s = json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } });
    if let Value::Object(extra) = settings {
        for (k, v) in extra {
            s[k] = v;
        }
    }
    std::fs::write(cfg.join("settings.json"), s.to_string()).unwrap();
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, trusted).unwrap();
    Env { _dir: dir, root, ws, cfg, docs, log, fake_cfg, fake }
}

fn run_env(e: &Env, script: &str, args: &[&str], envs: &[(&str, &str)]) -> (i32, String, Value) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::SeqCst);
    let state = e.root.join(format!("state-{n}.json"));
    let script_path = e.root.join(format!("script-{n}.txt"));
    // Model a user who pauses before each key / click (the dialog input guard, virtual clock).
    let mut text = String::new();
    for line in script.lines() {
        if matches!(line.split_whitespace().next(), Some("key" | "click")) {
            text.push_str("advance 500\n");
        }
        text.push_str(line);
        text.push('\n');
    }
    text.push_str(&format!("dump-state {}\n", state.display()));
    std::fs::write(&script_path, text).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render")
        .arg("--script")
        .arg(&script_path)
        .args(args)
        .env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", std::path::Path::new(&e.cfg).join("state"))
        .env("FERRUM_LOG", "warn")
        .env("FERRUM_FAKE_LSP", &e.fake_cfg)
        // An explicit hard limit kills after 3 consecutive samples spanning >= 10 s; the
        // test-mode hook keeps the 3 samples but shortens the span (no 10 s wait per kill).
        .env("FERRUM_LSP_HARD_CONFIRM", "3,500")
        .env("RUST_BACKTRACE", "1");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("run ferrum");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let v = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), stderr, v)
}

fn run(e: &Env, script: &str, args: &[&str]) -> (i32, String, Value) {
    run_env(e, script, args, &[])
}

fn dump(e: &Env, name: &str) -> String {
    format!("dump-state {}\n", e.root.join(name).display())
}

fn state(e: &Env, name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(e.root.join(name)).unwrap_or_default()).unwrap_or(Value::Null)
}

fn received(e: &Env) -> Vec<Value> {
    std::fs::read_to_string(&e.log).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

fn count(msgs: &[Value], method: &str) -> usize {
    msgs.iter().filter(|m| m["method"] == method).count()
}

/// The toasts whose key contains `kind`.
fn toasts<'a>(st: &'a Value, kind: &str) -> Vec<&'a Value> {
    st["toasts"].as_array().map(|a| a.iter().filter(|t| t["key"].as_str().is_some_and(|k| k.contains(kind))).collect()).unwrap_or_default()
}

/// Every server mirror equals its buffer and the fake saw no protocol violation.
fn assert_mirror(e: &Env, st: &Value, name: &str) {
    let want = st["lsp"]["docs"]
        .as_array()
        .and_then(|a| a.iter().find(|d| d["uri"].as_str().is_some_and(|u| u.ends_with(name))))
        .and_then(|d| d["text"].as_str())
        .unwrap_or_else(|| panic!("no tracked doc {name}: {}", st["lsp"]["docs"]));
    assert_eq!(std::fs::read_to_string(e.docs.join(name)).unwrap(), want, "server mirror of {name}");
    let msgs = received(e);
    assert!(msgs.iter().all(|m| m.get("fake_error").is_none()), "{:?}", msgs.iter().filter(|m| m.get("fake_error").is_some()).collect::<Vec<_>>());
}

fn main_rs(e: &Env) -> String {
    p(&e.ws.join("src/main.rs"))
}

// ------------------------------------------------------------------------------------ soft

/// A soft crossing shows ONE low-key info toast and the status badge; the badge clears when
/// the memory drops back (no sampling by the UI: the library reports the re-arm).
#[test]
fn soft_warning_notifies_once_badges_the_status_and_clears() {
    let e = env(
        true,
        json!({ "on": { "textDocument/didOpen": [ { "alloc_mib": 120 } ], "textDocument/didChange": [ { "free": true } ] } }),
        json!({ "ferrum.languageServer.memoryLimitMB": 400, "ferrum.languageServer.memoryWarningMB": 100 }),
    );
    let s = format!(
        "settle\n{READY}\nwait-for 30000 /lsp/supervision/badges/rust/warned != null\nwait-for 5000 /notifications contains \"is using\"\n{}\
         key ctrl+end\ntype x\nwait-for 30000 /lsp/supervision/badges/rust/warned == null\nwait-for 5000 /statusById/lsp.status == \"{NAME}\"\n{}",
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, err, _) = run(&e, &s, &[&p(&e.ws), &main_rs(&e)]);
    assert_eq!(code, 0, "{err}");
    let a = state(&e, "a.json");
    let warn = toasts(&a, "mem.warn");
    assert_eq!(warn.len(), 1, "one live notification per server and kind: {}", a["toasts"]);
    assert_eq!(warn[0]["level"], "Info");
    assert_eq!(warn[0]["sticky"], false);
    assert_eq!(warn[0]["buttons"], json!([]));
    let msg = warn[0]["message"].as_str().unwrap();
    assert!(msg.starts_with(&format!("{NAME} is using ")) && msg.ends_with(" MB (limit 400 MB). It will be restarted if it exceeds the limit."), "{msg}");
    let status = a["statusById"]["lsp.status"].as_str().unwrap();
    assert!(status.starts_with(&format!("{NAME} \u{26a0} ")) && status.ends_with(" MB"), "{status}");
    let b = state(&e, "b.json");
    assert_eq!(b["statusById"]["lsp.status"], NAME);
    assert_eq!(b["lsp"]["supervision"]["usageReads"], 0, "the UI never read usage on its own");
    // exactly one warning event in the log (no repeats while above, none for the drop)
    let log = b["lsp"]["log"].as_array().unwrap();
    assert_eq!(log.iter().filter(|l| l.as_str().is_some_and(|l| l.contains("memory warning"))).count(), 1, "{log:?}");
    assert_mirror(&e, &b, "main.rs");
}

// ------------------------------------------------------------------------------------ hard

/// The hard limit stops and restarts the server: warning toast, documents re-opened (the
/// server mirror equals the buffer afterwards), status back to ready.
#[test]
fn hard_limit_restarts_with_a_warning_and_reopens_documents() {
    let marker = tempfile::tempdir().unwrap();
    let once = p(&marker.path().join("alloc"));
    let e = env(
        true,
        json!({ "on": { "textDocument/didOpen": [ { "alloc_mib": 150, "once": once } ] } }),
        json!({ "ferrum.languageServer.memoryLimitMB": 100 }),
    );
    let s = format!(
        "settle\n{READY}\nwait-for 30000 /statusById/lsp.status == \"{NAME}: restarting (memory)\"\nwait-for 30000 /notifications contains \"and was restarted.\"\n{}\
         wait-for 30000 /statusById/lsp.status == \"{NAME}\"\nkey ctrl+end\ntype z\nwait 100\n{}",
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, err, _) = run(&e, &s, &[&p(&e.ws), &main_rs(&e)]);
    assert_eq!(code, 0, "{err}");
    let a = state(&e, "a.json");
    let t = toasts(&a, "mem.restarted");
    assert_eq!(t.len(), 1, "{}", a["toasts"]);
    assert_eq!(t[0]["level"], "Warning");
    let msg = t[0]["message"].as_str().unwrap();
    assert!(msg.starts_with(&format!("{NAME} used 1")) && msg.ends_with(" MB (limit 100 MB) and was restarted."), "{msg}");
    assert!(toasts(&a, "mem.warn").is_empty(), "the warning is superseded by the restart");
    let b = state(&e, "b.json");
    assert_eq!(b["lsp"]["servers"][0]["status"], "Ready");
    let msgs = received(&e);
    assert_eq!(count(&msgs, "initialize"), 2);
    assert_eq!(count(&msgs, "textDocument/didOpen"), 2, "documents were re-opened on the new process");
    assert_mirror(&e, &b, "main.rs");
    assert_eq!(std::fs::read_to_string(e.docs.join("main.rs")).unwrap(), "fn main() {}\nz");
}

/// The DEFAULT configuration (no `memoryLimitMB`) never kills or stops a server, even far
/// above the warning level: it only warns.
#[test]
fn default_configuration_only_warns_and_never_kills() {
    let e = env(
        true,
        json!({ "on": { "textDocument/didOpen": [ { "alloc_mib": 150 } ] } }),
        json!({ "ferrum.languageServer.memoryWarningMB": 50 }),
    );
    let s = format!(
        "settle\n{READY}\nwait-for 30000 /lsp/supervision/badges/rust/warned != null\nwait-for 5000 /notifications contains \"warning threshold\"\n{}\
         wait-for 30000 /lsp/supervision/sampler/samples >= 8\nwait 1500\n{}",
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, err, _) = run(&e, &s, &[&p(&e.ws), &main_rs(&e)]);
    assert_eq!(code, 0, "{err}");
    let a = state(&e, "a.json");
    assert!(a["lsp"]["limits"]["default"]["memoryLimitMB"].is_null(), "{}", a["lsp"]["limits"]);
    let b = state(&e, "b.json");
    assert_eq!(b["lsp"]["servers"][0]["status"], "Ready", "{}", b["lsp"]["servers"]);
    assert!(toasts(&b, "mem.restarted").is_empty() && toasts(&b, "mem.stopped").is_empty(), "{}", b["toasts"]);
    assert_eq!(count(&received(&e), "initialize"), 1, "never restarted");
    let status = b["statusById"]["lsp.status"].as_str().unwrap();
    assert!(status.starts_with(&format!("{NAME} \u{26a0} ")), "still warned: {status}");
}

/// After too many memory kills the server stays stopped: a sticky error with "Restart Server"
/// (a real click restarts through `LspManager::restart` and clears the notification) and
/// "Configure Limit".
#[test]
fn repeated_kills_leave_it_stopped_and_the_restart_button_restarts() {
    let e = env(
        true,
        json!({ "on": { "textDocument/didOpen": [ { "alloc_mib": 150 } ] } }),
        json!({ "ferrum.languageServer.memoryLimitMB": 100, "ferrum.languageServer.maxMemoryRestarts": 1 }),
    );
    let healthy = {
        let mut f = e.fake.clone();
        f["on"] = json!({});
        f.to_string()
    };
    let s = format!(
        "settle\nwait-for 60000 /statusById/lsp.status == \"{NAME}: stopped (memory)\"\n{}\
         write-file {} {healthy}\nclick-toast Restart Server\nwait-for 30000 /statusById/lsp.status == \"{NAME}\"\nkey ctrl+end\ntype q\nwait 100\n{}",
        dump(&e, "a.json"),
        p(&e.fake_cfg),
        dump(&e, "b.json")
    );
    let (code, err, _) = run(&e, &s, &[&p(&e.ws), &main_rs(&e)]);
    assert_eq!(code, 0, "{err}");
    let a = state(&e, "a.json");
    let t = toasts(&a, "mem.stopped");
    assert_eq!(t.len(), 1, "{}", a["toasts"]);
    assert_eq!((t[0]["level"].as_str(), t[0]["sticky"].as_bool()), (Some("Error"), Some(true)));
    assert_eq!(t[0]["buttons"], json!(["Restart Server", "Configure Limit"]));
    let msg = t[0]["message"].as_str().unwrap();
    assert!(msg.starts_with(&format!("{NAME} used 1")) && msg.ends_with(" MB (limit 100 MB) and was stopped after exceeding the limit 2 times in 10 min."), "{msg}");
    assert!(toasts(&a, "mem.restarted").is_empty(), "the stopped error replaces the restarted warning");
    let b = state(&e, "b.json");
    assert!(toasts(&b, "mem.stopped").is_empty(), "pressing Restart clears the notification: {}", b["toasts"]);
    assert_eq!(b["lsp"]["servers"][0]["status"], "Ready");
    assert_eq!(count(&received(&e), "initialize"), 3, "first start, one automatic restart, the button");
    assert_mirror(&e, &b, "main.rs");
}

/// "Configure Limit" opens the user's settings.json at the memory limit key.
#[test]
fn configure_limit_opens_the_settings_at_the_key() {
    let e = env(
        true,
        json!({ "on": { "textDocument/didOpen": [ { "alloc_mib": 150 } ] } }),
        json!({ "ferrum.languageServer.memoryLimitMB": 100, "ferrum.languageServer.maxMemoryRestarts": 0 }),
    );
    // one key per line so the cursor line is meaningful
    let settings = std::fs::read_to_string(e.cfg.join("settings.json")).unwrap();
    let pretty = serde_json::to_string_pretty(&serde_json::from_str::<Value>(&settings).unwrap()).unwrap();
    std::fs::write(e.cfg.join("settings.json"), &pretty).unwrap();
    let line = pretty.lines().position(|l| l.contains("ferrum.languageServer.memoryLimitMB")).unwrap() + 1;
    let s = format!(
        "settle\nwait-for 60000 /statusById/lsp.status == \"{NAME}: stopped (memory)\"\nclick-toast Configure Limit\nwait-for 10000 /active/title == \"settings.json\"\nwait-for 10000 /active/cursors/0/line == {line}\n"
    );
    let (code, err, st) = run(&e, &s, &[&p(&e.ws), &main_rs(&e)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["active"]["cursors"][0]["line"], line, "{}", st["active"]["cursors"]);
    assert_eq!(st["active"]["path"], p(&e.cfg.join("settings.json")));
}

// ------------------------------------------------------------------------------------ settings

/// Changing the settings applies live: the default limits and a per-language override reach
/// the running server (a lowered limit then restarts it).
#[test]
fn settings_changes_apply_live() {
    let marker = tempfile::tempdir().unwrap();
    let once = p(&marker.path().join("alloc"));
    let e = env(true, json!({ "on": { "textDocument/didOpen": [ { "alloc_mib": 60, "once": once } ] } }), json!({}));
    let user = |extra: Value| {
        let mut s = json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } });
        for (k, v) in extra.as_object().unwrap() {
            s[k] = v.clone();
        }
        s
    };
    let lowered = script_json(&user(json!({ "ferrum.languageServer.memoryLimitMB": 40 })));
    let per_lang = {
        let mut s = user(json!({ "ferrum.languageServer.memoryLimitMB": 40 }));
        s["ferrum.lsp.servers"]["rust"]["limits"] = json!({ "memoryLimitMB": 500, "idleShutdownMinutes": 0, "cpuRunawayWarning": false });
        script_json(&s)
    };
    let settings = p(&e.cfg.join("settings.json"));
    let s = format!(
        "settle\n{READY}\n{}write-file {settings} {lowered}\nwait-for 10000 /lsp/limits/default/memoryLimitMB == 40\n\
         wait-for 30000 /notifications contains \"(limit 40 MB) and was restarted.\"\nwait-for 30000 /statusById/lsp.status == \"{NAME}\"\n{}\
         write-file {settings} {per_lang}\nwait-for 10000 /lsp/limits/perLanguage/rust/memoryLimitMB == 500\nwait-for 10000 /lsp/servers/0/limits/memoryLimitMB == 500\n{}",
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        dump(&e, "c.json"),
    );
    let (code, err, _) = run(&e, &s, &[&p(&e.ws), &main_rs(&e)]);
    assert_eq!(code, 0, "{err}");
    let a = state(&e, "a.json");
    assert!(a["lsp"]["limits"]["default"]["memoryLimitMB"].is_null(), "warn-only by default: {}", a["lsp"]["limits"]);
    let c = state(&e, "c.json");
    let l = &c["lsp"]["servers"][0]["limits"];
    assert_eq!((l["memoryLimitMB"].as_u64(), l["cpuRunawayWarning"].as_bool()), (Some(500), Some(false)));
    assert!(l["idleShutdownMinutes"].is_null(), "0 disables idle shutdown: {l}");
    assert_eq!(c["lsp"]["limits"]["default"]["memoryLimitMB"], 40);
}

/// Untrusted folder: every spelling of every new key in the WORKSPACE settings is ignored
/// (the user's values stand); the same file is honoured once the folder is trusted.
#[test]
fn untrusted_workspace_cannot_change_limits() {
    let user = json!({
        "ferrum.languageServer.memoryLimitMB": 500,
        "ferrum.languageServer.memoryWarningMB": 400,
        "ferrum.languageServer.maxMemoryRestarts": 5,
        "ferrum.languageServer.idleShutdownMinutes": 7,
    });
    let hostile = json!({
        "ferrum.languageServer.memoryLimitMB": 1,
        "ferrum": { "languageServer": { "memoryWarningMB": 1, "maxMemoryRestarts": 0 } },
        "ferrum.languageServer": { "idleShutdownMinutes": 0, "cpuRunawayWarning": false },
        "ferrum.lsp": { "servers": { "rust": { "limits": { "memoryLimitMB": 1, "idleShutdownMinutes": 0 } } } },
        "ferrum.lsp.servers.rust.limits.maxMemoryRestarts": 0,
    });
    let mut limits = vec![];
    for trusted in [false, true] {
        let e = env(trusted, json!({}), user.clone());
        std::fs::create_dir_all(e.ws.join(".vscode")).unwrap();
        std::fs::write(e.ws.join(".vscode/settings.json"), hostile.to_string()).unwrap();
        let (code, err, st) = run(&e, "settle\n", &[&p(&e.ws)]);
        assert_eq!(code, 0, "{err}");
        limits.push(st["lsp"]["limits"].clone());
    }
    let (untrusted, trusted) = (&limits[0], &limits[1]);
    let d = &untrusted["default"];
    assert_eq!(
        (d["memoryLimitMB"].as_u64(), d["memoryWarningMB"].as_u64(), d["maxMemoryRestarts"].as_u64(), d["idleShutdownMinutes"].as_f64(), d["cpuRunawayWarning"].as_bool()),
        (Some(500), Some(400), Some(5), Some(7.0), Some(true)),
        "{untrusted}"
    );
    assert_eq!(untrusted["perLanguage"], json!({}), "no per-language override from an untrusted folder");
    // teeth: the trusted folder's file takes effect
    let t = &trusted["default"];
    assert_eq!((t["memoryLimitMB"].as_u64(), t["maxMemoryRestarts"].as_u64(), t["cpuRunawayWarning"].as_bool()), (Some(1), Some(0), Some(false)), "{trusted}");
    assert_eq!(trusted["perLanguage"]["rust"]["memoryLimitMB"], 1, "{trusted}");
}

// ------------------------------------------------------------------------------------ idle

/// Idle shutdown (simulated clock): no notification, no redraw; opening a file starts the
/// server again.
///
/// The redraw counter is sampled at the two ends of the idle shutdown itself, not compared
/// across unsynchronised boundaries: real-time debounce timers armed earlier (the lightbulb's
/// 250 ms) are drained first, so only the shutdown happens between `a` (just before the
/// supervisor clock is advanced past the idle limit) and `b` (shutdown observed, wakes drained).
#[test]
fn idle_shutdown_is_silent_and_opening_a_file_restarts_the_server() {
    let e = env(true, json!({}), json!({}));
    let file = main_rs(&e);
    let s = format!(
        "settle\n{READY}\ncmd workbench.action.closeActiveEditor\nwait-for 10000 /statusById/lsp.status == null\nsettle\n{}\
         wait-for 10000 /timers == []\nsettle\n{}advance-lsp-clock 301\n\
         wait-for 10000 /lsp/servers/0/status == \"StoppedIdle\"\nsettle\n{}drop {file}\n{READY}\n{}",
        dump(&e, "a0.json"),
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        dump(&e, "c.json")
    );
    let (code, err, _) = run_env(&e, &s, &[&p(&e.ws), &file], &[("FERRUM_LSP_SIM_CLOCK", "1")]);
    assert_eq!(code, 0, "{err}");
    let (a0, a, b, c) = (state(&e, "a0.json"), state(&e, "a.json"), state(&e, "b.json"), state(&e, "c.json"));
    assert_eq!(a0["redraws"], a["redraws"], "a pending timer repainted for nothing before the shutdown");
    assert_eq!(a["redraws"], b["redraws"], "an idle shutdown repainted");
    assert_eq!(b["notifications"], json!([]));
    assert!(b["lsp"]["log"].as_array().unwrap().iter().any(|l| l.as_str().is_some_and(|l| l.contains("shut down"))), "{}", b["lsp"]["log"]);
    let msgs = received(&e);
    assert_eq!(count(&msgs, "initialize"), 2, "the second open started a new process");
    assert_eq!(count(&msgs, "textDocument/didOpen"), 2);
    assert_eq!(c["lsp"]["servers"][0]["status"], "Ready");
    assert_mirror(&e, &c, "main.rs");
}

// ------------------------------------------------------------------------------------ commands

/// The tooltip numbers are read when the status item is hovered (not before), "Show Resource
/// Usage" samples once when it opens, and with several servers "Restart" asks which.
#[test]
fn usage_is_read_on_hover_and_in_menus_and_restart_asks_which_server() {
    let e = env(
        true,
        json!({}),
        json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] }, "python": { "command": FAKE, "args": ["--py"] } } }),
    );
    let py = e.ws.join("a.py");
    std::fs::write(&py, "x = 1\n").unwrap();
    let s = format!(
        "settle\nwait-for 10000 /lsp/servers/1/status == \"Ready\"\nwait-for 10000 /lsp/servers/0/status == \"Ready\"\nwait-for 10000 /lsp/supervision/sampler/samples >= 2\n{}\
         hover-status lsp.status\nwait-for 5000 /statusTooltips/lsp.status contains \"Memory:\"\n{}\
         cmd ferrum.lsp.showResourceUsage\n{}key escape\ncmd ferrum.lsp.restartServer\n{}key down\nkey enter\n\
         wait-for 30000 /lsp/servers/0/status == \"Ready\"\nwait-for 30000 /lsp/servers/1/status == \"Ready\"\nwait 200\n{}",
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        dump(&e, "c.json"),
        dump(&e, "d.json"),
        dump(&e, "e.json"),
    );
    let (code, err, _) = run(&e, &s, &[&p(&e.ws), &main_rs(&e), &p(&py)]);
    assert_eq!(code, 0, "{err}");
    let a = state(&e, "a.json");
    assert_eq!(a["lsp"]["supervision"]["usageReads"], 0, "no read before the tooltip opens");
    assert!(a["statusTooltips"]["lsp.status"].as_str().unwrap().contains("Memory: not sampled yet"));
    let b = state(&e, "b.json");
    assert_eq!(b["lsp"]["supervision"]["usageReads"], 1);
    let tip = b["statusTooltips"]["lsp.status"].as_str().unwrap();
    assert!(tip.contains("Limits: warn only, at") && tip.contains("Memory: server ") && tip.contains("CPU time") && tip.contains("process") && tip.contains("Restart Server, Show Log"), "{tip}");
    let c = state(&e, "c.json");
    let items = c["quickInput"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{items:?}");
    assert!(items.iter().all(|i| i.as_str().unwrap().contains("Memory:") && i.as_str().unwrap().contains("1 process")), "{items:?}");
    assert_eq!(c["lsp"]["supervision"]["usageReads"], 2);
    let d = state(&e, "d.json");
    assert_eq!(d["quickInput"]["items"].as_array().unwrap().len(), 2, "several servers: a quick pick asks which");
    // exactly one of the two servers restarted
    let msgs = received(&e);
    assert_eq!(count(&msgs, "initialize"), 3, "{}", count(&msgs, "initialize"));
}

/// The restart command (one server: no question) goes through `LspManager::restart`: a new
/// process, the document re-opened.
#[test]
fn restart_command_restarts_the_only_server() {
    let e = env(true, json!({}), json!({}));
    let s = format!("settle\n{READY}\ncmd ferrum.lsp.restartServer\nwait-for 10000 /notifications contains \"Restarting\"\nwait-for 10000 /lsp/log contains \"(restart)\"\n{READY}\nkey ctrl+end\ntype b\nwait 100\n");
    let (code, err, st) = run(&e, &s, &[&p(&e.ws), &main_rs(&e)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready");
    let msgs = received(&e);
    assert_eq!((count(&msgs, "initialize"), count(&msgs, "textDocument/didOpen")), (2, 2));
    assert_mirror(&e, &st, "main.rs");
}

// ------------------------------------------------------------------------------------ exit

/// Quitting stops the server tree within the quit bound: the child the server started is gone.
#[cfg(target_os = "linux")]
#[test]
fn exit_leaves_no_server_descendants() {
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = p(&tmp.path().join("child.pid"));
    let quit_ms = p(&tmp.path().join("quit.ms"));
    let e = env(
        true,
        json!({ "on": { "textDocument/didOpen": [
            { "spawn_child_mib": 20, "pid_file": pid_file },
            { "send": { "jsonrpc": "2.0", "method": "window/logMessage", "params": { "type": 3, "message": "child spawned" } } } ] } }),
        json!({}),
    );
    let s = format!("settle\n{READY}\nwait-for 10000 /lsp/log contains \"child spawned\"\n");
    let (code, err, _) = run_env(&e, &s, &[&p(&e.ws), &main_rs(&e)], &[("FERRUM_REPORT_QUIT_MS_TO", &quit_ms)]);
    assert_eq!(code, 0, "{err}");
    let pid: u32 = std::fs::read_to_string(&pid_file).expect("the fake spawned its child").trim().parse().unwrap();
    // The editor kills the tree on quit; the kernel then takes however long it takes to run the
    // dying process to its exit on a busy machine. Wait for the child to be gone (a deadline
    // against a hang, not a timing assertion); a zombie is gone as far as the editor's concern.
    let alive = || std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.rsplit(')').next().unwrap_or("").trim_start().starts_with('Z'));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while alive() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!alive(), "child {pid} of the language server outlived the editor");
    let ms: u64 = std::fs::read_to_string(&quit_ms).unwrap().trim().parse().unwrap();
    assert!(ms < 2000, "quit took {ms} ms");
}

//! A config directory laid out by a build before the rename to Vault
//! (`<config>/connections/`) is moved by the first run, and its keys still work.

use crate::vault_env::*;
use ferrum_vault::fake_http::{FakeServer, Script};
use serde_json::json;

const WORD: &str = "zq7canary";
const PK: &str = "pk-zq7canary-legacy-0001";
const SK: &str = "sk-zq7canary-legacy-0001";
const KEY: &str = "i:catalogs/catalog/stage";

/// Every file below `d`.
fn walk(d: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

fn assert_clean(what: &str, bytes: &[u8]) {
    let hex: String = WORD.bytes().map(|b| format!("{b:02x}")).collect();
    for f in [WORD.to_string(), hex.clone(), hex.to_uppercase()] {
        assert!(!bytes.windows(f.len()).any(|w| w == f.as_bytes()), "{what} holds the test secret's word (as {f})");
    }
}

#[test]
fn a_legacy_layout_is_moved_and_its_stored_key_still_tests() {
    let (script, _) = Script::catalogs(&format!("project,env,public_key,secret_key\nCatalog,stage,{PK},{SK}\n"));
    let server = FakeServer::start(script).expect("the fake server");
    let e = env();
    seed(&e, &[catalogs_template(&server.origin())], &[("catalogs/catalog/stage", &[("public_key", PK), ("secret_key", SK)])]);
    // The layout of before the rename: the same files under `connections/`.
    let (new, legacy) = (vault_dir(&e), e.cfg.join(ferrum_vault::store::LEGACY_DIR_NAME));
    std::fs::rename(&new, &legacy).expect("make the legacy layout");
    let before: Vec<(std::ffi::OsString, Vec<u8>)> =
        std::fs::read_dir(&legacy).unwrap().flatten().filter(|f| f.path().is_file()).map(|f| (f.file_name(), std::fs::read(f.path()).unwrap())).collect();

    let s = format!(
        "{SHOWN}{}wait-for 15000 /vault/tree/painted > 0\n{}{}wait-for 60000 /vault/tests/running == false\nsettle\nwait 200\ndump-painted {}\n{}shot {}\n",
        unlock(),
        cmd("vault.test.toggle", json!({"key": "p:catalogs/catalog"})),
        cmd("vault.test", json!({"key": KEY})),
        e.root.join("p.json").display(),
        dump(&e, "a.json"),
        e.root.join("a.png").display(),
    );
    let (code, out) = run_rendered_with_env(&e, &s, &[("FERRUM_LOG", "debug")]);
    assert_eq!(code, 0, "{out}");

    // The directory is `vault`, whole; the legacy one is gone.
    assert!(new.is_dir(), "the vault directory");
    assert!(!legacy.exists(), "the legacy directory is gone");
    for (name, bytes) in &before {
        if name != "connections.json" {
            assert_eq!(&std::fs::read(new.join(name)).unwrap_or_default(), bytes, "{name:?} moved as it was");
        }
    }
    // The vault opened, the connection is listed, and its stored key tested correctly.
    let st = state(&e, "a.json");
    assert_eq!(st["vault"]["file"]["state"], "open", "{}", st["vault"]["file"]);
    assert_eq!(st["vault"]["counts"]["instances"], 1, "{}", st["vault"]["counts"]);
    let row = st["vault"]["tree"]["list"].as_array().into_iter().flatten().find(|r| r["key"] == KEY).cloned().expect("the instance row");
    assert_eq!(row["state"], "ok", "{row}");
    let sent: Vec<String> = server.requests().iter().filter_map(|r| r.header("authorization").map(str::to_string)).collect();
    assert_eq!(sent.len(), 1, "one test request");
    assert!(out.contains("DEBUG"), "the debug log was produced");

    // The word is in no log, dump or file but the vault (the screenshot is pixels; the
    // painted dump is its text).
    assert_clean("the process output", out.as_bytes());
    assert_clean("the painted dump", &std::fs::read(e.root.join("p.json")).expect("the painted dump"));
    assert_clean("the state dump", &std::fs::read(e.root.join("a.json")).expect("the state dump"));
    let script = e.root.join("script.txt");
    for f in walk(&e.root) {
        if f == new.join("vault.bin") || f == script || f.extension().is_some_and(|x| x == "png") {
            continue;
        }
        assert_clean(&f.display().to_string(), &std::fs::read(&f).unwrap());
    }
    assert!(e.root.join("a.png").exists(), "the screenshot was taken");
}

/// Each of the service's notices reaches the user once per run: here the two-folders
/// notice, through the first load and a Refresh (a second load, a new snapshot).
#[test]
fn a_notice_is_shown_once() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", PK), ("secret_key", SK)])]);
    let legacy = e.cfg.join(ferrum_vault::store::LEGACY_DIR_NAME);
    std::fs::rename(vault_dir(&e), &legacy).expect("make the legacy layout");
    // A used `vault/` beside it: both are kept.
    ferrum_platform::private::ensure_private_dir(&vault_dir(&e)).unwrap();
    std::fs::write(vault_dir(&e).join("connections.json"), b"{}\n").unwrap();
    let s = format!("{SHOWN}settle\n{}{REFRESH}settle\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    for d in ["a.json", "b.json"] {
        let st = state(&e, d);
        let n: Vec<&serde_json::Value> = st["notifications"].as_array().into_iter().flatten().filter(|n| n.as_str().is_some_and(|t| t.contains("Two vault folders"))).collect();
        assert_eq!(n.len(), 1, "{d}: shown once: {}", st["notifications"]);
    }
    // The toast list folds repeats; every `notify` also logs a line: count those (the
    // folder code's own log line is the one that starts "vault: ").
    let shown = out.lines().filter(|l| l.contains("Two vault folders") && !l.contains("vault: Two vault folders")).count();
    assert_eq!(shown, 1, "notified once in the run: {out}");
    assert!(legacy.join("vault.bin").exists(), "left as it is");
}

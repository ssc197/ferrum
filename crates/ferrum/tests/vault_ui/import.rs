//! Import Keys: the source (a file through the system dialog, or the clipboard),
//! the format and column mapping, and the masked preview. Every secret cell holds
//! `zq7canary`; no dump, no painted text and no file the run left may hold it.

use crate::vault_env::*;
use ferrum_vault::fake_http::{FakeServer, Script};
use ferrum_vault::model::Template;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// What no dump, painted text or file may hold (in every secret cell of the fixtures).
const MARK: &str = "zq7canary";
const ENVS: [&str; 3] = ["stage", "tst", "prod"];
/// The preview modal is up.
const MODAL: &str = "wait-for 15000 /modal/message != null\n";

/// 150 rows (50 projects × stage, tst, prod) under `header`; the last row's environment is
/// `last_env` when given.
fn csv_rows(header: &str, last_env: Option<&str>) -> String {
    let mut s = format!("{header}\n");
    for p in 0..50 {
        for (i, env) in ENVS.iter().enumerate() {
            let env = if p == 49 && i == 2 { last_env.unwrap_or(env) } else { env };
            s += &format!("Catalog{p:02},{env},pk-{MARK}-{p:02}-{env}-0001,sk-{MARK}-{p:02}-{env}-secret-0001\n");
        }
    }
    s
}

fn csv() -> String {
    csv_rows("project,env,public_key,secret_key", None)
}

/// The catalogs template (no fake server: nothing is tested here); the vault exists and
/// has no instance.
fn setup_with(t: Template) -> Env {
    let e = env();
    seed(&e, &[t], &[]);
    e
}

fn setup() -> Env {
    setup_with(catalogs_template("http://127.0.0.1:9"))
}

/// The fixture `name` with `text`, in `e.root` (outside the folder).
fn fixture(e: &Env, name: &str, text: &str) -> PathBuf {
    let p = e.root.join(name);
    std::fs::write(&p, text).unwrap();
    p
}

/// Waits for a pick and chooses the item `typed` filters to.
fn pick(typed: &str) -> String {
    format!("wait-for 5000 /quickInput/mode == \"pick\"\ntext {typed}\nkey enter\n")
}

/// Import Keys into catalogs from the file `p` through the (fake) system dialog, up to the
/// pick that says what was detected.
fn from_file(p: &Path) -> String {
    format!(
        "{SHOWN}{}{}{}wait-for 5000 /dialog/open == true\ndialog pick {}\n",
        unlock(),
        cmd("vault.importKeys", json!({"key": "t:catalogs"})),
        pick("Choose File"),
        p.display()
    )
}

/// The detected pick, then Continue, up to the preview.
fn continue_to_preview() -> String {
    format!("wait-for 15000 /quickInput/items/0 == \"Continue\"\n{}{MODAL}", pick("Continue"))
}

/// Escape on the preview (after its input guard).
const ESCAPE: &str = "wait-for 5000 /modal/guarded == true\nadvance 500\nkey escape\nwait 300\n";

fn bullets(e: &Env, name: &str) -> Vec<String> {
    state(e, name)["modal"]["summary"]["bullets"].as_array().into_iter().flatten().map(|b| b["text"].as_str().unwrap_or_default().to_string()).collect()
}

fn details(e: &Env, name: &str) -> Vec<Value> {
    state(e, name)["modal"]["summary"]["details"].as_array().cloned().unwrap_or_default()
}

/// Every file below `d`.
fn walk(d: &Path) -> Vec<PathBuf> {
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

fn holds(bytes: &[u8], what: &str) -> bool {
    bytes.windows(what.len()).any(|w| w == what.as_bytes())
}

fn a_dump_holds(e: &Env, name: &str, what: &str) -> bool {
    holds(&std::fs::read(e.root.join(name)).unwrap(), what)
}

#[test]
fn the_150_row_file_previews_with_counts_and_masked_cells() {
    let e = setup();
    let p = fixture(&e, "keys.csv", &csv());
    let painted = e.root.join("painted.json");
    let s = format!("{}{}settle\n{}dump-painted {}\n", from_file(&p), continue_to_preview(), dump(&e, "a.json"), painted.display());
    let (code, out) = run_rendered(&e, &s);
    assert_eq!(code, 0, "{out}");
    // Security: names and lengths only
    let dumped = std::fs::read(e.root.join("a.json")).unwrap();
    let painted = std::fs::read(&painted).unwrap();
    assert!(!holds(&dumped, MARK), "the dump holds a secret cell");
    assert!(!holds(&painted, MARK), "the painted text holds a secret cell");
    assert!(!out.contains(MARK), "the app's output holds a secret cell");
    assert!(holds(&dumped, "secret_key \u{2022}\u{2022}\u{2022} ("), "the dump shows the masked cells");
    assert!(holds(&painted, "Import 150 key sets into catalogs?"), "the preview was painted");
    let a = state(&e, "a.json");
    assert_eq!(a["modal"]["message"], "Import 150 key sets into catalogs?", "{}", a["modal"]);
    assert_eq!(bullets(&e, "a.json"), ["150 key sets: 150 new, 0 replace, 0 unchanged, 0 errors", "Ferrum reads the file once and does not keep it."]);
    assert_eq!(a["modal"]["summary"]["expanded"], true);
    assert_eq!(a["modal"]["buttons"], json!(["Import", "Cancel"]));
    assert_eq!(a["modal"]["default"], "Cancel");
    let d = details(&e, "a.json");
    assert_eq!(d.len(), 300, "a heading and a line per row");
    assert_eq!(d[0]["text"], "catalog00 / stage", "{}", d[0]);
    assert_eq!(d[0]["tag"], "New");
    assert_eq!(d[1]["text"], format!("public_key \u{2022}\u{2022}\u{2022} ({}) \u{b7} secret_key \u{2022}\u{2022}\u{2022} ({})", "pk-zq7canary-00-stage-0001".len(), "sk-zq7canary-00-stage-secret-0001".len()));
    assert_eq!(a["vault"]["import"], json!({"stage": "preview", "template": "catalogs", "format": "csv", "summary": {"total": 150, "new": 150, "replace": 0, "unchanged": 0, "errors": 0}, "rows": 150, "discarded": 0, "last": null}));
}

#[test]
fn the_file_is_not_opened_or_remembered() {
    let e = setup();
    let p = fixture(&e, "keys.csv", &csv());
    let s = format!("{}{}{}{ESCAPE}{}", from_file(&p), continue_to_preview(), dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert!(b["tabs"].as_array().unwrap().iter().all(|t| !t.to_string().contains("keys.csv")), "{}", b["tabs"]);
    assert!(b["docs"].as_array().unwrap().iter().all(|d| !d.to_string().contains("keys.csv")), "{}", b["docs"]);
    // the folder of the key file is not remembered either
    let saved: Value = serde_json::from_slice(&std::fs::read(e.cfg.join("state.json")).unwrap_or_default()).unwrap_or(Value::Null);
    assert_ne!(saved["last_dialog_dir"], json!(e.root.display().to_string()), "state.json remembers the key file's folder");
    // nor the path in the dialog's dump
    assert!(!a_dump_holds(&e, "b.json", &p.display().to_string()), "the dump holds the path");
    let path = p.display().to_string();
    let mut files = walk(&e.cfg);
    files.extend(walk(&e.root.join("state")));
    assert!(!files.is_empty());
    for f in files {
        let bytes = std::fs::read(&f).unwrap();
        assert!(!holds(&bytes, &path), "{} holds the import file's path", f.display());
        assert!(!holds(&bytes, MARK), "{} holds a secret cell", f.display());
    }
    assert!(!out.contains(MARK));
}

#[test]
fn cancel_discards_and_changes_nothing() {
    let e = setup();
    let p = fixture(&e, "keys.csv", &csv());
    let vault = vault_dir(&e).join("vault.bin");
    let before = std::fs::read(&vault).unwrap();
    let s = format!("{}{}{ESCAPE}{}", from_file(&p), continue_to_preview(), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["modal"], Value::Null);
    assert_eq!(a["vault"]["counts"]["instances"], 0);
    assert_eq!(a["vault"]["import"]["stage"], "source", "{}", a["vault"]["import"]);
    assert_eq!(a["vault"]["import"]["rows"], 0, "the preview is gone");
    assert_eq!(std::fs::read(&vault).unwrap(), before, "vault.bin is unchanged");
    assert_eq!(connections_json(&e)["instances"], json!([]));
}

#[test]
fn an_unknown_environment_is_an_error_row() {
    let e = setup();
    let p = fixture(&e, "keys.csv", &csv_rows("project,env,public_key,secret_key", Some("qa")));
    let s = format!("{}{}{}", from_file(&p), continue_to_preview(), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(bullets(&e, "a.json")[0], "150 key sets: 149 new, 0 replace, 0 unchanged, 1 errors");
    let d = details(&e, "a.json");
    let errors: Vec<&Value> = d.iter().filter(|r| r["tag"].as_str().is_some_and(|t| t.starts_with("Error:"))).collect();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0]["text"], "line 151", "an error row is shown by its line");
    assert!(errors[0]["tag"].as_str().unwrap().contains("not one of catalogs"), "{}", errors[0]);
    assert!(!std::fs::read_to_string(e.root.join("a.json")).unwrap().contains(MARK));
}

#[test]
fn a_column_that_does_not_match_is_mapped_by_a_pick() {
    let e = setup();
    let p = fixture(&e, "keys.csv", &csv_rows("project,env,public_key,Secret", None));
    let s = format!(
        "{}wait-for 15000 /quickInput/message == \"Column 'Secret' is:\"\n{}{}{}{}{}",
        from_file(&p),
        dump(&e, "map.json"),
        pick("secret_key"),
        "wait-for 15000 /quickInput/message != \"Column 'Secret' is:\"\n",
        continue_to_preview(),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = state(&e, "map.json")["quickInput"].clone();
    let items: Vec<&str> = q["items"].as_array().unwrap().iter().map(|i| i.as_str().unwrap()).collect();
    assert_eq!(items, ["project", "environment", "public_key", "secret_key", "label", "base_url", "Title to split with a pattern...", "Ignore"], "{q}");
    assert_eq!(bullets(&e, "a.json")[0], "150 key sets: 150 new, 0 replace, 0 unchanged, 0 errors");
}

#[test]
fn an_env_file_asks_for_the_pattern_with_a_proposal() {
    let e = setup();
    let mut text = String::new();
    for (proj, env) in [("CATALOG", "STAGE"), ("CATALOG", "TST"), ("BRISTOL", "STAGE"), ("BRISTOL", "PROD")] {
        for f in ["PUBLIC_KEY", "SECRET_KEY"] {
            text += &format!("CATALOGS_{proj}_{env}_{f}={}-{MARK}-{proj}-{env}-0001\n", f.to_lowercase());
        }
    }
    let p = fixture(&e, "keys.env", &text);
    let s = format!("{}wait-for 15000 /quickInput/mode == \"prompt\"\n{}key enter\n{}{}", from_file(&p), dump(&e, "prompt.json"), continue_to_preview(), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = state(&e, "prompt.json")["quickInput"].clone();
    assert_eq!(q["message"], "Name pattern", "{q}");
    assert_eq!(q["text"], "CATALOGS_{PROJECT}_{ENV}_{FIELD}", "{q}");
    assert_eq!(bullets(&e, "a.json")[0], "4 key sets: 4 new, 0 replace, 0 unchanged, 0 errors");
    assert_eq!(state(&e, "a.json")["vault"]["import"]["format"], "env");
    assert!(!std::fs::read_to_string(e.root.join("a.json")).unwrap().contains(MARK));
}

#[test]
fn paste_from_clipboard_is_a_source() {
    let e = setup();
    let text = csv().replace('\n', "\\n");
    let s = format!(
        "{SHOWN}{}cmd workbench.action.files.newUntitledFile\ntext {text}\nkey ctrl+a\nkey ctrl+c\nkey backspace\nsettle\n{}{}{}",
        unlock(),
        cmd("vault.importKeys", json!({"key": "t:catalogs", "source": "clipboard"})),
        continue_to_preview(),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["modal"]["message"], "Import 150 key sets into catalogs?", "{}", a["modal"]);
    assert_eq!(bullets(&e, "a.json")[0], "150 key sets: 150 new, 0 replace, 0 unchanged, 0 errors");
    assert_eq!(a["vault"]["import"]["rows"], 150);
    // The preview (and the rest of the dump) holds no pasted value
    assert!(!a["modal"].to_string().contains(MARK), "the preview holds a secret cell");
    assert!(!a_dump_holds(&e, "a.json", MARK), "the dump holds a secret cell");
    assert!(!out.contains(MARK), "the app's output holds a secret cell");
}

#[test]
fn the_check_row_is_disabled_without_a_test_request() {
    let mut t = catalogs_template("http://127.0.0.1:9");
    t.test = None;
    let e = setup_with(t);
    let p = fixture(&e, "keys.csv", &csv());
    let s = format!("{}{}{}", from_file(&p), continue_to_preview(), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let c = state(&e, "a.json")["modal"]["check"].clone();
    assert_eq!(c["label"], "Test new keys first and import only the ones that pass", "{c}");
    assert_eq!(c["enabled"], false, "{c}");
    assert_eq!(c["on"], false);
}

#[test]
fn an_empty_file_says_why_and_shows_no_preview() {
    let e = setup();
    let p = fixture(&e, "keys.csv", "");
    let s = format!("{}wait-for 15000 /notifications != []\nsettle\n{}", from_file(&p), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["notifications"], json!(["The file has no rows."]), "{}", a["notifications"]);
    assert_eq!(a["modal"], Value::Null);
    assert_eq!(a["quickInput"], Value::Null);
}

/// Security: rows without a header row. The service reads the first record as a row of
/// data (150 rows, 150 key sets) and hands out no header, so neither the mapping picks nor the detected pick nor the preview paints
/// or dumps a cell of it.
#[test]
fn rows_without_a_header_are_never_shown() {
    let e = setup();
    let text = csv();
    let body = text.split_once('\n').unwrap().1;
    let p = fixture(&e, "keys.csv", body);
    let painted = |n: &str| format!("dump-painted {}\n", e.root.join(n).display());
    let s = format!(
        "{}wait-for 15000 /quickInput/mode == \"pick\"\nsettle\n{}{}{}{}{}{}wait-for 15000 /quickInput/items/0 == \"Continue\"\nsettle\n{}{}{}{MODAL}settle\n{}{}",
        from_file(&p),
        dump(&e, "map.json"),
        painted("map-p.json"),
        pick("project"),
        pick("environment"),
        pick("public_key"),
        pick("secret_key"),
        dump(&e, "detected.json"),
        painted("detected-p.json"),
        pick("Continue"),
        dump(&e, "a.json"),
        painted("a-p.json")
    );
    let (code, out) = run_rendered(&e, &s);
    assert_eq!(code, 0, "{out}");
    for n in ["map.json", "map-p.json", "detected.json", "detected-p.json", "a.json", "a-p.json"] {
        assert!(!a_dump_holds(&e, n, MARK), "{n} holds a secret cell");
    }
    assert!(!out.contains(MARK), "the app's output holds a secret cell");
    assert_eq!(state(&e, "map.json")["quickInput"]["message"], "Column 1 is:");
    assert_eq!(state(&e, "detected.json")["quickInput"]["message"], "CSV, 150 rows, 4 columns without names");
    assert_eq!(bullets(&e, "a.json")[0], "150 key sets: 150 new, 0 replace, 0 unchanged, 0 errors");
}

/// Ruling (security): a project cell that is not a valid name (a secret column with `+`,
/// mapped by mistake) is never shown: the rows are errors shown by their line, and their
/// reasons repeat no cell.
#[test]
fn an_invalid_project_name_is_never_shown() {
    let e = setup();
    let mut text = String::from("env,public_key,key\n");
    for (i, env) in ENVS.iter().enumerate() {
        // short and with `+`: not key-shaped, but not a valid project name either
        text += &format!("{env},pk-{MARK}-{i}-0001,{MARK}+{i}\n");
    }
    let p = fixture(&e, "keys.csv", &text);
    let painted = e.root.join("a-p.json");
    let s = format!(
        "{}wait-for 15000 /quickInput/message == \"Column 'key' is:\"\n{}wait-for 15000 /quickInput/items/0 == \"Continue\"\n{}{MODAL}settle\n{}dump-painted {}\n",
        from_file(&p),
        pick("project"),
        pick("Continue"),
        dump(&e, "a.json"),
        painted.display()
    );
    let (code, out) = run_rendered(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert!(!a_dump_holds(&e, "a.json", MARK), "the dump holds a secret cell");
    assert!(!a_dump_holds(&e, "a-p.json", MARK), "the painted text holds a secret cell");
    assert!(!out.contains(MARK));
    let d = details(&e, "a.json");
    assert_eq!(d[0]["text"], "line 2");
    assert!(d[0]["tag"].as_str().unwrap().starts_with("Error: not a valid project name ("), "{}", d[0]);
    assert_eq!(state(&e, "a.json")["modal"]["buttons"], json!(["Close"]), "nothing importable");
}

/// Security: a folder or a missing file is refused by the service with a message that
/// names no path (notifications, the dump, the app's output and log).
#[test]
fn a_file_that_cannot_be_read_is_named_by_no_path() {
    let e = setup();
    let dir = e.root.join("zq7folder");
    std::fs::create_dir(&dir).unwrap();
    let missing = e.root.join("zq7missing.csv");
    let s = format!(
        "{SHOWN}{}{}wait-for 15000 /notifications != []\n{}wait-for 15000 /notifications/1 != null\nsettle\n{}",
        unlock(),
        cmd("vault.importKeys", json!({"key": "t:catalogs", "path": dir.display().to_string()})),
        cmd("vault.importKeys", json!({"key": "t:catalogs", "path": missing.display().to_string()})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert!(!a_dump_holds(&e, "a.json", "zq7"), "the dump holds the path");
    assert!(!out.contains("zq7folder") && !out.contains("zq7missing"), "the app's output holds the path: {out}");
    let a = state(&e, "a.json");
    assert_eq!(a["notifications"], json!(["That is a folder, not a file.", "The file does not exist."]));
    assert_eq!(a["vault"]["error"], "The file does not exist.");
}

/// Ruling: JSON gets the automatic mapping step like CSV.
#[test]
fn a_json_key_that_does_not_match_is_mapped_by_a_pick() {
    let e = setup();
    let mut items = Vec::new();
    for (i, env) in ENVS.iter().enumerate() {
        items.push(json!({"project": "catalog", "env": env, "public_key": format!("pk-{MARK}-{i}-0001"), "Secret": format!("sk-{MARK}-{i}-secret-0001")}));
    }
    let p = fixture(&e, "keys.json", &serde_json::to_string(&items).unwrap());
    let s = format!("{}wait-for 15000 /quickInput/message == \"Column 'Secret' is:\"\n{}{}{}", from_file(&p), pick("secret_key"), continue_to_preview(), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(bullets(&e, "a.json")[0], "3 key sets: 3 new, 0 replace, 0 unchanged, 0 errors");
    assert_eq!(state(&e, "a.json")["vault"]["import"]["format"], "json");
    assert!(!a_dump_holds(&e, "a.json", MARK));
}

/// A key-shaped cell (`sk-ex-<uuid>`, which passes the name grammar)
/// mapped by mistake to the project, while the secret fields are all there, is an error row
/// that shows no cell, painted or dumped.
#[test]
fn a_key_shaped_project_is_an_error_row() {
    let e = setup();
    let mut text = String::from("env,public_key,secret_key,ref\n");
    for (i, env) in ENVS.iter().enumerate() {
        text += &format!("{env},pk-{MARK}-{i}-0001,sk-{MARK}-{i}-secret-0001,sk-ex-{MARK}-1b2c3d4e-5f60-7182-93a4-b5c6d7e8f90{i}\n");
    }
    let p = fixture(&e, "keys.csv", &text);
    let painted = e.root.join("a-p.json");
    let s = format!(
        "{}wait-for 15000 /quickInput/message == \"Column 'ref' is:\"\n{}wait-for 15000 /quickInput/items/0 == \"Continue\"\n{}{MODAL}settle\n{}dump-painted {}\n",
        from_file(&p),
        pick("project"),
        pick("Continue"),
        dump(&e, "a.json"),
        painted.display()
    );
    let (code, out) = run_rendered(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert!(!a_dump_holds(&e, "a.json", MARK), "the dump holds a secret cell");
    assert!(!a_dump_holds(&e, "a-p.json", MARK), "the painted text holds a secret cell");
    assert!(!out.contains(MARK));
    let d = details(&e, "a.json");
    assert_eq!(d[0]["text"], "line 2");
    assert_eq!(d[0]["tag"], "Error: the project looks like a key");
    assert_eq!(bullets(&e, "a.json")[0], "3 key sets: 0 new, 0 replace, 0 unchanged, 3 errors");
    assert_eq!(state(&e, "a.json")["modal"]["buttons"], json!(["Close"]));
}

// --- apply, test first, the notification, Move File to Trash, rotation, export,
// forget all keys ----------------------------------------------------------------------------

/// Choose Import on the preview (after its input guard; Import is left of Cancel).
const IMPORT: &str = "wait-for 5000 /modal/guarded == true\nadvance 500\nkey left\nkey enter\n";
/// The import's answer is here (`/vault/import/last`), and a frame after it.
const IMPORTED: &str = "wait-for 60000 /vault/import/last != null\nsettle\n";

/// `ferrum --no-render --script` on the workspace, as [`run`], with the trash of the
/// freedesktop spec (`XDG_DATA_HOME`) inside the test's folder: Move File to Trash never
/// reaches the user's own trash.
fn run_own_trash(e: &Env, script: &str) -> (i32, String) {
    let script_path = e.root.join("script.txt");
    std::fs::write(&script_path, script).unwrap();
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--script").arg(&script_path).arg(&e.ws);
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", e.root.join("state")).env("FERRUM_LOG", "warn").env("XDG_DATA_HOME", e.root.join("xdg"));
    let home = e.root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    cmd.env("HOME", &home).env("USERPROFILE", &home);
    let out = crate::vault_env::common::output(&mut cmd);
    (out.status.code().unwrap_or(-1), format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

fn notifications(e: &Env, name: &str) -> Vec<String> {
    state(e, name)["notifications"].as_array().into_iter().flatten().map(|n| n.as_str().unwrap_or_default().to_string()).collect()
}

/// The notification a file import of `n` key sets into catalogs shows.
fn imported_text(n: usize, p: &Path) -> String {
    format!("Imported {n} key sets into catalogs. Ferrum did not keep the file. You can delete {} now.", p.display())
}

/// The catalogs template against `server`; the vault holds the key pairs of `text` (a CSV
/// as [`csv_rows`] writes it), one instance each.
fn seed_from(e: &Env, origin: &str, text: &str) {
    let (_, keys) = Script::catalogs(text);
    let refs: Vec<String> = keys.iter().map(|k| format!("catalogs/{}/{}", k.project, k.env)).collect();
    let pairs: Vec<[(&str, &str); 2]> = keys.iter().map(|k| [("public_key", k.public_key.as_str()), ("secret_key", k.secret_key.as_str())]).collect();
    let entries: Vec<(&str, &[(&str, &str)])> = refs.iter().zip(&pairs).map(|(r, p)| (r.as_str(), &p[..])).collect();
    seed(e, &[catalogs_template(origin)], &entries);
}

/// [`csv`] with the secret key of the rows `which` (project, environment) changed.
fn csv_changing(which: impl Fn(usize, &str) -> bool) -> String {
    let mut s = String::from("project,env,public_key,secret_key\n");
    for p in 0..50 {
        for env in ENVS {
            let n = if which(p, env) { "0002" } else { "0001" };
            s += &format!("Catalog{p:02},{env},pk-{MARK}-{p:02}-{env}-0001,sk-{MARK}-{p:02}-{env}-secret-{n}\n");
        }
    }
    s
}

#[test]
fn import_writes_the_vault_once_and_tells_the_user_to_delete_the_file() {
    let e = setup();
    let p = fixture(&e, "keys.csv", &csv());
    let s = format!("{}{}{IMPORT}{IMPORTED}{}", from_file(&p), continue_to_preview(), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    // Security: no value in the dump (the notification is in it) or the output
    assert!(!a_dump_holds(&e, "a.json", MARK), "the dump holds a secret cell");
    assert!(!out.contains(MARK), "the app's output holds a secret cell");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["counts"]["instances"], 150, "{}", a["vault"]["import"]);
    assert_eq!(a["vault"]["counts"]["noKeys"], 0);
    assert_eq!(a["vault"]["import"]["last"], json!({"imported": 150, "failedTests": 0, "vaultWrites": 1, "path": p.display().to_string()}));
    assert_eq!(a["vault"]["import"]["stage"], "source");
    assert_eq!(a["modal"], Value::Null);
    assert_eq!(notifications(&e, "a.json"), [imported_text(150, &p)]);
    assert!(p.exists(), "nothing deletes the file without the click");
    assert_eq!(vault_ids(&e).len(), 300);
}

/// Moves a file to the trash: only where the trash is the freedesktop one, which
/// `run_own_trash` keeps inside the test's folder (Windows and macOS would use the user's
/// own Recycle Bin or Trash). That nothing moves the file before the click is checked on
/// every platform by `import_writes_the_vault_once_and_tells_the_user_to_delete_the_file`.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn move_file_to_trash_happens_only_on_the_click() {
    let e = setup();
    let p = fixture(&e, "keys.csv", &csv());
    let s = format!(
        "{}{}{IMPORT}{IMPORTED}wait 1000\n{}click-toast Move File to Trash\nwait 1000\n{}",
        from_file(&p),
        continue_to_preview(),
        dump(&e, "before.json"),
        dump(&e, "a.json")
    );
    let (code, out) = run_own_trash(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(notifications(&e, "before.json"), [imported_text(150, &p)], "the file stays until the click");
    assert!(!p.exists(), "the click moved the file to the trash");
    let n = notifications(&e, "a.json");
    assert!(n.contains(&"Moved keys.csv to the trash.".to_string()), "{n:?}");
    assert!(!n.contains(&imported_text(150, &p)), "the notification with the button went: {n:?}");
    assert!(walk(&e.root.join("xdg")).iter().any(|f| f.file_name().is_some_and(|n| n == "keys.csv")), "in the trash, not unlinked");
}

#[test]
fn the_trash_command_refuses_any_other_path() {
    let e = setup();
    let p = fixture(&e, "keys.csv", &csv());
    let keep = e.ws.join("keep.txt");
    std::fs::write(&keep, "keep").unwrap();
    let other = cmd("vault.moveFileToTrash", json!({"path": keep.display().to_string()}));
    // before any import, and after one
    let s = format!("{SHOWN}{other}wait 1000\n{}{}{IMPORT}{IMPORTED}{other}wait 1000\n{}{}wait 1000\n{}", from_file(&p), continue_to_preview(), dump(&e, "a.json"), cmd("vault.moveFileToTrash", json!({})), dump(&e, "b.json"));
    let (code, out) = run_own_trash(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert!(keep.exists(), "another path is never moved");
    assert!(p.exists(), "only the click moves the import's file");
    let n = notifications(&e, "a.json");
    assert!(n.contains(&"Only the file of the last import can be moved to the trash.".to_string()), "{n:?}");
    assert!(n.contains(&imported_text(150, &p)), "{n:?}");
}

#[test]
fn a_file_inside_the_folder_gets_the_commit_warning() {
    let e = setup();
    let p = e.ws.join("keys.csv");
    std::fs::write(&p, csv()).unwrap();
    let s = format!("{}{}{IMPORT}{IMPORTED}{}", from_file(&p), continue_to_preview(), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let want = format!("{} This file is inside your project folder; make sure it is not committed.", imported_text(150, &p));
    assert_eq!(notifications(&e, "a.json"), [want]);
}

#[test]
fn a_clipboard_import_has_no_file_to_delete() {
    let e = setup();
    let s = format!(
        "{SHOWN}{}cmd workbench.action.files.newUntitledFile\ntext {}\nkey ctrl+a\nkey ctrl+c\nkey backspace\nsettle\n{}{}{IMPORT}{IMPORTED}{}",
        unlock(),
        csv().replace('\n', "\\n"),
        cmd("vault.importKeys", json!({"key": "t:catalogs", "source": "clipboard"})),
        continue_to_preview(),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(notifications(&e, "a.json"), ["Imported 150 key sets into catalogs."]);
    assert_eq!(state(&e, "a.json")["vault"]["import"]["last"]["path"], Value::Null);
}

#[test]
fn test_first_imports_147_of_150() {
    let (script, _) = Script::catalogs(&csv());
    let server = FakeServer::start(script).expect("the fake server");
    let e = setup_with(catalogs_template(&server.origin()));
    // three rows carry a secret key the server does not know
    let p = fixture(&e, "keys.csv", &csv_changing(|p, env| env == "tst" && p % 20 == 5));
    let s = format!(
        "{}{}wait-for 5000 /modal/guarded == true\nadvance 500\nkey shift+tab\nkey enter\n{}{IMPORT}wait-for 15000 /vault/tests/running == true\n{}{IMPORTED}{}",
        from_file(&p),
        continue_to_preview(),
        dump(&e, "checked.json"),
        dump(&e, "running.json"),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "checked.json")["modal"]["check"]["on"], true);
    let running = state(&e, "running.json");
    // The first row under it
    let first = below_status(running["vault"]["tree"]["list"].as_array().unwrap())[0].clone();
    assert_eq!(first["kind"], "Progress", "{first}");
    assert!(first["label"].as_str().unwrap().starts_with("Testing ") && first["label"].as_str().unwrap().ends_with(" of 150"), "{first}");
    assert_eq!(first["text"], "Cancel");
    let a = state(&e, "a.json");
    let want = format!("{} 3 key sets failed the test and were not imported.", imported_text(147, &p));
    assert_eq!(notifications(&e, "a.json"), [want]);
    assert_eq!(a["vault"]["counts"]["instances"], 147);
    assert_eq!(a["vault"]["import"]["last"]["imported"], 147);
    assert_eq!(a["vault"]["import"]["last"]["failedTests"], 3);
    assert_eq!(a["vault"]["import"]["last"]["vaultWrites"], 1);
    assert_eq!(server.requests().len(), 150);
    assert!(!out.contains(MARK));
}

#[test]
fn cancel_during_test_first_imports_nothing() {
    let (script, _) = Script::catalogs(&csv());
    let server = FakeServer::start(script).expect("the fake server");
    let mut t = catalogs_template(&server.origin());
    // 2 tests a second: the run is still going when Cancel comes
    t.limits.per_second = 2;
    let e = setup_with(t);
    let vault_before = std::fs::read(vault_dir(&e).join("vault.bin")).unwrap();
    let p = fixture(&e, "keys.csv", &csv());
    let s = format!(
        "{}{}wait-for 5000 /modal/guarded == true\nadvance 500\nkey shift+tab\nkey enter\n{IMPORT}wait-for 15000 /vault/tests/running == true\n{}wait-for 15000 /vault/tests/running == false\nsettle\nwait 500\n{}",
        from_file(&p),
        continue_to_preview(),
        cmd("vault.cancelTests", json!({})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["counts"]["instances"], 0);
    assert_eq!(a["vault"]["tests"]["cancelled"], true);
    assert_eq!(a["vault"]["import"]["stage"], "source");
    assert_eq!(a["vault"]["import"]["last"], Value::Null);
    assert!(notifications(&e, "a.json").iter().all(|n| !n.starts_with("Imported")), "{:?}", notifications(&e, "a.json"));
    assert_eq!(std::fs::read(vault_dir(&e).join("vault.bin")).unwrap(), vault_before, "nothing was written");
}

#[test]
fn rotation_replaces_and_restore_previous_brings_the_old_keys_back() {
    let (script, _) = Script::catalogs(&csv());
    let server = FakeServer::start(script).expect("the fake server");
    let e = env();
    seed_from(&e, &server.origin(), &csv());
    // nine key sets rotated: catalog00..02, every environment
    let p = fixture(&e, "rotated.csv", &csv_changing(|p, _| p < 3));
    let test = cmd("vault.test", json!({"key": "i:catalogs/catalog00/stage"}));
    let ended = "wait-for 60000 /vault/tests/running == false\nsettle\n";
    let s = format!(
        "{}{}{}{IMPORT}{IMPORTED}{test}wait-for 15000 /vault/tests/running == true\n{ended}{}{}{test}wait-for 15000 /vault/tests/running == true\n{ended}{}",
        from_file(&p),
        continue_to_preview(),
        dump(&e, "preview.json"),
        dump(&e, "a.json"),
        cmd("vault.restorePrevious", json!({"key": "t:catalogs"})),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(bullets(&e, "preview.json")[0], "150 key sets: 0 new, 9 replace, 141 unchanged, 0 errors");
    let d = details(&e, "preview.json");
    assert_eq!(d[0]["text"], "catalog00 / stage");
    assert_eq!(d[0]["tag"], "Replaces keys");
    assert_eq!(state(&e, "preview.json")["modal"]["message"], "Import 9 key sets into catalogs?");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["import"]["last"]["imported"], 9);
    assert_eq!(a["vault"]["import"]["last"]["vaultWrites"], 1);
    assert_eq!(a["vault"]["tests"]["failed"], 1, "the server knows the old key: 401");
    let b = state(&e, "b.json");
    assert_eq!(b["vault"]["tests"], json!({"running": false, "done": 1, "total": 1, "failed": 0, "cancelled": false}), "the old keys are back");
    assert!(!out.contains(MARK));
}

#[test]
fn export_writes_names_and_no_key() {
    let e = env();
    seed_from(&e, "http://127.0.0.1:9", &csv());
    let out_file = e.root.join("templates.json");
    let s = format!(
        "{SHOWN}{}{}wait-for 5000 /quickInput/mode == \"prompt\"\n{}key escape\n{}wait-for 15000 /notifications/0 != null\n{}",
        // the vault is open: its values are at hand, and still none may reach the file
        unlock(),
        cmd("vault.exportTemplates", json!({})),
        dump(&e, "prompt.json"),
        // Only the test-only wrapper lets the arguments answer the question
        cmd("vault.test.confirmed", json!({"command": "vault.exportTemplates", "args": {"path": out_file.display().to_string()}})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = &state(&e, "prompt.json")["quickInput"];
    assert_eq!(q["message"], "Export templates to (a file path)", "{q}");
    assert!(q["text"].as_str().is_some_and(|v| v.ends_with("ferrum-connections-templates.json")), "{q}");
    assert_eq!(notifications(&e, "a.json"), ["Exported 1 template and 150 instance names. The file contains no keys."]);
    let text = std::fs::read_to_string(&out_file).unwrap();
    assert!(text.contains("contains_no_keys"), "{text}");
    assert!(text.contains("catalogs/catalog00/stage"), "{text}");
    // Security: no key, nor a part of one
    assert!(!text.contains(MARK), "the export holds a key");
    assert!(!text.contains("secret-0001") && !text.contains("-0001\""), "the export holds a key");
}

#[test]
fn export_into_the_connections_directory_is_refused() {
    let e = env();
    seed_from(&e, "http://127.0.0.1:9", &csv());
    let log_dir = vault_dir(&e).join("log");
    std::fs::create_dir_all(&log_dir).unwrap();
    let log = log_dir.join("catalogs.log");
    std::fs::write(&log, "a call log\n").unwrap();
    // Only the test-only wrapper lets the arguments answer the question
    let s = format!("{SHOWN}{}wait-for 15000 /notifications/0 != null\n{}", cmd("vault.test.confirmed", json!({"command": "vault.exportTemplates", "args": {"path": log.display().to_string()}})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "a call log\n", "the call log was overwritten");
    let n = notifications(&e, "a.json");
    assert!(n.iter().any(|m| m == "Choose a folder outside the vault folder."), "{n:?}");
}

#[test]
fn forget_all_keys_asks_and_then_every_row_has_no_keys() {
    let e = env();
    seed_from(&e, "http://127.0.0.1:9", &csv());
    let s = format!(
        "{SHOWN}{}{}{}{}wait-for 5000 /modal/guarded == true\nadvance 500\nkey left\nkey enter\nwait-for 15000 /vault/counts/noKeys == 150\n{}",
        unlock(),
        cmd("vault.forgetAllKeys", json!({})),
        MODAL,
        dump(&e, "ask.json"),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let m = &state(&e, "ask.json")["modal"];
    assert_eq!(m["message"], "Forget all keys?");
    assert_eq!(m["detail"], "Every stored key of every connection is removed from the vault. Templates and instances stay. This cannot be undone.");
    assert_eq!(m["buttons"], json!(["Forget All Keys", "Cancel"]));
    assert_eq!(m["default"], "Cancel");
    assert_eq!(m["irreversible"], json!(["Forget All Keys"]));
    assert_eq!(state(&e, "ask.json")["vault"]["counts"]["noKeys"], 0, "nothing is removed before the answer");
    let c = &state(&e, "a.json")["vault"]["counts"];
    assert_eq!((c["templates"].as_u64(), c["instances"].as_u64(), c["noKeys"].as_u64()), (Some(1), Some(150), Some(150)));
    assert_eq!(vault_ids(&e), Vec::<String>::new(), "the keys left the vault");
}

/// A vault locked under the preview: Import asks for the passphrase; Escape there ends the
/// import (nothing stays applying, nothing is written). Not on Windows: its key-store vault
/// asks nothing.
#[cfg(not(windows))]
#[test]
fn a_cancelled_unlock_on_import_ends_the_import() {
    let e = setup();
    let p = fixture(&e, "keys.csv", &csv());
    let s = format!(
        "{}{}{}wait-for 15000 /vault/file/state == \"locked\"\n{IMPORT}wait-for 5000 /quickInput/mode == \"secret\"\nkey escape\nwait 500\n{}",
        from_file(&p),
        continue_to_preview(),
        cmd("vault.lock", json!({})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["import"]["stage"], "source", "{}", a["vault"]["import"]);
    assert_eq!(a["vault"]["import"]["discarded"], 1, "ImportDiscard once");
    assert_eq!(a["vault"]["import"]["last"], Value::Null);
    assert_eq!(a["vault"]["counts"]["instances"], 0);
    assert_eq!(a["quickInput"], Value::Null);
}

/// The same after a wrong passphrase: the retry's prompt ends the import on Escape too.
#[cfg(not(windows))]
#[test]
fn a_wrong_passphrase_then_escape_ends_the_import() {
    let e = setup();
    let p = fixture(&e, "keys.csv", &csv());
    let s = format!(
        "{}{}{}wait-for 15000 /vault/file/state == \"locked\"\n{IMPORT}wait-for 5000 /quickInput/mode == \"secret\"\ntext not the passphrase at all\nkey enter\n\
         wait-for 15000 /quickInput/message == \"That passphrase does not open the vault. Try again.\"\n{}key escape\nwait 500\n{}",
        from_file(&p),
        continue_to_preview(),
        cmd("vault.lock", json!({})),
        dump(&e, "retry.json"),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "retry.json")["vault"]["import"]["stage"], "applying", "waiting for the vault");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["import"]["stage"], "source", "{}", a["vault"]["import"]);
    assert_eq!(a["vault"]["import"]["discarded"], 1, "ImportDiscard once");
    assert_eq!(a["vault"]["import"]["last"], Value::Null);
    assert_eq!(a["vault"]["counts"]["instances"], 0);
    assert_eq!(a["notifications"], json!(["The vault is locked."]));
}

/// No vault and no keyring: Import Keys asks to set a passphrase first; once set, the import
/// goes on and applies.
#[cfg(target_os = "linux")]
#[test]
fn without_a_keyring_the_passphrase_is_set_and_the_import_applies() {
    // No vault.bin and a template made in this run through the template form, so the first
    // keys seal it (a template file from before the run needs review, which the
    // app answers from then on; the fixture changes, not the product: not a weakening).
    let e = env();
    let mut made = cmd("vault.addTemplate", Value::Null);
    for (f, v) in [
        ("name", json!("catalogs")),
        ("description", json!("Catalog services")),
        ("base_url", json!("http://127.0.0.1:9/p/{project}/{env}")),
        ("has_projects", json!(true)),
        ("env.add", json!("stage")),
        ("env.add", json!("tst")),
        ("env.add", json!("prod")),
        ("env.2.protected", json!(true)),
        ("auth.scheme", json!("basic")),
        ("auth.username", json!("public_key")),
        ("auth.password", json!("secret_key")),
        ("test.method", json!("GET")),
        ("test.path", json!("/echo")),
    ] {
        made += &cmd("vault.form.set", json!({"field": f, "value": v}));
    }
    made += &cmd("vault.form.save", Value::Null);
    made += "wait-for 15000 /vault/counts/templates == 1\nwait-for 15000 /vault/form == null\n";
    let p = fixture(&e, "keys.csv", &csv());
    let s = format!(
        "{SHOWN}{made}{}wait-for 5000 /modal != null\nadvance 500\nkey tab\nkey enter\n\
         wait-for 5000 /vault/unlock/asking == \"set\"\ntext {PASS}\nkey enter\nwait-for 5000 /vault/unlock/asking == \"repeat\"\ntext {PASS}\nkey enter\n\
         {}{IMPORT}{IMPORTED}{}",
        cmd("vault.importKeys", json!({"key": "t:catalogs", "path": p.display().to_string()})),
        continue_to_preview(),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["file"]["state"], "open");
    assert_eq!(a["vault"]["counts"]["instances"], 150);
    assert_eq!(a["vault"]["import"]["last"]["vaultWrites"], 1);
    assert_eq!(a["vault"]["import"]["discarded"], 0);
}

/// Test first while another test run goes: the import is not applied, and says so.
#[test]
fn test_first_during_a_test_run_is_refused() {
    let (script, _) = Script::catalogs(&csv());
    let server = FakeServer::start(script).expect("the fake server");
    let e = env();
    let mut t = catalogs_template(&server.origin());
    // 2 tests a second: the run of every instance is still going when Import comes
    t.limits.per_second = 2;
    let (_, keys) = Script::catalogs(&csv());
    let refs: Vec<String> = keys.iter().map(|k| format!("catalogs/{}/{}", k.project, k.env)).collect();
    let pairs: Vec<[(&str, &str); 2]> = keys.iter().map(|k| [("public_key", k.public_key.as_str()), ("secret_key", k.secret_key.as_str())]).collect();
    let entries: Vec<(&str, &[(&str, &str)])> = refs.iter().zip(&pairs).map(|(r, p)| (r.as_str(), &p[..])).collect();
    seed(&e, &[t], &entries);
    let vault_before = std::fs::read(vault_dir(&e).join("vault.bin")).unwrap();
    let p = fixture(&e, "rotated.csv", &csv_changing(|p, _| p < 3));
    let s = format!(
        "{SHOWN}{}{}wait-for 15000 /vault/tests/running == true\n{}{}wait-for 5000 /modal/guarded == true\nadvance 500\nkey shift+tab\nkey enter\n{IMPORT}wait 500\n{}{}wait-for 15000 /vault/tests/running == false\n",
        unlock(),
        cmd("vault.test", json!({})),
        // the flow without its view and unlock steps (both done above)
        &from_file(&p)[SHOWN.len() + unlock().len()..],
        continue_to_preview(),
        dump(&e, "a.json"),
        cmd("vault.cancelTests", json!({}))
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let n = notifications(&e, "a.json");
    assert!(n.contains(&"A test run is in progress; the import was not applied. Import the file again when it ends.".to_string()), "{n:?}");
    assert_eq!(a["vault"]["import"]["stage"], "source");
    assert_eq!(a["vault"]["import"]["last"], Value::Null);
    assert_eq!(std::fs::read(vault_dir(&e).join("vault.bin")).unwrap(), vault_before, "nothing was written");
}

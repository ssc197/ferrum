//! Import Keys: the source (a file through the system dialog, or the clipboard),
//! the format and column mapping, and the masked preview. Every secret cell holds
//! `zq7canary`; no dump, no painted text and no file the run left may hold it.

use crate::connections_env::*;
use ferrum_connections::model::Template;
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
        cmd("connections.importKeys", json!({"key": "t:catalogs"})),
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
    assert_eq!(a["connections"]["import"], json!({"stage": "preview", "template": "catalogs", "format": "csv", "summary": {"total": 150, "new": 150, "replace": 0, "unchanged": 0, "errors": 0}, "rows": 150, "last": null}));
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
    let vault = conn_dir(&e).join("vault.bin");
    let before = std::fs::read(&vault).unwrap();
    let s = format!("{}{}{ESCAPE}{}", from_file(&p), continue_to_preview(), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["modal"], Value::Null);
    assert_eq!(a["connections"]["counts"]["instances"], 0);
    assert_eq!(a["connections"]["import"]["stage"], "source", "{}", a["connections"]["import"]);
    assert_eq!(a["connections"]["import"]["rows"], 0, "the preview is gone");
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
    assert_eq!(state(&e, "a.json")["connections"]["import"]["format"], "env");
    assert!(!std::fs::read_to_string(e.root.join("a.json")).unwrap().contains(MARK));
}

#[test]
fn paste_from_clipboard_is_a_source() {
    let e = setup();
    let text = csv().replace('\n', "\\n");
    let s = format!(
        "{SHOWN}{}cmd workbench.action.files.newUntitledFile\ntext {text}\nkey ctrl+a\nkey ctrl+c\nkey backspace\nsettle\n{}{}{}",
        unlock(),
        cmd("connections.importKeys", json!({"key": "t:catalogs", "source": "clipboard"})),
        continue_to_preview(),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["modal"]["message"], "Import 150 key sets into catalogs?", "{}", a["modal"]);
    assert_eq!(bullets(&e, "a.json")[0], "150 key sets: 150 new, 0 replace, 0 unchanged, 0 errors");
    assert_eq!(a["connections"]["import"]["rows"], 150);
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
        cmd("connections.importKeys", json!({"key": "t:catalogs", "path": dir.display().to_string()})),
        cmd("connections.importKeys", json!({"key": "t:catalogs", "path": missing.display().to_string()})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert!(!a_dump_holds(&e, "a.json", "zq7"), "the dump holds the path");
    assert!(!out.contains("zq7folder") && !out.contains("zq7missing"), "the app's output holds the path: {out}");
    let a = state(&e, "a.json");
    assert_eq!(a["notifications"], json!(["That is a folder, not a file.", "The file does not exist."]));
    assert_eq!(a["connections"]["error"], "The file does not exist.");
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
    assert_eq!(state(&e, "a.json")["connections"]["import"]["format"], "json");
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

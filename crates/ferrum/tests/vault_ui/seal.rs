//! Settings changed outside Ferrum: the row at the top of the Vault view, Review
//! and confirm (the list shown is the list confirmed), the review step of a first use, and the
//! switch that runs the unlock or set-up step before it turns a template on. Files are edited
//! directly here to show they are not trusted; every fixture key holds `zq7canary`, which no
//! dump may hold.

use crate::vault_env::*;
use ferrum_vault::fake_http::{FakeServer, Script};
use ferrum_vault::keystore::MemoryKeyStore;
use ferrum_vault::model::{Connections, FieldInfo, Folders, Instance, Reads, Reference, Template};
use ferrum_vault::seal::{self, Drift, Sealed};
use ferrum_vault::store::VaultDir;
use serde_json::{Value, json};

const ORIGIN: &str = "http://127.0.0.1:9";
const STAGE: &str = "catalogs/catalog/stage";
const PAIR: [(&str, &str); 2] = [("public_key", "pk-zq7canary-1-0123456789"), ("secret_key", "sk-zq7canary-1-0123456789")];
const MARK: &str = "zq7canary";
const PAINTED: &str = "wait-for 15000 /vault/tree/painted > 0\n";
const CHANGED_ROW: &str = "Some settings were changed outside Ferrum. Agents use the confirmed values until you review them.";
const UNCONFIRMED_ROW: &str = "Some connections are not confirmed for agents yet.";
const ONCE_ROW: &str = "Ferrum now protects these settings. Review and confirm them once.";
/// Opens Review and confirm (what the row's link runs) and waits for its list.
const REVIEW: &str = "cmd vault.confirmSettings {}\nwait-for 5000 /modal/message contains \"changed outside Ferrum:\"\nsettle\n"; // The message counts the rows
/// The first-turn-on dialog or the review step answered with its first button (a focus move
/// past the input guard, then Enter).
/// A review list read to its end, then its first button clicked past its own guard
const READ_AND_CONFIRM: &str = "wait-for 5000 /modal != null\nadvance 500\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nadvance 500\nclick-at /modal/rects/0\n"; // Every row is paged through (End alone no longer enables Confirm)
const FIRST_BUTTON: &str = "wait-for 5000 /modal != null\nadvance 500\nkey tab\nkey enter\n";
/// Waits for the drift list of the open vault.
const DRIFTED: &str = "wait-for 15000 /vault/drift/0 != null\n";

fn drift(e: &Env, name: &str) -> Vec<Drift> {
    serde_json::from_value(state(e, name)["vault"]["drift"].clone()).expect("/vault/drift is a list of drift rows")
}

/// The tree's rows of the dump `name`.
fn rows(e: &Env, name: &str) -> Vec<Value> {
    state(e, name)["vault"]["tree"]["list"].as_array().cloned().unwrap_or_default()
}

/// The "changed outside Ferrum" row's text (its wrapped lines joined), empty when absent.
fn drift_row(e: &Env, name: &str) -> String {
    let lines: Vec<String> = rows(e, name).iter().filter(|r| r["key"] == "drift" || r["key"].as_str().is_some_and(|k| k.starts_with("drift:"))).map(|r| r["label"].as_str().unwrap_or_default().to_string()).collect();
    lines.join(" ")
}

/// The row's link (Review and confirm), Null when absent.
fn review_link(e: &Env, name: &str) -> Value {
    rows(e, name).into_iter().find(|r| r["key"] == "link:vault.confirmSettings").unwrap_or(Value::Null)
}

/// The texts of the open dialog's list.
fn details(e: &Env, name: &str) -> Vec<String> {
    state(e, name)["modal"]["summary"]["details"].as_array().into_iter().flatten().map(|d| d["text"].as_str().unwrap_or_default().to_string()).collect()
}

fn no_mark(e: &Env, names: &[&str], out: &str) {
    for n in names {
        let t = std::fs::read_to_string(e.root.join(n)).unwrap_or_default();
        assert!(!t.is_empty(), "{n} was written");
        assert!(!t.contains(MARK), "{n} holds a key");
    }
    assert!(!out.contains(MARK), "the output holds a key");
}

/// The catalogs template (sealed) and its stage instance with keys.
fn seed_stage(e: &Env) {
    seed(e, &[catalogs_template(ORIGIN)], &[(STAGE, &PAIR)]);
}

/// Edit `connections.json` as another program would.
fn edit_conns(e: &Env, f: impl FnOnce(&mut Value)) {
    let mut c = connections_json(e);
    f(&mut c);
    write_connections_json(e, &c);
}

/// The script line that writes `connections.json` mid-run.
fn write_conns_line(e: &Env, c: &Value) -> String {
    format!("write-file {} {}\n", vault_dir(e).join("connections.json").display(), serde_json::to_string(c).unwrap())
}

/// The vault's sealed copy (opened with the library after the run; outside Windows).
#[cfg(not(windows))]
fn copy_of(e: &Env) -> Option<Sealed> {
    use ferrum_vault::secret::SecretValue;
    use ferrum_vault::vault_file::{Unlock, VaultFile};
    let dir = VaultDir::open(&e.cfg, &MemoryKeyStore::new()).expect("the vault directory");
    let pass = SecretValue::from_str_copy(PASS);
    VaultFile::open(dir.root(), Unlock::Passphrase(&pass)).expect("open the vault").sealed().cloned()
}

/// A vault with an empty copy and `templates` only in `connections.json` (never seen by the
/// user in Ferrum).
fn files_only(e: &Env, templates: &[Template], instances: &[Instance]) {
    seed(e, &[], &[]);
    let dir = VaultDir::open(&e.cfg, &MemoryKeyStore::new()).expect("the vault directory");
    let mut c = Connections::default();
    for t in templates {
        c.add_template(t.clone()).unwrap();
    }
    for i in instances {
        c.upsert_instance(i.clone()).unwrap();
    }
    dir.save_connections(&c).unwrap();
}

fn folders_path(e: &Env) -> std::path::PathBuf {
    vault_dir(e).join("folders.json")
}

#[test]
fn a_file_edit_shows_the_row() {
    let e = env();
    seed_stage(&e);
    edit_conns(&e, |c| c["instances"][0]["base_url"] = json!(format!("{ORIGIN}/elsewhere/{{env}}")));
    let s = format!("{SHOWN}{}{PAINTED}{DRIFTED}settle\n{}", unlock(), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let d = drift(&e, "a.json");
    assert_eq!(d[0].what, format!("{STAGE}: base URL"));
    assert_eq!(d[0].now, format!("{ORIGIN}/elsewhere/{{env}}"));
    assert!(d[0].changed);
    assert_eq!(drift_row(&e, "a.json"), CHANGED_ROW);
    let link = review_link(&e, "a.json");
    assert_eq!(link["label"], "Review and confirm");
    assert!(link["rect"].is_array(), "the link is painted under the row: {link}");
    no_mark(&e, &["a.json"], &out);
}

#[test]
fn the_row_names_settings_and_the_review_shows_both_values() {
    let e = env();
    seed_stage(&e);
    edit_conns(&e, |c| c["templates"][0]["base_url"] = json!("https://user:pw@bücher.example/p/{project}/{env}"));
    let s = format!("{SHOWN}{}{PAINTED}{DRIFTED}settle\n{}{REVIEW}{}", unlock(), dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    // the row names settings, never a value
    let row = drift_row(&e, "a.json");
    assert_eq!(row, CHANGED_ROW);
    for r in rows(&e, "a.json") {
        let text = format!("{} {}", r["label"], r["text"]);
        assert!(!text.contains("://") && !text.contains("example"), "a row shows a URL: {text}");
    }
    let b = state(&e, "b.json");
    assert_eq!(b["modal"]["buttons"], json!(["Confirm", "Cancel"]));
    assert_eq!(b["modal"]["default"], "Cancel");
    let d = details(&e, "b.json");
    let at = d.iter().position(|t| t == "catalogs: base URL").unwrap_or_else(|| panic!("{d:#?}"));
    assert_eq!(d[at + 1], format!("{ORIGIN}/p/{{project}}/{{env}} \u{2192} https://xn--bcher-kva.example/p/{{project}}/{{env}}"), "both values, the host in ASCII form");
    let all = serde_json::to_string(&b["modal"]).unwrap();
    assert!(!all.contains("user:pw") && !all.contains("pw@") && !all.contains("bücher"), "{all}");
    no_mark(&e, &["a.json", "b.json"], &out);
}

#[test]
fn confirm_clears_the_row() {
    let e = env();
    seed_stage(&e);
    edit_conns(&e, |c| c["templates"][0]["base_url"] = json!("http://127.0.0.1:8/p/{project}/{env}"));
    let (code, out) = run(&e, &format!("{SHOWN}{}{PAINTED}{DRIFTED}settle\n{}", unlock(), dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let shown = drift(&e, "a.json");
    assert!(!shown.is_empty());
    let s = format!(
        "{SHOWN}{}{PAINTED}{DRIFTED}{}wait-for 15000 /vault/drift == []\n{PAINTED}settle\n{}",
        unlock(),
        // Only the test-only id answers a list from its digest
        cmd("vault.test.confirmSettings", json!({"seen": seal::drift_digest(&shown)})),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert!(drift(&e, "b.json").is_empty());
    assert_eq!(drift_row(&e, "b.json"), "", "the row is gone");
    assert!(review_link(&e, "b.json").is_null());
    #[cfg(not(windows))]
    assert_eq!(copy_of(&e).unwrap().templates["catalogs"].base_url, "http://127.0.0.1:8/p/{project}/{env}", "the copy holds what was confirmed");
}

#[test]
fn confirm_of_a_stale_review_is_refused() {
    let e = env();
    seed_stage(&e);
    edit_conns(&e, |c| c["templates"][0]["base_url"] = json!("http://127.0.0.1:8/p/{project}/{env}"));
    let mut again = connections_json(&e);
    again["templates"][0]["base_url"] = json!("http://127.0.0.1:7/p/{project}/{env}");
    // the list is open; the file changes again and the view hears of it; then Confirm
    let s = format!(
        "{SHOWN}{}{PAINTED}{DRIFTED}{REVIEW}{}{}cmd vault.refresh\nwait-for 15000 /vault/drift/0/now contains \"127.0.0.1:7\"\nadvance 500\nclick-at /modal/rects/0\nwait-for 15000 /modal/summary/details contains \"127.0.0.1:7\"\nsettle\n{}",
        unlock(),
        dump(&e, "a.json"),
        write_conns_line(&e, &again),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert!(details(&e, "a.json").iter().any(|t| t.contains("127.0.0.1:8")));
    let b = state(&e, "b.json");
    assert!(b["modal"]["message"].as_str().is_some_and(|m| m.ends_with("changed outside Ferrum: 1 changes where keys are sent or what is allowed")), "the list is shown again: {}", b["modal"]["message"]); // The message counts the rows
    let d = details(&e, "b.json");
    assert!(d.iter().any(|t| t.ends_with("127.0.0.1:7/p/{project}/{env}")), "the new values: {d:#?}");
    assert!(!d.iter().any(|t| t.contains("127.0.0.1:8")), "not the old ones: {d:#?}");
    assert!(b["notifications"].as_array().unwrap().iter().any(|n| n == "The files changed again. Review them once more."), "{}", b["notifications"]);
    let rows = drift(&e, "b.json");
    assert!(rows.iter().any(|r| r.what == "catalogs: base URL" && r.changed), "nothing was confirmed: {rows:#?}");
    #[cfg(not(windows))]
    assert_eq!(copy_of(&e).unwrap().templates["catalogs"].base_url, format!("{ORIGIN}/p/{{project}}/{{env}}"), "the copy is unchanged");
}

/// A passphrase `vault.bin` exactly as an older version wrote it (no copy, no id; generation 4) with
/// the stage keys `pk-`/`sk-zq7canary-5-0123456789`, sealed with [`PASS`] (Argon2id 64 KiB, 1,
/// 1; salt 5s, nonce 9s), as `ferrum-vault`'s `copyless_passphrase_vault` makes it.
#[cfg(not(windows))]
const COPYLESS_VAULT: &str = concat!(
    "465256540102050505050505050505050505050505054000000001000000010000000909090909090909090909090909090909090909090909091f12",
    "8d1307fe55e794766cc93996eb7a7a7020ab304d30e478b2bf2fda4652bbed6e006c4cbe4e995ddaf957d28c849025c2542e8b5956196a91e7140b28",
    "342160547c7f7c844d7ed06fb0233e2013af4d0646b2ceae5463cf3fcf8bd77dd6e6d5030e8ca6a2a71b1daf07fb33d99a17b136ff69ca038c4fab05",
    "d04298572b48194af8b1a05e62c6efbf974e2b5472790eba5bc9e8f2b0cfca214f24a803f8a3e42fc02b22fce6ef0ca8af3439372d986039634a828d",
    "30f85de1d0804feeed3d8d02fd380210a3dcf56d88284b04d56ee824c52d1647029c0282945a2359664744cb9209406c17c2dcf52bf02f820acb",
);

/// A vault of before the sealed copy existed with the stage instance, `folders.json` turning catalogs on for the
/// workspace and for a folder with a 400-character name.
#[cfg(not(windows))]
fn copyless(e: &Env) -> String {
    let dir = VaultDir::open(&e.cfg, &MemoryKeyStore::new()).expect("the vault directory");
    let mut c = Connections::default();
    c.add_template(catalogs_template(ORIGIN)).unwrap();
    let mut i = Instance::new(&Reference::parse(STAGE).unwrap());
    for f in ["public_key", "secret_key"] {
        i.fields_set.insert(f.into(), FieldInfo { len: 25, changed: "2026-12-01".into() });
    }
    c.upsert_instance(i).unwrap();
    dir.save_connections(&c).unwrap();
    let long = format!("/x/{}", "d".repeat(400));
    let mut f = Folders::default();
    f.set_on(&e.ws.to_string_lossy(), "catalogs", true);
    f.set_on(&long, "catalogs", true);
    dir.save_folders(&f).unwrap();
    let bytes: Vec<u8> = (0..COPYLESS_VAULT.len()).step_by(2).map(|i| u8::from_str_radix(&COPYLESS_VAULT[i..i + 2], 16).unwrap()).collect();
    std::fs::write(dir.root().join("vault.bin"), bytes).unwrap();
    long
}

#[cfg(not(windows))]
#[test]
fn a_copyless_vault_asks_to_confirm_once() {
    let e = env();
    let long = copyless(&e);
    let ws = e.ws.to_string_lossy().to_string();
    let s = format!("{SHOWN}{}{PAINTED}{DRIFTED}settle\n{}{REVIEW}{}advance 500\nkey escape\nwait 300\n", unlock(), dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(drift_row(&e, "a.json"), ONCE_ROW);
    assert!(!review_link(&e, "a.json").is_null());
    let b = state(&e, "b.json");
    let list = b["modal"]["summary"]["details"].as_array().cloned().unwrap_or_default();
    // the rows that grant access come first, each with its own box, none ticked
    let boxes: Vec<&Value> = list.iter().filter(|d| !d["check"].is_null()).collect();
    assert_eq!(boxes.len(), 2, "{list:#?}");
    assert!(boxes.iter().all(|d| d["check"] == false), "unticked by default");
    assert!(!list[0]["check"].is_null(), "an access row is first");
    let texts: Vec<String> = list.iter().map(|d| d["text"].as_str().unwrap_or_default().to_string()).collect();
    assert!(texts.iter().any(|t| t.contains(&long)), "the folder is shown whole: {texts:#?}");
    let ws_row = list.iter().position(|d| !d["check"].is_null() && d["text"].as_str().unwrap_or_default().contains(&format!("\"{ws}\""))).expect("the workspace's row");
    assert!(b["modal"]["summary"]["details"][ws_row]["checkRect"].is_array(), "its box is painted");
    no_mark(&e, &["a.json", "b.json"], &out);
    // tick the workspace's row only, then Confirm (a click on each)
    let s = format!(
        "{SHOWN}{}{PAINTED}{DRIFTED}{REVIEW}advance 500\nclick-at /modal/summary/details/{ws_row}/checkRect\n{}advance 500\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nadvance 500\nclick-at /modal/rects/0\nwait-for 15000 /vault/drift == []\nsettle\n{}", // Confirm answers once the list was scrolled to its end: paged through, End alone is not enough
        unlock(),
        dump(&e, "c.json"),
        dump(&e, "d.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let c = state(&e, "c.json");
    let ticked: Vec<bool> = c["modal"]["summary"]["details"].as_array().unwrap().iter().filter(|d| !d["check"].is_null()).map(|d| d["check"] == true).collect();
    assert_eq!(ticked.iter().filter(|t| **t).count(), 1, "one box ticked: {ticked:?}");
    assert_eq!(state(&e, "d.json")["vault"]["folder"]["on"], json!(["catalogs"]), "the ticked switch is adopted");
    let files = std::fs::read_to_string(folders_path(&e)).unwrap();
    assert!(!files.contains(&long), "the unticked one left folders.json");
    let copy = copy_of(&e).unwrap();
    assert_eq!(copy.folders.keys().cloned().collect::<Vec<_>>(), vec![ws]);
    no_mark(&e, &["c.json", "d.json"], &out);
}

#[test]
fn a_locked_vault_has_no_row() {
    let e = env();
    seed_stage(&e);
    edit_conns(&e, |c| c["templates"][0]["base_url"] = json!("http://127.0.0.1:8/p/{project}/{env}"));
    let (code, out) = run(&e, &format!("{SHOWN}{PAINTED}settle\n{}", dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_ne!(a["vault"]["file"]["state"], "open");
    assert!(drift(&e, "a.json").is_empty(), "no list while the copy cannot be read");
    assert_eq!(drift_row(&e, "a.json"), "");
    assert!(review_link(&e, "a.json").is_null());
}

#[cfg(not(windows))]
#[test]
fn the_switch_with_a_locked_vault_asks_to_unlock_then_turns_on() {
    let e = env();
    seed_stage(&e);
    let s = format!(
        "{SHOWN}{PAINTED}{}wait-for 5000 /vault/unlock/asking == \"unlock\"\n{}text {PASS}\nkey enter\nwait-for 5000 /modal/message != null\n{}{FIRST_BUTTON}wait-for 15000 /vault/folder/on == [\"catalogs\"]\n{}",
        cmd("vault.turnOnForFolder", json!({"key": "t:catalogs"})),
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        dump(&e, "c.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["quickInput"]["mode"], "secret", "the unlock step comes first");
    assert_eq!(a["modal"], Value::Null);
    assert_eq!(a["vault"]["folder"]["on"], json!([]));
    assert_eq!(state(&e, "b.json")["modal"]["message"], "Let agents in 'ws' use catalogs?", "then the 3.6 dialog");
    let ws = e.ws.to_string_lossy().to_string();
    assert_eq!(copy_of(&e).unwrap().folders[&ws].on, ["catalogs"], "on and sealed");
    // Cancel at the unlock step leaves the switch off and writes nothing
    let e = env();
    seed_stage(&e);
    let s = format!(
        "{SHOWN}{PAINTED}{}wait-for 5000 /vault/unlock/asking == \"unlock\"\nkey escape\nwait 300\n{}",
        cmd("vault.turnOnForFolder", json!({"key": "t:catalogs"})),
        dump(&e, "d.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let d = state(&e, "d.json");
    assert_eq!(d["vault"]["folder"]["on"], json!([]));
    assert_eq!(d["modal"], Value::Null);
    assert!(!folders_path(&e).exists(), "nothing written");
    assert!(copy_of(&e).unwrap().folders.is_empty());
}

#[cfg(not(windows))]
#[test]
fn the_switch_without_a_vault_runs_the_set_up_first() {
    let e = env();
    let dir = VaultDir::open(&e.cfg, &MemoryKeyStore::new()).expect("the vault directory");
    let mut c = Connections::default();
    c.add_template(catalogs_template(ORIGIN)).unwrap();
    dir.save_connections(&c).unwrap();
    let s = format!(
        "{REFRESH}{}{}wait-for 5000 /vault/unlock/asking == \"set\"\ntext {PASS}\nkey enter\nwait-for 5000 /vault/unlock/asking == \"repeat\"\ntext {PASS}\nkey enter\nwait-for 15000 /modal/message == \"Let agents in 'ws' use catalogs?\"\n{FIRST_BUTTON}wait-for 15000 /modal/message contains \"Confirm the settings of catalogs?\"\n{}{READ_AND_CONFIRM}wait-for 15000 /vault/folder/on == [\"catalogs\"]\n{}", // The message now counts the rows; the list is read to its end and Continue clicked once the end was shown
        cmd("vault.turnOnForFolder", json!({"template": "catalogs"})),
        "wait-for 5000 /modal/message == \"Protect the vault with a passphrase?\"\nadvance 500\nkey tab\nkey enter\n",
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert!(details(&e, "a.json").iter().any(|t| t == "catalogs: base URL"), "the template was shown before it was sealed: {:#?}", details(&e, "a.json"));
    assert_eq!(state(&e, "b.json")["vault"]["file"]["state"], "open");
    let ws = e.ws.to_string_lossy().to_string();
    let copy = copy_of(&e).unwrap();
    assert_eq!(copy.folders[&ws].on, ["catalogs"]);
    assert!(copy.templates.contains_key("catalogs"));
}

/// The catalogs template with what decides where requests go and what they carry set.
fn showing_template() -> Template {
    let mut t = catalogs_template(ORIGIN);
    t.methods = vec!["GET".into(), "POST".into()];
    t.fixed_headers.insert("X-Api".into(), "v1".into());
    t.environments[0].reads = Reads::Allow;
    t
}

#[cfg(not(windows))]
#[test]
fn the_first_turn_on_shows_what_is_sealed() {
    let e = env();
    files_only(&e, &[showing_template()], &[]);
    let s = format!(
        "{SHOWN}{}{PAINTED}{}{FIRST_BUTTON}wait-for 15000 /modal/message contains \"Confirm the settings of catalogs?\"\nsettle\n{}{READ_AND_CONFIRM}wait-for 15000 /vault/folder/on == [\"catalogs\"]\n{}", // The message now counts the rows; the list is read to its end and Continue clicked once the end was shown
        unlock(),
        cmd("vault.turnOnForFolder", json!({"template": "catalogs"})),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["modal"]["summary"]["footer"], "Agents and requests will use these settings:");
    assert_eq!(a["modal"]["buttons"], json!(["Continue", "Cancel"]));
    assert_eq!(a["modal"]["default"], "Cancel");
    assert_eq!(a["vault"]["folder"]["on"], json!([]), "nothing before Continue");
    let d = details(&e, "a.json").join("\n");
    for want in [
        "catalogs: base URL",
        &format!("{ORIGIN}/p/{{project}}/{{env}}"),
        "catalogs: environment stage reads",
        "allow",
        "catalogs: environment prod protected",
        "catalogs: methods",
        "POST",
        "catalogs: fixed headers X-Api",
        "v1",
    ] {
        assert!(d.contains(want), "{want} is shown: {d}");
    }
    let ws = e.ws.to_string_lossy().to_string();
    let copy = copy_of(&e).unwrap();
    assert_eq!(copy.folders[&ws].on, ["catalogs"]);
    assert_eq!(copy.templates["catalogs"].fixed_headers["X-Api"], "v1", "sealed as shown");
    let _ = state(&e, "b.json");
    // Cancel at the review step: nothing
    let e = env();
    files_only(&e, &[showing_template()], &[]);
    let s = format!(
        "{SHOWN}{}{PAINTED}{}{FIRST_BUTTON}wait-for 15000 /modal/message contains \"Confirm the settings of catalogs?\"\nadvance 500\nkey escape\nwait 300\n{}", // The message now counts the rows
        unlock(),
        cmd("vault.turnOnForFolder", json!({"template": "catalogs"})),
        dump(&e, "c.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let c = state(&e, "c.json");
    assert_eq!(c["modal"], Value::Null);
    assert_eq!(c["vault"]["folder"]["on"], json!([]));
    assert!(!folders_path(&e).exists());
    assert!(copy_of(&e).unwrap().templates.is_empty(), "nothing sealed");
}

/// The fake server's pair for catalog/stage.
const CSV: &str = "project,env,public_key,secret_key\nCatalog,stage,pk-zq7canary-stage-0001,sk-zq7canary-stage-0001\n";

/// Waits for a pick and chooses the item `typed` filters to.
fn pick(typed: &str) -> String {
    format!("wait-for 5000 /quickInput/mode == \"pick\"\ntext {typed}\nkey enter\n")
}

/// The two secret steps of catalog/stage, answered with the fake server's pair.
fn stage_keys() -> String {
    let asks = |f: &str| format!("wait-for 5000 /quickInput/mode == \"secret\"\nwait-for 5000 /quickInput/message == \"{f} for {STAGE}\"\n");
    format!("{}text pk-zq7canary-stage-0001\nkey enter\n{}text sk-zq7canary-stage-0001\nkey enter\n", asks("public_key"), asks("secret_key"))
}

#[cfg(not(windows))]
#[test]
fn the_first_key_shows_the_template_first() {
    let server = FakeServer::start(Script::catalogs(CSV).0).expect("the fake server");
    let e = env();
    files_only(&e, &[catalogs_template(&server.origin())], &[]);
    let s = format!(
        "{SHOWN}{}{PAINTED}{}{}wait-for 5000 /quickInput/mode == \"prompt\"\ntext Catalog\nkey enter\n{}{}{}wait-for 15000 /modal/message contains \"Confirm the settings of catalogs?\"\nsettle\n{}{READ_AND_CONFIRM}wait-for 15000 /vault/counts/instances == 1\nwait-for 15000 /vault/saveTests == 0\n{}", // The message now counts the rows; the list is read to its end and Continue clicked once the end was shown
        unlock(),
        cmd("vault.addInstance", json!({"key": "t:catalogs"})),
        pick("New project"),
        pick("stage"),
        stage_keys(),
        pick("Save and Test"),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["counts"]["instances"], 0, "nothing written before Continue");
    assert!(details(&e, "a.json").iter().any(|t| t == "catalogs: base URL"), "{:#?}", details(&e, "a.json"));
    assert_eq!(state(&e, "b.json")["vault"]["counts"]["instances"], 1);
    assert_eq!(vault_ids(&e).len(), 2, "the keys after Continue");
    assert!(copy_of(&e).unwrap().templates.contains_key("catalogs"));
    assert_eq!(server.requests().len(), 1, "Save and Test tested once, after the review");
    no_mark(&e, &["a.json", "b.json"], &out);
}

/// Catalogs confirmed; catalog/stage only in the files, with its own base URL.
#[cfg(not(windows))]
fn file_instance(e: &Env) {
    seed(e, &[catalogs_template(ORIGIN)], &[]);
    edit_conns(e, |c| {
        c["instances"] = json!([{"template": "catalogs", "project": "catalog", "environment": "stage", "base_url": "http://127.0.0.1:8/override/{env}"}]);
    });
}

#[cfg(not(windows))]
#[test]
fn a_file_instance_shows_its_values_before_keys_are_saved() {
    let e = env();
    file_instance(&e);
    let s = format!(
        "{SHOWN}{}{PAINTED}{}{}wait-for 15000 /modal/message contains \"Confirm the settings of catalogs?\"\nsettle\n{}advance 500\nkey escape\nwait 300\n{}", // The message now counts the rows
        unlock(),
        cmd("vault.replaceKeys", json!({"key": format!("i:{STAGE}")})),
        stage_keys(),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let d = details(&e, "a.json");
    let at = d.iter().position(|t| *t == format!("{STAGE}: base URL")).unwrap_or_else(|| panic!("{d:#?}"));
    assert!(d[at + 1].contains("http://127.0.0.1:8/override/{env}"), "the override is shown: {d:#?}");
    assert_eq!(state(&e, "b.json")["modal"], Value::Null);
    assert!(vault_ids(&e).is_empty(), "no key written");
    // the import preview shows the same before anything is written
    let p = e.root.join("keys.csv");
    std::fs::write(&p, CSV).unwrap();
    let s = format!(
        "{SHOWN}{}{}{}wait-for 5000 /dialog/open == true\ndialog pick {}\nwait-for 15000 /quickInput/items/0 == \"Continue\"\n{}wait-for 15000 /modal/message != null\nwait-for 5000 /modal/guarded == true\nadvance 500\nkey left\nkey enter\nwait-for 15000 /modal/message contains \"Confirm the settings of catalogs?\"\nsettle\n{}advance 500\nkey escape\nwait 300\n", // The message now counts the rows
        unlock(),
        cmd("vault.importKeys", json!({"key": "t:catalogs"})),
        pick("Choose File"),
        p.display(),
        pick("Continue"),
        dump(&e, "c.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let d = details(&e, "c.json");
    let at = d.iter().position(|t| *t == format!("{STAGE}: base URL")).unwrap_or_else(|| panic!("{d:#?}"));
    assert!(d[at + 1].contains("http://127.0.0.1:8/override/{env}"), "{d:#?}");
    assert!(vault_ids(&e).is_empty(), "no key written");
    no_mark(&e, &["a.json", "b.json", "c.json"], &out);
}

#[test]
fn only_unconfirmed_rows_use_the_milder_text() {
    let e = env();
    seed_stage(&e);
    // a second template written by another program: only in the files
    edit_conns(&e, |c| {
        let mut t = c["templates"][0].clone();
        t["name"] = json!("second");
        c["templates"].as_array_mut().unwrap().push(t);
    });
    let (code, out) = run(&e, &format!("{SHOWN}{}{PAINTED}{DRIFTED}settle\n{}", unlock(), dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    assert!(drift(&e, "a.json").iter().all(|d| !d.changed), "{:#?}", drift(&e, "a.json"));
    assert_eq!(drift_row(&e, "a.json"), UNCONFIRMED_ROW);
    assert!(!review_link(&e, "a.json").is_null());
}

#[cfg(not(windows))]
#[test]
fn confirming_a_removal_says_so_and_is_not_the_default() {
    let e = env();
    seed_stage(&e);
    edit_conns(&e, |c| c["instances"] = json!([]));
    let s = format!(
        "{SHOWN}{}{PAINTED}{DRIFTED}{REVIEW}{}advance 500\nkey enter\nwait 300\n{}",
        unlock(),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let d = details(&e, "a.json");
    let at = d.iter().position(|t| t.starts_with(STAGE)).unwrap_or_else(|| panic!("{d:#?}"));
    assert!(d[at..].iter().any(|t| t == "its saved keys will be removed"), "{d:#?}");
    assert_eq!(a["modal"]["default"], "Cancel");
    assert!(a["modal"]["irreversible"].as_array().unwrap().iter().any(|b| b == "Confirm"), "{}", a["modal"]);
    // Enter did not confirm
    let b = state(&e, "b.json");
    assert_eq!(b["modal"], Value::Null, "Enter took Cancel");
    assert!(!drift(&e, "b.json").is_empty());
    assert_eq!(vault_ids(&e).len(), 2, "the keys are still there");
    // a deliberate click does
    let s = format!("{SHOWN}{}{PAINTED}{DRIFTED}{REVIEW}advance 500\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nkey pagedown\nsettle\nadvance 500\nclick-at /modal/rects/0\nwait-for 15000 /vault/drift == []\n{}", unlock(), dump(&e, "c.json")); // Confirm answers once the list was scrolled to its end: paged through, End alone is not enough
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert!(vault_ids(&e).is_empty(), "the keys are gone");
    no_mark(&e, &["a.json", "b.json", "c.json"], &out);
}

#[cfg(not(windows))]
#[test]
fn the_template_form_shows_the_review_step() {
    // a template only in the files, replaced through the form: the copy does not hold it
    let e = env();
    files_only(&e, &[catalogs_template(ORIGIN)], &[]);
    let s = format!(
        "{SHOWN}{}{PAINTED}{}wait-for 5000 /vault/form != null\n{}{}wait-for 15000 /modal/message contains \"Confirm the settings of catalogs?\"\nsettle\n{}{READ_AND_CONFIRM}wait-for 15000 /vault/form == null\n{}", // The message now counts the rows; the list is read to its end and Continue clicked once the end was shown
        unlock(),
        cmd("vault.edit", json!({"key": "t:catalogs"})),
        cmd("vault.form.set", json!({"field": "description", "value": "Catalog services 2"})),
        cmd("vault.form.save", json!({})),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert!(!a["vault"]["form"].is_null(), "the form stays open while the review is shown");
    assert!(details(&e, "a.json").iter().any(|t| t == "catalogs: base URL"), "{:#?}", details(&e, "a.json"));
    let copy = copy_of(&e).unwrap();
    assert_eq!(copy.templates["catalogs"].description, "Catalog services 2", "saved after Continue");
}

#[cfg(not(windows))]
#[test]
fn a_switch_turned_off_while_locked_says_so_until_the_vault_opens() {
    let e = env();
    seed_stage(&e);
    let ws = e.ws.to_string_lossy().to_string();
    // turned on (and sealed) in a first run
    let s = format!("{SHOWN}{}{}{FIRST_BUTTON}wait-for 15000 /vault/folder/on == [\"catalogs\"]\n", unlock(), cmd("vault.turnOnForFolder", json!({"template": "catalogs"})));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let s = format!(
        "{SHOWN}{PAINTED}{}wait-for 15000 /vault/folder/on == []\n{}{}{}wait-for 15000 /vault/file/state == \"open\"\nsettle\n{}{}",
        cmd("vault.turnOnForFolder", json!({"template": "catalogs", "on": false})),
        cmd("vault.test.select", json!({"key": "t:catalogs"})) + "settle\n",
        dump(&e, "a.json"),
        unlock(),
        cmd("vault.test.select", json!({"key": "t:catalogs"})) + "settle\n",
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    const SAID: &str = "Off until Ferrum closes. Unlock to make it permanent.";
    let a = state(&e, "a.json");
    assert!(a["notifications"].as_array().unwrap().iter().any(|n| n == SAID), "{}", a["notifications"]);
    let lines = |name: &str| rows(&e, name).iter().filter(|r| r["kind"] == "Detail").map(|r| r["text"].as_str().unwrap_or_default().to_string()).collect::<Vec<_>>();
    assert!(lines("a.json").iter().any(|l| l == SAID), "{:?}", lines("a.json"));
    assert!(!lines("b.json").iter().any(|l| l == SAID), "the vault opened: it is permanent");
    assert!(copy_of(&e).unwrap().folders.get(&ws).is_none_or(|f| f.on.is_empty()), "the copy dropped it at the open");
}

/// A Test while a changed row exists says the call used the confirmed settings.
#[cfg(not(windows))]
#[test]
fn a_test_with_changed_files_says_it_used_the_confirmed_settings() {
    let server = FakeServer::start(Script::catalogs(CSV).0).expect("the fake server");
    let e = env();
    seed(&e, &[catalogs_template(&server.origin())], &[(STAGE, &[("public_key", "pk-zq7canary-stage-0001"), ("secret_key", "sk-zq7canary-stage-0001")])]);
    edit_conns(&e, |c| c["templates"][0]["description"] = json!("Edited outside"));
    let s = format!(
        "{SHOWN}{}{PAINTED}{DRIFTED}{}wait-for 60000 /vault/tests/running == false\nsettle\n{}",
        unlock(),
        cmd("vault.test", json!({"key": format!("i:{STAGE}")})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = serde_json::to_string(&state(&e, "a.json")).unwrap();
    assert!(a.contains("tested with the confirmed settings"), "{a}");
    no_mark(&e, &["a.json"], &out);
}

/// The command a keybinding (or any caller) can run never confirms from its
/// arguments. A digest anyone can compute from the files, bound to a key, opens the list and
/// changes nothing.
#[test]
fn a_bound_confirm_with_a_digest_opens_the_list_and_confirms_nothing() {
    let e = env();
    seed_stage(&e);
    edit_conns(&e, |c| c["templates"][0]["base_url"] = json!("http://127.0.0.1:8/p/{project}/{env}"));
    let (code, out) = run(&e, &format!("{SHOWN}{}{PAINTED}{DRIFTED}settle\n{}", unlock(), dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let shown = drift(&e, "a.json");
    let digest = seal::drift_digest(&shown);
    let allow: Vec<String> = shown.iter().map(|d| d.hash.clone()).collect();
    let bound = json!([{"key": "ctrl+alt+k", "command": "vault.confirmSettings", "args": {"seen": digest, "allow": allow}}]);
    std::fs::write(e.cfg.join("keybindings.json"), serde_json::to_string(&bound).unwrap()).unwrap();
    let s = format!(
        "{SHOWN}{}{PAINTED}{DRIFTED}settle\nkey ctrl+alt+k\nwait-for 5000 /modal/message contains \"changed outside Ferrum:\"\nsettle\n{}key escape\nwait 300\n{}{}wait 300\n{}", // The message now counts the rows
        unlock(),
        dump(&e, "b.json"),
        cmd("vault.confirmSettings", json!({"seen": digest, "allow": allow})),
        "wait-for 5000 /modal/message contains \"changed outside Ferrum:\"\nkey escape\n", // The message now counts the rows
        dump(&e, "c.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "b.json")["modal"]["buttons"], json!(["Confirm", "Cancel"]), "the list is shown");
    assert_eq!(drift(&e, "c.json"), shown, "nothing was confirmed");
    assert_eq!(drift_row(&e, "c.json"), CHANGED_ROW);
    #[cfg(not(windows))]
    assert_eq!(copy_of(&e).unwrap().templates["catalogs"].base_url, format!("{ORIGIN}/p/{{project}}/{{env}}"), "the copy is unchanged");
}

/// Duplicate on a locked vault runs the unlock step, then duplicates.
#[cfg(not(windows))]
#[test]
fn duplicate_on_a_locked_vault_unlocks_then_duplicates() {
    let e = env();
    seed_stage(&e);
    let s = format!(
        "{SHOWN}{PAINTED}{}wait-for 5000 /quickInput/mode == \"prompt\"\nkey enter\nwait-for 5000 /vault/unlock/asking == \"unlock\"\ntext {PASS}\nkey enter\nwait-for 15000 /vault/counts/templates == 2\n{}",
        cmd("vault.duplicateTemplate", json!({"key": "t:catalogs"})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert!(copy_of(&e).unwrap().templates.contains_key("catalogs-copy"), "sealed");
    let n = state(&e, "a.json")["notifications"].to_string();
    assert!(!n.contains("Unlock the vault to change"), "the refusal became the unlock step: {n}");
}

/// The template form's Save on a locked vault runs the unlock step, then saves.
#[cfg(not(windows))]
#[test]
fn template_save_on_a_locked_vault_unlocks_then_saves() {
    let e = env();
    seed_stage(&e);
    let s = format!(
        "{SHOWN}{PAINTED}{}wait-for 5000 /vault/form != null\n{}{}wait-for 5000 /vault/unlock/asking == \"unlock\"\ntext {PASS}\nkey enter\nwait-for 15000 /vault/form == null\n{}",
        cmd("vault.edit", json!({"key": "t:catalogs"})),
        cmd("vault.form.set", json!({"field": "description", "value": "Catalog services 3"})),
        cmd("vault.form.save", json!({})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(copy_of(&e).unwrap().templates["catalogs"].description, "Catalog services 3");
}

/// A planted keybinding cannot answer a Vault question for the user. Each
/// command bound with its skip-the-question argument opens its question (or its prompt) and
/// changes nothing; only the test-only `vault.test.confirmed` answers one.
#[cfg(not(windows))]
#[test]
fn bound_keys_never_answer_a_vault_question() {
    let bind = |e: &Env, command: &str, args: Value| {
        let b = json!([{"key": "ctrl+alt+k", "command": command, "args": args}]);
        std::fs::write(e.cfg.join("keybindings.json"), serde_json::to_string(&b).unwrap()).unwrap();
    };
    let press = |e: &Env, before: &str| {
        let s = format!("{SHOWN}{}{PAINTED}{before}settle\nkey ctrl+alt+k\nwait 300\nsettle\n{}", unlock(), dump(e, "k.json"));
        let (code, out) = run(e, &s);
        assert_eq!(code, 0, "{out}");
        state(e, "k.json")
    };
    // Delete and Remove Keys
    for (command, message) in [("vault.delete", "Delete catalogs?"), ("vault.removeKeys", "Remove the keys of catalogs?")] {
        let e = env();
        seed_stage(&e);
        bind(&e, command, json!({"key": "t:catalogs", "confirmed": true}));
        let k = press(&e, "");
        assert_eq!(k["modal"]["message"], message, "{command}: {}", k["modal"]);
        assert_eq!(vault_ids(&e).len(), 2, "{command}: the keys stay");
        assert_eq!(connections_json(&e)["templates"][0]["name"], "catalogs", "{command}");
    }
    // Forget All Keys
    let e = env();
    seed_stage(&e);
    bind(&e, "vault.forgetAllKeys", json!({"confirmed": true}));
    let k = press(&e, "");
    assert_eq!(k["modal"]["message"], "Forget all keys?", "{}", k["modal"]);
    assert_eq!(vault_ids(&e).len(), 2, "the keys stay");
    // Clear Log
    let e = env();
    seed_stage(&e);
    let log = vault_dir(&e).join("log");
    std::fs::create_dir_all(&log).unwrap();
    bind(&e, "vault.clearLog", json!({"template": "catalogs", "confirmed": true}));
    let k = press(&e, "");
    assert_eq!(k["modal"]["message"], "Clear the log of catalogs?", "{}", k["modal"]);
    // Turn On, in a folder that already has a switch: still the question
    let e = env();
    let mut second = catalogs_template(ORIGIN);
    second.name = "second".into();
    seed(&e, &[catalogs_template(ORIGIN), second], &[(STAGE, &PAIR)]);
    let (code, out) = run(&e, &format!("{SHOWN}{}{}{FIRST_BUTTON}wait-for 15000 /vault/folder/on == [\"catalogs\"]\n", unlock(), cmd("vault.turnOnForFolder", json!({"template": "catalogs"}))));
    assert_eq!(code, 0, "{out}");
    bind(&e, "vault.turnOnForFolder", json!({"template": "second", "on": true, "confirmed": true}));
    let k = press(&e, "");
    assert_eq!(k["modal"]["message"], "Let agents in 'ws' use second?", "{}", k["modal"]);
    assert_eq!(k["vault"]["folder"]["on"], json!(["catalogs"]), "not turned on");
    // the same without "confirmed": a bound turn-on always asks
    bind(&e, "vault.turnOnForFolder", json!({"template": "second", "on": true}));
    let k = press(&e, "");
    assert_eq!(k["modal"]["message"], "Let agents in 'ws' use second?", "{}", k["modal"]);
    assert_eq!(k["vault"]["folder"]["on"], json!(["catalogs"]));
    // Export to a path: the path is asked, never written at once
    let e = env();
    seed_stage(&e);
    let out_file = e.root.join("victim.txt");
    std::fs::write(&out_file, "the user's file\n").unwrap();
    bind(&e, "vault.exportTemplates", json!({"path": out_file.display().to_string()}));
    let k = press(&e, "");
    assert_eq!(k["quickInput"]["mode"], "prompt", "the path is asked: {}", k["quickInput"]);
    assert_eq!(std::fs::read_to_string(&out_file).unwrap(), "the user's file\n", "nothing written");
    // Allow plain HTTP in an open form
    let e = env();
    seed_stage(&e);
    bind(&e, "vault.form.set", json!({"field": "allow_http", "value": true, "confirmed": true}));
    let k = press(&e, &(cmd("vault.edit", json!({"key": "t:catalogs"})) + "wait-for 5000 /vault/form != null\n" + &cmd("vault.form.set", json!({"field": "more", "value": true}))));
    assert_eq!(k["modal"]["message"], "Allow plain HTTP for catalogs?", "{}", k["modal"]);
    let http = k["vault"]["form"]["rows"].as_array().unwrap().iter().find(|r| r["id"] == "allow_http").cloned().unwrap_or(Value::Null);
    assert_eq!(http["value"], "false", "unchanged: {http}");
}

/// The selected template's details say why agents cannot use it
/// while Claude Code's attachment is not verified (this build: always), and, while Claude
/// Code's safe launch is off (`ferrum.agent.claude.projectSettings`), that agents need it.
#[test]
fn the_template_details_say_why_agents_cannot_use_connections() {
    const NOT_VERIFIED: &str = "Agents cannot use connections in this build yet: Claude Code's attachment is not verified.";
    const SAFE_LAUNCH: &str = "Agents can use connections only with Claude Code's safe launch (Settings: Claude Code project settings off).";
    let template_details = |e: &Env, name: &str| -> Vec<String> {
        rows(e, name).iter().filter(|r| r["kind"] == "Detail").map(|r| r["text"].as_str().unwrap_or_default().to_string()).collect()
    };
    let select = format!("{}wait-for 5000 /vault/tree/selected == \"t:catalogs\"\nsettle\n", cmd("vault.test.select", json!({"key": "t:catalogs"})));
    let e = env();
    seed_stage(&e);
    let (code, out) = run(&e, &format!("{SHOWN}{PAINTED}{select}{}", dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let d = template_details(&e, "a.json");
    assert!(d.iter().any(|l| l == NOT_VERIFIED), "{d:?}");
    assert!(!d.iter().any(|l| l == SAFE_LAUNCH), "the safe launch is on by default: {d:?}");
    let e = env();
    seed_stage(&e);
    settings(&e, json!({"ferrum.agent.claude.projectSettings": true}));
    let (code, out) = run(&e, &format!("{SHOWN}{PAINTED}{select}{}", dump(&e, "b.json")));
    assert_eq!(code, 0, "{out}");
    let d = template_details(&e, "b.json");
    assert!(d.iter().any(|l| l == NOT_VERIFIED) && d.iter().any(|l| l == SAFE_LAUNCH), "{d:?}");
}

/// With the vault locked the template form's security fields say a
/// change needs the vault unlocked; open, they do not; a limit (not sealed) never does.
#[cfg(not(windows))]
#[test]
fn the_form_says_a_security_change_needs_the_vault_unlocked() {
    const HINT: &str = "Changing this needs the vault unlocked.";
    let hint_of = |e: &Env, name: &str, id: &str| -> String {
        state(e, name)["vault"]["form"]["rows"].as_array().into_iter().flatten().find(|r| r["id"] == id).and_then(|r| r["hint"].as_str()).unwrap_or("<no row>").to_string()
    };
    let e = env();
    seed_stage(&e);
    let edit = format!("{}wait-for 5000 /vault/form != null\nsettle\n", cmd("vault.edit", json!({"key": "t:catalogs"})));
    let (code, out) = run(&e, &format!("{REFRESH}{edit}{}cmd vault.form.cancel\nwait-for 5000 /vault/form == null\n{}{edit}{}", dump(&e, "a.json"), unlock(), dump(&e, "b.json")));
    assert_eq!(code, 0, "{out}");
    assert_ne!(state(&e, "a.json")["vault"]["file"]["state"], "open");
    for id in ["base_url", "env.0.protected", "env.0.reads", "auth.scheme", "methods.POST"] {
        assert!(hint_of(&e, "a.json", id).contains(HINT), "{id} (locked): {}", hint_of(&e, "a.json", id));
        assert!(!hint_of(&e, "b.json", id).contains(HINT), "{id} (open): {}", hint_of(&e, "b.json", id));
    }
    assert!(!hint_of(&e, "a.json", "limits.per_second").contains(HINT), "a limit is not sealed");
}

/// A user keybinding to `vault.turnOnForFolder` with every
/// argument it could carry, in a folder with no switch yet, only opens the question, whose
/// default is Cancel: Enter turns nothing on, nothing is written and nothing is sealed. (No
/// argument names another folder: the command acts on the window's own folder.)
#[cfg(not(windows))]
#[test]
fn a_bound_turn_on_only_opens_the_guarded_question() {
    let e = env();
    seed_stage(&e);
    let b = json!([{"key": "ctrl+alt+k", "command": "vault.turnOnForFolder", "args": {"key": "t:catalogs", "template": "catalogs", "on": true, "confirmed": true, "folder": "/elsewhere", "seen": "x"}}]);
    std::fs::write(e.cfg.join("keybindings.json"), serde_json::to_string(&b).unwrap()).unwrap();
    let s = format!("{SHOWN}{}{PAINTED}settle\nkey ctrl+alt+k\nwait-for 5000 /modal != null\nsettle\n{}key enter\nwait 300\nsettle\n{}", unlock(), dump(&e, "k.json"), dump(&e, "e.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let k = state(&e, "k.json");
    assert_eq!(k["modal"]["message"], "Let agents in 'ws' use catalogs?", "{}", k["modal"]);
    assert_eq!(k["modal"]["buttons"], json!(["Turn On", "Cancel"]));
    assert_eq!(k["vault"]["folder"]["on"], json!([]), "not turned on by the key");
    let k = state(&e, "e.json");
    assert_eq!(k["modal"], Value::Null, "Enter answered the default");
    assert_eq!(k["vault"]["folder"]["on"], json!([]), "not turned on by Enter");
    assert!(!folders_path(&e).exists(), "nothing written");
    assert!(copy_of(&e).unwrap().folders.is_empty(), "nothing sealed");
}

/// In an Agent Mode window the selected template's details say plainly that
/// agents there cannot use connections (the folder switch is not for them); in the IDE they
/// do not.
#[test]
fn the_template_details_say_agent_mode_cannot_use_connections() {
    const IN_AGENT_MODE: &str = "Agents in Agent Mode cannot use connections.";
    let template_details = |e: &Env, name: &str| -> Vec<String> {
        rows(e, name).iter().filter(|r| r["kind"] == "Detail").map(|r| r["text"].as_str().unwrap_or_default().to_string()).collect()
    };
    let select = format!("{}wait-for 5000 /vault/tree/selected == \"t:catalogs\"\nsettle\n", cmd("vault.test.select", json!({"key": "t:catalogs"})));
    let e = env();
    seed_stage(&e);
    let agent = "cmd ferrum.mode.agent\nwait-for 10000 /mode == \"agent\"\ncmd workbench.view.vault\nsettle\n";
    let (code, out) = run(&e, &format!("{SHOWN}{PAINTED}{select}{}{agent}{PAINTED}{select}{}", dump(&e, "a.json"), dump(&e, "b.json")));
    assert_eq!(code, 0, "{out}");
    let d = template_details(&e, "a.json");
    assert!(!d.iter().any(|l| l == IN_AGENT_MODE), "the IDE: {d:?}");
    let d = template_details(&e, "b.json");
    assert!(d.iter().any(|l| l == IN_AGENT_MODE), "Agent Mode: {d:?}");
}


/// Nine harmless edits (descriptions) and a base URL edit of the template
/// that sorts last. The base URL row is painted first (rows by danger), the message counts what
/// changed and what matters, Confirm is disabled until the list was scrolled to its end, Enter
/// never confirms, and a click after the end does. Read from what is painted, not the model.
#[test]
fn review_shows_the_dangerous_rows_first_and_confirms_only_after_its_end() {
    let e = env();
    let names = ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india", "zeta"];
    let templates: Vec<Template> = names.iter().map(|n| {
        let mut t = catalogs_template(ORIGIN);
        t.name = n.to_string();
        t
    }).collect();
    seed(&e, &templates, &[]);
    edit_conns(&e, |c| {
        for t in c["templates"].as_array_mut().unwrap() {
            if t["name"] == "zeta" {
                t["base_url"] = json!("http://127.0.0.1:7/p/{project}/{env}");
            } else {
                t["description"] = json!("Catalog services (EU)");
            }
        }
    });
    let s = format!(
        "{SHOWN}{}{PAINTED}{DRIFTED}{REVIEW}{}advance 500\nkey tab\nkey enter\nsettle\n{}advance 500\nkey tab\nkey enter\nsettle\nadvance 500\nkey end\nsettle\nkey end\nsettle\n{}advance 500\nkey tab\nsettle\n{}key enter\nwait-for 15000 /vault/drift == []\n",
        unlock(),
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        dump(&e, "c.json"),
        dump(&e, "d.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let painted = |name: &str| -> Vec<String> {
        let m = &state(&e, name)["modal"];
        let d = m["summary"]["details"].as_array().cloned().unwrap_or_default();
        m["summary"]["paintedRows"].as_array().into_iter().flatten().filter_map(|i| d.get(i.as_u64()? as usize)).map(|r| r["text"].as_str().unwrap_or_default().to_string()).collect()
    };
    let a = state(&e, "a.json");
    assert_eq!(a["modal"]["message"], "10 settings changed outside Ferrum: 1 changes where keys are sent or what is allowed");
    assert_eq!(painted("a.json").first().map(String::as_str), Some("zeta: base URL"), "the base URL row is painted first: {:?}", painted("a.json"));
    assert!(a["modal"]["summary"]["maxScroll"].as_u64().unwrap() > 0, "the list does not fit: the test needs a scroll");
    assert_eq!(a["modal"]["enabled"], json!([false, true]), "Confirm is disabled before the end");
    // Tab + Enter before the end: nothing (the dialog stays, nothing sealed)
    let b = state(&e, "b.json");
    assert!(b["modal"].is_object(), "the dialog is still open");
    assert_ne!(b["modal"]["selected"], "Confirm", "a disabled Confirm cannot take the focus");
    // (that Enter was on the details toggle, the next focus stop: the list was hidden, and the
    // script shows it again with Tab, Enter before reading it to its end)
    assert_ne!(b["vault"]["drift"], json!([]));
    // scrolled to the end: enabled, still never by Enter
    let c = state(&e, "c.json");
    assert_eq!((c["modal"]["summary"]["seenEnd"].clone(), c["modal"]["enabled"].clone()), (json!(true), json!([true, true])));
    // the keyboard path: Tab reaches the enabled Confirm, and Enter (after the guard) confirms
    // (the coordinator's ruling: a keyboard-only user can confirm once the end was shown)
    let d = state(&e, "d.json");
    assert_eq!(d["modal"]["selected"], "Confirm", "Tab reaches the enabled Confirm");
}

/// Cancel has the default focus, and Enter there
/// cancels: nothing is confirmed, the list stays changed.
#[test]
fn enter_on_the_review_with_the_default_focus_cancels() {
    let e = env();
    seed_stage(&e);
    edit_conns(&e, |c| c["instances"][0]["base_url"] = json!(format!("{ORIGIN}/elsewhere/{{env}}")));
    let s = format!("{SHOWN}{}{PAINTED}{DRIFTED}{REVIEW}settle\nadvance 500\nkey enter\nwait-for 5000 /modal == null\nsettle\n{}", unlock(), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_ne!(state(&e, "a.json")["vault"]["drift"], json!([]), "nothing was confirmed");
}

/// a form opened while an outside edit was in the files, the edit put back before Save:
/// the refusal says to reopen the form (nothing to review), and the form offers Close Form.
#[cfg(not(windows))]
#[test]
fn a_form_opened_on_a_put_back_edit_offers_to_close() {
    const FORM_STALE: &str = "This form was opened on settings that have changed since. Close it and open it again.";
    let e = env();
    seed_stage(&e);
    let original = connections_json(&e);
    let mut edited = original.clone();
    edited["templates"][0]["notes"] = json!("edited outside");
    let s = format!(
        "{SHOWN}{}{PAINTED}{}cmd vault.refresh\n{DRIFTED}{}wait-for 5000 /vault/form != null\n{}{}{}wait-for 15000 /modal/message == \"{FORM_STALE}\"\n{}advance 500\nclick-at /modal/rects/0\nwait-for 5000 /vault/form == null\n{}",
        unlock(),
        write_conns_line(&e, &edited),
        cmd("vault.edit", json!({"key": "t:catalogs"})),
        write_conns_line(&e, &original),
        cmd("vault.form.set", json!({"field": "description", "value": "Catalog services 4"})),
        cmd("vault.form.save", json!({})),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["modal"]["buttons"], json!(["Close Form", "Keep Editing"]));
    assert_eq!(a["modal"]["default"], "Keep Editing");
    assert_eq!(a["vault"]["drift"], json!([]), "nothing to review");
    assert_eq!(copy_of(&e).unwrap().templates["catalogs"].description, "Catalog services", "nothing was saved");
}


/// 20 templates, each base URL edited in the file: 20 dangerous rows, more than one screen.
fn twenty_edited_bases(e: &Env) {
    let templates: Vec<Template> = (0..20)
        .map(|i| {
            let mut t = catalogs_template(ORIGIN);
            t.name = format!("a{i:02}");
            t
        })
        .collect();
    seed(e, &templates, &[]);
    edit_conns(e, |c| {
        for t in c["templates"].as_array_mut().unwrap() {
            t["base_url"] = json!("http://127.0.0.1:7/p/{project}/{env}");
        }
    });
}

/// One End key paints the last lines only; the rows in the middle
/// were never painted, so Confirm stays disabled and Tab, Enter confirms nothing; the progress
/// line says how many settings were seen.
#[test]
fn the_end_key_alone_does_not_enable_confirm() {
    let e = env();
    twenty_edited_bases(&e);
    let s = format!("{SHOWN}{}{PAINTED}{DRIFTED}{REVIEW}advance 500\nkey end\nsettle\n{}advance 500\nkey tab\nadvance 500\nkey enter\nsettle\n{}", unlock(), dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["modal"]["summary"]["seenEnd"], false, "the middle was never painted");
    assert_eq!(a["modal"]["enabled"], json!([false, true]));
    let p = a["modal"]["summary"]["progress"].as_str().unwrap_or_default().to_string();
    assert!(p.starts_with("Read to the end to confirm: ") && p.ends_with(" of 20 settings seen."), "{p}");
    let b = state(&e, "b.json");
    assert!(b["modal"].is_object(), "nothing was confirmed");
    assert_ne!(b["vault"]["drift"], json!([]));
}

/// Scrolling through every row enables Confirm: by keys (Down to the end) then Tab, Enter after
/// the guard; and by the wheel, then a click.
#[test]
fn scrolling_through_every_row_enables_confirm() {
    for by_keys in [true, false] {
        let e = env();
        twenty_edited_bases(&e);
        let walk: String = if by_keys { "key down\nsettle\n".repeat(30) } else { "scroll-at /modal/summary/listRect 20\nsettle\n".repeat(40) };
        let answer = if by_keys { "advance 500\nkey tab\nadvance 500\nkey enter\n" } else { "advance 500\nclick-at /modal/rects/0\n" };
        let s = format!("{SHOWN}{}{PAINTED}{DRIFTED}{REVIEW}advance 500\n{walk}{}{answer}wait-for 15000 /vault/drift == []\n", unlock(), dump(&e, "a.json"));
        let (code, out) = run(&e, &s);
        assert_eq!(code, 0, "by keys {by_keys}: {out}");
        let a = state(&e, "a.json");
        assert_eq!((a["modal"]["summary"]["seenEnd"].clone(), a["modal"]["enabled"].clone()), (json!(true), json!([true, true])), "by keys {by_keys}");
    }
}

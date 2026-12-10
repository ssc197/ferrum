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
/// A review list read to its end, then its first button clicked past its own guard (it is disabled until the end was shown, and answers nothing inside the guard after).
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
    assert_eq!(b["modal"]["buttons"], json!(["Confirm", "Restore", "Cancel"])); // (Restore is offered beside Confirm)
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
    assert!(d[at..].iter().any(|t| t == "Confirm: removed, with its saved keys."), "{d:#?}"); // (what Confirm does is the dialog's own line beside Restore's)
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
    assert_eq!(state(&e, "b.json")["modal"]["buttons"], json!(["Confirm", "Restore", "Cancel"]), "the list is shown"); // (Restore is offered beside Confirm)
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

/// The selected template's details say why agents cannot use it.
/// cannot use connections in this build; was: they said so always.) While Claude Code's safe
/// launch is off (`ferrum.agent.claude.projectSettings`) they still say that agents need it.
#[test]
fn the_template_details_say_why_agents_cannot_use_connections() {
    const NOT_VERIFIED: &str = "Agents cannot use connections in this build yet: Claude Code's attachment is not verified.";
    const SCRIPTED_RELEASE: &str = "Agents cannot use connections in a scripted run of a release build.";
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
    assert!(!d.iter().any(|l| l == NOT_VERIFIED || l == SCRIPTED_RELEASE), "{d:?}");
    assert!(!d.iter().any(|l| l.starts_with("Agents cannot use connections")), "nothing says agents cannot use it: {d:?}");
    assert!(!d.iter().any(|l| l == SAFE_LAUNCH), "the safe launch is on by default: {d:?}");
    let e = env();
    seed_stage(&e);
    settings(&e, json!({"ferrum.agent.claude.projectSettings": true}));
    let (code, out) = run(&e, &format!("{SHOWN}{PAINTED}{select}{}", dump(&e, "b.json")));
    assert_eq!(code, 0, "{out}");
    let d = template_details(&e, "b.json");
    assert!(!d.iter().any(|l| l == NOT_VERIFIED) && d.iter().any(|l| l == SAFE_LAUNCH), "{d:?}");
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
    const IN_AGENT_MODE: &str = "Agents in Agent Mode cannot use connections. Turn on Vault in Agent Mode at the top of this view to allow it."; // (the sentence says how to allow it)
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
        "{SHOWN}{}{PAINTED}{DRIFTED}{REVIEW}{}advance 500\nkey tab\nkey enter\nsettle\n{}advance 500\nkey tab\nkey enter\nsettle\nadvance 500\n{}{}advance 500\nkey tab\nsettle\n{}key enter\nwait-for 15000 /vault/drift == []\n", // (each row has two more lines, so the list is paged through instead of End twice)
        unlock(),
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        pages(10), // (the list is paged through)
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
    assert_eq!(a["modal"]["enabled"], json!([false, false, true]), "Confirm is disabled before the end"); // (Restore is offered beside Confirm)
    // Tab + Enter before the end: nothing (the dialog stays, nothing sealed)
    let b = state(&e, "b.json");
    assert!(b["modal"].is_object(), "the dialog is still open");
    assert_ne!(b["modal"]["selected"], "Confirm", "a disabled Confirm cannot take the focus");
    // (that Enter was on the details toggle, the next focus stop: the list was hidden, and the
    // script shows it again with Tab, Enter before reading it to its end)
    assert_ne!(b["vault"]["drift"], json!([]));
    // scrolled to the end: enabled, still never by Enter
    let c = state(&e, "c.json");
    assert_eq!((c["modal"]["summary"]["seenEnd"].clone(), c["modal"]["enabled"].clone()), (json!(true), json!([true, true, true]))); // (Restore is offered beside Confirm)
    // the keyboard path: Tab reaches the enabled Confirm, and Enter (after the guard) confirms
    // (a keyboard-only user can confirm once the end was shown)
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

/// A Quick Input flow has no form to close. Its save, refused because
/// the copy's entry changed while the step was open, says the settings changed and to start
/// again; never the sentence written for forms.
#[cfg(not(windows))]
#[test]
fn a_stale_quick_input_save_says_to_start_again() {
    const FLOW_STALE: &str = "The settings of this connection changed while this step was open. Nothing was saved; start again.";
    const FORM_STALE: &str = "This form was opened on settings that have changed since. Close it and open it again.";
    let edited = |e: &Env| {
        let mut c = connections_json(e);
        c["instances"][0]["label"] = json!("Edited outside");
        c
    };
    // the list the outside edit makes (the same files in a second environment), for its digest
    let first = env();
    seed_stage(&first);
    edit_conns(&first, |c| c["instances"][0]["label"] = json!("Edited outside"));
    let (code, out) = run(&first, &format!("{SHOWN}{}{PAINTED}{DRIFTED}settle\n{}", unlock(), dump(&first, "a.json")));
    assert_eq!(code, 0, "{out}");
    let shown = drift(&first, "a.json");
    assert!(!shown.is_empty(), "the label edit is a change");
    let e = env();
    seed_stage(&e);
    let s = format!(
        "{SHOWN}{}{PAINTED}{}wait-for 5000 /quickInput/mode == \"pick\"\n{}cmd vault.refresh\n{DRIFTED}{}wait-for 15000 /vault/drift == []\nsettle\nwait-for 5000 /quickInput/mode == \"pick\"\ntext Done\nkey enter\nwait-for 15000 /notifications/0 != null\nsettle\n{}",
        unlock(),
        cmd("vault.edit", json!({"key": format!("i:{STAGE}")})),
        write_conns_line(&e, &edited(&e)),
        cmd("vault.test.confirmSettings", json!({"seen": seal::drift_digest(&shown)})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let notes: Vec<String> = a["notifications"].as_array().into_iter().flatten().map(|n| n.as_str().unwrap_or_default().to_string()).collect();
    assert!(notes.iter().any(|n| n == FLOW_STALE), "the flow's own sentence: {notes:?}");
    assert!(!notes.iter().any(|n| n == FORM_STALE), "never the form's: {notes:?}");
    assert_eq!(a["modal"], Value::Null, "no Close Form question: there is no form");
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
    assert_eq!(a["modal"]["enabled"], json!([false, false, true])); // (Restore is offered beside Confirm)
    let p = a["modal"]["summary"]["progress"].as_str().unwrap_or_default().to_string();
    assert!(p.starts_with("Read to the end to confirm or restore: ") && p.ends_with(" of 20 settings seen."), "{p}"); // (the line names both answers)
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
        let walk: String = if by_keys { "key down\nsettle\n".repeat(70) } else { "scroll-at /modal/summary/listRect 20\nsettle\n".repeat(80) }; // (each row has two more lines, the answers')
        let answer = if by_keys { "advance 500\nkey tab\nadvance 500\nkey enter\n" } else { "advance 500\nclick-at /modal/rects/0\n" };
        let s = format!("{SHOWN}{}{PAINTED}{DRIFTED}{REVIEW}advance 500\n{walk}{}{answer}wait-for 15000 /vault/drift == []\n", unlock(), dump(&e, "a.json"));
        let (code, out) = run(&e, &s);
        assert_eq!(code, 0, "by keys {by_keys}: {out}");
        let a = state(&e, "a.json");
        assert_eq!((a["modal"]["summary"]["seenEnd"].clone(), a["modal"]["enabled"].clone()), (json!(true), json!([true, true, true])), "by keys {by_keys}"); // (Restore is offered beside Confirm)
    }
}

// ------------------------------------------------------------------ Restore

const RESTORED: &str = "Restored the confirmed settings.";
const STALE: &str = "The files changed again. Review them once more.";
/// Opens the view's Restore list (what its second link runs) and waits for it.
const RESTORE_LIST: &str = "cmd vault.restoreSettings {}\nwait-for 5000 /modal/message contains \"Restore the confirmed settings?\"\nsettle\n";
/// Pages through a list of up to about 300 lines.
fn pages(n: usize) -> String {
    "key pagedown\nsettle\n".repeat(n)
}

/// The rows of the dump `name`'s dialog that were painted in its last paint: (index, text).
fn painted_rows(e: &Env, name: &str) -> Vec<(usize, String)> {
    let m = &state(e, name)["modal"];
    let d = m["summary"]["details"].as_array().cloned().unwrap_or_default();
    m["summary"]["paintedRows"].as_array().into_iter().flatten().filter_map(|i| i.as_u64()).map(|i| (i as usize, d.get(i as usize).and_then(|r| r["text"].as_str()).unwrap_or_default().to_string())).collect()
}

/// The vault's copy changed with the library (outside Windows), as the app would have sealed it.
#[cfg(not(windows))]
fn reseal(e: &Env, f: impl FnOnce(&mut Sealed)) {
    use ferrum_vault::secret::SecretValue;
    use ferrum_vault::vault_file::{Unlock, VaultFile};
    let dir = VaultDir::open(&e.cfg, &MemoryKeyStore::new()).expect("the vault directory");
    let pass = SecretValue::from_str_copy(PASS);
    let mut v = VaultFile::open(dir.root(), Unlock::Passphrase(&pass)).expect("open the vault");
    let mut c = v.sealed().cloned().unwrap_or_default();
    f(&mut c);
    v.apply_sealed(Vec::new(), Some(c)).expect("the vault write");
}

/// The base URLs `connections.json` holds, by template.
fn bases(e: &Env) -> Vec<String> {
    connections_json(e)["templates"].as_array().unwrap().iter().map(|t| t["base_url"].as_str().unwrap_or_default().to_string()).collect()
}

/// The view's second link restores: 20 base-URL edits; Restore is disabled until every row was
/// painted (End alone does not), then a click after its guard writes the confirmed bases back.
#[test]
fn restore_from_the_view_discards_the_outside_edit() {
    let e = env();
    twenty_edited_bases(&e);
    let (code, out) = run(&e, &format!("{SHOWN}{}{PAINTED}{DRIFTED}settle\n{}", unlock(), dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let list = rows(&e, "a.json");
    let at = list.iter().position(|r| r["key"] == "link:vault.restoreSettings").unwrap_or_else(|| panic!("the second link: {list:#?}"));
    assert_eq!(list[at]["label"], "Restore Confirmed Settings...");
    let s = format!(
        "{SHOWN}{}{PAINTED}{DRIFTED}settle\nclick-at /vault/tree/list/{at}/rect\nwait-for 5000 /modal/message contains \"Restore the confirmed settings?\"\nsettle\nadvance 500\nkey end\nsettle\n{}advance 500\nclick-at /modal/rects/0\nsettle\n{}key home\nsettle\n{}{}advance 500\nclick-at /modal/rects/0\nwait-for 15000 /vault/drift == []\nsettle\n{}",
        unlock(),
        dump(&e, "b.json"),
        dump(&e, "c.json"),
        pages(30),
        dump(&e, "d.json"),
        dump(&e, "f.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert_eq!(b["modal"]["message"], "Restore the confirmed settings? 20 settings changed outside Ferrum will be discarded.");
    assert_eq!(b["modal"]["buttons"], json!(["Restore", "Cancel"]));
    assert_eq!(b["modal"]["default"], "Cancel");
    assert_eq!(b["modal"]["enabled"], json!([false, true]), "End alone does not enable Restore");
    let p = b["modal"]["summary"]["progress"].as_str().unwrap_or_default();
    assert!(p.starts_with("Read to the end to restore: ") && p.ends_with(" of 20 settings seen."), "{p}");
    assert!(state(&e, "c.json")["modal"].is_object(), "a click on the disabled Restore answers nothing");
    assert_eq!(state(&e, "d.json")["modal"]["enabled"], json!([true, true]), "every row painted");
    let f = state(&e, "f.json");
    assert!(f["notifications"].as_array().unwrap().iter().any(|n| n == RESTORED), "{}", f["notifications"]);
    assert!(bases(&e).iter().all(|b| *b == format!("{ORIGIN}/p/{{project}}/{{env}}")), "the confirmed bases: {:?}", bases(&e));
    assert!(drift_row(&e, "f.json").is_empty(), "the row is gone");
    let backups: Vec<String> = std::fs::read_dir(vault_dir(&e).join("discarded")).unwrap().flatten().map(|d| d.file_name().to_string_lossy().to_string()).collect();
    assert!(backups.iter().any(|n| n.starts_with("connections-")), "the files as they were are kept: {backups:?}");
}

/// Review and confirm offers Restore beside Confirm: both wait for the list, Cancel is the
/// default, and Restore answers it.
#[test]
fn the_review_offers_restore_beside_confirm() {
    let e = env();
    twenty_edited_bases(&e);
    let s = format!(
        "{SHOWN}{}{PAINTED}{DRIFTED}{REVIEW}{}advance 500\n{}{}advance 500\nclick-at /modal/rects/1\nwait-for 15000 /vault/drift == []\nsettle\n{}",
        unlock(),
        dump(&e, "a.json"),
        pages(30),
        dump(&e, "b.json"),
        dump(&e, "c.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["modal"]["buttons"], json!(["Confirm", "Restore", "Cancel"]));
    assert_eq!(a["modal"]["default"], "Cancel");
    assert_eq!(a["modal"]["enabled"], json!([false, false, true]), "both wait for the list");
    assert!(a["modal"]["irreversible"].as_array().unwrap().is_empty(), "{}", a["modal"]);
    let p = a["modal"]["summary"]["progress"].as_str().unwrap_or_default();
    assert!(p.starts_with("Read to the end to confirm or restore: "), "{p}");
    assert_eq!(state(&e, "b.json")["modal"]["enabled"], json!([true, true, true]));
    assert!(state(&e, "c.json")["notifications"].as_array().unwrap().iter().any(|n| n == RESTORED));
    assert!(bases(&e).iter().all(|b| *b == format!("{ORIGIN}/p/{{project}}/{{env}}")), "Restore answered: {:?}", bases(&e));
    #[cfg(not(windows))]
    assert_eq!(copy_of(&e).unwrap().templates["a00"].base_url, format!("{ORIGIN}/p/{{project}}/{{env}}"), "the copy is unchanged");
}

/// The fixed lines every row kind of a drift list gets in the Review: (row, Confirm, Restore).
#[cfg(not(windows))]
fn each_kind(e: &Env) -> Vec<(String, String, String)> {
    let ws = e.ws.to_string_lossy().to_string();
    let ca = e.root.join("ca.pem");
    std::fs::write(&ca, b"the CA the user confirmed").unwrap();
    let mut orders = catalogs_template(ORIGIN);
    orders.name = "orders".into();
    orders.has_projects = false;
    orders.base_url = format!("{ORIGIN}/o/{{env}}");
    orders.ca_file = Some(ca.display().to_string());
    seed(e, &[catalogs_template(ORIGIN), orders], &[(STAGE, &PAIR), ("catalogs/catalog/tst", &PAIR)]);
    let ca_path = ca.display().to_string();
    let ws2 = ws.clone();
    reseal(e, move |c| {
        c.ca.insert(ca_path, ferrum_vault::openapi::sha256_hex(b"the CA the user confirmed"));
        c.folders.insert(ws2, seal::FolderSeal { on: vec!["catalogs".into()], covered: Default::default(), grants: vec!["catalogs/*/stage".into()] }); // (the new FolderSeal member covered, between on and grants; empty, as a copy written before it)
    });
    // folders.json: the switch, not the grant; a switch only the file has
    let mut f = Folders::default();
    f.set_on(&ws, "catalogs", true);
    f.set_on("/elsewhere", "catalogs", true);
    VaultDir::open(&e.cfg, &MemoryKeyStore::new()).unwrap().save_folders(&f).unwrap();
    std::fs::write(&ca, b"the CA an attacker put there").unwrap();
    edit_conns(e, |c| {
        let t = c["templates"].as_array_mut().unwrap();
        t[0]["base_url"] = json!("http://127.0.0.1:7/p/{project}/{env}");
        t[1]["openapi"] = json!({"source": "", "sha256": "ab".repeat(32)});
        let mut towns = t[1].clone();
        towns["name"] = json!("towns");
        towns["ca_file"] = Value::Null;
        towns["openapi"] = Value::Null;
        t.push(towns);
        let i = c["instances"].as_array_mut().unwrap();
        i.retain(|x| !x.to_string().contains("\"tst\""));
    });
    let grant = format!("folder \"{ws}\": read grant catalogs/*/stage");
    [
        ("catalogs/catalog/tst: instance", "Confirm: removed, with its saved keys.", "Restore: written back."),
        ("towns: base URL", "Confirm: adopted.", "Restore: removed from the files."),
        ("folder \"/elsewhere\": catalogs switch", "Confirm: removed.", "Restore: removed."),
        ("catalogs: folder switches", "Confirm: switches for catalogs turned off, and the previous keys of the connections it moves are forgotten.", "Restore: the switches stay as they are."), // (the moved-base Restore line says what stays) (the Confirm line says the previous keys go)
        (grant.as_str(), "Confirm: removed.", "Restore: written back."),
        ("orders: CA file content", "Confirm: the CA file as it is now is trusted.", "Restore: cannot bring this file back. Put the file back, or confirm it."),
        ("orders: OpenAPI document", "Confirm: the document with the new digest is used.", "Restore: the confirmed digest is written back. It cannot bring the document back: one that does not match is not used until it is attached again."),
        ("catalogs: base URL", "Confirm: the value in the files (right of the arrow) is used.", "Restore: the confirmed value (left of the arrow) is written back."),
    ]
    .iter()
    .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
    .collect()
}

/// Each row of the Review says, in Ferrum's own marked lines, what Confirm does and what
/// Restore does to it, read from what was painted.
#[cfg(not(windows))]
#[test]
fn every_row_says_what_each_answer_does() {
    let e = env();
    let want = each_kind(&e);
    let mut s = format!("{SHOWN}{}{PAINTED}{DRIFTED}{REVIEW}advance 500\n", unlock());
    for k in 0..12 {
        s += &dump(&e, &format!("p{k}.json"));
        s += &pages(1);
    }
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let details = state(&e, "p0.json")["modal"]["summary"]["details"].as_array().cloned().unwrap();
    let mut painted = std::collections::BTreeSet::new();
    for k in 0..12 {
        painted.extend(painted_rows(&e, &format!("p{k}.json")).into_iter().map(|(i, _)| i));
    }
    for (row, confirm, restore) in &want {
        let at = details.iter().position(|d| d["text"] == row.as_str() && d["heading"] == true).unwrap_or_else(|| panic!("no row {row}: {details:#?}"));
        let end = details.iter().skip(at + 1).position(|d| d["heading"] == true).map_or(details.len(), |n| at + 1 + n);
        let lines: Vec<(&str, bool)> = details[at + 1..end].iter().map(|d| (d["text"].as_str().unwrap_or_default(), d["answer"] == true)).collect();
        assert!((at..end).all(|i| painted.contains(&i)), "{row} ({at}..{end} of {}) was painted whole: {painted:?}", details.len());
        assert!(lines.contains(&(confirm.as_str(), true)), "{row}: {confirm} as the dialog's own line: {lines:#?}");
        assert!(lines.contains(&(restore.as_str(), true)), "{row}: {restore} as the dialog's own line: {lines:#?}");
        assert_eq!(lines.iter().filter(|l| l.1).count(), 2, "{row}: one line per answer: {lines:#?}");
        // no sentence of one answer is shown as a fact of the row
        assert!(!lines.iter().any(|l| !l.1 && (l.0 == "its saved keys will be removed" || l.0.contains("will be turned off"))), "{row}: {lines:#?}");
    }
    // a value of the files is never the dialog's line, whatever it says
    assert!(details.iter().filter(|d| d["answer"] == true).all(|d| d["indent"] == 1 && d["heading"] == false));
}

/// A missing folders.json (the copy holds a switch and a grant): its row says both answers.
#[cfg(not(windows))]
#[test]
fn the_missing_file_row_says_what_each_answer_does() {
    let e = env();
    seed_stage(&e);
    let ws = e.ws.to_string_lossy().to_string();
    reseal(&e, move |c| {
        c.folders.insert(ws, seal::FolderSeal { on: vec!["catalogs".into()], covered: Default::default(), grants: vec!["catalogs/*/stage".into()] }); // (the new FolderSeal member covered, between on and grants; empty, as a copy written before it)
    });
    let _ = std::fs::remove_file(folders_path(&e));
    let s = format!("{SHOWN}{}{PAINTED}{DRIFTED}{REVIEW}{}", unlock(), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let p: Vec<String> = painted_rows(&e, "a.json").into_iter().map(|(_, t)| t).collect();
    let at = p.iter().position(|t| t == "folders.json is missing").unwrap_or_else(|| panic!("{p:#?}"));
    assert_eq!(at, 0, "first: {p:#?}");
    assert!(p.contains(&"Confirm: every folder switch and read grant is removed.".to_string()), "{p:#?}");
    assert!(p.contains(&"Restore: the read grants are written back (each has its own row); the folder switches stay off until you turn them on again.".to_string()), "{p:#?}");
}

/// A file that cannot be read: Confirm cannot succeed, so the list offers Restore · Cancel only;
/// its row comes first and says what Restore writes; Restore writes the file again.
#[test]
fn an_unreadable_file_offers_restore_only() {
    let e = env();
    seed_stage(&e);
    std::fs::write(vault_dir(&e).join("connections.json"), b"{ not json").unwrap();
    let s = format!(
        "{SHOWN}{}{PAINTED}{DRIFTED}settle\n{}cmd vault.confirmSettings {{}}\nwait-for 5000 /modal != null\nsettle\n{}{}advance 500\nclick-at /modal/rects/0\nwait-for 15000 /vault/drift == []\nsettle\n{}",
        unlock(),
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        pages(10),
        dump(&e, "c.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = rows(&e, "a.json");
    assert!(a.iter().any(|r| r["key"] == "link:vault.restoreSettings"), "{a:#?}");
    let b = state(&e, "b.json");
    assert_eq!(b["modal"]["buttons"], json!(["Restore", "Cancel"]), "Confirm is not offered");
    assert!(b["modal"]["message"].as_str().unwrap().starts_with("Restore the confirmed settings? "), "{}", b["modal"]["message"]);
    let p: Vec<String> = painted_rows(&e, "b.json").into_iter().map(|(_, t)| t).collect();
    assert_eq!(p.first().map(String::as_str), Some("connections.json could not be read"), "{p:#?}");
    assert!(p.contains(&"Restore: written again from the confirmed settings; limits, test results and OpenAPI dates and counts go back to their defaults.".to_string()), "{p:#?}");
    assert!(!p.iter().any(|t| t.starts_with("Confirm")), "no line about an answer not offered: {p:#?}");
    assert!(!b["modal"]["summary"]["footer"].as_str().unwrap().contains("stay as they are"), "{}", b["modal"]["summary"]["footer"]);
    assert_eq!(connections_json(&e)["templates"][0]["base_url"], format!("{ORIGIN}/p/{{project}}/{{env}}"), "written again");
}

/// Enter on the Restore list, read to its end, takes the default Cancel: nothing is restored.
#[test]
fn enter_on_the_restore_list_cancels() {
    let e = env();
    twenty_edited_bases(&e);
    let s = format!("{SHOWN}{}{PAINTED}{DRIFTED}{RESTORE_LIST}advance 500\n{}{}advance 500\nkey enter\nwait-for 5000 /modal == null\nsettle\n{}", unlock(), pages(30), dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!((a["modal"]["default"].clone(), a["modal"]["selected"].clone(), a["modal"]["enabled"].clone()), (json!("Cancel"), json!("Cancel"), json!([true, true])));
    assert_ne!(state(&e, "b.json")["vault"]["drift"], json!([]), "nothing was restored");
    assert!(bases(&e).iter().all(|b| b.contains("127.0.0.1:7")), "{:?}", bases(&e));
}

/// The list changed after it was shown: Restore is refused as stale, said so, and the new list
/// is shown; nothing is written.
#[test]
fn restore_of_a_stale_list_shows_it_again() {
    let e = env();
    seed_stage(&e);
    edit_conns(&e, |c| c["templates"][0]["base_url"] = json!("http://127.0.0.1:8/p/{project}/{env}"));
    let mut again = connections_json(&e);
    again["templates"][0]["base_url"] = json!("http://127.0.0.1:7/p/{project}/{env}");
    let s = format!(
        "{SHOWN}{}{PAINTED}{DRIFTED}{RESTORE_LIST}{}{}cmd vault.refresh\nwait-for 15000 /vault/drift/0/now contains \"127.0.0.1:7\"\nadvance 500\nclick-at /modal/rects/0\nwait-for 15000 /modal/summary/details contains \"127.0.0.1:7\"\nsettle\n{}",
        unlock(),
        dump(&e, "a.json"),
        write_conns_line(&e, &again),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert!(details(&e, "a.json").iter().any(|t| t.contains("127.0.0.1:8")));
    let b = state(&e, "b.json");
    assert_eq!(b["modal"]["buttons"], json!(["Restore", "Cancel"]), "the Restore list again");
    assert!(b["notifications"].as_array().unwrap().iter().any(|n| n == STALE), "{}", b["notifications"]);
    assert!(!b["notifications"].as_array().unwrap().iter().any(|n| n.as_str().is_some_and(|n| n.starts_with(RESTORED))));
    assert_eq!(connections_json(&e)["templates"][0]["base_url"], "http://127.0.0.1:7/p/{project}/{env}", "nothing was written");
}

/// Restore answered while the vault was locked runs the unlock step, then the same list's
/// answer; the command run on a locked vault unlocks before the list.
#[cfg(not(windows))]
#[test]
fn restore_with_a_locked_vault_unlocks_first() {
    let e = env();
    seed_stage(&e);
    edit_conns(&e, |c| c["templates"][0]["base_url"] = json!("http://127.0.0.1:8/p/{project}/{env}"));
    let s = format!(
        "{SHOWN}{}{PAINTED}{DRIFTED}{RESTORE_LIST}cmd vault.lock\nwait-for 15000 /vault/file/state == \"locked\"\nsettle\n{}advance 500\nclick-at /modal/rects/0\n{}wait-for 15000 /vault/file/state == \"open\"\nwait-for 15000 /notifications contains \"Restored the confirmed settings.\"\nsettle\n{}", // (the drift list is empty while locked; wait for the open and the notice instead)
        unlock(),
        dump(&e, "a.json"),
        answer_unlock(),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["modal"]["buttons"], json!(["Restore", "Cancel"]), "the list stays while locked");
    assert!(state(&e, "b.json")["notifications"].as_array().unwrap().iter().any(|n| n == RESTORED));
    assert_eq!(connections_json(&e)["templates"][0]["base_url"], format!("{ORIGIN}/p/{{project}}/{{env}}"));
    // locked from the start: the command asks to unlock first, then shows the list
    edit_conns(&e, |c| c["templates"][0]["base_url"] = json!("http://127.0.0.1:8/p/{project}/{env}"));
    let s = format!("{SHOWN}{PAINTED}cmd vault.restoreSettings {{}}\n{}wait-for 15000 /modal/message contains \"Restore the confirmed settings?\"\nsettle\n{}", answer_unlock(), dump(&e, "c.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "c.json")["modal"]["buttons"], json!(["Restore", "Cancel"]));
}

/// The notice says what the service did: a CA file Restore cannot bring back leaves one row
/// ("1 settings still differ"); a later Restore's notice replaces it.
#[cfg(not(windows))]
#[test]
fn the_notice_after_restore_is_true() {
    let e = env();
    let ca = e.root.join("ca.pem");
    std::fs::write(&ca, b"the CA the user confirmed").unwrap();
    let mut t = catalogs_template(ORIGIN);
    t.ca_file = Some(ca.display().to_string());
    seed(&e, &[t], &[(STAGE, &PAIR)]);
    let p = ca.display().to_string();
    reseal(&e, move |c| {
        c.ca.insert(p, ferrum_vault::openapi::sha256_hex(b"the CA the user confirmed"));
    });
    std::fs::write(&ca, b"the CA an attacker put there").unwrap();
    edit_conns(&e, |c| c["templates"][0]["notes"] = json!("edited outside"));
    let part = "Restored the confirmed settings. 1 settings still differ; review them.";
    let mut edited = connections_json(&e);
    edited["templates"][0]["notes"] = json!("edited again");
    let s = format!(
        "{SHOWN}{}{PAINTED}{DRIFTED}{RESTORE_LIST}{}advance 500\n{}advance 500\nclick-at /modal/rects/0\nwait-for 15000 /notifications contains \"still differ\"\nsettle\n{}{}write-file {} the CA the user confirmed\ncmd vault.refresh\nwait-for 15000 /vault/drift/0/what == \"catalogs: notes\"\n{RESTORE_LIST}advance 500\n{}advance 500\nclick-at /modal/rects/0\nwait-for 15000 /vault/drift == []\nsettle\n{}",
        unlock(),
        dump(&e, "a.json"),
        pages(5),
        dump(&e, "b.json"),
        write_conns_line(&e, &edited),
        ca.display(),
        pages(5),
        dump(&e, "c.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a: Vec<String> = painted_rows(&e, "a.json").into_iter().map(|(_, t)| t).collect();
    assert!(a.contains(&"Restore: cannot bring this file back. Put the file back, or confirm it.".to_string()), "{a:#?}");
    let b = state(&e, "b.json");
    let n: Vec<&str> = b["notifications"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(n.contains(&part) && !n.contains(&RESTORED), "{n:?}");
    let d = drift(&e, "b.json");
    assert_eq!(d.iter().map(|r| r.what.as_str()).collect::<Vec<_>>(), ["catalogs: CA file content"], "{d:#?}");
    let c = state(&e, "c.json");
    let n: Vec<&str> = c["notifications"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert_eq!(n.iter().filter(|x| x.starts_with(RESTORED)).copied().collect::<Vec<_>>(), [RESTORED], "the new notice replaced the old: {n:?}");
}

/// A Restore that fails (its backup folder is a link) is shown whole, above the list shown
/// again, and nothing says it restored.
#[cfg(unix)]
#[test]
fn a_failed_restore_says_why_beside_the_list() {
    let e = env();
    seed_stage(&e);
    edit_conns(&e, |c| c["templates"][0]["base_url"] = json!("http://127.0.0.1:8/p/{project}/{env}"));
    let elsewhere = e.root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, vault_dir(&e).join("discarded")).unwrap();
    let s = format!(
        "{SHOWN}{}{PAINTED}{DRIFTED}{RESTORE_LIST}advance 500\nclick-at /modal/rects/0\nwait-for 15000 /modal/summary/bullets/0 != null\nsettle\n{}",
        unlock(),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let bullet = &a["modal"]["summary"]["bullets"][0];
    assert_eq!(bullet["tone"], "danger");
    let said = bullet["text"].as_str().unwrap().to_string();
    let n: Vec<&str> = a["notifications"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(n.contains(&said.as_str()), "the same sentence, whole, in a notice: {n:?} / {said}");
    assert!(!n.iter().any(|x| x.starts_with(RESTORED)), "{n:?}");
    assert_eq!(a["modal"]["buttons"], json!(["Restore", "Cancel"]));
    assert_eq!(connections_json(&e)["templates"][0]["base_url"], "http://127.0.0.1:8/p/{project}/{env}");
}

// ------------------------------------------------------------------ The Agent Mode question

/// With `folders.json` unreadable, the unreadable row and each grant row say what
/// Restore does, and it does it: the grant is written back, the switch is left off.
#[cfg(not(windows))]
#[test]
fn an_unreadable_folders_file_says_its_grants_are_written_back() {
    let e = env();
    seed_stage(&e);
    let ws = e.ws.to_string_lossy().to_string();
    let w = ws.clone();
    reseal(&e, move |c| {
        c.folders.insert(w, seal::FolderSeal { on: vec!["catalogs".into()], covered: Default::default(), grants: vec!["catalogs/*/stage".into()] }); // (the new FolderSeal member covered, between on and grants; empty, as a copy written before it)
    });
    std::fs::write(folders_path(&e), b"[1,").unwrap();
    let s = format!(
        "{SHOWN}{}{PAINTED}{DRIFTED}cmd vault.confirmSettings {{}}\nwait-for 5000 /modal != null\nsettle\n{}advance 500\n{}advance 500\nclick-at /modal/rects/0\nwait-for 15000 /notifications contains \"not restored\"\nsettle\n{}",
        unlock(),
        dump(&e, "a.json"),
        pages(5),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["modal"]["buttons"], json!(["Restore", "Cancel"]));
    let p: Vec<String> = painted_rows(&e, "a.json").into_iter().map(|(_, t)| t).collect();
    assert_eq!(p.first().map(String::as_str), Some("folders.json could not be read"), "{p:#?}");
    assert!(p.contains(&"Restore: written again with no folder switch; the read grants are written back (each has its own row).".to_string()), "{p:#?}");
    let grant = format!("folder \"{ws}\": read grant catalogs/*/stage");
    let at = p.iter().position(|t| *t == grant).unwrap_or_else(|| panic!("{p:#?}"));
    assert!(p[at..].contains(&"Restore: written back.".to_string()), "{p:#?}");
    let files = std::fs::read_to_string(folders_path(&e)).unwrap();
    let f: Folders = serde_json::from_str(&files).unwrap();
    assert_eq!(f.0.get(&ws).and_then(|x| x.reads.get("catalogs/*/stage")), Some(&Reads::Allow), "written back: {files}");
    assert!(!f.is_on(&ws, "catalogs"), "the switch has no row: off");
    let b = state(&e, "b.json");
    let n: Vec<&str> = b["notifications"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(n.contains(&"1 folder switch was not restored because folders.json was missing or could not be read. Turn it on again in the Vault view."), "{n:?}");
    assert!(!drift(&e, "b.json").iter().any(|r| r.what.contains(": read grant ")), "no grant row is left");
}

/// The painted rows of the dump `name`'s dialog: (text, the dialog's own line, mark, band).
fn painted_marks(e: &Env, name: &str) -> Vec<(String, bool, bool, bool)> {
    let m = &state(e, name)["modal"];
    let d = m["summary"]["details"].as_array().cloned().unwrap_or_default();
    m["summary"]["paintedRows"].as_array().into_iter().flatten().filter_map(|i| d.get(i.as_u64()? as usize)).map(|r| (r["text"].as_str().unwrap_or_default().to_string(), r["answer"] == true, r["mark"] == true, r["band"] == true)).collect()
}

/// Every painted row: a value line carries neither the gutter mark nor the band and holds no
/// bar character; every line of the dialog's own carries both.
fn assert_marks_are_the_dialogs(rows: &[(String, bool, bool, bool)]) {
    assert!(!rows.is_empty());
    for (t, answer, mark, band) in rows {
        if *answer {
            assert!(*mark && *band, "the dialog's line keeps its mark and band: {t}");
        } else {
            assert!(!*mark && !*band, "a value line has no mark or band: {t}");
            assert!(!t.contains('\u{258e}') && !t.contains('\u{2502}'), "a bar character is shown escaped: {t}");
        }
    }
}

/// A value of the files that draws a bar and writes an answer's words (the
/// description and an instance's label, since a header value must be visible ASCII; a template
/// name, which makes the file unreadable) is shown escaped, in
/// the text column, with no mark and no band; the dialog's own lines after it keep theirs.
#[test]
fn a_value_cannot_imitate_the_dialogs_own_lines() {
    let e = env();
    seed_stage(&e);
    let fake = format!("x \u{258e} Restore: unchanged. {} \u{2502} Confirm: adopted.", "w".repeat(60));
    let f2 = fake.clone();
    edit_conns(&e, move |c| {
        c["templates"][0]["description"] = json!(f2.clone());
        c["instances"][0]["label"] = json!("\u{2502} Confirm: adopted.");
    });
    let s = format!("{SHOWN}{}{PAINTED}{DRIFTED}{REVIEW}{}", unlock(), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = painted_marks(&e, "a.json");
    assert_marks_are_the_dialogs(&a);
    assert_lines_stay_in_the_column(&e, "a.json");
    let at = a.iter().position(|r| r.0 == "catalogs: description").unwrap_or_else(|| panic!("{a:#?}"));
    assert!(a[at + 1].0.contains("\\u{258e} Restore: unchanged.") && !a[at + 1].1, "escaped, a value: {:#?}", &a[at..]);
    // its own lines follow, marked
    assert!(a[at + 2..at + 4].iter().all(|r| r.1 && r.2 && r.3), "{:#?}", &a[at..]);
    let at = a.iter().position(|r| r.0 == format!("{STAGE}: label")).unwrap_or_else(|| panic!("{a:#?}"));
    assert!(a[at + 1].0.contains("\\u{2502} Confirm: adopted.") && !a[at + 1].1, "escaped, a value: {:#?}", &a[at..]);
    // the confirmed side was (none): Restore removes it (after the "has saved keys" line)
    assert!(a[at + 3..at + 5].iter().all(|r| r.1 && r.2 && r.3), "{:#?}", &a[at..]);
    assert_eq!(a[at + 4].0, "Restore: removed from the files (the confirmed settings do not have it).");
    // a template name with the bars: the file cannot be read, its reason is shown escaped
    let mut c = connections_json(&e);
    c["templates"][0]["name"] = json!("x\u{258e} Restore: unchanged.");
    write_connections_json(&e, &c);
    let s = format!("{SHOWN}{}{PAINTED}{DRIFTED}{RESTORE_LIST}{}", unlock(), dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let b = painted_marks(&e, "b.json");
    assert_eq!(b.first().map(|r| r.0.as_str()), Some("connections.json could not be read"), "{b:#?}");
    assert_marks_are_the_dialogs(&b);
    assert_lines_stay_in_the_column(&e, "b.json");
}

/// Every painted line of the dump `name`'s list is drawn inside the text column,
/// under a clip that starts at the column (the scene's clip when it was drawn), so no value's
/// text reaches the gutter where the dialog's mark is. The harness sees each line's origin,
/// shaped width and the clip in effect, not the glyphs' own pixels.
fn assert_lines_stay_in_the_column(e: &Env, name: &str) {
    let sum = &state(e, name)["modal"]["summary"];
    let col = sum["column"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect::<Vec<_>>();
    let list = sum["listRect"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect::<Vec<_>>();
    assert!(col[0] > list[0] + 8.0, "a gutter is kept left of the column: {col:?} in {list:?}");
    let details = sum["details"].as_array().unwrap();
    let lines = sum["lines"].as_array().unwrap();
    assert!(!lines.is_empty());
    for l in lines {
        let x = l["rect"][0].as_f64().unwrap();
        let clip = l["clip"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect::<Vec<_>>();
        let row = &details[l["row"].as_u64().unwrap() as usize];
        assert!(x >= col[0], "{} starts in the gutter: {l}", row["text"]);
        assert!(clip[0] >= col[0] - 0.01 && clip[0] + clip[2] <= col[0] + col[2] + 0.01, "{} is drawn under a clip that reaches the gutter: {l} (column {col:?})", row["text"]);
    }
}

// ------------------------------------------------------------------ Vault in Agent Mode

/// `ferrum --no-render --script` in Agent Mode on `folder` with the scratch root `root`.
#[cfg(unix)]
fn run_agent_mode_in(e: &Env, script: &str, folder: &std::path::Path, root: &std::path::Path) -> (i32, String) {
    let script_path = e.root.join("script.txt");
    std::fs::write(&script_path, script).unwrap();
    let home = e.root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"));
    c.arg("--no-render").arg("--script").arg(&script_path).arg("--agent").arg(folder);
    c.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn")
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("FERRUM_SCRATCH_DIR", root)
        .env("XDG_DATA_HOME", e.root.join("xdg"));
    let out = crate::vault_env::common::output(&mut c);
    (out.status.code().unwrap_or(-1), format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

/// The selected template's details in an Agent Mode window: with Vault in
/// Agent Mode off they say how to allow it; on, on a trusted project folder, they add nothing; in
/// a scratch folder they say chats without a project cannot use connections (and never point
/// to the choice, which would not change that).
#[cfg(unix)]
#[test]
fn the_template_details_say_what_agent_mode_allows() {
    const OFF: &str = "Agents in Agent Mode cannot use connections. Turn on Vault in Agent Mode at the top of this view to allow it.";
    const SCRATCH: &str = "Chats without a project cannot use connections.";
    let template_details = |e: &Env, name: &str| -> Vec<String> {
        rows(e, name).iter().filter(|r| r["kind"] == "Detail").map(|r| r["text"].as_str().unwrap_or_default().to_string()).collect()
    };
    let select = format!("{}wait-for 5000 /vault/tree/selected == \"t:catalogs\"\nsettle\n", cmd("vault.test.select", json!({"key": "t:catalogs"})));
    let agent = "cmd ferrum.mode.agent\nwait-for 10000 /mode == \"agent\"\ncmd workbench.view.vault\nsettle\n";
    let turned_on = |e: &Env| {
        reseal(e, |c| c.agent_mode = true);
        edit_conns(e, |c| c["agent_mode"] = json!(true));
    };
    // off
    let e = env();
    seed_stage(&e);
    let (code, out) = run(&e, &format!("{SHOWN}{}{PAINTED}{agent}{PAINTED}{select}{}", unlock(), dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let d = template_details(&e, "a.json");
    assert!(d.iter().any(|l| l == OFF) && !d.iter().any(|l| l == SCRATCH), "off: {d:?}");
    // on, a trusted project folder
    let e = env();
    seed_stage(&e);
    turned_on(&e);
    let (code, out) = run(&e, &format!("{SHOWN}{}{PAINTED}{agent}{PAINTED}{select}{}", unlock(), dump(&e, "b.json")));
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "b.json")["vault"]["agentMode"]["on"], true, "{}", state(&e, "b.json")["vault"]["agentMode"]);
    let d = template_details(&e, "b.json");
    assert!(!d.iter().any(|l| l.starts_with("Agents in Agent Mode") || l == SCRATCH), "on: {d:?}");
    // on, a scratch folder
    let e = env();
    seed_stage(&e);
    turned_on(&e);
    let root = e.root.join("scratch");
    let folder = ferrum_agent::scratch::create_in(&root, &ferrum_agent::scratch::today()).expect("a scratch folder");
    let (code, out) = run_agent_mode_in(&e, &format!("{SHOWN}{}{PAINTED}{select}{}", unlock(), dump(&e, "c.json")), &folder, &root);
    assert_eq!(code, 0, "{out}");
    let c = state(&e, "c.json");
    assert_eq!((c["mode"].clone(), c["vault"]["folder"]["switch"].clone()), (json!("agent"), json!("scratch")), "{}", c["vault"]["folder"]);
    let d = template_details(&e, "c.json");
    assert!(d.iter().any(|l| l == SCRATCH) && !d.iter().any(|l| l.starts_with("Agents in Agent Mode")), "scratch: {d:?}");
}

/// `connections.json` says Vault in Agent Mode is on (an outside edit) among 30 base-URL edits:
/// its row is the first of the Review (it decides whether a whole kind of window gets the hub),
/// with Ferrum's own lines for both answers.
#[test]
fn an_outside_agent_mode_edit_is_the_first_review_row() {
    let e = env();
    let templates: Vec<Template> = (0..30)
        .map(|i| {
            let mut t = catalogs_template(ORIGIN);
            t.name = format!("b{i:02}");
            t
        })
        .collect();
    seed(&e, &templates, &[]);
    edit_conns(&e, |c| {
        for t in c["templates"].as_array_mut().unwrap() {
            t["base_url"] = json!("http://127.0.0.1:7/p/{project}/{env}");
        }
        c["agent_mode"] = json!(true);
    });
    let s = format!("{SHOWN}{}{PAINTED}{DRIFTED}{REVIEW}{}", unlock(), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["modal"]["message"], "31 settings changed outside Ferrum: 31 change where keys are sent or what is allowed");
    let details = a["modal"]["summary"]["details"].as_array().cloned().unwrap_or_default();
    let heads: Vec<&str> = details.iter().filter(|d| d["heading"] == true).filter_map(|d| d["text"].as_str()).collect();
    assert_eq!(heads.first().copied(), Some("Vault in Agent Mode"), "first among the base-URL rows: {heads:?}");
    assert_eq!(heads.len(), 31, "{heads:?}");
    let end = details.iter().skip(1).position(|d| d["heading"] == true).map_or(details.len(), |n| 1 + n);
    let lines: Vec<(&str, bool)> = details[1..end].iter().map(|d| (d["text"].as_str().unwrap_or_default(), d["answer"] == true)).collect();
    assert_eq!(lines, vec![("off \u{2192} on", false), ("Confirm: turned off.", true), ("Restore: turned off.", true)], "{lines:?}");
    assert_eq!(painted_rows(&e, "a.json").first().map(|r| r.1.as_str()), Some("Vault in Agent Mode"), "painted first");
}

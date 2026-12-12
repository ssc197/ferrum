//! Every action of the Vault section from the keyboard, the accessible
//! names and the target sizes in the dump.

use crate::vault_env::*;
use serde_json::{Value, json};

/// Waits until the last frame painted connection rows.
const PAINTED: &str = "wait-for 15000 /vault/tree/painted > 0\n";

/// The keyboard in the side bar (the Agent Customizations view).
const FOCUS: &str = "cmd workbench.action.focusSideBar\n";

/// Waits for the run a `vault.test` started to end (and a frame after it).
const ENDED: &str = "wait-for 60000 /vault/tests/running == false\nsettle\nwait 200\n";

/// The script lines that select the row `key` (the view takes it at its next paint).
fn select(key: &str) -> String {
    format!("{}wait 100\n", cmd("vault.test.select", json!({"key": key})))
}

/// The catalogs template with one project: stage and tst with both keys, prod with only its
/// public key.
fn seed_one_project(e: &Env, origin: &str) {
    seed(
        e,
        &[catalogs_template(origin)],
        &[
            ("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")]),
            ("catalogs/catalog/tst", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")]),
            ("catalogs/catalog/prod", &[("public_key", "pk-0123456789")]),
        ],
    );
}

fn tree(e: &Env, name: &str) -> Value {
    state(e, name)["vault"]["tree"].clone()
}

/// The row `key` of the tree in the dump `name`.
fn row(e: &Env, name: &str, key: &str) -> Value {
    tree(e, name)["list"].as_array().into_iter().flatten().find(|r| r["key"] == key).cloned().unwrap_or(Value::Null)
}

/// The Agent Customizations view's own dump.
fn view(e: &Env, name: &str) -> Value {
    let st = state(e, name);
    st["sidebarViews"].as_array().into_iter().flatten().find(|v| v["id"] == "workbench.view.vault").map(|v| v["state"].clone()).unwrap_or(Value::Null)
}

fn rect(v: &Value) -> [f64; 4] {
    let a = v.as_array().unwrap_or_else(|| panic!("a rect: {v}"));
    [a[0].as_f64().unwrap(), a[1].as_f64().unwrap(), a[2].as_f64().unwrap(), a[3].as_f64().unwrap()]
}

#[test]
fn arrows_walk_expand_and_collapse() {
    let e = env();
    // 50 projects: the template starts collapsed
    seed_catalogs(&e, "http://127.0.0.1:9");
    let s = format!(
        "{SHOWN}{PAINTED}{FOCUS}{}{}key right\n{}key right\n{}key left\n{}key left\n{}",
        select("t:catalogs"),
        dump(&e, "0.json"),
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        dump(&e, "c.json"),
        dump(&e, "d.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["focus"], "sidebar");
    assert_eq!(row(&e, "0.json", "t:catalogs")["expanded"], false, "collapsed at first");
    assert_eq!(row(&e, "a.json", "t:catalogs")["expanded"], true, "right expands");
    assert_eq!(tree(&e, "a.json")["selected"], "t:catalogs");
    let first = tree(&e, "b.json")["list"].as_array().unwrap().iter().find(|r| r["kind"] == "Project").map(|r| r["key"].clone()).expect("a project row");
    assert!(first.as_str().unwrap().starts_with("p:catalogs/"), "{first}");
    assert_eq!(tree(&e, "b.json")["selected"], first, "right again: the first child");
    assert_eq!(tree(&e, "c.json")["selected"], "t:catalogs", "left: the parent");
    assert_eq!(row(&e, "c.json", "t:catalogs")["expanded"], true);
    assert_eq!(row(&e, "d.json", "t:catalogs")["expanded"], false, "left again collapses");
    assert_eq!(state(&e, "d.json")["notifications"], json!([]));
}

#[test]
fn enter_tests_an_environment_and_toggles_a_project() {
    // a closed port: the test fails with "could not connect", and that is enough to see it ran
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let e = env();
    seed_one_project(&e, &format!("http://127.0.0.1:{port}"));
    let s = format!(
        "{SHOWN}{}{PAINTED}{FOCUS}{}key enter\n{}{}key enter\n{ENDED}{}{}key enter\n{}",
        unlock(),
        select("p:catalogs/catalog"),
        dump(&e, "a.json"),
        select("i:catalogs/catalog/stage"),
        dump(&e, "b.json"),
        select("p:catalogs/catalog"),
        dump(&e, "c.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(row(&e, "a.json", "p:catalogs/catalog")["expanded"], true, "enter expands the project");
    assert!(!row(&e, "a.json", "i:catalogs/catalog/stage").is_null(), "its environments are shown");
    let r = row(&e, "b.json", "i:catalogs/catalog/stage");
    assert_eq!(r["state"], "failed", "enter tested the environment: {r}");
    assert!(r["text"].as_str().unwrap().contains("could not connect"), "{r}");
    assert_eq!(state(&e, "b.json")["vault"]["tests"]["total"], 1);
    assert_eq!(row(&e, "c.json", "p:catalogs/catalog")["expanded"], false, "enter again collapses the project");
}

#[test]
fn space_toggles_the_folder_switch() {
    let e = env();
    seed_one_project(&e, "http://127.0.0.1:9");
    // the switch now unlocks a locked vault first: unlocked before, Space is as it was
    let s = format!("{SHOWN}{}{PAINTED}{FOCUS}{}key space\nwait 100\n{}", unlock(), select("t:catalogs"), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "a.json");
    // the first time: the catalogs dialog
    assert_eq!(st["modal"]["message"], "Let agents in 'ws' use catalogs?", "{}", st["modal"]);
    assert_eq!(st["modal"]["buttons"], json!(["Turn On", "Cancel"]));

    // a disabled switch: Space gives its reason and does nothing
    let e = env_untrusted();
    seed_one_project(&e, "http://127.0.0.1:9");
    let s = format!("{SHOWN}{PAINTED}{FOCUS}{}key space\nwait 100\n{}", select("t:catalogs"), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "a.json");
    assert_eq!(st["modal"], Value::Null);
    assert_eq!(st["notifications"], json!(["This folder is in Restricted Mode."]));
    assert!(!vault_dir(&e).join("folders.json").exists(), "nothing is written");
}

#[test]
fn shift_f10_opens_the_context_menu_and_delete_asks() {
    let e = env();
    seed_one_project(&e, "http://127.0.0.1:9");
    let s = format!(
        "{SHOWN}{PAINTED}{FOCUS}{}key shift+f10\n{}key escape\nsettle\nkey contextmenu\n{}key escape\nsettle\nkey delete\n{}",
        select("t:catalogs"),
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        dump(&e, "c.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let menu = a["contextMenu"].as_array().unwrap_or_else(|| panic!("a menu: {a}")).clone();
    // every inline action of a template is in its menu
    for label in ["Add Instance...", "Import Keys...", "Test", "Turn On for This Folder...", "Rename...", "Delete"] {
        assert!(menu.iter().any(|m| m == label), "{label} in {menu:?}");
    }
    // at the row
    let r = rect(&row(&e, "a.json", "t:catalogs")["rect"]);
    let m = rect(&a["popupMenu"]["rect"]);
    assert!(m[1] >= r[1] && m[1] <= r[1] + r[3] + 8.0, "the menu opens under the row: {m:?} {r:?}");
    assert_eq!(state(&e, "b.json")["contextMenu"], json!(menu), "the Menu key opens the same menu");
    let c = state(&e, "c.json");
    assert_eq!(c["contextMenu"], Value::Null);
    assert_eq!(c["modal"]["message"], "Delete catalogs?");
    assert_eq!(c["modal"]["default"], "Cancel");
    assert_eq!(c["vault"]["counts"]["templates"], 1, "nothing is deleted before the answer");
}

#[test]
fn f2_renames() {
    let e = env();
    seed_one_project(&e, "http://127.0.0.1:9");
    let s = format!("{SHOWN}{PAINTED}{FOCUS}{}key f2\nwait 100\n{}", select("t:catalogs"), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = state(&e, "a.json")["quickInput"].clone();
    assert_eq!(q["mode"], "prompt", "{q}");
    assert_eq!(q["text"], "catalogs");
    assert!(q.to_string().contains("New name for the template 'catalogs'"), "{q}");
}

#[test]
fn ctrl_c_copies_an_environments_reference() {
    let e = env();
    seed_one_project(&e, "http://127.0.0.1:9");
    let s = format!(
        "{SHOWN}{PAINTED}{}{FOCUS}{}key ctrl+c\ncmd workbench.action.files.newUntitledFile\ncmd editor.action.clipboardPasteAction\nsettle\n{}",
        cmd("vault.test.toggle", json!({"key": "p:catalogs/catalog"})),
        select("i:catalogs/catalog/stage"),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "a.json");
    let texts: Vec<&str> = st["docs"].as_array().unwrap().iter().filter(|d| d["path"].is_null()).filter_map(|d| d["text"].as_str()).collect();
    assert_eq!(texts, ["catalogs/catalog/stage"], "{}", st["docs"]);
}

#[test]
fn the_selected_row_scrolls_into_view() {
    let e = env();
    seed_catalogs(&e, "http://127.0.0.1:9");
    let s = format!(
        "{SHOWN}{}{PAINTED}{FOCUS}{}key end\n{}key home\n{}",
        cmd("vault.filter", json!({"text": "stage"})),
        select("t:catalogs"),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let t = tree(&e, "a.json");
    let last = t["list"].as_array().unwrap().iter().rev().find(|r| r["kind"] == "Environment").expect("an environment row").clone();
    assert_eq!(t["selected"], last["key"], "end: the last row");
    let lr = rect(&view(&e, "a.json")["listRect"]);
    let r = rect(&last["rect"]);
    assert!(r[1] >= lr[1] - 0.5 && r[1] + r[3] <= lr[1] + lr[3] + 0.5, "the last row {r:?} is inside the list {lr:?}");
    // home: back to the top of the list
    let b = tree(&e, "b.json");
    assert_ne!(b["selected"], last["key"]);
    assert!(b["list"][0]["rect"].is_array(), "the top of the list is painted: {} {}", b["list"][0], view(&e, "b.json"));
}

#[test]
fn every_action_has_a_label_and_a_22_px_target_in_compact_density() {
    let e = env();
    settings(&e, json!({"ferrum.density": "compact"}));
    seed_one_project(&e, "http://127.0.0.1:9");
    let s = format!(
        "{SHOWN}{PAINTED}{}{}{}{}{}{}{}{}",
        cmd("vault.test.toggle", json!({"key": "p:catalogs/catalog"})),
        select("t:catalogs"),
        dump(&e, "t.json"),
        select("p:catalogs/catalog"),
        dump(&e, "p.json"),
        select("i:catalogs/catalog/stage"),
        dump(&e, "i.json"),
        dump(&e, "h.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "t.json")["layout"]["density"], "compact");
    let mut checked = 0;
    for f in ["t.json", "p.json", "i.json", "h.json"] {
        for r in tree(&e, f)["list"].as_array().unwrap().iter().filter(|r| r["rect"].is_array()) {
            assert!(rect(&r["rect"])[3] >= 22.0, "{f}: a row at least 22 high: {r}");
            if ["Template", "Project", "Environment"].contains(&r["kind"].as_str().unwrap()) {
                assert!(!r["name"].as_str().unwrap_or_default().is_empty(), "{f}: an accessible name: {r}");
            }
            for a in r["actions"].as_array().into_iter().flatten() {
                assert!(!a["label"].as_str().unwrap_or_default().is_empty(), "{f}: a label: {a}");
                let x = rect(&a["rect"]);
                assert!(x[2] >= 22.0 && x[3] >= 22.0, "{f}: a 22 x 22 target: {a}");
                checked += 1;
            }
            if !r["switch"].is_null() {
                let sw = &r["switch"];
                let x = rect(&sw["rect"]);
                assert!(x[2] >= 22.0 && x[3] >= 22.0, "{f}: a 22 x 22 switch: {sw}");
                assert!(sw["on"].is_boolean() && sw["enabled"].is_boolean() && sw["reason"].is_string(), "{sw}");
            }
        }
    }
    let t = row(&e, "t.json", "t:catalogs");
    assert_eq!(t["name"], "catalogs, Catalog services, 1 project, off for this folder");
    let labels: Vec<&str> = t["actions"].as_array().unwrap().iter().map(|a| a["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["Add Instance...", "Import Keys...", "Test All", "More Actions..."]);
    assert_eq!(t["switch"]["on"], false);
    assert_eq!(t["switch"]["enabled"], true);
    assert_eq!(t["switch"]["reason"], "");
    assert_eq!(row(&e, "p.json", "p:catalogs/catalog")["actions"].as_array().unwrap().len(), 3);
    assert_eq!(row(&e, "i.json", "i:catalogs/catalog/stage")["name"], "stage, not tested");
    assert_eq!(row(&e, "i.json", "i:catalogs/catalog/stage")["actions"].as_array().unwrap().len(), 4);
    let acts = tree(&e, "h.json")["actions"].as_array().expect("the view's actions").clone();
    assert_eq!(acts.len(), 4, "the view's actions: Add key, Add, Refresh, More"); // changed (the Add key button is first)
    for a in &acts {
        assert!(!a["label"].as_str().unwrap_or_default().is_empty(), "a label: {a}");
        let x = rect(&a["rect"]);
        assert!(x[2] >= 22.0 && x[3] >= 22.0, "a 22 x 22 target: {a}");
        checked += 1;
    }
    assert!(checked >= 14, "{checked}");
}

/// The keys the template form or the filter box does not take never act on the list's
/// selected row: no Delete question from the focused Cancel button, no Rename from a text
/// row, no expand or collapse, no move.
#[test]
fn keys_in_the_form_or_the_filter_never_reach_the_selected_row() {
    let e = env();
    seed_one_project(&e, "http://127.0.0.1:9");
    let s = format!(
        "{SHOWN}{PAINTED}{FOCUS}{}{}click-at /vault/form/rows/0/rect\ntype x\nkey f2\nkey left\nkey home\nwait 100\n{}key shift+tab\nkey delete\nkey f2\nkey left\nkey end\nkey contextmenu\nwait 100\n{}{}key /\nkey delete\nkey f2\nkey left\nkey end\nwait 100\n{}",
        select("t:catalogs"),
        cmd("vault.addTemplate", Value::Null),
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        "key escape\nkey escape\nwait-for 5000 /modal != null\nadvance 500\nkey left\nkey enter\nwait-for 5000 /vault/form == null\n",
        dump(&e, "c.json")
    );
    let (code, out) = run(&e, &s);
    // the dumps first: a leaked key breaks the rest of the script
    let a = state(&e, "a.json");
    assert!(!a["vault"]["form"].is_null(), "the form is open");
    assert_eq!(a["vault"]["form"]["rows"][0]["value"], "x", "the text row took the typing");
    for (f, st) in [("a", &a), ("b", &state(&e, "b.json")), ("c", &state(&e, "c.json"))] {
        assert_eq!(st["quickInput"], Value::Null, "{f}: no rename prompt");
        assert_eq!(st["contextMenu"], Value::Null, "{f}: no row menu");
        assert_eq!(st["vault"]["tree"]["selected"], "t:catalogs", "{f}: the selection stays");
        let t = st["vault"]["tree"]["list"].as_array().unwrap().iter().find(|r| r["key"] == "t:catalogs").cloned().unwrap();
        assert_eq!(t["expanded"], true, "{f}: the template stays open");
    }
    assert_eq!(state(&e, "b.json")["modal"], Value::Null, "Delete on the form's button asks nothing");
    assert_eq!(state(&e, "c.json")["modal"], Value::Null, "Delete in the filter box asks nothing");
    assert!(view(&e, "c.json")["focus"] == "Filter", "the filter box had the keyboard: {}", view(&e, "c.json"));
    assert_eq!(code, 0, "{out}");
}

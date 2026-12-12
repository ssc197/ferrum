use crate::vault_env::*;

#[test]
fn dump_state_has_vault_and_nothing_starts_at_startup() {
    let e = env();
    let (code, out) = run(&e, &format!("wait 300\n{}", dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "a.json");
    assert_eq!(st["vault"]["started"], false);
    assert!(!vault_dir(&e).exists(), "nothing is created before first use");
}

#[test]
fn refresh_loads_a_snapshot_without_opening_the_vault() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-canary-0123456789")])]);
    let (code, out) = run(&e, &format!("{REFRESH}{}", dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let text = std::fs::read_to_string(e.root.join("a.json")).unwrap();
    assert!(!text.contains("canary"));
    let c = &state(&e, "a.json")["vault"];
    assert_eq!(c["started"], true);
    assert_eq!(c["loaded"], true);
    assert_eq!(c["counts"]["templates"], 1);
    assert_eq!(c["counts"]["instances"], 1);
    assert_eq!(c["counts"]["noKeys"], 0);
    assert_eq!(c["counts"]["failed"], 0);
    assert_eq!(c["file"]["state"], "locked", "Load never opens the vault");
    assert_eq!(c["file"]["kind"], if cfg!(windows) { "keystore" } else { "passphrase" });
    assert_eq!(c["folder"]["switch"], "enabled");
    assert_eq!(c["folder"]["key"], e.ws.to_string_lossy().as_ref());
    assert_eq!(c["folder"]["on"], serde_json::json!([]));
    assert_eq!(c["error"], serde_json::Value::Null);
    for k in ["rev", "events", "tree", "form", "tests", "import", "log", "unlock", "testSecretLen"] {
        assert!(c.get(k).is_some(), "/vault/{k} is present: {c}");
    }
    assert!(c["events"].as_u64().unwrap() >= 2, "a snapshot and the Load's Finished: {c}");
}

#[test]
fn the_started_service_costs_zero_wakes_while_idle() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    let s = format!("{REFRESH}settle\nwait 500\nblur\nwait 300\n{}wait 3000\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(a["vault"]["started"], true);
    assert_eq!(a["wakes"], b["wakes"], "the idle service woke the UI");
    assert_eq!(a["redraws"], b["redraws"]);
    assert_eq!(a["timers"], b["timers"], "no timer armed while idle: {}", b["timers"]);
    assert_eq!(a["vault"]["events"], b["vault"]["events"]);
}

/// The section's dump (`/vault/tree`) of the dump file `name`.
fn tree(e: &Env, name: &str) -> serde_json::Value {
    state(e, name)["vault"]["tree"].clone()
}

/// The catalogs template with one project: stage and tst with both keys, prod with only its
/// public key (no secret key: "no keys").
fn seed_one_project(e: &Env) {
    seed(
        e,
        &[catalogs_template("http://127.0.0.1:9")],
        &[
            ("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")]),
            ("catalogs/catalog/tst", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")]),
            ("catalogs/catalog/prod", &[("public_key", "pk-0123456789")]),
        ],
    );
}

/// Waits until the last frame painted connection rows (the view's scan may still run).
const PAINTED: &str = "wait-for 15000 /vault/tree/painted > 0\n";

#[test]
fn the_section_lists_templates_projects_and_environments() {
    let e = env();
    // an open vault: no banner rows above the tree (the vault tests cover those)
    let unlocked = unlock();
    seed_one_project(&e);
    let s = format!("{SHOWN}{unlocked}{PAINTED}{}{}", cmd("vault.test.toggle", serde_json::json!({"key": "p:catalogs/catalog"})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let t = tree(&e, "a.json");
    // The rows under it, indexed as before
    let list = &below_status(t["list"].as_array().expect("list"));
    let got: Vec<(String, String, serde_json::Value, String, String)> = list
        .iter()
        .map(|r| (r["kind"].as_str().unwrap().to_string(), r["label"].as_str().unwrap().to_string(), r["count"].clone(), r["text"].as_str().unwrap().to_string(), r["state"].as_str().unwrap().to_string()))
        .collect();
    use serde_json::json;
    let row = |k: &str, l: &str, c: serde_json::Value, t: &str, s: &str| (k.to_string(), l.to_string(), c, t.to_string(), s.to_string());
    assert_eq!(
        got,
        vec![
            row("Template", "catalogs", json!(null), "Catalog services · 1 project · off for this folder", "none"),
            row("Project", "catalog", json!([2, 3]), "! 1 without keys", "none"),
            row("Environment", "stage", json!(null), "not tested", "none"),
            row("Environment", "tst", json!(null), "not tested", "none"),
            row("Environment", "prod", json!(null), "no keys", "nokeys"),
        ]
    );
    assert_eq!(list[0]["on"], false);
    assert_eq!(list[0]["key"], "t:catalogs");
    assert_eq!(list[2]["key"], "i:catalogs/catalog/stage");
    assert_eq!((list[0]["indent"].as_u64(), list[1]["indent"].as_u64(), list[2]["indent"].as_u64()), (Some(0), Some(1), Some(2)));
    // changed (the status row on Windows)
    assert_eq!(t["rows"].as_u64(), Some(5 + status_rows() as u64), "no row of the Vault's own on top: the view's title is its header");
    assert_eq!((t["shown"].as_u64(), t["total"].as_u64()), (Some(3), Some(3)));
    assert!(list[0]["rect"].is_array() && list[0]["twistie"].is_array(), "painted rows carry their rects: {}", list[0]);
    assert!(list[2]["twistie"].is_null(), "an environment has no twistie");
    let text = std::fs::read_to_string(e.root.join("a.json")).unwrap();
    assert!(!text.contains("sk-0123456789") && !text.contains("pk-0123456789"), "no value in the dump");
}

#[test]
fn showing_the_view_starts_the_service() {
    let e = env();
    seed_one_project(&e);
    let (code, out) = run(&e, &format!("{SHOWN}{}", dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "a.json");
    assert_eq!(st["vault"]["started"], true);
    assert!(st["vault"]["tree"]["rows"].as_u64().unwrap() >= 2, "{}", st["vault"]["tree"]);
}

#[test]
fn a_click_on_the_twistie_collapses_and_expands() {
    let e = env();
    // an open vault: no banner rows above the tree (the vault tests cover those)
    let unlocked = unlock();
    seed_one_project(&e);
    let r = status_rows();
    let s = format!(
        // The template row's index
        "{SHOWN}{unlocked}{PAINTED}{}click-at /vault/tree/list/{r}/twistie\n{}click-at /vault/tree/list/{r}/twistie\n{}",
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        dump(&e, "c.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    // The rows under it
    let rows = |n: &str| tree(&e, n)["rows"].as_u64().unwrap() - r as u64;
    assert_eq!(rows("a.json"), 2, "template, project (collapsed)");
    assert_eq!(rows("b.json"), 1, "the template collapsed");
    assert_eq!(rows("c.json"), 2, "and expanded again");
    assert_eq!(below_status(tree(&e, "b.json")["list"].as_array().unwrap())[0]["expanded"], false);
}

#[test]
fn a_click_selects_a_row() {
    let e = env();
    // an open vault: no banner rows above the tree (the vault tests cover those)
    let unlocked = unlock();
    seed_one_project(&e);
    let r = 2 + status_rows();
    let s = format!(
        // The stage row's index
        "{SHOWN}{unlocked}{PAINTED}{}click-at /vault/tree/list/{r}/rect\n{}",
        cmd("vault.test.toggle", serde_json::json!({"key": "p:catalogs/catalog"})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(tree(&e, "a.json")["selected"], "i:catalogs/catalog/stage");
    let st = state(&e, "a.json");
    let view = st["sidebarViews"].as_array().unwrap().iter().find(|v| v["id"] == "workbench.view.vault").expect("the view");
    assert_eq!(view["state"]["selected"], "i:catalogs/catalog/stage", "the view's selection is the same");
}

#[test]
fn a_test_select_survives_the_next_paint() {
    let e = env();
    seed_one_project(&e);
    let s = format!("{SHOWN}{PAINTED}{}wait 100\n{}", cmd("vault.test.select", serde_json::json!({"key": "t:catalogs"})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(tree(&e, "a.json")["selected"], "t:catalogs");
}

/// The view's title is its header. No row of the Vault's own on top (it was a second, collapsible
/// "Vault" header under the title); the first row is a template, and with no connections the one row is
/// the empty-state hint.
#[test]
fn the_view_has_no_header_row_of_its_own() {
    let e = env();
    // an open vault: no banner rows above the tree
    let unlocked = unlock();
    seed_one_project(&e);
    let s = format!("{SHOWN}{unlocked}{PAINTED}{}", dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let t = tree(&e, "a.json");
    assert!(t["list"].as_array().unwrap().iter().all(|r| r["label"] != "Vault" && r["kind"] != "Header"), "{}", t["list"]);
    // changed (the status row on Windows)
    assert_eq!(below_status(t["list"].as_array().unwrap())[0]["kind"], "Template", "{}", t["list"]);
    assert!(t.get("sectionCollapsed").is_none(), "nothing collapses the whole view: {t}");
    // no connections: the hint is the one row
    let e = env();
    seed(&e, &[], &[]);
    let unlocked = unlock();
    let (code, out) = run(&e, &format!("{SHOWN}{unlocked}{PAINTED}{}", dump(&e, "b.json")));
    assert_eq!(code, 0, "{out}");
    let t = tree(&e, "b.json");
    // the hint and the Add key link are the two rows
    // The two rows under it
    assert_eq!(t["rows"].as_u64(), Some(2 + status_rows() as u64), "{}", t["list"]);
    let list = below_status(t["list"].as_array().unwrap());
    assert_eq!((list[0]["kind"].as_str(), list[0]["label"].as_str()), (Some("Empty"), Some("No keys yet.")));
    assert_eq!((list[1]["kind"].as_str(), list[1]["label"].as_str()), (Some("Link"), Some("Add key")));
}

#[test]
fn the_views_filter_box_filters_the_section() {
    let e = env();
    seed_catalogs(&e, "http://127.0.0.1:9");
    let s = format!("{SHOWN}{}{}", cmd("vault.filter", serde_json::json!({"text": "env:prod"})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let t = tree(&e, "a.json");
    assert_eq!((t["shown"].as_u64(), t["total"].as_u64()), (Some(50), Some(150)));
    let envs: Vec<&serde_json::Value> = t["list"].as_array().unwrap().iter().filter(|r| r["kind"] == "Environment").collect();
    assert_eq!(envs.len(), 50);
    assert!(envs.iter().all(|r| r["label"] == "prod"), "{envs:?}");
}

#[test]
fn only_the_visible_rows_are_painted() {
    let e = env();
    seed_catalogs(&e, "http://127.0.0.1:9");
    let s = format!("{SHOWN}{}{PAINTED}{}", cmd("vault.filter", serde_json::json!({"text": "stage"})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let t = tree(&e, "a.json");
    assert!(t["rows"].as_u64().unwrap() > 100, "{}", t["rows"]);
    let painted = t["painted"].as_u64().unwrap();
    assert!(painted > 0 && painted < 60, "{painted}");
    let with_rect = t["list"].as_array().unwrap().iter().filter(|r| r["rect"].is_array()).count() as u64;
    assert_eq!(with_rect, painted, "every painted row and only those carry a rect");
}

#[test]
fn a_long_description_is_cut_not_overlapping() {
    let e = env();
    // an open vault: no banner rows above the tree (the vault tests cover those)
    let unlocked = unlock();
    let mut t = catalogs_template("http://127.0.0.1:9");
    t.description = "a very long description ".repeat(9)[..200].to_string();
    assert_eq!(t.description.chars().count(), 200);
    seed(&e, &[t], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    // filtering gives the template row its count badge ("1": one project of one)
    let s = format!(
        "{SHOWN}{unlocked}{}{PAINTED}dump-painted {}\n{}",
        cmd("vault.filter", serde_json::json!({"text": "catalogs"})),
        e.root.join("p.json").display(),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    // changed (the status row on Windows)
    let row = below_status(tree(&e, "a.json")["list"].as_array().unwrap())[0].clone();
    assert_eq!(row["count"], serde_json::json!([1, 1]), "{row}");
    let r: Vec<f64> = row["rect"].as_array().expect("painted").iter().map(|v| v.as_f64().unwrap()).collect();
    let painted: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(e.root.join("p.json")).unwrap()).unwrap();
    let inside = |y: f64| y >= r[1] - 0.5 && y < r[1] + r[3];
    // the badge: the rounded rect at the row's right
    let badge = painted
        .iter()
        .filter(|p| p["kind"] == "rect" && inside(p["rect"][1].as_f64().unwrap()) && p["radius"].as_f64().unwrap() > 0.0)
        .map(|p| p["rect"][0].as_f64().unwrap())
        .filter(|x| *x > r[0] + r[2] * 0.5)
        .fold(f64::MAX, f64::min);
    assert!(badge < f64::MAX, "a badge was painted in the row");
    let desc: Vec<&serde_json::Value> = painted.iter().filter(|p| p["kind"] == "text" && inside(p["y"].as_f64().unwrap()) && p["text"].as_str().unwrap().starts_with("a very long")).collect();
    assert_eq!(desc.len(), 1, "{desc:?}");
    let d = desc[0];
    assert!(d["text"].as_str().unwrap().ends_with('\u{2026}'), "cut with an ellipsis: {d}");
    let clip_right = d["clip"][0].as_f64().unwrap() + d["clip"][2].as_f64().unwrap();
    assert!(clip_right <= badge, "the text ends at {clip_right}, before the badge at {badge}");
}

#[test]
fn the_shown_section_costs_zero_wakes_while_idle() {
    let e = env();
    seed_one_project(&e);
    let s = format!("{SHOWN}{PAINTED}settle\nwait 500\nblur\nwait 300\n{}wait 3000\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(a["wakes"], b["wakes"], "the shown section woke the UI");
    assert_eq!(a["redraws"], b["redraws"]);
    assert_eq!(a["timers"], b["timers"], "no timer armed while idle: {}", b["timers"]);
}

/// The view's actions (Add, Refresh, More) are buttons on the filter row, always there: the view's title
/// is its header, there is no row of its own to carry them on hover.
#[test]
fn the_views_actions_sit_on_the_filter_row_and_refresh_reloads() {
    let e = env();
    seed_one_project(&e);
    let s = format!("{SHOWN}{PAINTED}settle\n{}click-at /vault/tree/actions/2/rect\nsettle\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let acts = a["vault"]["tree"]["actions"].as_array().expect("the buttons were painted");
    let ids: Vec<&str> = acts.iter().map(|x| x["id"].as_str().unwrap()).collect();
    // Add key is first, the + stays and is the template form
    assert_eq!(ids, ["vault.addKey", "vault.addTemplate", "vault.refresh", "vault.sectionMenu"], "Add key, Add, Refresh and More");
    let labels: Vec<&str> = acts.iter().map(|x| x["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["Add key", "Add a template with projects and environments...", "Refresh", "More Actions..."]);
    let view = a["sidebarViews"].as_array().unwrap().iter().find(|v| v["id"] == "workbench.view.vault").expect("the view");
    let list_top = rect_of(&view["state"]["listRect"])[1];
    for x in acts {
        let r = rect_of(&x["rect"]);
        assert!(r[2] >= 22.0 && r[3] >= 22.0, "a 22 x 22 target: {x}");
        assert!(r[1] + r[3] <= list_top + 0.5, "above the list, on the filter row: {x}");
    }
    let b = state(&e, "b.json");
    let (ea, eb) = (a["vault"]["events"].as_u64().unwrap(), b["vault"]["events"].as_u64().unwrap());
    assert!(eb >= ea + 2, "Refresh sent Load: a snapshot and its Finished ({ea} -> {eb})");
    assert_eq!(b["vault"]["loaded"], true);
}

/// A real Enter on a selected row reaches the view (the keymap's `list.select` does not
/// take it): on an environment it tests it, on a template it collapses it; never
/// `agentCustomizations.open` (which warns about an unknown item).
#[test]
fn enter_on_a_connection_row_warns_nothing() {
    let e = env();
    // an open vault: no banner rows above the tree (the vault tests cover those)
    let unlocked = unlock();
    seed_one_project(&e);
    // The stage row's index
    let r = 2 + status_rows();
    let s = format!(
        "{SHOWN}{unlocked}{PAINTED}cmd notifications.clearAll
{}click-at /vault/tree/list/{r}/rect
key enter
wait-for 60000 /vault/tests/running == false
settle
wait 100
{}{}wait-for 5000 /vault/tree/selected == \"t:catalogs\"
key enter
wait 100
{}",
        cmd("vault.test.toggle", serde_json::json!({"key": "p:catalogs/catalog"})),
        dump(&e, "a.json"),
        // the template row's middle holds its inline actions in this narrow side bar
        cmd("vault.test.select", serde_json::json!({"key": "t:catalogs"})),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(a["focus"], "sidebar");
    assert_eq!(a["vault"]["tree"]["selected"], "i:catalogs/catalog/stage");
    assert_eq!(a["vault"]["tests"]["total"], 1, "enter tested the environment: {}", a["vault"]["tests"]);
    assert_eq!(b["vault"]["tree"]["selected"], "t:catalogs");
    let t = b["vault"]["tree"]["list"].as_array().unwrap().iter().find(|r| r["key"] == "t:catalogs").cloned().expect("the template row");
    assert_eq!(t["expanded"], false, "enter collapsed the template: {t}");
    for st in [&a, &b] {
        assert_eq!(st["notifications"], serde_json::json!([]), "no warning: {}", st["notifications"]);
    }
}

/// The `list` rows of kind Detail (their texts) of the dump file `name`.
fn details(e: &Env, name: &str) -> Vec<String> {
    tree(e, name)["list"].as_array().unwrap().iter().filter(|r| r["kind"] == "Detail").map(|r| r["text"].as_str().unwrap().to_string()).collect()
}

#[test]
fn the_selected_environment_shows_what_is_set_and_never_a_value() {
    let e = env();
    let unlocked = unlock();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-zq7canary1"), ("secret_key", "sk-zq7canary-0123456")])]);
    assert_eq!(("pk-zq7canary1".len(), "sk-zq7canary-0123456".len()), (13, 20));
    // a key the model does not know: it lands in `Instance.extra` and is never shown
    let mut j = connections_json(&e);
    j["instances"][0]["x_note"] = serde_json::json!("sk-zq7canary-extra");
    write_connections_json(&e, &j);
    let s = format!(
        "{SHOWN}{unlocked}{PAINTED}{}{}wait-for 5000 /vault/tree/selected == \"i:catalogs/catalog/stage\"\nsettle\ndump-painted {}\n{}",
        cmd("vault.test.toggle", serde_json::json!({"key": "p:catalogs/catalog"})),
        cmd("vault.test.select", serde_json::json!({"key": "i:catalogs/catalog/stage"})),
        e.root.join("p.json").display(),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let today = ferrum_vault::today_utc();
    let d = details(&e, "a.json");
    assert_eq!(
        d,
        vec![
            "Base URL: http://127.0.0.1:9/p/catalog/stage".to_string(),
            "Auth: Basic (public_key, secret_key)".into(),
            format!("public_key: set \u{b7} 13 characters \u{b7} changed {today}"),
            format!("secret_key: set \u{b7} 20 characters \u{b7} changed {today}"),
            "Reads: ask".into(),
            "Methods: GET, HEAD, POST, PUT, PATCH".into(),
            "Not tested".into(),
        ]
    );
    // the selected row shows its inline actions
    let list = tree(&e, "a.json")["list"].as_array().unwrap().clone();
    let row = list.iter().find(|r| r["key"] == "i:catalogs/catalog/stage").unwrap();
    let ids: Vec<&str> = row["actions"].as_array().expect("painted").iter().map(|a| a["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["vault.test", "vault.replaceKeys", "vault.showLog", "more"]);
    for f in ["a.json", "p.json"] {
        let text = std::fs::read_to_string(e.root.join(f)).unwrap();
        // the substring every seeded value (and the unknown key) shares
        assert!(!text.contains("zq7canary"), "{f} holds a value");
    }
    let painted = std::fs::read_to_string(e.root.join("p.json")).unwrap();
    assert!(painted.contains("public_key: set"), "the details were painted");
}

#[test]
fn delete_asks_and_names_what_is_deleted() {
    let e = env();
    seed_catalogs(&e, "http://127.0.0.1:9");
    let s = format!("{REFRESH}{}{}", cmd("vault.delete", serde_json::json!({"key": "t:catalogs"})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "a.json");
    let m = &st["modal"];
    assert_eq!(m["message"], "Delete catalogs?");
    assert_eq!(m["detail"], "The template, its 150 instances and their keys are deleted. This cannot be undone.");
    assert_eq!(m["buttons"], serde_json::json!(["Delete", "Cancel"]));
    assert_eq!(m["default"], "Cancel");
    assert_eq!(m["irreversible"], serde_json::json!(["Delete"]));
    assert_eq!(st["vault"]["counts"]["templates"], 1, "nothing is deleted before the answer");
}

#[test]
fn a_confirmed_delete_removes_the_template_and_its_keys() {
    let e = env();
    let unlocked = unlock();
    seed_one_project(&e);
    let s = format!(
        "{REFRESH}{unlocked}{}wait-for 15000 /vault/counts/templates == 0\n{}",
        // Only the test-only wrapper lets the arguments answer the question
        cmd("vault.test.confirmed", serde_json::json!({"command": "vault.delete", "args": {"key": "t:catalogs", "confirmed": true}})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let c = &state(&e, "a.json")["vault"];
    assert_eq!(c["counts"]["instances"], 0);
    let j = connections_json(&e);
    assert!(j["instances"].as_array().is_none_or(|a| a.is_empty()), "{j}");
    assert_eq!(vault_ids(&e), Vec::<String>::new(), "the keys left the vault");
}

#[test]
fn remove_keys_keeps_the_instance_and_shows_no_keys() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    // asked first
    let (code, out) = run(&e, &format!("{REFRESH}{}{}", cmd("vault.removeKeys", serde_json::json!({"key": "i:catalogs/catalog/stage"})), dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    // confirmed, on a locked vault: the vault prompt comes, then the keys go
    let s = format!(
        "{SHOWN}{}{}wait-for 15000 /vault/counts/noKeys == 1\n{}{}",
        // Only the test-only wrapper lets the arguments answer the question
        cmd("vault.test.confirmed", serde_json::json!({"command": "vault.removeKeys", "args": {"key": "i:catalogs/catalog/stage", "confirmed": true}})),
        answer_unlock(),
        cmd("vault.test.toggle", serde_json::json!({"key": "p:catalogs/catalog"})),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["modal"]["message"], "Remove the keys of catalogs/catalog/stage?");
    assert_eq!(a["modal"]["default"], "Cancel");
    let b = state(&e, "b.json");
    assert_eq!(b["vault"]["counts"]["instances"], 1, "the instance stays");
    let list = b["vault"]["tree"]["list"].as_array().unwrap();
    let row = list.iter().find(|r| r["key"] == "i:catalogs/catalog/stage").expect("the environment row");
    assert_eq!((row["text"].as_str(), row["state"].as_str()), (Some("no keys"), Some("nokeys")));
    let j = connections_json(&e);
    assert_eq!(j["instances"].as_array().unwrap().len(), 1);
    assert!(j["instances"][0]["fields_set"].as_object().is_none_or(|m| m.is_empty()), "{j}");
    assert_eq!(vault_ids(&e), Vec::<String>::new(), "the keys left the vault");
}

#[test]
fn copy_reference_copies_the_name() {
    let e = env();
    seed_one_project(&e);
    let s = format!(
        "{REFRESH}{}cmd workbench.action.files.newUntitledFile\ncmd editor.action.clipboardPasteAction\nsettle\n{}",
        cmd("vault.copyReference", serde_json::json!({"key": "i:catalogs/catalog/stage"})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "a.json");
    let texts: Vec<&str> = st["docs"].as_array().unwrap().iter().filter(|d| d["path"].is_null()).filter_map(|d| d["text"].as_str()).collect();
    assert_eq!(texts, ["catalogs/catalog/stage"], "{}", st["docs"]);
}

#[test]
fn rename_refuses_a_reserved_name() {
    let e = env();
    seed_one_project(&e);
    let s = format!(
        "{REFRESH}{}wait-for 5000 /quickInput/mode == \"prompt\"\ntext ferrum\nkey enter\nwait 300\n{}",
        cmd("vault.rename", serde_json::json!({"key": "t:catalogs"})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "a.json");
    assert_eq!(st["notifications"], serde_json::json!(["The name 'ferrum' is reserved"]));
    assert_eq!(connections_json(&e)["templates"][0]["name"], "catalogs", "the template keeps its name");
}

#[test]
fn the_context_menu_of_each_kind() {
    let e = env();
    let unlocked = unlock();
    seed_one_project(&e);
    // bottom up: a right click selects its row, and the details shift the rows below it
    // The rows' indexes under it
    let (r0, r1, r2) = (status_rows(), 1 + status_rows(), 2 + status_rows());
    let s = format!(
        "{SHOWN}{unlocked}{PAINTED}{}settle\nrclick-at /vault/tree/list/{r2}/rect\n{}key escape\nsettle\nrclick-at /vault/tree/list/{r1}/rect\n{}key escape\nsettle\nrclick-at /vault/tree/list/{r0}/rect\n{}",
        cmd("vault.test.toggle", serde_json::json!({"key": "p:catalogs/catalog"})),
        dump(&e, "e.json"),
        dump(&e, "p.json"),
        dump(&e, "t.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let menu = |n: &str| state(&e, n)["contextMenu"].clone();
    assert_eq!(tree(&e, "e.json")["selected"], "i:catalogs/catalog/stage");
    assert_eq!(menu("e.json"), serde_json::json!(["Edit...", "Replace Keys...", "Remove Keys", "Delete", "Copy Reference", "Show Log", "Clear Log", "Test"]));
    assert_eq!(tree(&e, "p.json")["selected"], "p:catalogs/catalog");
    assert_eq!(menu("p.json"), serde_json::json!(["Edit...", "Rename...", "Replace Keys...", "Remove Keys", "Delete", "Test"]));
    assert_eq!(tree(&e, "t.json")["selected"], "t:catalogs");
    assert_eq!(
        menu("t.json"),
        serde_json::json!([
            "Add Instance...",
            "Import Keys...",
            "Edit...",
            "Rename...",
            "Duplicate Template...",
            "Turn On for This Folder...",
            "Replace Keys...",
            "Remove Keys",
            "Delete",
            "Show Log",
            "Clear Log",
            "Open API Notes",
            "Test"
        ])
    );
}

#[test]
fn rename_waits_for_the_vault_and_moves_the_template() {
    let e = env();
    seed_one_project(&e);
    // The template row's index
    let r = status_rows();
    let s = format!(
        "{SHOWN}{}wait-for 5000 /quickInput/mode == \"prompt\"\ntext towns\nkey enter\n{}wait-for 15000 /vault/tree/list/{r}/key == \"t:towns\"\n{}wait-for 5000 /quickInput/mode == \"prompt\"\nkey enter\nwait-for 15000 /vault/counts/templates == 2\n{}",
        cmd("vault.rename", serde_json::json!({"key": "t:catalogs"})),
        answer_unlock(),
        cmd("vault.duplicateTemplate", serde_json::json!({"key": "t:towns"})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let names: Vec<String> = connections_json(&e)["templates"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names, ["towns", "towns-copy"]);
    let mut ids = vault_ids(&e);
    ids.sort();
    assert!(ids.len() == 5 && ids.iter().all(|i| i.starts_with("conn:towns/catalog/")), "the keys moved with it: {ids:?}");
}

#[test]
fn remove_keys_of_a_template_is_one_service_command() {
    let e = env();
    let unlocked = unlock();
    seed_catalogs(&e, "http://127.0.0.1:9");
    let s = format!(
        "{REFRESH}{unlocked}cmd notifications.clearAll\nsettle\n{}{}wait-for 30000 /vault/counts/noKeys == 150\nsettle\n{}",
        dump(&e, "a.json"),
        // Only the test-only wrapper lets the arguments answer the question
        cmd("vault.test.confirmed", serde_json::json!({"command": "vault.removeKeys", "args": {"key": "t:catalogs", "confirmed": true}})),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    let events = b["vault"]["events"].as_u64().unwrap() - a["vault"]["events"].as_u64().unwrap();
    assert!(events <= 2, "one snapshot and one Finished, not one per instance: {events} events");
    assert!(b["notifications"].as_array().unwrap().len() <= 1, "{}", b["notifications"]);
    assert_eq!(b["vault"]["counts"]["instances"], 150, "the instances stay");
    assert_eq!(vault_ids(&e), Vec::<String>::new(), "the keys left the vault");
}

#[test]
fn delete_names_keys_only_when_there_are_some() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[]), ("catalogs/catalog/tst", &[])]);
    let (code, out) = run(&e, &format!("{REFRESH}{}{}", cmd("vault.delete", serde_json::json!({"key": "t:catalogs"})), dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["modal"]["detail"], "The template, its 2 instances are deleted. This cannot be undone.");
}

/// `/vault/folder` of the dump file `name`.
fn folder(e: &Env, name: &str) -> serde_json::Value {
    state(e, name)["vault"]["folder"].clone()
}

/// The script lines that answer the first-turn-on dialog with "Turn On".
const TURN_ON: &str = "wait-for 5000 /modal != null\nadvance 500\nkey tab\nkey enter\n";

fn folders_json(e: &Env) -> serde_json::Value {
    let t = std::fs::read_to_string(vault_dir(e).join("folders.json")).expect("folders.json");
    serde_json::from_str(&t).expect("folders.json is JSON")
}

fn seed_three(e: &Env) {
    let keys: Vec<(String, [(&str, &str); 2])> =
        ["a", "b", "c"].iter().map(|p| (format!("catalogs/{p}/stage"), [("public_key", "pk-0123456789"), ("secret_key", "sk-zq7canary-0123456789")])).collect();
    let entries: Vec<(&str, &[(&str, &str)])> = keys.iter().map(|(r, f)| (r.as_str(), &f[..])).collect();
    seed(e, &[catalogs_template("http://127.0.0.1:9")], &entries);
}

#[test]
fn the_first_turn_on_asks_with_the_folders_name_and_the_instance_count() {
    let e = env();
    seed_three(&e);
    // the switch now unlocks a locked vault first: unlocked before, the dialog is as it was
    let s = format!("{REFRESH}{}{}{}", unlock(), cmd("vault.turnOnForFolder", serde_json::json!({"template": "catalogs"})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "a.json");
    let m = &st["modal"];
    assert_eq!(m["message"], "Let agents in 'ws' use catalogs?");
    let d = m["detail"].as_str().unwrap();
    assert!(d.contains("(3 instances)"), "{d}");
    assert!(d.contains("It never gets the keys."), "{d}");
    assert_eq!(d, "An agent you run in this folder can then read from this service (3 instances) through Ferrum and ask you to approve changes. It never gets the keys. Turn this on only in folders you trust.");
    assert_eq!(m["buttons"], serde_json::json!(["Turn On", "Cancel"]));
    assert_eq!(m["default"], "Cancel");
    assert!(!std::fs::read_to_string(e.root.join("a.json")).unwrap().contains("zq7canary"));
}

#[test]
fn cancel_writes_nothing() {
    let e = env();
    seed_three(&e);
    // the switch now unlocks a locked vault first: unlocked before, Cancel is as it was
    let s = format!(
        "{REFRESH}{}{}wait-for 5000 /modal != null\nadvance 500\nkey enter\nwait 300\n{}",
        unlock(),
        cmd("vault.turnOnForFolder", serde_json::json!({"template": "catalogs"})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["modal"], serde_json::Value::Null);
    assert!(!vault_dir(&e).join("folders.json").exists(), "Cancel writes nothing");
    assert_eq!(folder(&e, "a.json")["on"], serde_json::json!([]));
}

#[test]
fn turn_on_is_stored_per_folder_and_the_row_says_so() {
    let e = env();
    seed_three(&e);
    let s = format!(
        "{SHOWN}{}{}{TURN_ON}wait-for 15000 /vault/folder/on == [\"catalogs\"]\n{PAINTED}wait 300\n{}",
        unlock(),
        cmd("vault.turnOnForFolder", serde_json::json!({"key": "t:catalogs"})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(folder(&e, "a.json")["on"], serde_json::json!(["catalogs"]));
    let list = tree(&e, "a.json")["list"].clone();
    let row = list.as_array().unwrap().iter().find(|r| r["key"] == "t:catalogs").expect("the template row");
    assert!(row["text"].as_str().unwrap().ends_with("on for this folder"), "{row}");
    assert_eq!(row["on"], true);
    let j = folders_json(&e).to_string();
    assert!(j.contains(e.ws.to_string_lossy().as_ref()) && j.contains("catalogs"), "{j}");
}

#[test]
fn a_second_template_in_the_same_folder_does_not_ask() {
    let e = env();
    let mut other = catalogs_template("http://127.0.0.1:9");
    other.name = "second".into();
    seed(&e, &[catalogs_template("http://127.0.0.1:9"), other], &[("catalogs/a/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-zq7canary-0123456789")])]);
    // A command's turn-on always asks; the second one is the user's Space on the
    // view's own switch, which is the path that asks nothing
    let s = format!(
        "{SHOWN}{}{}{TURN_ON}wait-for 15000 /vault/folder/on == [\"catalogs\"]\n{PAINTED}cmd workbench.action.focusSideBar\n{}wait 100\nkey space\nwait-for 15000 /vault/folder/on == [\"catalogs\",\"second\"]\n{}",
        unlock(),
        cmd("vault.turnOnForFolder", serde_json::json!({"template": "catalogs"})),
        cmd("vault.test.select", serde_json::json!({"key": "t:second"})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["modal"], serde_json::Value::Null, "the second turn-on asks nothing");
    // and a turn-off never asks
    let s = format!(
        "{REFRESH}{}wait-for 15000 /vault/folder/on == [\"second\"]\n{}",
        cmd("vault.turnOnForFolder", serde_json::json!({"template": "catalogs", "on": false})),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "b.json")["modal"], serde_json::Value::Null);
}

#[test]
fn without_a_folder_the_switch_is_off_with_the_reason_and_the_rest_works() {
    let e = env();
    let unlocked = unlock();
    seed_one_project(&e);
    let s = format!(
        "{REFRESH}{}{}wait 300\n{unlocked}cmd vault.rename {{\"key\":\"t:catalogs\"}}\nwait-for 5000 /quickInput/mode == \"prompt\"\n",
        cmd("vault.turnOnForFolder", serde_json::json!({"template": "catalogs"})),
        dump(&e, "a.json"),
    );
    let (code, out) = run_no_folder(&e, &s);
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "a.json");
    assert_eq!(st["vault"]["folder"]["switch"], "noFolder");
    assert!(st["notifications"].as_array().unwrap().iter().any(|n| n == "Open a folder to turn connections on for it."), "{}", st["notifications"]);
    assert_eq!(st["modal"], serde_json::Value::Null);
    assert!(!vault_dir(&e).join("folders.json").exists());
}

#[test]
fn restricted_mode_disables_only_the_switch() {
    let e = env_untrusted();
    let unlocked = unlock();
    seed_one_project(&e);
    let s = format!(
        "{SHOWN}{unlocked}{PAINTED}{}wait 300\n{}{}wait 300\n{}{}wait-for 15000 /vault/counts/templates == 0\n{}",
        cmd("vault.turnOnForFolder", serde_json::json!({"template": "catalogs"})),
        dump(&e, "a.json"),
        cmd("vault.test.select", serde_json::json!({"key": "t:catalogs"})),
        dump(&e, "c.json"),
        // Only the test-only wrapper lets the arguments answer the question
        cmd("vault.test.confirmed", serde_json::json!({"command": "vault.delete", "args": {"key": "t:catalogs", "confirmed": true}})),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["folder"]["switch"], "restricted");
    assert!(a["notifications"].as_array().unwrap().iter().any(|n| n == "This folder is in Restricted Mode."), "{}", a["notifications"]);
    assert_eq!(a["modal"], serde_json::Value::Null);
    assert!(!vault_dir(&e).join("folders.json").exists());
    assert!(details(&e, "c.json").iter().any(|d| d == "This folder is in Restricted Mode."), "{:?}", details(&e, "c.json"));
    assert_eq!(state(&e, "b.json")["vault"]["counts"]["templates"], 0, "delete still works");
}

// ---- the Forge audit: the rules for the accent colour and the sizes, the state colours ----

/// A colour of the Ferrum Forge theme file, as `#RRGGBBFF` (what `dump-painted` writes).
fn forge(key: &str) -> String {
    let t: serde_json::Value = serde_json::from_str(include_str!("../../../ferrum-syntax/src/themes/ferrum-forge.json")).expect("the theme file");
    format!("{}FF", t["colors"][key].as_str().unwrap_or_else(|| panic!("{key} in the theme")).to_uppercase())
}

fn rect_of(v: &serde_json::Value) -> [f64; 4] {
    let a = v.as_array().unwrap_or_else(|| panic!("not a rect: {v}"));
    [a[0].as_f64().unwrap(), a[1].as_f64().unwrap(), a[2].as_f64().unwrap(), a[3].as_f64().unwrap()]
}

fn inside(r: &[f64; 4], x: f64, y: f64) -> bool {
    x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3]
}

/// A word of 4 letters or more written in capitals only. The HTTP methods and the
/// protocol's name are tokens, not a heading's case: "Methods: GET, HEAD, ..." and "Allow plain HTTP".
fn shouts(text: &str) -> Option<&str> {
    const METHODS: [&str; 5] = ["HEAD", "POST", "PATCH", "HTTP", "HTTPS"];
    text.split(|c: char| !c.is_alphabetic()).find(|w| w.chars().count() >= 4 && w.chars().all(|c| c.is_uppercase()) && !METHODS.contains(w) && *w != "DELETE")
}

/// What a run painted inside the side bar: the items of `dump-painted` whose box starts there
/// (a line by its first point), and the run's dump.
fn painted_in_sidebar(e: &Env, name: &str) -> (serde_json::Value, Vec<serde_json::Value>) {
    let st = state(e, name);
    let side = rect_of(&st["rects"]["sidebar"]);
    let all: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(e.root.join(format!("p-{name}"))).unwrap()).unwrap();
    // the Vault part: from the section header's row (or the form's first row) down
    let rects: Vec<[f64; 4]> = st["vault"]["tree"]["list"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(st["vault"]["form"]["rows"].as_array().into_iter().flatten())
        .filter(|r| r["rect"].is_array())
        .map(|r| rect_of(&r["rect"]))
        .chain(["save", "cancel"].iter().filter(|k| st["vault"]["form"][**k].is_array()).map(|k| rect_of(&st["vault"]["form"][*k])))
        .collect();
    assert!(!rects.is_empty(), "a painted row in {name}");
    let top = rects.iter().map(|r| r[1]).fold(f64::MAX, f64::min);
    // the form ends at its Save and Cancel buttons (its last rows scroll under them)
    let bottom = match st["vault"]["form"]["save"].as_array() {
        Some(_) => rect_of(&st["vault"]["form"]["save"])[1] + rect_of(&st["vault"]["form"]["save"])[3],
        None => rects.iter().map(|r| r[1] + r[3]).fold(0.0, f64::max),
    };
    let mine: Vec<serde_json::Value> = all
        .into_iter()
        .filter(|i| match i["kind"].as_str().unwrap() {
            "text" => inside(&side, i["x"].as_f64().unwrap(), i["y"].as_f64().unwrap()),
            "line" => inside(&side, i["from"][0].as_f64().unwrap(), i["from"][1].as_f64().unwrap()),
            _ => {
                let r = rect_of(&i["rect"]);
                inside(&side, r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
            }
        })
        .collect();
    let mine = mine.into_iter().filter(|i| {
        let y = i["y"].as_f64().or_else(|| i["from"][1].as_f64()).or_else(|| i["rect"][1].as_f64()).unwrap();
        (top..bottom).contains(&y)
    }).collect();
    (st, mine)
}

fn paint_line(e: &Env, name: &str) -> String {
    format!("settle\ndump-painted {}\n{}", e.root.join(format!("p-{name}")).display(), dump(e, name))
}

#[test]
fn the_section_follows_forge() {
    use ferrum_vault::fake_http::{FakeServer, Script};
    use serde_json::json;
    let (script, keys) = Script::catalogs(include_str!("../../../ferrum-vault/tests/fixtures/catalogs-keys.csv"));
    let server = FakeServer::start(script).expect("the fake server");
    let e = env();
    settings(&e, json!({"workbench.colorTheme": "Ferrum Forge"}));
    let other = seed_states(&e, &keys, &server.origin());
    let stage = keys.iter().find(|k| k.project == "catalog" && k.env == "stage").unwrap().clone();
    let (code, out) = run_isolated(&e, &format!("{}{}", show_states(&other), paint_line(&e, "tree.json")));
    assert_eq!(code, 0, "{out}");
    // the form, in a second run
    let e2 = env();
    settings(&e2, json!({"workbench.colorTheme": "Ferrum Forge"}));
    let s2 = format!(
        "{REFRESH}{SHOWN}{}{}{}{}{}wait 300\n{}",
        cmd("vault.addTemplate", serde_json::Value::Null),
        cmd("vault.form.set", json!({"field": "name", "value": "orders"})),
        cmd("vault.form.set", json!({"field": "base_url", "value": "http://example.com"})),
        cmd("vault.form.set", json!({"field": "env.add", "value": "stage"})),
        cmd("vault.form.save", serde_json::Value::Null),
        paint_line(&e2, "form.json"),
    );
    let (code, out) = run_isolated(&e2, &s2);
    assert_eq!(code, 0, "{out}");

    let accents = ["#C8551FFF", "#B7410EFF", "#A3380BFF"];
    let (success, danger, warning) = (forge("ferrum.state.success"), forge("errorForeground"), forge("ferrum.state.warning"));
    for (env_, name) in [(&e, "tree.json"), (&e2, "form.json")] {
        let (st, items) = painted_in_sidebar(env_, name);
        assert_eq!(st["theme"], "Ferrum Forge");
        assert!(items.iter().any(|i| i["kind"] == "text"), "{name}: the side bar painted text");
        // the host view (agent/customize/view.rs:602) sets every row to m.px(22.0) whatever the
        // density; the audit pins that (the density's own rowH, 26 in comfortable, is not used there)
        let row_h = 22.0;
        let zoom_one = (13.0, 11.0);
        for i in &items {
            match i["kind"].as_str().unwrap() {
                "rect" => assert!(!accents.contains(&i["fill"].as_str().unwrap()), "{name}: R1, an Ember or Rust fill in the side bar: {i}"),
                "text" => {
                    let size = i["size"].as_f64().unwrap();
                    assert!(size == zoom_one.0 || size == zoom_one.1, "{name}: a text size other than m.ui and m.ui_small: {i}");
                    let text = i["text"].as_str().unwrap();
                    assert!(shouts(text).is_none(), "{name}: R3, sentence case: {text:?} {i}");
                }
                _ => {}
            }
        }
        if name == "tree.json" {
            // the state marks, each on its own row and in the theme's colour. The ! is text: the
            // painted dump reports every text as white (the colour is a span style it does not
            // read), so only its row is checked.
            let list = st["vault"]["tree"]["list"].as_array().unwrap();
            let in_row = |rr: &[f64; 4], y: f64| y >= rr[1] && y < rr[1] + rr[3];
            let (mut marked, mut label_x) = (std::collections::BTreeMap::new(), std::collections::BTreeMap::new());
            let painted: Vec<&serde_json::Value> = list.iter().filter(|r| r["rect"].is_array()).collect();
            for r in &painted {
                let rr = rect_of(&r["rect"]);
                assert_eq!(rr[3], row_h, "a row of the view's row height: {r}");
                let strokes = |colour: &str| items.iter().filter(|i| i["kind"] == "line" && i["color"] == colour && in_row(&rr, i["from"][1].as_f64().unwrap())).count();
                let dots = items.iter().filter(|i| i["kind"] == "rect" && i["fill"] == warning.as_str() && i["radius"].as_f64().unwrap() > 0.0 && in_row(&rr, i["rect"][1].as_f64().unwrap() + 1.0)).count();
                let bangs = items.iter().filter(|i| i["kind"] == "text" && i["text"] == "!" && in_row(&rr, i["y"].as_f64().unwrap())).count();
                let want = match r["state"].as_str().unwrap() {
                    "ok" => (2, 0, 0, 0),
                    "failed" => (0, 2, 0, 0),
                    "protected" => (0, 0, 1, 0),
                    "nokeys" => (0, 0, 0, 1),
                    _ => (0, 0, 0, 0),
                };
                assert_eq!((strokes(&success), strokes(&danger), dots, bangs), want, "the mark of {r} in its own row, in the theme's colour ({success} ✓, {danger} ✕, {warning} ●)");
                marked.insert(r["state"].as_str().unwrap().to_string(), r["key"].clone());
                // the label's painted x: the base plus 16 px for each level of indent
                let label = r["label"].as_str().unwrap();
                if matches!(r["kind"].as_str().unwrap(), "Template" | "Project" | "Environment")
                    && let Some(t) = items.iter().find(|i| i["kind"] == "text" && i["text"] == label && in_row(&rr, i["y"].as_f64().unwrap()))
                {
                    label_x.insert(r["key"].as_str().unwrap().to_string(), (r["indent"].as_u64().unwrap() as f64, t["x"].as_f64().unwrap() - rr[0]));
                }
            }
            for state in ["ok", "failed", "protected", "nokeys"] {
                assert!(marked.contains_key(state), "a painted {state} row: {marked:?}");
            }
            let base = label_x.values().find(|(i, _)| *i == 0.0).expect("a painted template row").1;
            for (key, (indent, x)) in &label_x {
                assert_eq!(*x, base + indent * 16.0, "{key}: the label sits {indent} levels of 16 px in: {label_x:?}");
            }
            assert!(label_x.values().any(|(i, _)| *i == 1.0) && label_x.values().any(|(i, _)| *i == 2.0), "{label_x:?}");
        }
    }
    let text = std::fs::read_to_string(e.root.join("p-tree.json")).unwrap();
    assert!(!text.contains(&stage.secret_key) && !text.contains(&stage.public_key), "no value painted");
}

#[test]
fn the_palette_has_exactly_the_vault_commands() {
    let e = env();
    let s = format!("{REFRESH}key ctrl+shift+p\ntype Vault: \nsettle\n{}", dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "a.json");
    let items = st["quickInput"]["items"].as_array().unwrap_or_else(|| panic!("palette items: {}", st["quickInput"]));
    let mut got: Vec<String> = items.iter().filter_map(|i| i.as_str().or_else(|| i["label"].as_str())).filter(|t| t.starts_with("Vault: ")).map(str::to_string).collect();
    got.sort();
    // Eleven commands, plus the vault's (Unlock, Set Passphrase, Start
    // Over, Open Folder), Refresh, Cancel Connection Tests and Clear Log,
    // and titled two in full ("Add Connection Instance...", "Import Connection Keys..."). Replace
    // Keys has no palette title: it needs a row to say whose keys (a row menu entry).
    let mut want: Vec<String> = [
        "Add Connection Template...",
        "Add Key", // changed (Vault: Add Key)
        "Add Connection Instance...",
        "Import Connection Keys...",
        "Test Connections",
        "Cancel Connection Tests",
        "Refresh",
        "Show Log",
        "Clear Log",
        "Turn On for This Folder...",
        "Unlock...",
        "Lock",
        "Set Passphrase...",
        "Change Passphrase...",
        "Start Over...",
        "Open Folder",
        "Open Vault",
        "Focus Filter",
        "Export Templates (No Keys)...",
        "Forget All Keys...",
    ]
    .iter()
    .map(|t| format!("Vault: {t}"))
    .collect();
    // Require a Passphrase... only where the switch is
    // offered (Windows' test store); Remove Old Key from Keyring only while an old key is left,
    // never here (no vault, no old key)
    if store_offered_by_default() {
        want.push("Vault: Require a Passphrase...".to_string());
    }
    want.sort();
    assert_eq!(got, want, "{items:?}");

    // Nothing is left under the old category: the palette filtered by the old name itself.
    let s = format!("{REFRESH}key ctrl+shift+p\ntype Connections: \nsettle\n{}", dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "b.json");
    let items = st["quickInput"]["items"].as_array().unwrap_or_else(|| panic!("palette items: {}", st["quickInput"]));
    let labels: Vec<&str> = items.iter().filter_map(|i| i.as_str().or_else(|| i["label"].as_str())).collect();
    assert!(!labels.iter().any(|t| t.starts_with("Connections: ")), "nothing is left under the old category: {labels:?}");
}

/// The painted text items whose origin lies in the row `key` of the dump `st`.
fn row_texts(st: &serde_json::Value, items: &[serde_json::Value], key: &str) -> Vec<String> {
    let r = st["vault"]["tree"]["list"].as_array().unwrap().iter().find(|r| r["key"] == key).unwrap_or_else(|| panic!("row {key}"));
    let rr = rect_of(&r["rect"]);
    items.iter().filter(|i| i["kind"] == "text" && i["x"].as_f64().unwrap() < rr[0] + rr[2] && i["y"].as_f64().unwrap() >= rr[1] && i["y"].as_f64().unwrap() < rr[1] + rr[3]).map(|i| i["text"].as_str().unwrap().to_string()).collect()
}

#[test]
fn a_hint_that_does_not_fit_beside_the_action_buttons_is_not_drawn_cut() {
    let e = env();
    seed_one_project(&e);
    let s = format!(
        "{SHOWN}{}{PAINTED}{}{}wait-for 5000 /vault/tree/selected == \"i:catalogs/catalog/stage\"\nsettle\ndump-painted {}\n{}",
        unlock(),
        cmd("vault.test.toggle", serde_json::json!({"key": "p:catalogs/catalog"})),
        cmd("vault.test.select", serde_json::json!({"key": "i:catalogs/catalog/stage"})),
        e.root.join("p.json").display(),
        dump(&e, "a.json")
    );
    let (code, out) = run_isolated(&e, &s);
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "a.json");
    let items: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(e.root.join("p.json")).unwrap()).unwrap();
    let selected = row_texts(&st, &items, "i:catalogs/catalog/stage");
    assert_eq!(selected, ["stage"], "the selected row: its label, and no hint cut to a stub");
    let other = row_texts(&st, &items, "i:catalogs/catalog/tst");
    assert_eq!(other, ["tst", "not tested"], "an unselected row keeps its hint");
}

#[test]
fn the_no_keyring_banner_wraps_instead_of_being_cut() {
    let e = env();
    seed_many(&e, 1, 2);
    let s = format!("{SHOWN}{PAINTED}settle\ndump-painted {}\n{}", e.root.join("p.json").display(), dump(&e, "a.json"));
    let (code, out) = run_isolated(&e, &s);
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "a.json");
    if cfg!(windows) {
        return; // the OS key store: no banner
    }
    let banner = st["vault"]["unlock"]["banner"].as_array().unwrap();
    assert_eq!(banner[0], "No system keyring was found. Protect the vault with a passphrase", "the dump keeps the sentence whole");
    let items: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(e.root.join("p.json")).unwrap()).unwrap();
    let list = st["vault"]["tree"]["list"].as_array().unwrap();
    let rows: Vec<&serde_json::Value> = list.iter().filter(|r| r["kind"] == "Banner").collect();
    assert!(rows.len() >= 2, "the sentence takes more than one row: {rows:?}");
    let joined: Vec<String> = rows.iter().map(|r| r["label"].as_str().unwrap().to_string()).collect();
    assert_eq!(joined.join(" "), banner[0].as_str().unwrap());
    for r in &rows {
        let t = row_texts(&st, &items, r["key"].as_str().unwrap());
        assert_eq!(t, [r["label"].as_str().unwrap()], "each line is painted whole: {r}");
    }
}

/// The selected connection's details say how agents reach
/// it, in words true for the window: both doors, only the local address, only Claude Code's
/// tools (a remote window before the relay), or neither. The view of a local, trusted window in
/// a debug build has both; no line says the build cannot use connections.
#[test]
fn the_view_says_how_agents_reach_a_key() {
    use ferrum::vault::view::{BOTH_DOORS, CODEX_LOCAL, HUB_ONLY_OLD_SERVER, LOCAL_ONLY, NO_DOOR, agents_reach}; // (Codex's sentence)
    assert_eq!(agents_reach(true, true, false, true, false), vec![BOTH_DOORS]); // (one sentence per agent with the door; Claude Code alone here)
    assert_eq!(BOTH_DOORS, "Claude Code uses this through Ferrum's tools. Its commands can use it through the local address (FERRUM_VAULT_URL) when the connection has one environment.");
    assert_eq!(agents_reach(false, true, false, true, false), vec![LOCAL_ONLY]); // (as above)
    assert_eq!(LOCAL_ONLY, "Claude Code's commands use this through the local address (FERRUM_VAULT_URL) when the connection has one environment."); // (as above)
    assert_eq!(agents_reach(true, false, true, true, false), vec![HUB_ONLY_OLD_SERVER]); // (a remote window lacks the address only behind an older server) (the new arguments)
    assert_eq!(HUB_ONLY_OLD_SERVER, "Claude Code uses this through Ferrum's tools. Agents' commands in this remote window cannot use the local address: reconnect to update the server."); // (the relay's sentence)
    assert_eq!(agents_reach(false, false, false, true, true), vec![NO_DOOR]); // (the new arguments)
    assert_eq!(agents_reach(false, false, true, true, false), vec![ferrum::vault::view::OLD_SERVER]); // (REMOTE_NO_DOOR became the older server's sentence) (the new arguments)
    // Codex has its own sentence; both agents: one sentence each
    assert_eq!(CODEX_LOCAL, "Codex's commands use this through the local address (FERRUM_VAULT_URL) when the connection has one environment.");
    assert_eq!(agents_reach(false, true, false, false, true), vec![CODEX_LOCAL]);
    assert_eq!(agents_reach(true, true, false, true, true), vec![BOTH_DOORS, CODEX_LOCAL]);
    assert_eq!(agents_reach(false, true, false, true, true), vec![LOCAL_ONLY, CODEX_LOCAL]);
    // end to end: a local trusted window shows the sentence of both doors
    let e = env();
    seed_one_project(&e);
    let select = "cmd workbench.view.vault\nwait-for 15000 /vault/tree/painted > 0\ncmd vault.test.select {\"key\": \"t:catalogs\"}\nwait-for 5000 /vault/tree/selected == \"t:catalogs\"\nsettle\n";
    let s = format!("{REFRESH}{select}{}", dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let details: Vec<String> = a["vault"]["tree"]["list"].as_array().into_iter().flatten().filter(|r| r["kind"] == "Detail").filter_map(|r| r["text"].as_str().map(str::to_string)).collect();
    assert!(details.iter().any(|d| d == BOTH_DOORS), "{details:?}");
    assert!(!details.iter().any(|d| d == CODEX_LOCAL), "no Codex connection was started in this window: {details:?}"); // (Codex is named only once a Codex connection of the window exists; none was started here)
    assert!(!details.iter().any(|d| d.contains("cannot use connections in this build")), "{details:?}");
}

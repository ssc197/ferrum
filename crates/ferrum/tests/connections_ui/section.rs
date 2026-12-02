use crate::connections_env::*;

#[test]
fn dump_state_has_connections_and_nothing_starts_at_startup() {
    let e = env();
    let (code, out) = run(&e, &format!("wait 300\n{}", dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "a.json");
    assert_eq!(st["connections"]["started"], false);
    assert!(!conn_dir(&e).exists(), "nothing is created before first use");
}

#[test]
fn refresh_loads_a_snapshot_without_opening_the_vault() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-canary-0123456789")])]);
    let (code, out) = run(&e, &format!("{REFRESH}{}", dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let text = std::fs::read_to_string(e.root.join("a.json")).unwrap();
    assert!(!text.contains("canary"));
    let c = &state(&e, "a.json")["connections"];
    assert_eq!(c["started"], true);
    assert_eq!(c["loaded"], true);
    assert_eq!(c["counts"]["templates"], 1);
    assert_eq!(c["counts"]["instances"], 1);
    assert_eq!(c["counts"]["noKeys"], 0);
    assert_eq!(c["counts"]["failed"], 0);
    assert_eq!(c["vault"]["state"], "locked", "Load never opens the vault");
    assert_eq!(c["vault"]["kind"], if cfg!(windows) { "keystore" } else { "passphrase" });
    assert_eq!(c["folder"]["switch"], "enabled");
    assert_eq!(c["folder"]["key"], e.ws.to_string_lossy().as_ref());
    assert_eq!(c["folder"]["on"], serde_json::json!([]));
    assert_eq!(c["error"], serde_json::Value::Null);
    for k in ["rev", "events", "tree", "form", "tests", "import", "log", "unlock", "testSecretLen"] {
        assert!(c.get(k).is_some(), "/connections/{k} is present: {c}");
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
    assert_eq!(a["connections"]["started"], true);
    assert_eq!(a["wakes"], b["wakes"], "the idle service woke the UI");
    assert_eq!(a["redraws"], b["redraws"]);
    assert_eq!(a["timers"], b["timers"], "no timer armed while idle: {}", b["timers"]);
    assert_eq!(a["connections"]["events"], b["connections"]["events"]);
}

/// The section's dump (`/connections/tree`) of the dump file `name`.
fn tree(e: &Env, name: &str) -> serde_json::Value {
    state(e, name)["connections"]["tree"].clone()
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
const PAINTED: &str = "wait-for 15000 /connections/tree/painted > 0\n";

#[test]
fn the_section_lists_templates_projects_and_environments() {
    let e = env();
    // an open vault: no banner rows above the tree (the vault tests cover those)
    let unlocked = unlock();
    seed_one_project(&e);
    let s = format!("{SHOWN}{unlocked}{PAINTED}{}{}", cmd("connections.test.toggle", serde_json::json!({"key": "p:catalogs/catalog"})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let t = tree(&e, "a.json");
    let list = t["list"].as_array().expect("list");
    let got: Vec<(String, String, serde_json::Value, String, String)> = list
        .iter()
        .map(|r| (r["kind"].as_str().unwrap().to_string(), r["label"].as_str().unwrap().to_string(), r["count"].clone(), r["text"].as_str().unwrap().to_string(), r["state"].as_str().unwrap().to_string()))
        .collect();
    use serde_json::json;
    let row = |k: &str, l: &str, c: serde_json::Value, t: &str, s: &str| (k.to_string(), l.to_string(), c, t.to_string(), s.to_string());
    assert_eq!(
        got,
        vec![
            row("Header", "Connections", json!([3, 3]), "", "none"),
            row("Template", "catalogs", json!(null), "Catalog services · 1 project · off for this folder", "none"),
            row("Project", "catalog", json!([2, 3]), "! 1 without keys", "none"),
            row("Environment", "stage", json!(null), "not tested", "none"),
            row("Environment", "tst", json!(null), "not tested", "none"),
            row("Environment", "prod", json!(null), "no keys", "nokeys"),
        ]
    );
    assert_eq!(list[1]["on"], false);
    assert_eq!(list[1]["key"], "t:catalogs");
    assert_eq!(list[3]["key"], "i:catalogs/catalog/stage");
    assert_eq!((list[0]["indent"].as_u64(), list[1]["indent"].as_u64(), list[2]["indent"].as_u64(), list[3]["indent"].as_u64()), (Some(0), Some(0), Some(1), Some(2)));
    assert_eq!(t["rows"], 6);
    assert_eq!((t["shown"].as_u64(), t["total"].as_u64()), (Some(3), Some(3)));
    assert_eq!(t["sectionCollapsed"], false);
    assert!(list[1]["rect"].is_array() && list[1]["twistie"].is_array(), "painted rows carry their rects: {}", list[1]);
    assert!(list[3]["twistie"].is_null(), "an environment has no twistie");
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
    assert_eq!(st["connections"]["started"], true);
    assert!(st["connections"]["tree"]["rows"].as_u64().unwrap() >= 2, "{}", st["connections"]["tree"]);
}

#[test]
fn a_click_on_the_twistie_collapses_and_expands() {
    let e = env();
    // an open vault: no banner rows above the tree (the vault tests cover those)
    let unlocked = unlock();
    seed_one_project(&e);
    let s = format!(
        "{SHOWN}{unlocked}{PAINTED}{}click-at /connections/tree/list/1/twistie\n{}click-at /connections/tree/list/1/twistie\n{}",
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        dump(&e, "c.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let rows = |n: &str| tree(&e, n)["rows"].as_u64().unwrap();
    assert_eq!(rows("a.json"), 3, "header, template, project (collapsed)");
    assert_eq!(rows("b.json"), 2, "the template collapsed");
    assert_eq!(rows("c.json"), 3, "and expanded again");
    assert_eq!(tree(&e, "b.json")["list"][1]["expanded"], false);
}

#[test]
fn a_click_selects_a_row() {
    let e = env();
    // an open vault: no banner rows above the tree (the vault tests cover those)
    let unlocked = unlock();
    seed_one_project(&e);
    let s = format!(
        "{SHOWN}{unlocked}{PAINTED}{}click-at /connections/tree/list/3/rect\n{}",
        cmd("connections.test.toggle", serde_json::json!({"key": "p:catalogs/catalog"})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(tree(&e, "a.json")["selected"], "i:catalogs/catalog/stage");
    let st = state(&e, "a.json");
    let view = st["sidebarViews"].as_array().unwrap().iter().find(|v| v["id"] == "workbench.view.agentCustomizations").expect("the view");
    assert_eq!(view["state"]["selected"], "i:catalogs/catalog/stage", "the view's selection is the same");
}

#[test]
fn a_test_select_survives_the_next_paint() {
    let e = env();
    seed_one_project(&e);
    let s = format!("{SHOWN}{PAINTED}{}wait 100\n{}", cmd("connections.test.select", serde_json::json!({"key": "t:catalogs"})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(tree(&e, "a.json")["selected"], "t:catalogs");
}

#[test]
fn a_click_on_the_header_collapses_the_section() {
    let e = env();
    seed_one_project(&e);
    let s = format!("{SHOWN}{PAINTED}click-at /connections/tree/list/0/rect\n{}", dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let t = tree(&e, "a.json");
    assert_eq!(t["sectionCollapsed"], true);
    assert_eq!(t["rows"], 1);
}

#[test]
fn the_views_filter_box_filters_the_section() {
    let e = env();
    seed_catalogs(&e, "http://127.0.0.1:9");
    let s = format!("{SHOWN}{}{}", cmd("agentCustomizations.filter", serde_json::json!({"text": "env:prod"})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let t = tree(&e, "a.json");
    assert_eq!((t["shown"].as_u64(), t["total"].as_u64()), (Some(50), Some(150)));
    let envs: Vec<&serde_json::Value> = t["list"].as_array().unwrap().iter().filter(|r| r["kind"] == "Environment").collect();
    assert_eq!(envs.len(), 50);
    assert!(envs.iter().all(|r| r["label"] == "prod"), "{envs:?}");
    assert_eq!(t["list"][0]["count"], serde_json::json!([50, 150]));
}

#[test]
fn only_the_visible_rows_are_painted() {
    let e = env();
    seed_catalogs(&e, "http://127.0.0.1:9");
    let s = format!("{SHOWN}{}{PAINTED}{}", cmd("agentCustomizations.filter", serde_json::json!({"text": "stage"})), dump(&e, "a.json"));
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
        cmd("agentCustomizations.filter", serde_json::json!({"text": "catalogs"})),
        e.root.join("p.json").display(),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let row = &tree(&e, "a.json")["list"][1];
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

#[test]
fn hovering_the_header_shows_its_actions_and_refresh_reloads() {
    let e = env();
    seed_one_project(&e);
    let s = format!(
        "{SHOWN}{PAINTED}settle\nmove-to /connections/tree/list/0/rect\n{}click-at /connections/tree/list/0/actions/1/rect\nsettle\n{}",
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let ids: Vec<&str> = a["connections"]["tree"]["list"][0]["actions"].as_array().expect("the header was painted").iter().map(|x| x["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["connections.addTemplate", "connections.refresh", "connections.sectionMenu"], "the hovered header shows Add, Refresh and More");
    let b = state(&e, "b.json");
    let (ea, eb) = (a["connections"]["events"].as_u64().unwrap(), b["connections"]["events"].as_u64().unwrap());
    assert!(eb >= ea + 2, "Refresh sent Load: a snapshot and its Finished ({ea} -> {eb})");
    assert_eq!(b["connections"]["loaded"], true);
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
    let s = format!(
        "{SHOWN}{unlocked}{PAINTED}cmd notifications.clearAll
{}click-at /connections/tree/list/3/rect
key enter
wait-for 60000 /connections/tests/running == false
settle
wait 100
{}{}wait-for 5000 /connections/tree/selected == \"t:catalogs\"
key enter
wait 100
{}",
        cmd("connections.test.toggle", serde_json::json!({"key": "p:catalogs/catalog"})),
        dump(&e, "a.json"),
        // the template row's middle holds its inline actions in this narrow side bar
        cmd("connections.test.select", serde_json::json!({"key": "t:catalogs"})),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(a["focus"], "sidebar");
    assert_eq!(a["connections"]["tree"]["selected"], "i:catalogs/catalog/stage");
    assert_eq!(a["connections"]["tests"]["total"], 1, "enter tested the environment: {}", a["connections"]["tests"]);
    assert_eq!(b["connections"]["tree"]["selected"], "t:catalogs");
    let t = b["connections"]["tree"]["list"].as_array().unwrap().iter().find(|r| r["key"] == "t:catalogs").cloned().expect("the template row");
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
        "{SHOWN}{unlocked}{PAINTED}{}{}wait-for 5000 /connections/tree/selected == \"i:catalogs/catalog/stage\"\nsettle\ndump-painted {}\n{}",
        cmd("connections.test.toggle", serde_json::json!({"key": "p:catalogs/catalog"})),
        cmd("connections.test.select", serde_json::json!({"key": "i:catalogs/catalog/stage"})),
        e.root.join("p.json").display(),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let today = ferrum_connections::today_utc();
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
    assert_eq!(ids, ["connections.test", "connections.replaceKeys", "connections.showLog", "more"]);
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
    let s = format!("{REFRESH}{}{}", cmd("connections.delete", serde_json::json!({"key": "t:catalogs"})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "a.json");
    let m = &st["modal"];
    assert_eq!(m["message"], "Delete catalogs?");
    assert_eq!(m["detail"], "The template, its 150 instances and their keys are deleted. This cannot be undone.");
    assert_eq!(m["buttons"], serde_json::json!(["Delete", "Cancel"]));
    assert_eq!(m["default"], "Cancel");
    assert_eq!(m["irreversible"], serde_json::json!(["Delete"]));
    assert_eq!(st["connections"]["counts"]["templates"], 1, "nothing is deleted before the answer");
}

#[test]
fn a_confirmed_delete_removes_the_template_and_its_keys() {
    let e = env();
    let unlocked = unlock();
    seed_one_project(&e);
    let s = format!(
        "{REFRESH}{unlocked}{}wait-for 15000 /connections/counts/templates == 0\n{}",
        cmd("connections.delete", serde_json::json!({"key": "t:catalogs", "confirmed": true})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let c = &state(&e, "a.json")["connections"];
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
    let (code, out) = run(&e, &format!("{REFRESH}{}{}", cmd("connections.removeKeys", serde_json::json!({"key": "i:catalogs/catalog/stage"})), dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    // confirmed, on a locked vault: the vault prompt comes, then the keys go
    let s = format!(
        "{SHOWN}{}{}wait-for 15000 /connections/counts/noKeys == 1\n{}{}",
        cmd("connections.removeKeys", serde_json::json!({"key": "i:catalogs/catalog/stage", "confirmed": true})),
        answer_unlock(),
        cmd("connections.test.toggle", serde_json::json!({"key": "p:catalogs/catalog"})),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["modal"]["message"], "Remove the keys of catalogs/catalog/stage?");
    assert_eq!(a["modal"]["default"], "Cancel");
    let b = state(&e, "b.json");
    assert_eq!(b["connections"]["counts"]["instances"], 1, "the instance stays");
    let list = b["connections"]["tree"]["list"].as_array().unwrap();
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
        cmd("connections.copyReference", serde_json::json!({"key": "i:catalogs/catalog/stage"})),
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
        cmd("connections.rename", serde_json::json!({"key": "t:catalogs"})),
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
    let s = format!(
        "{SHOWN}{unlocked}{PAINTED}{}settle\nrclick-at /connections/tree/list/3/rect\n{}key escape\nsettle\nrclick-at /connections/tree/list/2/rect\n{}key escape\nsettle\nrclick-at /connections/tree/list/1/rect\n{}",
        cmd("connections.test.toggle", serde_json::json!({"key": "p:catalogs/catalog"})),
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
    let s = format!(
        "{SHOWN}{}wait-for 5000 /quickInput/mode == \"prompt\"\ntext towns\nkey enter\n{}wait-for 15000 /connections/tree/list/1/key == \"t:towns\"\n{}wait-for 5000 /quickInput/mode == \"prompt\"\nkey enter\nwait-for 15000 /connections/counts/templates == 2\n{}",
        cmd("connections.rename", serde_json::json!({"key": "t:catalogs"})),
        answer_unlock(),
        cmd("connections.duplicateTemplate", serde_json::json!({"key": "t:towns"})),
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
        "{REFRESH}{unlocked}cmd notifications.clearAll\nsettle\n{}{}wait-for 30000 /connections/counts/noKeys == 150\nsettle\n{}",
        dump(&e, "a.json"),
        cmd("connections.removeKeys", serde_json::json!({"key": "t:catalogs", "confirmed": true})),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    let events = b["connections"]["events"].as_u64().unwrap() - a["connections"]["events"].as_u64().unwrap();
    assert!(events <= 2, "one snapshot and one Finished, not one per instance: {events} events");
    assert!(b["notifications"].as_array().unwrap().len() <= 1, "{}", b["notifications"]);
    assert_eq!(b["connections"]["counts"]["instances"], 150, "the instances stay");
    assert_eq!(vault_ids(&e), Vec::<String>::new(), "the keys left the vault");
}

#[test]
fn delete_names_keys_only_when_there_are_some() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[]), ("catalogs/catalog/tst", &[])]);
    let (code, out) = run(&e, &format!("{REFRESH}{}{}", cmd("connections.delete", serde_json::json!({"key": "t:catalogs"})), dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["modal"]["detail"], "The template, its 2 instances are deleted. This cannot be undone.");
}

/// `/connections/folder` of the dump file `name`.
fn folder(e: &Env, name: &str) -> serde_json::Value {
    state(e, name)["connections"]["folder"].clone()
}

/// The script lines that answer the first-turn-on dialog with "Turn On".
const TURN_ON: &str = "wait-for 5000 /modal != null\nadvance 500\nkey tab\nkey enter\n";

fn folders_json(e: &Env) -> serde_json::Value {
    let t = std::fs::read_to_string(conn_dir(e).join("folders.json")).expect("folders.json");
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
    let s = format!("{REFRESH}{}{}", cmd("connections.turnOnForFolder", serde_json::json!({"template": "catalogs"})), dump(&e, "a.json"));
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
    let s = format!(
        "{REFRESH}{}wait-for 5000 /modal != null\nadvance 500\nkey enter\nwait 300\n{}",
        cmd("connections.turnOnForFolder", serde_json::json!({"template": "catalogs"})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["modal"], serde_json::Value::Null);
    assert!(!conn_dir(&e).join("folders.json").exists(), "Cancel writes nothing");
    assert_eq!(folder(&e, "a.json")["on"], serde_json::json!([]));
}

#[test]
fn turn_on_is_stored_per_folder_and_the_row_says_so() {
    let e = env();
    seed_three(&e);
    let s = format!(
        "{SHOWN}{}{}{TURN_ON}wait-for 15000 /connections/folder/on == [\"catalogs\"]\n{PAINTED}wait 300\n{}",
        unlock(),
        cmd("connections.turnOnForFolder", serde_json::json!({"key": "t:catalogs"})),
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
    let s = format!(
        "{REFRESH}{}{TURN_ON}wait-for 15000 /connections/folder/on == [\"catalogs\"]\n{}wait-for 15000 /connections/folder/on == [\"catalogs\",\"second\"]\n{}",
        cmd("connections.turnOnForFolder", serde_json::json!({"template": "catalogs"})),
        cmd("connections.turnOnForFolder", serde_json::json!({"template": "second"})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["modal"], serde_json::Value::Null, "the second turn-on asks nothing");
    // and a turn-off never asks
    let s = format!(
        "{REFRESH}{}wait-for 15000 /connections/folder/on == [\"second\"]\n{}",
        cmd("connections.turnOnForFolder", serde_json::json!({"template": "catalogs", "on": false})),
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
        "{REFRESH}{}{}wait 300\n{unlocked}cmd connections.rename {{\"key\":\"t:catalogs\"}}\nwait-for 5000 /quickInput/mode == \"prompt\"\n",
        cmd("connections.turnOnForFolder", serde_json::json!({"template": "catalogs"})),
        dump(&e, "a.json"),
    );
    let (code, out) = run_no_folder(&e, &s);
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "a.json");
    assert_eq!(st["connections"]["folder"]["switch"], "noFolder");
    assert!(st["notifications"].as_array().unwrap().iter().any(|n| n == "Open a folder to turn connections on for it."), "{}", st["notifications"]);
    assert_eq!(st["modal"], serde_json::Value::Null);
    assert!(!conn_dir(&e).join("folders.json").exists());
}

#[test]
fn restricted_mode_disables_only_the_switch() {
    let e = env_untrusted();
    let unlocked = unlock();
    seed_one_project(&e);
    let s = format!(
        "{SHOWN}{unlocked}{PAINTED}{}wait 300\n{}{}wait 300\n{}{}wait-for 15000 /connections/counts/templates == 0\n{}",
        cmd("connections.turnOnForFolder", serde_json::json!({"template": "catalogs"})),
        dump(&e, "a.json"),
        cmd("connections.test.select", serde_json::json!({"key": "t:catalogs"})),
        dump(&e, "c.json"),
        cmd("connections.delete", serde_json::json!({"key": "t:catalogs", "confirmed": true})),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["connections"]["folder"]["switch"], "restricted");
    assert!(a["notifications"].as_array().unwrap().iter().any(|n| n == "This folder is in Restricted Mode."), "{}", a["notifications"]);
    assert_eq!(a["modal"], serde_json::Value::Null);
    assert!(!conn_dir(&e).join("folders.json").exists());
    assert!(details(&e, "c.json").iter().any(|d| d == "This folder is in Restricted Mode."), "{:?}", details(&e, "c.json"));
    assert_eq!(state(&e, "b.json")["connections"]["counts"]["templates"], 0, "delete still works");
}

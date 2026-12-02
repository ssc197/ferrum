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

/// A real Enter on a selected row. Today the keymap's `list.select` (listFocus) takes Enter
/// before the view's key handler, so this pins only "no warning, nothing changes"; the
/// routes the keys of the view.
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
wait 100
{}click-at /connections/tree/list/1/rect
key enter
wait 100
{}",
        cmd("connections.test.toggle", serde_json::json!({"key": "p:catalogs/catalog"})),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(a["focus"], "sidebar");
    assert_eq!(a["connections"]["tree"]["selected"], "i:catalogs/catalog/stage");
    assert_eq!(b["connections"]["tree"]["selected"], "t:catalogs");
    for st in [&a, &b] {
        assert_eq!(st["notifications"], serde_json::json!([]), "no warning: {}", st["notifications"]);
    }
}

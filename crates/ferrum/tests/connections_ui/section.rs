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

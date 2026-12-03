//! The ways into the Vault: `vault.open` (the palette's "Vault: Open Vault") and the status
//! bar's `status.vault` item. Both exist only with the
//! Vault feature (which needs Agents) and come and go with it.

use crate::vault_env::*;
use serde_json::{Value, json};

const CUSTOMIZE: &str = "workbench.view.agentCustomizations";

fn status(e: &Env, name: &str) -> (Value, Value) {
    let st = state(e, name);
    (st["statusById"]["status.vault"].clone(), st["statusTooltips"]["status.vault"].clone())
}

fn seed_one(e: &Env) {
    seed(e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
}

#[test]
fn vault_open_shows_the_customizations_view_at_the_vault_section_with_the_focus_on_its_tree() {
    let e = env();
    // enough templates that the Vault section is below the fold of the view
    seed_many(&e, 3, 40);
    let s = format!("settle\ncmd workbench.action.focusActiveEditorGroup\ncmd vault.open\nwait-for 15000 /vault/loaded == true\nwait-for 15000 /vault/tree/painted > 0\nsettle\n{}", dump(&e, "a.json"));
    let (code, out) = run_isolated(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["sidebarActive"], CUSTOMIZE);
    assert_eq!(a["sidebarVisible"], true);
    assert_eq!(a["focus"], "sidebar");
    let view = a["sidebarViews"].as_array().unwrap().iter().find(|v| v["id"] == CUSTOMIZE).unwrap();
    assert!(view["state"]["focus"].is_null(), "the list, not a text field, has the keys: {}", view["state"]);
    assert!(view["state"]["selected"].as_str().is_some_and(|k| k.starts_with("t:")), "a row of the tree is selected: {}", view["state"]);
    assert!(a["vault"]["tree"]["painted"].as_u64().unwrap() > 0, "the section is on screen: {}", a["vault"]["tree"]);
}

#[test]
fn the_status_item_follows_the_vault_state_and_a_click_opens_the_vault() {
    let e = env();
    seed_one(&e);
    let s = format!(
        "settle\n{}{REFRESH}settle\n{}{}settle\n{}cmd vault.lock\nsettle\n{}cmd workbench.action.focusActiveEditorGroup\nclick-status status.vault\nsettle\n{}",
        dump(&e, "start.json"),
        dump(&e, "locked.json"),
        unlock(),
        dump(&e, "open.json"),
        dump(&e, "relocked.json"),
        dump(&e, "clicked.json"),
    );
    let (code, out) = run_isolated(&e, &s);
    assert_eq!(code, 0, "{out}");
    // nothing has asked the vault yet: the item names the place and claims no state
    let (t, tip) = status(&e, "start.json");
    assert_eq!(t, "Vault");
    assert_eq!(tip, "Open the Vault.");
    let (t, tip) = status(&e, "locked.json");
    assert_eq!((t.as_str(), tip.as_str()), (Some("Vault locked"), Some("The vault is locked. Click to open the Vault.")));
    let (t, tip) = status(&e, "open.json");
    assert_eq!((t.as_str(), tip.as_str()), (Some("Vault unlocked"), Some("The vault is unlocked. Click to open the Vault.")));
    assert_eq!(status(&e, "relocked.json").0, "Vault locked");
    assert_eq!(state(&e, "clicked.json")["sidebarActive"], CUSTOMIZE, "the click ran vault.open");
}

#[test]
fn without_a_vault_the_item_says_so() {
    let e = env();
    let (code, out) = run_isolated(&e, &format!("{REFRESH}settle\n{}", dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let (t, tip) = status(&e, "a.json");
    assert_eq!((t.as_str(), tip.as_str()), (Some("Vault"), Some("There is no vault yet. Click to open the Vault.")));
}

#[test]
fn nothing_of_a_connection_reaches_the_status_item() {
    let e = env();
    let mut t = catalogs_template("http://127.0.0.1:9");
    t.name = "zq7canary".into();
    seed(&e, &[t], &[("zq7canary/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    let s = format!("{REFRESH}settle\n{}{}settle\n{}", dump(&e, "locked.json"), unlock(), dump(&e, "open.json"));
    let (code, out) = run_isolated(&e, &s);
    assert_eq!(code, 0, "{out}");
    for n in ["locked.json", "open.json"] {
        let st = state(&e, n);
        // the item's text and tooltip, its rectangle entry, and the whole status bar part of the dump
        for k in ["statusById", "statusTooltips", "statusRects", "status"] {
            assert!(!st[k].to_string().contains("zq7canary"), "{n}: /{k} holds the connection's name: {}", st[k]);
        }
        let (t, tip) = status(&e, n);
        assert!(t.is_string(), "{n}: the item exists to be checked");
        let say = format!("{t} {tip}");
        assert!(!say.contains("zq7canary") && !say.to_lowercase().contains("catalogs") && !say.contains("pk-") && !say.contains("127.0.0.1"), "{say}");
        assert!(!say.chars().any(|c| c.is_ascii_digit()), "no counts: {say}");
    }
}

#[test]
fn vault_off_has_neither_and_switching_it_on_and_off_adds_and_removes_them_live() {
    let e = env();
    settings(&e, json!({"ferrum.features.vault": false}));
    let off = "cmd ferrum.features.disable {\"id\": \"vault\"}\nsettle\n";
    let on = "cmd ferrum.features.enable {\"id\": \"vault\"}\nsettle\n";
    let (code, out) = run_isolated(&e, &format!("settle\ntry-cmd vault.open\nsettle\n{}{on}{}{off}{}", dump(&e, "off0.json"), dump(&e, "on1.json"), dump(&e, "off2.json")));
    assert_eq!(code, 0, "{out}");
    let (a, b, c) = (state(&e, "off0.json"), state(&e, "on1.json"), state(&e, "off2.json"));
    assert!(a["statusById"].get("status.vault").is_none(), "{}", a["statusById"]);
    assert!(a["toasts"].to_string().contains("command 'vault.open' not found"), "{}", a["toasts"]);
    assert!(b["statusById"].get("status.vault").is_some(), "{}", b["statusById"]);
    assert!(c["statusById"].get("status.vault").is_none(), "{}", c["statusById"]);
}

/// Vault is in effect only while Agents is on: with Agents off the Customizations view, which is
/// where the Vault section lives, is not there either, so neither entry point is offered.
#[test]
fn with_agents_off_neither_entry_point_is_offered() {
    let e = env();
    settings(&e, json!({"ferrum.features.agents": false, "ferrum.features.vault": true}));
    let (code, out) = run_isolated(&e, &format!("settle\ntry-cmd vault.open\nsettle\n{}", dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["features"]["vault"]["on"], false, "{}", a["features"]);
    assert!(a["statusById"].get("status.vault").is_none());
    assert!(a["toasts"].to_string().contains("command 'vault.open' not found"), "{}", a["toasts"]);
}

#[test]
fn in_agent_mode_vault_open_shows_the_customize_page() {
    let e = env();
    seed_one(&e);
    let home = e.root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let h = home.to_string_lossy().to_string();
    let script = e.root.join("s.txt");
    std::fs::write(&script, format!("settle\ncmd vault.open\nwait-for 15000 /vault/loaded == true\nsettle\n{}", dump(&e, "a.json"))).unwrap();
    let out = crate::vault_env::common::output(
        std::process::Command::new(env!("CARGO_BIN_EXE_ferrum")).args(["--no-render", "--agent", "--script"]).arg(&script).arg(&e.ws).env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", e.root.join("state")).env("FERRUM_LOG", "warn").env("HOME", &h),
    );
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let a = state(&e, "a.json");
    assert_eq!(a["mode"], "agent");
    assert_eq!(a["agentMode"]["page"], "customize", "{}", a["agentMode"]["page"]);
}

/// A vault file that cannot be opened: the item says it needs attention, with a fixed
/// tooltip, and neither the reason nor anything of what the vault held reaches the status bar.
#[cfg(not(windows))]
#[test]
fn a_damaged_vault_makes_the_item_say_it_needs_attention_without_the_reason() {
    let e = env();
    let mut t = catalogs_template("http://127.0.0.1:9");
    t.name = "zq7canary".into();
    seed(&e, &[t], &[("zq7canary/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    crate::unlock::flip(&e, 0);
    let (code, out) = run_isolated(&e, &format!("{REFRESH}settle\n{}", dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["file"]["state"], "failed", "{}", a["vault"]["file"]);
    let (t, tip) = status(&e, "a.json");
    assert_eq!((t.as_str(), tip.as_str()), (Some("Vault needs attention"), Some("The vault could not be opened. Click to open the Vault.")));
    let why = a["vault"]["file"]["reason"].as_str().unwrap().to_string();
    for k in ["statusById", "statusTooltips", "statusRects", "status"] {
        let s = a[k].to_string();
        assert!(!s.contains("zq7canary") && !s.contains(&why), "/{k} holds the reason or a name: {s}");
    }
}

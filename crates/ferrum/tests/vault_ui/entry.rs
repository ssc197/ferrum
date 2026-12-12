//! The ways into the Vault: `workbench.view.vault` (the activity bar icon, "View: Show Vault"),
//! `vault.open` (the palette's "Vault: Open Vault") and the status bar's `status.vault` item.
//! All exist only with the Vault feature (with Agents on or
//! off) and come and go with it; a collaboration guest window has none of them.

use crate::vault_env::*;
use serde_json::{Value, json};

const VAULT: &str = "workbench.view.vault";

fn status(e: &Env, name: &str) -> (Value, Value) {
    let st = state(e, name);
    (st["statusById"]["status.vault"].clone(), st["statusTooltips"]["status.vault"].clone())
}

fn seed_one(e: &Env) {
    seed(e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
}

#[test]
fn vault_open_shows_the_vault_view_with_the_focus_on_its_tree() {
    let e = env();
    // enough templates that the tree is longer than the view
    seed_many(&e, 3, 40);
    let s = format!("settle\ncmd workbench.action.focusActiveEditorGroup\ncmd vault.open\nwait-for 15000 /vault/loaded == true\nwait-for 15000 /vault/tree/painted > 0\nsettle\n{}", dump(&e, "a.json"));
    let (code, out) = run_isolated(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["sidebarActive"], VAULT);
    assert_eq!(a["sidebarVisible"], true);
    assert_eq!(a["focus"], "sidebar");
    let view = a["sidebarViews"].as_array().unwrap().iter().find(|v| v["id"] == VAULT).unwrap();
    assert!(view["state"]["focus"].is_null(), "the list, not a text field, has the keys: {}", view["state"]);
    assert!(view["state"]["selected"].as_str().is_some_and(|k| k.starts_with("t:")), "a row of the tree is selected: {}", view["state"]);
    assert!(a["vault"]["tree"]["painted"].as_u64().unwrap() > 0, "the tree is on screen: {}", a["vault"]["tree"]);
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
    // on Windows the test vault's key is in Credential Manager, and the
    // tooltip then also says what Lock does not protect
    // Where the switch is offered, the status row's sentence
    // comes after the text, before the Lock note
    // the Lock note's last sentence points at Require a Passphrase
    let note = |t: &str| {
        let t = with_form(t, seeded_form());
        if cfg!(windows) { format!("{t} Lock stops Ferrum's agents and commands from using the keys. It does not protect them from other programs running as you: Windows Credential Manager gives them the vault's key without asking. To change that, choose Require a Passphrase in the Vault view's menu.") } else { t }
    };
    let (t, tip) = status(&e, "locked.json");
    assert_eq!((t.as_str(), tip.as_str()), (Some("Vault locked"), Some(note("The vault is locked. Click to open the Vault.").as_str()))); // note() on Windows
    let (t, tip) = status(&e, "open.json");
    assert_eq!((t.as_str(), tip.as_str()), (Some("Vault unlocked"), Some(note("The vault is unlocked. Click to open the Vault.").as_str()))); // note() on Windows
    assert_eq!(status(&e, "relocked.json").0, "Vault locked");
    assert_eq!(state(&e, "clicked.json")["sidebarActive"], VAULT, "the click ran vault.open");
}

#[test]
fn without_a_vault_the_item_says_so() {
    let e = env();
    let (code, out) = run_isolated(&e, &format!("{REFRESH}settle\n{}", dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let (t, tip) = status(&e, "a.json");
    // The status row's sentence where the switch is offered
    assert_eq!((t.as_str(), tip.as_str()), (Some("Vault"), Some(with_form("There is no vault yet. Click to open the Vault.", new_vault_form()).as_str())));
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
fn vault_off_has_no_item_view_or_command_and_switching_it_on_and_off_adds_and_removes_them_live() {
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

/// Vault does not need Agents: with Agents off the view, its commands and the
/// status item are there, and a connection can be created and listed through the view.
#[test]
fn with_agents_off_the_vault_view_works() {
    let e = env();
    settings(&e, json!({"ferrum.features.agents": false, "ferrum.features.vault": true}));
    seed_one(&e);
    let s = format!("settle\ncmd vault.open\nwait-for 15000 /vault/loaded == true\nwait-for 15000 /vault/tree/painted > 0\nsettle\n{}", dump(&e, "a.json"));
    let (code, out) = run_isolated(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["features"]["agents"]["on"], false);
    assert_eq!(a["features"]["vault"]["on"], true, "{}", a["features"]);
    assert_eq!(a["sidebarActive"], VAULT);
    assert_eq!(a["focus"], "sidebar");
    assert!(a["statusById"].get("status.vault").is_some());
    assert_eq!(a["vault"]["counts"]["instances"], 1, "{}", a["vault"]["counts"]);
    assert!(a["vault"]["tree"]["painted"].as_u64().unwrap() > 0, "{}", a["vault"]["tree"]);
    // with Agents off the folder switch says why it cannot be used, and is no dead button
    assert_eq!(a["vault"]["folder"]["switch"], "agentsOff", "{}", a["vault"]["folder"]);
}

/// With Agents off a template is created through the view's own commands (no agent code runs).
#[test]
fn with_agents_off_a_template_can_be_created_and_listed() {
    let e = env();
    settings(&e, json!({"ferrum.features.agents": false, "ferrum.features.vault": true}));
    let mut s = format!("{SHOWN}{}", cmd("vault.addTemplate", Value::Null));
    for (f, v) in [("name", json!("orders")), ("base_url", json!("https://orders.example/{env}")), ("env.add", json!("stage")), ("auth.scheme", json!("basic"))] {
        s += &cmd("vault.form.set", json!({"field": f, "value": v}));
    }
    s += &cmd("vault.form.save", Value::Null);
    s += &format!("wait-for 15000 /vault/counts/templates == 1\nwait-for 15000 /vault/form == null\nwait-for 15000 /vault/tree/painted > 0\nsettle\n{}", dump(&e, "a.json"));
    let (code, out) = run_isolated(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["features"]["agents"]["on"], false);
    assert_eq!(a["vault"]["counts"]["templates"], 1);
    let rows: Vec<&Value> = a["vault"]["tree"]["list"].as_array().unwrap().iter().filter(|r| r["kind"] == "Template").collect();
    assert_eq!(rows.len(), 1, "{}", a["vault"]["tree"]);
    assert_eq!(rows[0]["label"], "orders");
}

/// The index of the Vault item among the activity bar's buttons (a first run reads it).
fn activity_index(e: &Env) -> usize {
    let (code, out) = run_isolated(e, &format!("settle\n{}", dump(e, "idx.json")));
    assert_eq!(code, 0, "{out}");
    state(e, "idx.json")["activityBar"]["buttons"].as_array().unwrap().iter().position(|b| b["id"] == VAULT).expect("the Vault item")
}

/// The activity bar has a Vault item with no badge, after the other views; a click shows the view
/// with the keyboard in it and starts nothing before that.
#[test]
fn the_activity_bar_has_a_vault_item_and_a_click_shows_the_view() {
    let e = env();
    seed_one(&e);
    let i = activity_index(&e);
    let s = format!("settle\n{}click-at /activityBar/buttons/{i}/rect\nwait-for 15000 /vault/loaded == true\nsettle\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run_isolated(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let buttons = a["activityBar"]["buttons"].as_array().unwrap();
    assert_eq!(buttons[i]["badge"], false, "no badge: {}", buttons[i]);
    assert!(buttons[..i].iter().any(|b| b["id"] == "workbench.view.explorer") && buttons[..i].iter().any(|b| b["id"] == "workbench.view.agentCustomizations"), "after the built-in views");
    let view = a["sidebarViews"].as_array().unwrap().iter().find(|v| v["id"] == VAULT).expect("the view is in the side bar");
    assert_eq!(view["title"], "Vault");
    assert_ne!(a["sidebarActive"], VAULT, "it starts on the Explorer");
    assert_eq!(a["vault"]["started"], false, "nothing started");
    let b = state(&e, "b.json");
    assert_eq!(b["sidebarActive"], VAULT);
    assert_eq!(b["focus"], "sidebar");
    assert_eq!(b["vault"]["started"], true);
}

/// `workbench.view.vault` shows the view (the first paint starts the service), unlocking nothing.
#[test]
fn the_view_command_lands_in_the_view_and_unlocks_nothing() {
    let e = env();
    seed_one(&e);
    let s = format!("settle\ncmd workbench.action.focusActiveEditorGroup\ncmd {VAULT}\nwait-for 15000 /vault/loaded == true\nsettle\n{}", dump(&e, "a.json"));
    let (code, out) = run_isolated(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["sidebarActive"], VAULT);
    assert_eq!(a["focus"], "sidebar");
    assert_eq!(a["vault"]["file"]["state"], "locked", "showing the view never opens the vault");
    assert!(a["quickInput"].is_null() && a["modal"].is_null(), "no prompt");
}

/// The view's header: title "Vault", and a locked vault whose connection is named with the canary
/// shows the canary nowhere outside the tree rows: not in the activity bar item, its tooltip, the
/// side bar header or the status bar. (The tree shows names once the snapshot is held: that is
/// today's rule for the section, and the vault's lock state does not change it.)
#[test]
fn the_new_surfaces_show_no_connection_name_in_the_chrome() {
    let e = env();
    let mut t = catalogs_template("http://127.0.0.1:9");
    t.name = "zq7canary".into();
    seed(&e, &[t], &[("zq7canary/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    let i = activity_index(&e);
    let s = format!("settle\nmove-to /activityBar/buttons/{i}/rect\nwait-for 5000 /tooltip/shown != null\n{}cmd {VAULT}\nwait-for 15000 /vault/loaded == true\nsettle\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run_isolated(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["tooltip"]["shown"], "Vault", "the item's tooltip is its name and nothing else");
    for n in ["a.json", "b.json"] {
        let st = state(&e, n);
        for k in ["statusById", "statusTooltips", "statusRects", "status", "tooltip", "toasts", "notifications", "activityBar", "sidebarActive"] {
            assert!(!st[k].to_string().contains("zq7canary"), "{n}: /{k}: {}", st[k]);
        }
        let item = st["sidebarViews"].as_array().unwrap().iter().find(|v| v["id"] == VAULT).expect("the view");
        let mut chrome = item.clone();
        chrome["state"] = Value::Null;
        assert!(!chrome.to_string().contains("zq7canary"), "{n}: the activity item: {chrome}");
    }
}

/// The Customizations view has one compact "Vault" row (and no tree, form or banner of the Vault):
/// Enter on it opens the Vault view.
#[test]
fn customizations_shows_only_the_link_row_and_it_opens_the_view() {
    let e = env();
    seed_one(&e);
    let s = format!(
        "settle\ncmd workbench.view.agentCustomizations\nwait-for 15000 /agent/customize/scanned == true\nsettle\ndump-painted {}\n{}{}key enter\nwait-for 15000 /vault/loaded == true\nsettle\n{}",
        e.root.join("p.json").display(),
        dump(&e, "a.json"),
        cmd("agentCustomizations.test.select", json!({"key": "vault:link"})),
        dump(&e, "b.json"),
    );
    let (code, out) = run_isolated(&e, &s);
    assert_eq!(code, 0, "{out}");
    let painted = std::fs::read_to_string(e.root.join("p.json")).unwrap();
    // (the description is cut with an ellipsis at the side bar's width)
    assert!(painted.contains("\"text\":\"Vault\"") && painted.contains("\"text\":\"Connections and"), "the link row is painted");
    let a = state(&e, "a.json");
    assert_eq!(a["sidebarActive"], "workbench.view.agentCustomizations");
    assert_eq!(a["agent"]["customize"]["vaultLink"], true);
    assert_eq!(a["vault"]["started"], false, "showing the Customizations view starts nothing of Vault");
    assert_eq!(a["vault"]["tree"]["rows"], 0, "no Vault rows there");
    let b = state(&e, "b.json");
    assert_eq!(b["sidebarActive"], VAULT, "Enter on the row opened the view");
    assert_eq!(b["focus"], "sidebar");
}

/// Switching Vault off with its view open falls the side bar back to another view; on again brings
/// the view back with nothing remembered.
#[test]
fn switching_vault_off_and_on_with_the_view_open_leaves_no_stale_state() {
    let e = env();
    seed_one(&e);
    let off = "cmd ferrum.features.disable {\"id\": \"vault\"}\nsettle\n";
    let on = "cmd ferrum.features.enable {\"id\": \"vault\"}\nsettle\n";
    let s = format!("{SHOWN}wait-for 15000 /vault/tree/painted > 0\n{off}{}{on}{}", dump(&e, "off.json"), dump(&e, "on.json"));
    let (code, out) = run_isolated(&e, &s);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "off.json"), state(&e, "on.json"));
    assert_ne!(a["sidebarActive"], VAULT);
    assert!(!a["sidebarViews"].as_array().unwrap().iter().any(|v| v["id"] == VAULT), "no view while off");
    assert!(!a["activityBar"]["buttons"].as_array().unwrap().iter().any(|v| v["id"] == VAULT), "no icon while off");
    assert!(a["statusById"].get("status.vault").is_none());
    assert_eq!(a["vault"]["started"], false);
    assert!(b["sidebarViews"].as_array().unwrap().iter().any(|v| v["id"] == VAULT), "the view is back");
    assert_ne!(b["sidebarActive"], VAULT, "and it is not the active one");
    assert_eq!(b["vault"]["started"], false, "nothing started by the switch");
    assert_eq!(b["vault"]["tree"]["rows"], 0);
}

#[test]
fn in_agent_mode_vault_open_shows_the_vault_page() {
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
    assert_eq!(a["agentMode"]["page"], "vault", "{}", a["agentMode"]["page"]);
}

/// An Agent Mode window left on the Vault page when Vault is switched off live goes back to the chat
/// page, and the window paints something. (`ferrum.features.disable` is refused in Agent Mode, so the
/// way to switch off there is a settings edit.)
#[test]
fn in_agent_mode_switching_vault_off_live_leaves_the_vault_page_for_the_chat() {
    let how = "settings";
    {
        let e = env();
        seed_one(&e);
        let home = e.root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let off = match how {
            "command" => "cmd ferrum.features.disable {\"id\": \"vault\"}\n".to_string(),
            _ => format!("write-file {} {}\n", e.cfg.join("settings.json").display(), r#"{"ferrum.features.vault": false}"#),
        };
        let painted = e.root.join("painted.json");
        let script = e.root.join("s.txt");
        std::fs::write(
            &script,
            format!("settle\ncmd vault.open\nwait-for 15000 /vault/loaded == true\nsettle\n{}{off}wait-state 10000 /features/vault/on false\nsettle\n{}dump-painted {}\n", dump(&e, "on.json"), dump(&e, "off.json"), painted.display()),
        )
        .unwrap();
        let out = crate::vault_env::common::output(
            std::process::Command::new(env!("CARGO_BIN_EXE_ferrum")).args(["--no-render", "--agent", "--script"]).arg(&script).arg(&e.ws).env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", e.root.join("state")).env("FERRUM_LOG", "warn").env("HOME", &home),
        );
        assert_eq!(out.status.code(), Some(0), "{how}: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(state(&e, "on.json")["agentMode"]["page"], "vault", "{how}: control");
        let off = state(&e, "off.json");
        assert_eq!(off["agentMode"]["page"], "chat", "{how}: {}", off["agentMode"]["page"]);
        let p: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&painted).unwrap()).unwrap();
        let texts = p.as_array().unwrap().iter().filter(|i| i["kind"] == "text").count();
        assert!(texts > 3, "{how}: the window paints something: {texts} texts");
    }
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

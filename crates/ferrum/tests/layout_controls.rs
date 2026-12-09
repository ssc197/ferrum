//! The title bar's controls (VS Code's `workbench.layoutControl` "icons" + the Chat
//! button) and the chat hidden by default, on the real `ferrum` binary in scripted mode.
//! Positions come from dump-state (`/titleBar/controls/<i>/rect`, read by the `click-at`
//! and `move-to` steps), never from literal coordinates.
//!
//! `FERRUM_SHOTS=dir cargo test -p ferrum --test layout_controls -- --ignored screenshots`
//! writes the screenshots.

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;

const CHAT: &str = "/titleBar/controls/1/rect";
const SIDEBAR: &str = "/titleBar/controls/2/rect";
const PANEL: &str = "/titleBar/controls/3/rect";
const AUX: &str = "/titleBar/controls/4/rect";

/// A dump-state pointer for the `click-at` / `move-to` steps.
fn at(p: &str) -> String {
    p.to_string()
}

/// Run `script` in a window of `folder` (`None`: an empty window), 1280x800.
fn window(e: &Env, script: &str, folder: Option<&Path>, shot: Option<&Path>) -> (i32, String) {
    let sp = e.root.join("script.txt");
    std::fs::write(&sp, script).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    match shot {
        Some(s) => c.arg("--screenshot").arg(s),
        None => c.arg("--no-render"),
    };
    c.arg("--size").arg("1280x800").arg("--script").arg(&sp);
    if let Some(f) = folder {
        c.arg(f);
    }
    c.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn")
        .env("HOME", e.root.join("home"))
        .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()));
    let out = common::output(&mut c);
    (out.status.code().unwrap_or(-1), format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

fn controls(s: &Value) -> Vec<(String, Vec<f64>, bool)> {
    s["titleBar"]["controls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["id"].as_str().unwrap().to_string(), c["rect"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect(), c["hover"] == true))
        .collect()
}

#[test]
fn first_start_hides_the_chat_and_the_controls_toggle_each_part() {
    let e = env(true, "claude", json!([]));
    let s = format!(
        "settle\n{}click-at {}\nsettle\n{}click-at {}\nsettle\n{}key ctrl+alt+i\nsettle\n{}key ctrl+alt+b\nsettle\n{}cmd workbench.action.chat.toggle\nsettle\n{}cmd workbench.action.chat.toggle\nsettle\nclick-at {}\nsettle\nclick-at {}\nsettle\n{}click-at {}\nclick-at {}\nsettle\n{}",
        dump(&e, "start.json"),
        at(CHAT),
        dump(&e, "chat-open.json"),
        at(CHAT),
        dump(&e, "chat-closed.json"),
        dump(&e, "keys-open.json"),
        dump(&e, "keys-closed.json"),
        dump(&e, "cmd-open.json"),
        at(AUX),
        at(SIDEBAR),
        dump(&e, "aux-side.json"),
        at(PANEL),
        at(SIDEBAR),
        dump(&e, "panel.json"),
    );
    let (code, out) = window(&e, &s, Some(&e.ws), None);
    assert_eq!(code, 0, "{out}");
    let st = |n: &str| state(&e, n);
    let start = st("start.json");
    assert_eq!(start["auxVisible"], false, "the chat is hidden on the first start");
    assert_eq!(start["rects"]["aux"][2], 0.0, "no layout for the hidden chat");
    let c = controls(&start);
    let ids: Vec<&str> = c.iter().map(|x| x.0.as_str()).collect();
    assert_eq!(ids, ["share", "chat", "sidebar", "panel", "auxiliaryBar", "agentMode"]);
    // The layout controls are 22 px squares 10 px apart, 12 px from the
    // right edge, centred in the 38 px title bar; the Chat button (26 high) 12 px left of them
    let title = start["layout"]["title"].clone();
    let (tw, th) = (title[2].as_f64().unwrap(), title[3].as_f64().unwrap());
    for b in &c[2..5] {
        assert_eq!((b.1[2], b.1[3]), (22.0, 22.0), "{b:?}");
        assert_eq!(b.1[1], ((th - 22.0) / 2.0).round(), "{b:?}");
    }
    assert_eq!(c[4].1[0] + 22.0, tw - 12.0, "{c:?}");
    assert_eq!(c[3].1[0] + 22.0 + 10.0, c[4].1[0], "{c:?}");
    assert_eq!(c[2].1[0] + 22.0 + 10.0, c[3].1[0], "{c:?}");
    assert_eq!(c[1].1[0] + c[1].1[2] + 12.0, c[2].1[0], "{c:?}");
    assert_eq!(c[1].1[3], 26.0, "{c:?}");
    // the Chat button shows the chat focused, and hides it again
    let o = st("chat-open.json");
    assert_eq!(o["auxVisible"], true);
    assert_eq!(o["focus"], "aux");
    assert_eq!(st("chat-closed.json")["auxVisible"], false);
    assert_eq!(st("chat-closed.json")["focus"], "editor");
    // Ctrl+Alt+I opens and focuses the chat, Ctrl+Alt+B toggles the Secondary Side Bar
    assert_eq!(st("keys-open.json")["auxVisible"], true);
    assert_eq!(st("keys-open.json")["focus"], "aux");
    assert_eq!(st("keys-closed.json")["auxVisible"], false);
    assert_eq!(st("cmd-open.json")["auxVisible"], true);
    // the layout controls: Secondary Side Bar on, Primary Side Bar off; then the panel on
    // and the Primary Side Bar back
    let a = st("aux-side.json");
    assert_eq!(a["auxVisible"], true, "{}", a["titleBar"]);
    assert_eq!(a["sidebarVisible"], false);
    let p = st("panel.json");
    assert_eq!(p["panelVisible"], true);
    assert_eq!(p["sidebarVisible"], true);
}

#[test]
fn the_chat_state_is_remembered_per_folder_and_for_the_empty_window() {
    let e = env(true, "claude", json!([]));
    let other = e.root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    record_trust(&e, &other, true);
    // folder ws: open the chat, quit
    let (code, out) = window(&e, &format!("settle\nclick-at {}\nsettle\n", at(CHAT)), Some(&e.ws), None);
    assert_eq!(code, 0, "{out}");
    // ws again: shown; another folder without a saved layout: hidden
    let (code, out) = window(&e, &format!("settle\n{}", dump(&e, "ws.json")), Some(&e.ws), None);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "ws.json")["auxVisible"], true, "remembered for the folder");
    let (code, out) = window(&e, &format!("settle\n{}", dump(&e, "other.json")), Some(&other), None);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "other.json")["auxVisible"], false, "a new folder starts with the chat hidden");
    // ws: hide it; it stays hidden there
    let (code, out) = window(&e, &format!("settle\nclick-at {}\nsettle\n", at(CHAT)), Some(&e.ws), None);
    assert_eq!(code, 0, "{out}");
    let (code, out) = window(&e, &format!("settle\n{}", dump(&e, "ws2.json")), Some(&e.ws), None);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "ws2.json")["auxVisible"], false);
    // the empty window keeps its own last state
    let (code, out) = window(&e, &format!("settle\n{}cmd workbench.action.chat.open\nsettle\n", dump(&e, "empty0.json")), None, None);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "empty0.json")["auxVisible"], false);
    let (code, out) = window(&e, &format!("settle\n{}", dump(&e, "empty1.json")), None, None);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "empty1.json")["auxVisible"], true);
    // ...and a folder without a saved layout opened from it still starts hidden
    let fresh = e.root.join("fresh");
    std::fs::create_dir_all(&fresh).unwrap();
    record_trust(&e, &fresh, true);
    let (code, out) = window(&e, &format!("settle\n{}", dump(&e, "fresh.json")), Some(&fresh), None);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "fresh.json")["auxVisible"], false);
}

#[test]
fn tooltips_name_the_toggles_with_their_keys_and_hover_marks_one_button() {
    let e = env(true, "claude", json!([]));
    let mut s = String::from("settle\n");
    for (n, p) in [("t-chat", CHAT), ("t-side", SIDEBAR), ("t-panel", PANEL), ("t-aux", AUX)] {
        s.push_str(&format!("move 640 400\nwait 50\nmove-to {}\nwait 700\n{}", at(p), dump(&e, &format!("{n}.json"))));
    }
    // a click hides the tooltip; the chat's own Hide button has one too
    s.push_str(&format!("click-at {}\nsettle\n{}", at(CHAT), dump(&e, "clicked.json")));
    let (code, out) = window(&e, &s, Some(&e.ws), None);
    assert_eq!(code, 0, "{out}");
    let tip = |n: &str| state(&e, n)["tooltip"]["shown"].as_str().unwrap_or("").to_string();
    assert_eq!(tip("t-chat.json"), "Toggle Chat (Ctrl+Alt+I)");
    assert_eq!(tip("t-side.json"), "Toggle Primary Side Bar (Ctrl+B)");
    assert_eq!(tip("t-panel.json"), "Toggle Panel (Ctrl+J)");
    assert_eq!(tip("t-aux.json"), "Toggle Secondary Side Bar (Ctrl+Alt+B)");
    let hovered: Vec<String> = controls(&state(&e, "t-panel.json")).into_iter().filter(|c| c.2).map(|c| c.0).collect();
    assert_eq!(hovered, ["panel"], "exactly the button under the pointer is hovered");
    let c = state(&e, "clicked.json");
    assert!(c["tooltip"]["shown"].is_null(), "{}", c["tooltip"]);
    assert_eq!(c["auxVisible"], true);
}

#[test]
fn the_chats_more_menu_hides_it() {
    let e = env(true, "claude", json!([]));
    // the chat's Hide button: where the chat view last painted it (its `acts` in dump-state)
    let (code, out) = window(&e, &format!("settle\ncmd workbench.action.chat.open\nsettle\n{}", dump(&e, "open.json")), Some(&e.ws), None);
    assert_eq!(code, 0, "{out}");
    let acts = state(&e, "open.json")["agent"]["view"]["acts"].clone();
    // Forge: Hide moved into the header's ··· menu, its last entry
    let more = acts.as_array().unwrap().iter().find(|a| a["act"] == "More").unwrap_or_else(|| panic!("no More act: {acts}"))["rect"].clone();
    let (x, y) = (more[0].as_f64().unwrap() + more[2].as_f64().unwrap() / 2.0, more[1].as_f64().unwrap() + more[3].as_f64().unwrap() / 2.0);
    let s = format!("settle\nassert-state /auxVisible true\nmove 640 400\nmove {x} {y}\nwait 700\n{}click {x} {y}\nsettle\n{}key up\nkey enter\nsettle\n{}", dump(&e, "tip.json"), dump(&e, "menu.json"), dump(&e, "hidden.json"));
    let (code, out) = window(&e, &s, Some(&e.ws), None);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "tip.json")["tooltip"]["shown"], "More Actions...");
    let menu = state(&e, "menu.json")["contextMenu"].clone();
    assert_eq!(menu.as_array().and_then(|m| m.last()).cloned(), Some(json!("Hide Chat")), "{menu}");
    let h = state(&e, "hidden.json");
    assert_eq!(h["auxVisible"], false);
    assert_eq!(h["focus"], "editor");
}

#[test]
fn a_card_while_the_chat_is_hidden_badges_the_chat_button_until_the_chat_opens() {
    let turns = json!([[{"permission": {"tool_id": "t1", "tool_call": {"kind": "execute", "title": "Run rm", "rawInput": {"command": "rm -rf build"}}, "stop_if_rejected": true}}]]);
    let e = env(true, "claude", turns);
    let s = format!(
        "{OPEN}cmd workbench.action.chat.submit {{\"text\": \"go\"}}\ncmd workbench.action.chat.close\nsettle\n{}wait-for 15000 /toasts >= 1\nsettle\n{}wait 1500\n{}move 640 400\nmove-to {}\nwait 700\n{}click-at {}\nsettle\n{}cmd workbench.action.chat.close\nsettle\n{}",
        dump(&e, "before.json"),
        dump(&e, "badge.json"),
        dump(&e, "idle-hidden.json"),
        at(CHAT),
        dump(&e, "tip.json"),
        at(CHAT),
        dump(&e, "open.json"),
        dump(&e, "closed.json"),
    );
    let (code, out) = window(&e, &s, Some(&e.ws), None);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "badge.json");
    assert_eq!(b["auxVisible"], false);
    assert_eq!(b["titleBar"]["chatBadge"], 1, "{}", b["agent"]["attention"]);
    assert_eq!(b["toasts"][0]["buttons"], json!(["Show Request", "Deny"]), "the toast stays");
    assert!(b["agent"]["cards"][0]["answer"].is_null(), "nothing is answered while hidden");
    let idle = state(&e, "idle-hidden.json");
    assert_eq!(idle["agent"]["chatPaints"], b["agent"]["chatPaints"], "no chat paint while hidden");
    assert_eq!(idle["redraws"], b["redraws"], "the waiting card costs no frames");
    assert_eq!(state(&e, "tip.json")["tooltip"]["shown"], "Toggle Chat (Ctrl+Alt+I)\n1 request waiting for you");
    let o = state(&e, "open.json");
    assert_eq!(o["auxVisible"], true);
    assert_eq!(o["titleBar"]["chatBadge"], 0);
    assert!(o["agent"]["attention"].as_array().unwrap().is_empty(), "opening the chat clears the badge");
    assert!(o["agent"]["cards"][0]["answer"].is_null(), "still pending: the card is answered in the chat only");
    let c = state(&e, "closed.json");
    assert_eq!(c["titleBar"]["chatBadge"], 0, "seen: no badge when hidden again");
}

#[test]
fn idle_costs_zero_wakes_with_the_chat_hidden_and_shown() {
    let e = env(true, "claude", json!([]));
    std::fs::write(e.ws.join("a.txt"), "hello\n").unwrap();
    for (name, open) in [("hidden", ""), ("shown", "cmd workbench.action.chat.open\n")] {
        let s = format!("{open}blur\nsettle\nwait 500\n{}wait 3000\n{}", dump(&e, &format!("{name}-a.json")), dump(&e, &format!("{name}-b.json")));
        let (code, out) = window(&e, &s, Some(&e.ws), None);
        assert_eq!(code, 0, "{out}");
        let (a, b) = (state(&e, &format!("{name}-a.json")), state(&e, &format!("{name}-b.json")));
        assert_eq!(a["wakes"], b["wakes"], "{name}: wakes {} -> {}", a["wakes"], b["wakes"]);
        assert_eq!(a["redraws"], b["redraws"], "{name}: redraws {} -> {}", a["redraws"], b["redraws"]);
        assert_eq!(a["auxVisible"], name == "shown");
        assert!(a["timers"].as_array().unwrap().is_empty(), "{name}: timers {}", a["timers"]);
    }
}

#[test]
fn hovering_a_control_repaints_only_its_tiles() {
    let e = env(true, "claude", json!([]));
    let shot = e.root.join("hover.png");
    // frame 1: nothing hovered (the pointer is parked off the compact page's rows, which now show a hover
    // of their own); frame 2: the Panel toggle hovered (no tooltip yet)
    let s = format!("settle\nmove 1100 150\nsettle\nshot {}\nmove-to {}\nshot {}\n{}", shot.display(), at(PANEL), shot.display(), dump(&e, "h.json"));
    let (code, out) = window(&e, &s, Some(&e.ws), Some(&shot));
    assert_eq!(code, 0, "{out}");
    let h = state(&e, "h.json");
    let r = &h["render"];
    assert_eq!(r["full"], false, "{r}");
    let dirty = r["tilesDirty"].as_u64().unwrap();
    assert!((1..=4).contains(&dirty), "only the button's tiles: {r}");
    assert!(r["pixelsRepainted"].as_u64().unwrap() < 64 * 64 * 4, "{r}");
}

#[test]
#[ignore]
fn screenshots() {
    let dir = std::path::PathBuf::from(std::env::var("FERRUM_SHOTS").expect("FERRUM_SHOTS"));
    std::fs::create_dir_all(&dir).unwrap();
    let turns = json!([[{"permission": {"tool_id": "t1", "tool_call": {"kind": "execute", "title": "Run rm", "rawInput": {"command": "rm -rf build"}}, "stop_if_rejected": true}}]]);
    let e = env(true, "claude", turns);
    std::fs::create_dir_all(e.ws.join("src")).unwrap();
    std::fs::write(e.ws.join("src/main.rs"), "fn main() {\n    println!(\"hello\");\n}\n").unwrap();
    let mut settings: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
    settings["workbench.colorTheme"] = json!("Default Dark Modern");
    std::fs::write(e.cfg.join("settings.json"), settings.to_string()).unwrap();
    let main = e.ws.join("src/main.rs");
    let shot = |name: &str, script: &str| {
        let sp = e.root.join("shot.txt");
        std::fs::write(&sp, script).unwrap();
        let mut c = Command::new(env!("CARGO_BIN_EXE_ferrum"));
        c.arg("--screenshot").arg(dir.join(format!("{name}.png"))).arg("--size").arg("1280x800").arg("--script").arg(&sp).arg(&e.ws).arg(&main);
        c.env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", e.root.join("state")).env("FERRUM_LOG", "warn").env("HOME", e.root.join("home"));
        let o = common::output(&mut c);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    };
    shot("1-hidden-hover-panel", &format!("settle\nmove-to {}\nwait 700\n", at(PANEL)));
    shot("2-hover-chat", &format!("settle\nmove-to {}\nwait 700\n", at(CHAT)));
    shot("3-chat-open", "settle\ncmd workbench.action.chat.open\nsettle\nwait 300\nmove 640 400\n");
    shot("4-all-hidden", &format!("settle\nclick-at {}\nsettle\nclick-at {}\nmove 640 400\nsettle\n", at(SIDEBAR), at(AUX)));
    shot("5-badge", &format!("{OPEN}cmd workbench.action.chat.submit {{\"text\": \"go\"}}\ncmd workbench.action.chat.close\nwait-for 15000 /toasts >= 1\nsettle\nmove-to {}\nwait 700\n", at(CHAT)));
}

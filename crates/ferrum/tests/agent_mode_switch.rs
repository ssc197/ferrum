//! The visible ways between the IDE and Agent Mode:
//! 3.2): the IDE title bar's "Agent mode" button (the mirror of Agent Mode's "Open in
//! editor"), the Chat button's context menu entry, the Welcome page's Start row and its
//! "Start in" control. All of them belong to the Agents feature and come and go with it.
#![cfg(target_os = "linux")]

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};

fn run_in(e: &Env, script: &str, args: &[&str]) {
    let home = e.root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let (code, out) = run_local_env(e, script, args, &[("HOME", home.to_str().unwrap())]);
    assert_eq!(code, 0, "{out}");
}

/// The pointer of the title bar control `id` (a rect), from a state dump.
fn control(st: &Value, id: &str) -> Option<String> {
    st["titleBar"]["controls"].as_array()?.iter().position(|c| c["id"] == id).map(|i| format!("/titleBar/controls/{i}/rect"))
}

fn rect(v: &Value) -> [f64; 4] {
    let a = v.as_array().unwrap_or_else(|| panic!("not a rect: {v}"));
    [a[0].as_f64().unwrap(), a[1].as_f64().unwrap(), a[2].as_f64().unwrap(), a[3].as_f64().unwrap()]
}

fn overlap(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

/// Texts painted in the title bar (the top 38 px).
fn title_texts(e: &Env, name: &str) -> Vec<String> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join(name)).unwrap()).unwrap();
    v.as_array().unwrap().iter().filter(|i| i["kind"] == "text" && i["y"].as_f64().unwrap() < 38.0).map(|i| i["text"].as_str().unwrap().to_string()).collect()
}

fn painted(e: &Env, name: &str) -> String {
    format!("dump-painted {}\n", e.root.join(name).display())
}

fn agents_off() -> Value {
    json!({"ferrum.features.agents": false})
}

#[test]
fn the_ide_title_bar_has_an_agent_mode_button_that_switches_and_comes_back() {
    let e = env(true, "fake", json!([]));
    let ws = p(&e.ws);
    let s = format!("settle\n{OPEN}settle\n{}{}", dump(&e, "a.json"), painted(&e, "a-painted.json"));
    run_in(&e, &s, &[&ws]);
    let a = state(&e, "a.json");
    assert_eq!(a["mode"], "ide");
    let ptr = control(&a, "agentMode").unwrap_or_else(|| panic!("no agentMode control: {}", a["titleBar"]["controls"]));
    assert!(title_texts(&e, "a-painted.json").contains(&"Agent mode".to_string()), "{:?}", title_texts(&e, "a-painted.json"));
    // click it: Agent Mode on the same folder; its "Open in editor" comes back, same session
    let s = format!(
        "settle\n{OPEN}settle\n{}click-at {ptr}\nsettle\n{}click-at /agentMode/titleBar/openInEditor/rect\nsettle\n{}",
        dump(&e, "before.json"),
        dump(&e, "agent.json"),
        dump(&e, "back.json")
    );
    run_in(&e, &s, &[&ws]);
    let (before, agent, back) = (state(&e, "before.json"), state(&e, "agent.json"), state(&e, "back.json"));
    assert_eq!(agent["mode"], "agent");
    assert_eq!(agent["workspace"], ws);
    assert_eq!(back["mode"], "ide");
    assert_eq!(back["workspace"], ws);
    assert_eq!(back["agent"]["conns"][0]["session"], before["agent"]["conns"][0]["session"], "the session survives the round trip");
}

#[test]
fn the_chat_buttons_context_menu_offers_switch_to_agent_mode() {
    let e = env(true, "fake", json!([]));
    let ws = p(&e.ws);
    run_in(&e, &format!("settle\n{}", dump(&e, "a.json")), &[&ws]);
    let chat = control(&state(&e, "a.json"), "chat").expect("chat button");
    let s = format!("settle\nrclick-at {chat}\nsettle\n{}key down\nkey enter\nsettle\n{}", dump(&e, "menu.json"), dump(&e, "after.json"));
    run_in(&e, &s, &[&ws]);
    let menu = state(&e, "menu.json");
    assert_eq!(menu["contextMenu"], json!(["Switch to Agent Mode"]));
    assert_eq!(state(&e, "after.json")["mode"], "agent");
    assert_eq!(state(&e, "after.json")["workspace"], ws);
}

#[test]
fn the_welcome_page_has_a_start_row_and_a_start_in_control() {
    let e = env(true, "fake", json!([]));
    run_in(&e, &format!("settle\n{}", dump(&e, "a.json")), &["--ide"]);
    let a = state(&e, "a.json");
    let start = a["welcome"]["start"].as_array().unwrap_or_else(|| panic!("no welcome page: {}", a["welcome"]));
    let i = start.iter().position(|r| r["label"] == "Switch to Agent Mode").unwrap_or_else(|| panic!("no Start row: {start:?}"));
    assert_eq!(start[i]["command"], "ferrum.mode.agent");
    assert_eq!(i, 1, "the row after Open folder");
    let seg = a["welcome"]["startIn"].as_array().unwrap();
    assert_eq!(seg.iter().map(|s| s["label"].as_str().unwrap()).collect::<Vec<_>>(), ["Ask", "IDE", "Agent mode"]);
    assert_eq!(seg.iter().map(|s| s["value"].as_str().unwrap()).collect::<Vec<_>>(), ["ask", "ide", "agent"], "the values the setting takes");
    assert_eq!(seg.iter().map(|s| s["selected"].clone()).collect::<Vec<_>>(), [true, false, false], "the default is \"ask\": Ask is selected");
    // the row runs the command
    run_in(&e, &format!("settle\nclick-at /welcome/start/{i}/rect\nsettle\n{}", dump(&e, "row.json")), &["--ide"]);
    assert_eq!(state(&e, "row.json")["mode"], "agent");
    // the control writes the user setting
    let write = format!("settle\nclick-at /welcome/startIn/2/rect\nsettle\n{}click-at /welcome/startIn/1/rect\nsettle\n{}", dump(&e, "s1.json"), dump(&e, "s0.json"));
    let startup = || serde_json::from_str::<Value>(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap()["ferrum.startupMode"].clone();
    run_in(&e, &write, &["--ide"]);
    assert_eq!(startup(), "ide", "the last click wrote IDE");
    let (s1, s0) = (state(&e, "s1.json"), state(&e, "s0.json"));
    assert_eq!(s1["welcome"]["startIn"][2]["selected"], true);
    assert_eq!(s0["welcome"]["startIn"][1]["selected"], true);
    assert_eq!(s0["welcome"]["startIn"][0]["selected"], false);
    // Ask writes "ask" again
    run_in(&e, &format!("settle\nclick-at /welcome/startIn/0/rect\nsettle\n{}", dump(&e, "ask.json")), &["--ide"]);
    assert_eq!(startup(), "ask");
    assert_eq!(state(&e, "ask.json")["welcome"]["startIn"][0]["selected"], true);
    assert_eq!(s0["mode"], "ide", "choosing does not switch this window");
}

#[test]
fn with_agents_off_there_is_no_button_row_or_menu_entry_and_the_control_offers_ide_only() {
    let e = env_with(true, "fake", json!([]), agents_off());
    let ws = p(&e.ws);
    run_in(&e, &format!("settle\n{}{}", dump(&e, "w.json"), painted(&e, "w-painted.json")), &[&ws]);
    let w = state(&e, "w.json");
    assert!(control(&w, "agentMode").is_none() && control(&w, "chat").is_none(), "{}", w["titleBar"]["controls"]);
    assert!(!title_texts(&e, "w-painted.json").contains(&"Agent mode".to_string()));
    run_in(&e, &format!("settle\n{}{}", dump(&e, "x.json"), painted(&e, "x-painted.json")), &["--ide"]);
    let x = state(&e, "x.json");
    assert!(control(&x, "agentMode").is_none());
    assert!(!title_texts(&e, "x-painted.json").contains(&"Agent mode".to_string()));
    assert!(x["welcome"]["start"].as_array().unwrap().iter().all(|r| r["label"] != "Switch to Agent Mode"), "{}", x["welcome"]["start"]);
    let seg = x["welcome"]["startIn"].as_array().unwrap();
    assert_eq!(seg.iter().map(|s| s["label"].as_str().unwrap()).collect::<Vec<_>>(), ["IDE"]);
}

#[test]
fn switching_agents_on_and_off_adds_and_removes_the_entry_points_live() {
    let e = env(true, "fake", json!([]));
    let off = "cmd ferrum.features.disable {\"id\": \"agents\"}\nsettle\n";
    let on = "cmd ferrum.features.enable {\"id\": \"agents\"}\nsettle\n";
    let s = format!("settle\n{}{off}{}{on}{}", dump(&e, "on.json"), dump(&e, "off.json"), dump(&e, "on2.json"));
    run_in(&e, &s, &["--ide"]);
    let (a, b, c) = (state(&e, "on.json"), state(&e, "off.json"), state(&e, "on2.json"));
    assert!(control(&a, "agentMode").is_some());
    assert!(control(&b, "agentMode").is_none(), "{}", b["titleBar"]["controls"]);
    assert_eq!(b["welcome"]["startIn"].as_array().unwrap().len(), 1);
    assert!(control(&c, "agentMode").is_some(), "{}", c["titleBar"]["controls"]);
    assert_eq!(c["welcome"]["startIn"].as_array().unwrap().len(), 3);
}

#[test]
fn the_button_never_overlaps_its_neighbours_and_goes_when_the_bar_is_narrow() {
    let e = env(true, "fake", json!([]));
    let ws = p(&e.ws);
    let widths = [1600, 1200, 1100, 1050, 1000, 900, 800, 700, 600, 480];
    let mut s = String::from("settle\n");
    for w in widths {
        s += &format!("resize {w} 700\nsettle\n{}", dump(&e, &format!("w{w}.json")));
    }
    run_in(&e, &s, &[&ws]);
    let mut shown = Vec::new();
    for w in widths {
        let st = state(&e, &format!("w{w}.json"));
        let ctl: Vec<(String, [f64; 4])> = st["titleBar"]["controls"].as_array().unwrap().iter().map(|c| (c["id"].as_str().unwrap().to_string(), rect(&c["rect"]))).collect();
        for (i, (ia, ra)) in ctl.iter().enumerate() {
            for (ib, rb) in &ctl[i + 1..] {
                assert!(!overlap(*ra, *rb), "{w}: {ia} overlaps {ib}");
            }
        }
        let mine = ctl.iter().find(|(id, _)| id == "agentMode").map(|(_, r)| *r);
        shown.push(mine.is_some());
        if let Some(r) = mine {
            let cc = &st["titleBar"]["commandCenter"];
            // the command centre keeps its 220 px (the layout's minimum) whenever the button is there
            assert_eq!(cc["visible"], true, "{w}: the command centre is shown with the button");
            {
                let c = rect(&cc["rect"]);
                assert!(c[2] >= 220.0, "{w}: the command centre is {} px wide", c[2]);
                assert!(r[0] >= c[0] + c[2] + 12.0 - 0.5, "{w}: the button {r:?} is {:.0} px from the command centre {c:?}", r[0] - c[0] - c[2]);
            }
            assert!(r[0] + r[2] <= w as f64, "{w}: inside the window");
        }
    }
    eprintln!("shown at {widths:?}: {shown:?}");
    // the contract: in a folder window (Share shown) the button is there at 1050 px and gone at 1000
    // px, where it would leave the command centre under 220 px
    assert!(shown[3] && !shown[4], "shown at 1050, hidden at 1000: {shown:?}");
    assert!(shown[0], "shown at 1600 wide: {shown:?}");
    assert!(!shown[widths.len() - 1], "hidden at 480 wide: {shown:?}");
    // once it is gone it stays gone as the bar gets narrower
    assert!(shown.windows(2).all(|p| p[0] || !p[1]), "{shown:?}");
}

#[test]
fn the_buttons_tooltip_names_the_shortcut() {
    let e = env(true, "fake", json!([]));
    let ws = p(&e.ws);
    run_in(&e, &format!("settle\n{}", dump(&e, "a.json")), &[&ws]);
    let ptr = control(&state(&e, "a.json"), "agentMode").unwrap();
    run_in(&e, &format!("settle\nmove-to {ptr}\nwait 700\n{}", dump(&e, "tip.json")), &[&ws]);
    let tip = state(&e, "tip.json")["tooltip"].to_string();
    assert!(tip.contains("Switch to Agent Mode (Ctrl+Alt+E)"), "{tip}");
}

#[test]
fn only_a_left_click_switches() {
    let e = env(true, "fake", json!([]));
    let ws = p(&e.ws);
    let s = format!("settle\nrclick-at /titleBar/agentMode\nsettle\n{}", dump(&e, "a.json"));
    run_in(&e, &s, &[&ws]);
    assert_eq!(state(&e, "a.json")["mode"], "ide", "a right click on the button does nothing");
}

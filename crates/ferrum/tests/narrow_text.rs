//! Text that does not fit the narrow side bar is cut with an ellipsis (`view_kit::ellipsize`,
//! one helper), never hard-clipped: the filter placeholders and the rows of the Customizations
//! view and of the Vault view.

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};
use std::process::Command;

fn painted_texts(e: &Env, view: &str) -> Vec<String> {
    // the Customizations view lists nothing until its inventory is scanned
    let scan = if view.contains("agentCustomizations") { "wait-for 15000 /agent/customize/scanned == true\n" } else { "" };
    let sp = e.root.join("script.txt");
    let out = e.root.join("painted.json");
    std::fs::write(&sp, format!("settle\ncmd {view}\nsettle\n{scan}settle\ndump-painted {}\n", out.display())).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    c.arg("--no-render").arg("--size").arg("1280x800").arg("--script").arg(&sp).arg(&e.ws);
    c.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn")
        .env("HOME", e.root.join("home"))
        .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()));
    let o = common::output(&mut c);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
    // the side bar is the left 330 px below the title bar
    v.as_array().unwrap().iter().filter(|i| i["kind"] == "text" && i["x"].as_f64().unwrap() < 330.0 && i["y"].as_f64().unwrap() > 80.0).map(|i| i["text"].as_str().unwrap().to_string()).collect()
}

#[test]
fn the_customizations_view_cuts_long_text_with_an_ellipsis() {
    let e = env(false, "claude", json!([]));
    let t = painted_texts(&e, "workbench.view.agentCustomizations");
    let cut = |start: &str| t.iter().find(|x| x.starts_with(start)).unwrap_or_else(|| panic!("no text starting {start:?} in {t:?}")).clone();
    assert!(cut("Filter (e.g. github").ends_with('\u{2026}'), "the filter placeholder: {:?}", cut("Filter (e.g. github"));
    assert!(cut("Load this project's instructions").ends_with('\u{2026}'), "{:?}", cut("Load this project's instructions"));
    assert!(cut("Connections and").ends_with('\u{2026}'), "{:?}", cut("Connections and"));
    // text that fits is whole
    assert!(t.iter().any(|x| x == "Project customizations"), "{t:?}");
}

#[test]
fn the_vault_view_filter_placeholder_fits_or_is_cut_with_an_ellipsis() {
    let e = env(false, "claude", json!([]));
    let t = painted_texts(&e, "workbench.view.vault");
    let ph = t.iter().find(|x| x.starts_with("Filter (e.g.")).unwrap_or_else(|| panic!("no placeholder in {t:?}"));
    assert!(ph == "Filter (e.g. env:prod)" || ph.ends_with('\u{2026}'), "{ph:?}");
}

//! The app with Codex through the built-in bridge: a fake `codex` (the schema-shaped fake
//! `codex app-server`) on PATH is detected by Ferrum's program policy, started as `codex
//! app-server`, and its reply reaches the chat; with the hidden fallback setting the Node
//! adapter entry is used instead.

mod agent_env;

use agent_env::*;
use serde_json::json;

const FAKE_CODEX: &str = env!("CARGO_BIN_EXE_ferrum-fake-codex");

fn codex_on_path(e: &Env, script: serde_json::Value) {
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(FAKE_CODEX, bin.join("codex")).unwrap();
    std::fs::write(bin.join("codex.json"), script.to_string()).unwrap();
}

#[test]
fn codex_runs_through_the_built_in_bridge() {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "codex"}));
    codex_on_path(&e, json!({"turns": [[{"text": "Hello from the bridge"}]]}));
    let s = format!(
        "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/codex == \"ready\"\n\
         cmd workbench.action.chat.submit {{\"text\": \"hi\"}}\n{}{}",
        turn_done(0),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let conn = &a["agent"]["conns"][0];
    assert!(conn["transcript"].to_string().contains("Hello from the bridge"), "{conn}");
    assert_eq!(conn["mode"], "ask", "the asking mode: {conn}");
    assert!(a["agent"]["caps"]["codex"].as_str().unwrap().contains("mode Ask"), "{}", a["agent"]["caps"]);
}

#[test]
fn the_adapter_fallback_is_a_hidden_user_setting() {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "codex", "ferrum.agent.codex.transport": "acp-adapter"}));
    codex_on_path(&e, json!({}));
    let s = format!("cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/codex != \"detecting\"\n{}", dump(&e, "a.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    // the adapter (`codex-acp`) is not on PATH: its own install hint, not the bridge's
    assert_eq!(a["agent"]["availKind"]["codex"], "notInstalled", "{}", a["agent"]["avail"]);
    assert!(a["agent"]["avail"]["codex"].as_str().unwrap().contains("codex-acp"), "{}", a["agent"]["avail"]);
}

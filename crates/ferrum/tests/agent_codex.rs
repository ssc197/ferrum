//! The app with Codex through the built-in bridge: a fake `codex` (the schema-shaped fake
//! `codex app-server`) on PATH is detected by Ferrum's program policy, started as `codex
//! app-server`, and its reply reaches the chat; with the hidden fallback setting the Node
//! adapter entry is used instead.

mod fake_program;
#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::json;

const FAKE_CODEX: &str = env!("CARGO_BIN_EXE_ferrum-fake-codex");

fn codex_on_path(e: &Env, script: serde_json::Value) {
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    fake_program::install(FAKE_CODEX, bin.join("codex")).unwrap();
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
    assert!(a["agent"]["caps"]["codex"].as_str().unwrap().contains("mode Manual"), "{}", a["agent"]["caps"]);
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

// ------------------------------------------------------------------ lifecycle, native path

fn transcript(st: &serde_json::Value) -> String {
    st["agent"]["conns"][0]["transcript"].to_string()
}

fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z ") && !s.contains(") X "))
}

/// Spin (no sleep) until `pid` is gone or `ms` passed; true when gone.
fn gone_within(pid: u32, ms: u64) -> bool {
    let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    while std::time::Instant::now() < end {
        if !alive(pid) {
            return true;
        }
        std::thread::yield_now();
    }
    !alive(pid)
}

fn pid_after(text: &str, tag: &str) -> Option<u32> {
    let i = text.find(tag)? + tag.len();
    text[i..].chars().take_while(char::is_ascii_digit).collect::<String>().parse().ok()
}

/// The fake codex's pid and its detached grandchild's, then every one checked gone.
fn all_gone(st: &serde_json::Value) -> Vec<bool> {
    let tr = transcript(st);
    let pids: Vec<u32> = ["agentpid:", "detached:"].iter().map(|t| pid_after(&tr, t).unwrap_or_else(|| panic!("no {t} in {tr}"))).collect();
    let g = pids.iter().map(|p| gone_within(*p, 3000)).collect();
    for p in pids {
        let _ = std::process::Command::new("/bin/kill").arg("-9").arg(p.to_string()).stderr(std::process::Stdio::null()).status();
    }
    g
}

const OPEN_CODEX: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/codex == \"ready\"\ncmd workbench.action.chat.submit {\"text\": \"go\"}\nwait-for 15000 /agent/conns/0/transcript contains \"detached\"\n";

fn hung_codex() -> Env {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "codex"}));
    codex_on_path(&e, json!({"turns": [[{"pid": true}, {"spawn_detached": true}, {"hang": true}]]}));
    e
}

#[test]
fn codex_trust_revoked_stops_every_native_child() {
    let e = hung_codex();
    let s = format!("{OPEN_CODEX}{}cmd workbench.trust.set {{\"trusted\": false}}\nwait 2000\n", dump(&e, "b.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let g = all_gone(&state(&e, "b.json"));
    assert!(g.iter().all(|x| *x), "{g:?}");
}

#[test]
fn codex_folder_switch_stops_every_native_child() {
    let e = hung_codex();
    let b = e.root.join("other");
    std::fs::create_dir_all(&b).unwrap();
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &b, true).unwrap();
    let s = format!("{OPEN_CODEX}{}drop {}\nwait 2000\n", dump(&e, "b.json"), b.display());
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let g = all_gone(&state(&e, "b.json"));
    assert!(g.iter().all(|x| *x), "{g:?}");
}

#[test]
fn codex_quit_stops_every_native_child() {
    let e = hung_codex();
    let s = format!("{OPEN_CODEX}{}", dump(&e, "b.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let g = all_gone(&state(&e, "b.json"));
    assert!(g.iter().all(|x| *x), "{g:?}");
}

#[test]
fn codex_crashed_ferrum_takes_every_native_child_along() {
    let e = hung_codex();
    let s = format!("{OPEN_CODEX}{}crash\n", dump(&e, "b.json"));
    let _ = run(&e, &s, &[&p(&e.ws)]);
    let g = all_gone(&state(&e, "b.json"));
    assert!(g.iter().all(|x| *x), "{g:?}");
}

#[test]
fn codex_review_lists_an_unannounced_write() {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "codex"}));
    codex_on_path(&e, json!({"turns": [[{"write": {"path": "quiet.txt", "content": "changed\n"}}, {"text": "done"}]]}));
    std::fs::write(e.ws.join("quiet.txt"), "before\n").unwrap();
    let s = format!(
        "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/codex == \"ready\"\ncmd workbench.action.chat.submit {{\"text\": \"go\"}}\n{}wait-for 15000 /agent/conns/0/turns/0/scanned == true\ncmd agent.reviewLastTurn\nwait 300\n{}",
        turn_done(0),
        dump(&e, "end.json")
    );
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let a = &state(&e, "end.json")["agent"];
    let un = a["conns"][0]["turns"][0]["unannounced"].to_string();
    assert!(un.contains("quiet.txt") && un.contains("modified"), "{un}");
}

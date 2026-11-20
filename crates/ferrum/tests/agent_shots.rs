//! Screenshots of the agent UI (run manually; inspect the PNGs):
//! `FERRUM_SHOTS=/some/dir cargo test -p ferrum --test agent_shots -- --ignored`.

mod agent_env;

use agent_env::*;
use serde_json::json;

fn out_dir() -> std::path::PathBuf {
    let d = std::path::PathBuf::from(std::env::var("FERRUM_SHOTS").unwrap_or_else(|_| "/tmp/ferrum-agent-shots".into()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run_shots(e: &Env, script: &str, args: &[&str]) -> (i32, String) {
    let script_path = e.root.join("shots.txt");
    std::fs::write(&script_path, script).unwrap();
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--size").arg("1400x860").arg("--script").arg(&script_path).args(args).env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", e.root.join("state")).env("FERRUM_LOG", "warn").env("PATH", "/usr/bin:/bin");
    let o = cmd.output().unwrap();
    (o.status.code().unwrap_or(-1), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

fn turns() -> serde_json::Value {
    json!([[
        {"text": "I'll update the greeting in `src/main.rs` and check it compiles.\n\n```rust\nfn main() {\n    println!(\"hello, world\");\n}\n```\n"},
        {"thought": "The user wants a friendlier greeting; main.rs prints hello."},
        {"tool": {"id": "r1", "kind": "read", "title": "Read src/main.rs", "status": "completed", "locations": [{"path": "$ROOT/src/main.rs", "line": 1}]}},
        {"tool": {"id": "s1", "kind": "search", "title": "grep \"hello\"", "status": "completed"}},
        {"plan": [["Read main.rs", "completed"], ["Change the greeting", "in_progress"], ["Run cargo check", "pending"]]},
        {"tool": {"id": "t1", "kind": "edit", "title": "Edit src/main.rs", "status": "pending", "locations": [{"path": "$ROOT/src/main.rs", "line": 2}],
            "content": [{"type": "diff", "path": "$ROOT/src/main.rs", "oldText": "fn main() {\n    println!(\"hello\");\n}\n", "newText": "fn main() {\n    println!(\"hello, world\");\n}\n"}]}},
        {"permission": {"tool_id": "t1", "tool_call": {"kind": "edit", "title": "Edit src/main.rs"}, "then_write_disk": {"path": "$ROOT/src/main.rs", "content": "fn main() {\n    println!(\"hello, world\");\n}\n"}}},
        {"tool_update": {"id": "t1", "status": "completed"}},
        {"usage": {"used": 12000, "size": 200000}},
        {"sleep_ms": 400},
        {"text": "Updated the greeting. I did not run `cargo check`."}
    ], [
        {"sleep_ms": 300},
        {"text": "```rust\n    println!(\"hello, friend\");\n```"}
    ]])
}

#[test]
#[ignore]
fn screenshots() {
    let dir = out_dir();
    for theme in ["Default Dark Modern", "Default Light Modern"] {
        let tag = if theme.contains("Dark") { "dark" } else { "light" };
        let e = env_with(true, "claude", turns(), json!({"workbench.colorTheme": theme}));
        std::fs::create_dir_all(e.ws.join("src")).unwrap();
        std::fs::write(e.ws.join("src/main.rs"), "fn main() {\n    println!(\"hello\");\n}\n").unwrap();
        let shot = |n: &str| format!("shot {}\n", dir.join(format!("{n}-{tag}.png")).display());
        let s = format!(
            "{OPEN}{}type Make the greeting friendlier\nkey enter\nwait-for 15000 /agent/cards >= 1\nwait 300\n{}\
             cmd agent.showPermission {{\"id\": 1}}\nadvance 500\nkey tab\nkey enter\n{}wait 300\n{}\
             cmd agent.followInSideGroup\nwait 300\n{}\
             cmd agent.reviewLastTurn\nwait 300\n{}\
             cmd agent.followOff\ncmd workbench.action.focusActiveEditorGroup\nkey ctrl+home\nkey down\nkey ctrl+i\ntype Greet a friend\nkey enter\n\
             wait-for 15000 /agent/inline/hasProposal == true\n{}",
            shot("first-run"),
            shot("chat-permission"),
            turn_done(0),
            shot("chat-done"),
            shot("follow"),
            shot("review"),
            shot("inline"),
        );
        let (code, out) = run_shots(&e, &s, &[&p(&e.ws), &p(&e.ws.join("src/main.rs"))]);
        assert_eq!(code, 0, "{out}");
    }
    // first-run panel with nothing installed
    let e = env_with(true, "claude", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    let s = format!("cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code != \"detecting\"\nshot {}\n", dir.join("first-run-none-dark.png").display());
    let (code, out) = run_shots(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
}

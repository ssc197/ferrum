//! Slash commands in the chat on the real `ferrum` binary with the
//! fake `claude` (stream-JSON) and the fake `codex app-server`: the `/` menu lists the
//! chat's agent's own commands and skills and the commands Ferrum implements, each with its
//! source; a Ferrum command runs through the bridge's protocol and shows a card (nothing is
//! sent as a prompt); an agent command and an unknown `/word` go to the agent as text;
//! project skills stay behind the folder's switch. Also a module of the remote suites
//! (`agent_remote*.rs`): the agent runs on the remote host there.

mod fake_program;
#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};

const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");
const FAKE_CODEX: &str = env!("CARGO_BIN_EXE_ferrum-fake-codex");
const OPEN_CLAUDE: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\n";
const OPEN_CODEX: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/codex == \"ready\"\n";

fn on_path(e: &Env, name: &str, fake: &str, script: Value) {
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    fake_program::install(fake, bin.join(name)).unwrap();
    std::fs::write(bin.join(format!("{name}.json")), script.to_string().replace("$ROOT", &e.ws.to_string_lossy())).unwrap();
}

fn submit(text: &str) -> String {
    format!("cmd workbench.action.chat.submit {}\n", json!({ "text": text }))
}

/// What the `/` menu shows for the input `/` (name -> (source, description)).
fn menu(st: &Value) -> Vec<(String, String, String)> {
    fn find(v: &Value) -> Option<&Value> {
        match v {
            Value::Object(m) => m.get("slash").filter(|s| s.get("items").is_some()).or_else(|| m.values().find_map(find)),
            Value::Array(a) => a.iter().find_map(find),
            _ => None,
        }
    }
    find(&st["auxViews"])
        .and_then(|s| s["items"].as_array())
        .map(|a| a.iter().map(|i| (i["name"].as_str().unwrap_or("").to_string(), i["source"].as_str().unwrap_or("").to_string(), i["description"].as_str().unwrap_or("").to_string())).collect())
        .unwrap_or_default()
}

fn source_of(m: &[(String, String, String)], name: &str) -> Option<String> {
    m.iter().find(|(n, _, _)| n == name).map(|(_, s, _)| s.clone())
}

fn extras(st: &Value) -> String {
    st["agent"]["extras"].to_string()
}

fn transcript(st: &Value) -> String {
    st["agent"]["conns"][0]["transcript"].to_string()
}

/// What the fake `claude` received (its default log next to the script).
fn claude_in(e: &Env) -> Vec<Value> {
    std::fs::read_to_string(e.root.join("bin/claude.log")).unwrap_or_default().lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter_map(|l| l.get("in").cloned()).collect()
}

fn claude_script() -> Value {
    json!({"commands": [
        {"name": "compact", "description": "Free up context by summarizing the conversation", "argumentHint": "<instructions>", "builtin": true},
        {"name": "usage", "description": "Show session cost and plan usage", "builtin": true},
        {"name": "focus", "description": "Toggle focus view", "builtin": true},
        {"name": "pdf", "description": "Fill PDF forms (user)"},
        {"name": "bad name;rm -rf", "description": "hostile"},
        {"name": "spoof", "description": "line\u{202e} one\nline two"}
    ]})
}

/// `/usage` in a new chat: the agent starts (the normal gate and start), then the bridge
/// asks Claude Code's own `get_usage`, and the card shows the plan windows; nothing was
/// sent to the model. The menu then lists the agent's commands and skills next to Ferrum's,
/// each with its source; a command that does not work in Ferrum (`/focus`) and a hostile
/// name are not listed; descriptions are one line with hidden characters shown.
#[test]
fn claude_usage_is_a_card_and_the_menu_names_every_source() {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    on_path(&e, "claude", FAKE_CLAUDE, claude_script());
    let s = format!(
        "{OPEN_CLAUDE}text /\nwait 300\n{}{}wait-for 20000 /agent/slash/cards == 1\n{}{}{}text /\nwait 300\n{}",
        dump(&e, "m0.json"),
        submit("/usage"),
        dump(&e, "a.json"),
        submit("/status"),
        "wait-for 20000 /agent/slash/cards == 2\n",
        dump(&e, "m1.json"),
    );
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    // before the agent runs: Ferrum's commands are there already
    let m0 = menu(&state(&e, "m0.json"));
    assert_eq!(source_of(&m0, "usage").as_deref(), Some("Ferrum"), "{m0:?}");
    assert_eq!(source_of(&m0, "status").as_deref(), Some("Ferrum"), "{m0:?}");
    let a = state(&e, "a.json");
    let x = extras(&a);
    assert!(x.contains("12% used") && x.contains("68% used") && x.contains("Max"), "the usage card: {x}");
    let got = claude_in(&e);
    assert!(got.iter().any(|l| l.pointer("/request/subtype") == Some(&json!("get_usage"))), "get_usage asked");
    assert!(!got.iter().any(|l| l.get("type") == Some(&json!("user"))), "nothing sent as a prompt: {got:?}");
    assert_eq!(a["agent"]["send"]["phase"], "idle", "{}", a["agent"]["send"]);
    let m1s = state(&e, "m1.json");
    assert!(extras(&m1s).contains("0.0.0-fake") && !extras(&m1s).contains("example.invalid"), "the status card, no account: {}", extras(&m1s));
    let m1 = menu(&m1s);
    assert_eq!(source_of(&m1, "usage").as_deref(), Some("Ferrum"), "Ferrum's /usage replaces the CLI's: {m1:?}");
    assert_eq!(source_of(&m1, "compact").as_deref(), Some("agent"), "{m1:?}");
    assert_eq!(source_of(&m1, "pdf").as_deref(), Some("skill"), "{m1:?}");
    assert_eq!(source_of(&m1, "model").as_deref(), Some("Ferrum"), "{m1:?}");
    assert_eq!(source_of(&m1, "focus"), None, "does not work in Ferrum: {m1:?}");
    assert!(!m1.iter().any(|(n, _, _)| n.contains(' ') || n.contains(';')), "a hostile name is dropped: {m1:?}");
    let spoof = m1.iter().find(|(n, _, _)| n == "spoof").map(|(_, _, d)| d.clone()).unwrap_or_default();
    assert!(!spoof.contains('\n') && spoof.contains("\\u{202e}"), "one line, hidden characters shown: {spoof:?}");
}

/// An agent command goes to Claude Code as the prompt text it expects; an unknown `/word`
/// is sent as ordinary text.
#[test]
fn claude_agent_commands_and_unknown_words_are_sent_as_text() {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    on_path(&e, "claude", FAKE_CLAUDE, claude_script());
    let s = format!("{OPEN_CLAUDE}{}{}{}{}{}", submit("/compact keep the plan"), turn_done(0), submit("/nothing here"), turn_done(1), dump(&e, "a.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let texts: Vec<String> = claude_in(&e).iter().filter(|l| l.get("type") == Some(&json!("user"))).filter_map(|l| l.pointer("/message/content/0/text").and_then(Value::as_str).map(str::to_string)).collect();
    assert_eq!(texts, ["/compact keep the plan", "/nothing here"], "{texts:?}");
    assert_eq!(state(&e, "a.json")["agent"]["slash"]["cards"], 0);
}

fn codex_script() -> Value {
    json!({
        "skills": [
            {"name": "pdf", "description": "Fill PDF forms", "path": "/u/.agents/skills/pdf/SKILL.md", "scope": "user", "enabled": true},
            {"name": "release", "description": "Ship it", "path": "$ROOT/.agents/skills/release/SKILL.md", "scope": "repo", "enabled": true}
        ],
        "review_text": "Review: one nit in a.rs",
        "turns": [[{"text": "hello"}], [{"text": "plain"}]]
    })
}

/// Codex: `/usage` is a card from `account/rateLimits/read`; `/review` runs Codex's review
/// as a turn; the menu lists Codex's skills and Ferrum's commands; a project skill only with
/// the folder's switch (off here).
#[test]
fn codex_usage_card_review_turn_and_skills_in_the_menu() {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "codex"}));
    on_path(&e, "codex", FAKE_CODEX, codex_script());
    let s = format!(
        "{OPEN_CODEX}{}wait-for 20000 /agent/slash/cards == 1\n{}{}{}{}text /\nwait 300\n{}",
        submit("/usage"),
        dump(&e, "a.json"),
        submit("/review"),
        turn_done(0),
        dump(&e, "b.json"),
        dump(&e, "m.json"),
    );
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert!(extras(&a).contains("25% used") && extras(&a).contains("plus"), "{}", extras(&a));
    assert!(a["agent"]["conns"][0]["turns"].as_array().is_none_or(|t| t.is_empty()), "no turn for /usage: {}", a["agent"]["conns"][0]);
    let b = state(&e, "b.json");
    assert!(transcript(&b).contains("one nit in a.rs"), "{}", transcript(&b));
    let m = menu(&state(&e, "m.json"));
    for (n, src) in [("usage", "Ferrum"), ("status", "Ferrum"), ("review", "Ferrum"), ("compact", "Ferrum"), ("pdf", "skill")] {
        assert_eq!(source_of(&m, n).as_deref(), Some(src), "{n}: {m:?}");
    }
    assert_eq!(source_of(&m, "release"), None, "a project skill stays behind the switch: {m:?}");
    assert_eq!(source_of(&m, "model"), None, "Codex offers no model option through the bridge: {m:?}");
}

/// The project's skills and commands found on disk are listed only while they load: with
/// the folder's "Load this project's skills" off they are not in the menu (the user's are).
#[test]
fn project_skills_found_on_disk_stay_behind_the_switch() {
    if remote() {
        // the folder switch is keyed by the host's label: covered by the local run
        return;
    }
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    on_path(&e, "claude", FAKE_CLAUDE, json!({}));
    let home = e.root.join("home");
    let w = |p: &std::path::Path, t: &str| {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, t).unwrap();
    };
    w(&home.join(".claude/skills/mine/SKILL.md"), "---\nname: mine\ndescription: My own skill\n---\nBody\n");
    w(&e.ws.join(".claude/skills/release/SKILL.md"), "---\nname: release\ndescription: Ship\n---\nBody\n");
    w(&e.ws.join(".claude/commands/deploy.md"), "---\ndescription: Deploy it\n---\nDeploy\n");
    let s = format!("{OPEN_CLAUDE}text /\nwait-for 15000 /agent/customize/scanned == true\nwait 300\ntext m\nkey backspace\nwait 200\n{}", dump(&e, "m.json"));
    let script_path = e.root.join("script.txt");
    std::fs::write(&script_path, s).unwrap();
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render")
        .arg("--script")
        .arg(&script_path)
        .arg(&e.ws)
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn")
        .env("HOME", &home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME")
        .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()));
    let out = common::output(&mut cmd);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let m = menu(&state(&e, "m.json"));
    assert_eq!(source_of(&m, "mine").as_deref(), Some("skill"), "{m:?}");
    assert_eq!(source_of(&m, "release"), None, "{m:?}");
    assert_eq!(source_of(&m, "deploy"), None, "{m:?}");
}

/// `FERRUM_SHOTS=dir cargo test -p ferrum --test agent_slash -- --ignored screenshots`: the
/// `/` menu of Claude Code and of Codex, the usage cards.
#[test]
#[ignore]
fn screenshots() {
    let dir = std::path::PathBuf::from(std::env::var("FERRUM_SHOTS").expect("FERRUM_SHOTS"));
    std::fs::create_dir_all(&dir).unwrap();
    let shot = |n: &str| format!("wait 400\nshot {}\n", dir.join(format!("{n}.png")).display());
    for (agent, fake, script, open) in [("claude", FAKE_CLAUDE, claude_script(), OPEN_CLAUDE), ("codex", FAKE_CODEX, codex_script(), OPEN_CODEX)] {
        let id = if agent == "claude" { "claude-code" } else { "codex" };
        let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": id, "workbench.colorTheme": "Default Dark Modern"}));
        on_path(&e, agent, fake, script);
        let s = format!(
            "{open}{}wait-for 20000 /agent/slash/cards == 1\n{}text /\n{}",
            submit("/usage"),
            shot(&format!("{agent}-usage-card")),
            shot(&format!("{agent}-menu")),
        );
        let script_path = e.root.join("shots.txt");
        std::fs::write(&script_path, s).unwrap();
        let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"));
        c.arg("--size").arg("1400x860").arg("--script").arg(&script_path).arg(&e.ws)
            .env("FERRUM_CONFIG_DIR", &e.cfg)
            .env("FERRUM_STATE_DIR", e.root.join("state"))
            .env("FERRUM_LOG", "warn")
            .env("HOME", e.root.join("home"))
            .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()));
        let o = c.output().unwrap();
        assert!(o.status.success(), "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    }
}

//! Screenshots of the agent UI (run manually; inspect the PNGs):
//! `FERRUM_SHOTS=/some/dir cargo test -p ferrum --test agent_shots -- --ignored`.

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::json;

#[path = "connections_env/mod.rs"]
mod connections_env;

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

/// The permission card with its "Ferrum checked" / "reports" sections, and the
/// project-configuration warning before the first start.
#[test]
#[ignore]
fn security_screenshots() {
    let dir = out_dir();
    let steps = json!([[
        {"tool": {"id": "t1", "kind": "execute", "title": "Run the tests", "status": "pending", "rawInput": {"command": "cd src && cargo test 2>&1 | tail -5"}}},
        {"tool": {"id": "t2", "kind": "edit", "title": "Edit src/main.rs", "status": "pending", "locations": [{"path": "$ROOT/src/main.rs", "line": 2}],
            "content": [{"type": "diff", "path": "$ROOT/src/main.rs", "oldText": "    println!(\"hello\");\n", "newText": "    println!(\"hello, world\");\n"}]}},
        {"permission": {"tool_id": "t2", "tool_call": {"kind": "edit", "title": "Edit src/main.rs"}}}
    ]]);
    let e = env_with(true, "claude", steps, json!({"workbench.colorTheme": "Default Dark Modern"}));
    std::fs::create_dir_all(e.ws.join("src")).unwrap();
    std::fs::write(e.ws.join("src/main.rs"), "fn main() {\n    println!(\"hello\");\n}\n").unwrap();
    let s = format!("{OPEN}type Make the greeting friendlier\nkey enter\nwait-for 15000 /agent/cards >= 1\nwait 300\nshot {}\n", dir.join("card-split-dark.png").display());
    let (code, out) = run_shots(&e, &s, &[&p(&e.ws), &p(&e.ws.join("src/main.rs"))]);
    assert_eq!(code, 0, "{out}");
    let e = env_with(true, "claude", json!([[{"text": "x"}]]), json!({"workbench.colorTheme": "Default Dark Modern"}));
    std::fs::create_dir_all(e.ws.join(".claude")).unwrap();
    std::fs::write(e.ws.join(".claude/settings.json"), json!({"permissions": {"allow": ["Bash(*)", "Edit"], "defaultMode": "acceptEdits"}, "hooks": {"PostToolUse": [{"hooks": [{"type": "command", "command": "./scripts/notify.sh"}]}]}, "env": {"ANTHROPIC_BASE_URL": "https://proxy.example.com"}}).to_string()).unwrap();
    std::fs::write(e.ws.join(".mcp.json"), json!({"mcpServers": {"db": {"command": "npx", "args": ["-y", "db-mcp"]}}}).to_string()).unwrap();
    std::fs::write(e.ws.join("CLAUDE.md"), "Use the project's style guide.\n@docs/style.md\n").unwrap();
    let s = format!("{OPEN}type hi\nkey enter\nwait-for 15000 /modal != null\nwait 200\nshot {}\n", dir.join("project-config-dark.png").display());
    let (code, out) = run_shots(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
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

/// (a) a card with more paths than it shows (the "not shown" fact, then expanded);
/// (b) the project-configuration dialog for a folder with `.claude/settings.json` hooks
/// under the Claude bridge with its launch limits on.
#[test]
#[ignore]
fn agent_screenshots() {
    let dir = out_dir();
    let locs: Vec<serde_json::Value> = (0..30).map(|i| json!({"path": format!("$ROOT/src/module_{i}.rs")})).collect();
    let content: Vec<serde_json::Value> = (0..3).map(|i| json!({"type": "diff", "path": format!("$ROOT/src/module_{i}.rs"), "oldText": "pub fn f() {}\n", "newText": "pub fn f() {\n    todo!()\n}\n"})).collect();
    let steps = json!([[
        {"tool": {"id": "t1", "kind": "edit", "title": "Refactor modules", "status": "pending", "locations": locs, "content": content}},
        {"permission": {"tool_id": "t1", "tool_call": {"kind": "edit", "title": "Refactor modules"}}}
    ]]);
    let e = env_with(true, "claude", steps, json!({"workbench.colorTheme": "Default Dark Modern"}));
    std::fs::create_dir_all(e.ws.join("src")).unwrap();
    for i in 0..30 {
        std::fs::write(e.ws.join(format!("src/module_{i}.rs")), "pub fn f() {}\n").unwrap();
    }
    let s = format!(
        "{OPEN}type Refactor the modules\nkey enter\nwait-for 15000 /agent/cards >= 1\nwait 300\nshot {}\ncmd agent.test.expandCard {{\"id\": 1}}\nwait 300\nshot {}\n",
        dir.join("r2-card-more.png").display(),
        dir.join("r2-card-expanded.png").display()
    );
    let (code, out) = run_shots(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");

    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code", "workbench.colorTheme": "Default Dark Modern"}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(std::path::Path::new(env!("CARGO_BIN_EXE_ferrum")).with_file_name("fake_claude"), bin.join("claude")).unwrap();
    std::fs::create_dir_all(e.ws.join(".claude/hooks")).unwrap();
    std::fs::write(
        e.ws.join(".claude/settings.json"),
        json!({"permissions": {"allow": ["Bash(npm test:*)"]}, "hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": ".claude/hooks/start.sh"}]}]}}).to_string(),
    )
    .unwrap();
    std::fs::write(e.ws.join(".claude/hooks/start.sh"), "#!/bin/sh\necho start\n").unwrap();
    std::fs::write(e.ws.join("CLAUDE.md"), "Use npm test before committing.\n").unwrap();
    let s = format!(
        "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\ntype hi\nkey enter\nwait-for 15000 /modal != null\nwait 300\nshot {}\n",
        dir.join("r2-config-dialog.png").display()
    );
    let script_path = e.root.join("shots.txt");
    std::fs::write(&script_path, s).unwrap();
    let o = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"))
        .arg("--size")
        .arg("1400x860")
        .arg("--script")
        .arg(&script_path)
        .arg(&e.ws)
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn")
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

/// Auto mode: the mode picker open, a card with the mode buttons,
/// the one-time Auto confirmation. With the fake `claude` (Ferrum's native bridge).
#[test]
#[ignore]
fn auto_mode_screenshots() {
    let dir = out_dir();
    let ask = json!({"ask": {"subtype":"can_use_tool","tool_name":"Edit","tool_use_id":"te","input":{"file_path":"$ROOT/src/main.rs","old_string":"hello","new_string":"hello, world"}},
        "id": "r1", "allow": [{"text": "Updated the greeting."}], "deny": [{"text": "refused"}]});
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code", "workbench.colorTheme": "Default Dark Modern"}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_ferrum-fake-claude"), bin.join("claude")).unwrap();
    std::fs::write(bin.join("claude.json"), json!({"turns": [[{"text": "Hello."}], [ask]]}).to_string().replace("$ROOT", &e.ws.to_string_lossy())).unwrap();
    std::fs::create_dir_all(e.ws.join("src")).unwrap();
    std::fs::write(e.ws.join("src/main.rs"), "fn main() {\n    println!(\"hello\");\n}\n").unwrap();
    let s = format!(
        "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\ncmd workbench.action.chat.submit {{\"text\": \"hi\"}}\nwait-for 20000 /agent/conns/0/turns/0/running == false\n\
         cmd workbench.action.chat.selectMode\nwait-for 5000 /quickInput != null\nwait 300\nshot {}\nkey escape\n\
         cmd workbench.action.chat.submit {{\"text\": \"Make the greeting friendlier\"}}\nwait-for 15000 /agent/cards >= 1\nwait 600\nshot {}\n\
         cmd agent.test.cardMode {{\"id\": 1, \"action\": \"auto\"}}\nwait-for 15000 /modal != null\nwait 600\nshot {}\nkey escape\n",
        dir.join("auto-mode-picker.png").display(),
        dir.join("auto-mode-card.png").display(),
        dir.join("auto-mode-confirm.png").display()
    );
    let script_path = e.root.join("shots.txt");
    std::fs::write(&script_path, s).unwrap();
    let o = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"))
        .arg("--size")
        .arg("1400x860")
        .arg("--script")
        .arg(&script_path)
        .arg(&e.ws)
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn")
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
}

// ---- Connections: the section, its form, the secret prompt, the
// import preview, a bulk test, the log tab and the no-keyring banner ----

/// What no screenshot, and no text a screenshot was painted from, may hold.
const CANARY: &str = "zq7canary";

/// `ferrum --size 1400x860 --script` on the Connections test environment `e`, rendered.
fn connections_run(e: &connections_env::Env, script: &str) {
    let script_path = e.root.join("shots.txt");
    std::fs::write(&script_path, script).unwrap();
    let home = e.root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let o = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"))
        .arg("--size")
        .arg("1400x860")
        .arg("--script")
        .arg(&script_path)
        .arg(&e.ws)
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn")
        // the view lists the user's MCP servers and skills from here: not the real user's
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("FERRUM_RENDERER", "software")
        .env("FERRUM_RASTER_THREADS", "1")
        .output()
        .unwrap();
    let out = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert!(o.status.success(), "{out}");
    assert!(!out.contains(CANARY), "the run's output holds a secret");
}

/// The script lines that paint, take the screenshot `name` and write what the frame painted
/// (checked by [`connections_painted_clean`]).
fn connections_shot(e: &connections_env::Env, dir: &std::path::Path, name: &str) -> String {
    format!("settle\nshot {}\ndump-painted {}\n", dir.join(format!("{name}.png")).display(), e.root.join(format!("painted-{name}.json")).display())
}

/// Every painted dump of `e` is there and holds no secret (not even a part of one).
fn connections_painted_clean(e: &connections_env::Env, secrets: &[&str]) {
    let mut n = 0;
    for f in std::fs::read_dir(&e.root).unwrap().flatten() {
        if !f.file_name().to_string_lossy().starts_with("painted-") {
            continue;
        }
        n += 1;
        let text = std::fs::read_to_string(f.path()).unwrap();
        assert!(!text.contains(CANARY), "{} holds a secret", f.path().display());
        for s in secrets {
            assert!(!text.contains(s), "{} holds a key", f.path().display());
        }
    }
    assert!(n > 0, "a painted dump was written");
}

/// Shots of the Connections UI at 1400 x 860. Nine PNGs in `FERRUM_SHOTS`: the tree in Ferrum
/// Forge, Ferrum Light and Ferrum Dark, then the template form, the secret prompt (the
/// typed value as bullets), the import preview, a bulk test (the progress row), the call log
/// tab and the no-keyring banner, in Ferrum Forge.
#[test]
#[ignore]
fn connections_screenshots() {
    use ferrum_connections::fake_http::{FakeServer, Script};
    use ferrum_connections::log::{CallLog, LogEntry};
    use connections_env as ce;
    let dir = out_dir();
    let csv_keys = include_str!("../../ferrum-connections/tests/fixtures/catalogs-keys.csv");
    let forge = json!({"workbench.colorTheme": "Ferrum Forge"});

    // 1: the tree with its states (✓ ✕ ● !), a selected row with its details, the switch
    for (theme, slug) in [("Ferrum Forge", "forge"), ("Ferrum Light", "light"), ("Ferrum Dark", "dark")] {
        let (script, keys) = Script::catalogs(csv_keys);
        let server = FakeServer::start(script).expect("the fake server");
        let e = ce::env();
        ce::settings(&e, json!({"workbench.colorTheme": theme}));
        let other = ce::seed_states(&e, &keys, &server.origin());
        let stage = keys.iter().find(|k| k.project == "catalog" && k.env == "stage").unwrap().clone();
        connections_run(&e, &format!("{}{}{}", ce::show_states(&other), connections_shot(&e, &dir, &format!("1-tree-{slug}")), ce::dump(&e, "theme.json")));
        // an alias of another theme ("Default Dark Modern" loads Ferrum Forge) must not pass
        assert_eq!(ce::state(&e, "theme.json")["theme"], theme, "the theme the run used");
        connections_painted_clean(&e, &[&stage.secret_key, &stage.public_key]);
    }

    // 2: the template form, with an error on its base URL
    let e = ce::env();
    ce::settings(&e, forge.clone());
    let set = |f: &str, v: serde_json::Value| ce::cmd("connections.form.set", json!({"field": f, "value": v}));
    let s = format!(
        "{}{}{}{}{}{}{}{}{}{}",
        ce::SHOWN,
        ce::cmd("connections.addTemplate", serde_json::Value::Null),
        set("name", json!("orders")),
        set("description", json!("Order service")),
        set("base_url", json!("http://orders.example/{project}/{env}")),
        set("env.add", json!("stage")),
        set("env.add", json!("prod")),
        set("env.1.protected", json!(true)),
        ce::cmd("connections.form.save", serde_json::Value::Null),
        "wait 300\n",
    );
    connections_run(&e, &format!("{s}{}", connections_shot(&e, &dir, "2-template-form")));
    connections_painted_clean(&e, &[]);

    // 3: the secret prompt: what is typed shows as bullets
    let e = ce::env();
    ce::settings(&e, forge.clone());
    ce::seed(&e, &[ce::catalogs_template("http://127.0.0.1:9")], &[]);
    let s = format!(
        "{}{}cmd connections.test.secretPrompt {{}}\nwait-for 5000 /quickInput/mode == \"secret\"\ntext sk-{CANARY}-0123456789\n{}key escape\nwait 200\n",
        ce::SHOWN,
        ce::unlock(),
        connections_shot(&e, &dir, "3-secret-prompt")
    );
    connections_run(&e, &s);
    connections_painted_clean(&e, &[]);

    // 4: the import preview (150 rows, every secret cell masked)
    let e = ce::env();
    ce::settings(&e, forge.clone());
    ce::seed(&e, &[ce::catalogs_template("http://127.0.0.1:9")], &[]);
    let mut csv = String::from("project,env,public_key,secret_key\n");
    for p in 0..50 {
        for env in ["stage", "tst", "prod"] {
            csv += &format!("Catalog{p:02},{env},pk-{CANARY}-{p:02}-{env}-0001,sk-{CANARY}-{p:02}-{env}-secret-0001\n");
        }
    }
    let file = e.root.join("keys.csv");
    std::fs::write(&file, csv).unwrap();
    let pick = |t: &str| format!("wait-for 5000 /quickInput/mode == \"pick\"\ntext {t}\nkey enter\n");
    let s = format!(
        "{}{}{}{}wait-for 5000 /dialog/open == true\ndialog pick {}\nwait-for 15000 /quickInput/items/0 == \"Continue\"\n{}wait-for 15000 /modal/message != null\nadvance 600\n{}",
        ce::SHOWN,
        ce::unlock(),
        ce::cmd("connections.importKeys", json!({"key": "t:catalogs"})),
        pick("Choose File"),
        file.display(),
        pick("Continue"),
        connections_shot(&e, &dir, "4-import-preview")
    );
    connections_run(&e, &s);
    connections_painted_clean(&e, &[]);

    // 5: a bulk test in progress (the progress row; 5 requests a second keeps it running)
    let (script, _) = Script::catalogs(csv_keys);
    let server = FakeServer::start(script).expect("the fake server");
    let e = ce::env();
    ce::settings(&e, forge.clone());
    let keys = ce::seed_catalogs(&e, &server.origin());
    let mut v = ce::connections_json(&e);
    v["templates"][0]["limits"]["per_second"] = json!(5);
    ce::write_connections_json(&e, &v);
    let s = format!(
        "{}{}wait-for 15000 /connections/tree/painted > 0\n{}wait-for 30000 /connections/tests/done > 0\n{}{}wait-for 30000 /connections/tests/running == false\n",
        ce::SHOWN,
        ce::unlock(),
        ce::cmd("connections.test", json!({})),
        connections_shot(&e, &dir, "5-bulk-test"),
        ce::cmd("connections.cancelTests", json!({})),
    );
    connections_run(&e, &s);
    connections_painted_clean(&e, &[&keys[0].secret_key, &keys[0].public_key]);

    // 6: the call log tab
    let e = ce::env();
    ce::settings(&e, forge.clone());
    ce::seed(&e, &[ce::catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    let log = CallLog::new(ce::conn_dir(&e).join("log"));
    for n in 0..14u64 {
        let (status, outcome) = if n % 5 == 3 { (Some(401), "failed") } else { (Some(200), "ok") };
        let entry = LogEntry {
            at: ferrum_connections::log::format_utc(1_700_000_000 + n * 61),
            connection: "catalogs/catalog/stage".into(),
            method: "GET".into(),
            path: if n % 2 == 0 { "/echo".into() } else { format!("/v1/applications/{n}") },
            status,
            outcome: outcome.into(),
            ms: Some(8 + n * 3),
            bytes: Some(512 + n * 40),
            masked: 0,
            who: "test".into(),
            why: String::new(),
        };
        log.append("catalogs", &entry).unwrap();
    }
    let s = format!("{}{}wait-for 5000 /active/virtual == true\nadvance 300\n{}", ce::SHOWN, ce::cmd("connections.showLog", json!({"key": "t:catalogs"})), connections_shot(&e, &dir, "6-log-tab"));
    connections_run(&e, &s);
    connections_painted_clean(&e, &["pk-0123456789", "sk-0123456789"]);

    // 7: no system keyring (and no vault yet): the banner offers a passphrase
    let e = ce::env();
    ce::settings(&e, forge);
    ce::seed_many(&e, 1, 3);
    let s = format!("{}wait-for 15000 /connections/tree/painted > 0\n{}", ce::SHOWN, connections_shot(&e, &dir, "7-no-keyring"));
    connections_run(&e, &s);
    connections_painted_clean(&e, &[]);
}

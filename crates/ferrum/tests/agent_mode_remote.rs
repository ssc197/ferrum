//! Agent Mode: remote projects,
//! the Projects page, the remote `@`, and where chats without a project run.
//!
//! Remote hosts are the direct test host (`test+Ubuntu`: `ferrum-server` started as a child
//! process, every remote code path but `wsl.exe`), labelled "WSL: Ubuntu". The server
//! inherits the client's environment: its "distribution user" has the home `home` (its login
//! shell reads `home/.profile`, so its `PATH` can differ from the editor's), and both sides
//! see the same disk. The scratch-host cases tell "installed on this machine" from
//! "installed in WSL" by the two `PATH`s: the editor's `bin` and the distribution's `wslbin`.
#![cfg(target_os = "linux")]

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");
const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"go\"}\n";
const OPEN_CLAUDE: &str = "cmd workbench.action.chat.open\nwait-for 30000 /agent/availKind/claude-code == \"ready\"\n";
const SESSION: &str = "77777777-7777-4777-8777-777777777777";
const NEW_NO_PROJECT: &str = "cmd ferrum.agentMode.newChatNoProject\n";

fn transcript(st: &Value) -> String {
    st["agent"]["conns"][0]["transcript"].to_string()
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_millis() as i64
}

/// The fake `claude` in `dir` (a private bin directory) playing `script`.
fn claude_in(dir: &Path, script: &Value) {
    std::fs::create_dir_all(dir).unwrap();
    let _ = std::os::unix::fs::symlink(FAKE_CLAUDE, dir.join("claude"));
    std::fs::write(dir.join("claude.json"), script.to_string()).unwrap();
}

fn env_claude(trusted: bool, script: Value) -> Env {
    let e = env_with(trusted, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    claude_in(&e.root.join("bin"), &script);
    // the remote host's trust record (`test+Ubuntu:<path>`)
    let key = format!("test+Ubuntu:{}", e.ws.display());
    ferrum::trust::record_key_to(&e.cfg.join("workspace-trust.json"), &key, ferrum::trust::identity_full(&e.ws), trusted, None).unwrap();
    std::fs::create_dir_all(e.root.join("home")).unwrap();
    e
}

/// `--agent --remote test+direct:Ubuntu <ws>`: the chat works and the agent runs on the
/// host; neither the window nor the server starts a tree, finder or git service; a turn's
/// Review lists its files; a dropped link shows the unavailable state with the host's name.
#[test]
fn a_remote_project_in_agent_mode_runs_the_agent_there_with_dormant_services_on_both_sides() {
    let e = env_claude(true, json!({"turns": [[{"parent": true}, {"pwd": true}, {"write": {"path": "notes.md", "content": "remote notes\n"}}, {"text": "done remotely"}]]}));
    std::fs::write(e.ws.join("main.rs"), "fn main() {}\n").unwrap();
    let s = format!(
        "{OPEN_CLAUDE}{SUBMIT}{}wait-for 20000 /agent/conns/0/turns/0/scanned == true\ncmd agent.reviewLastTurn\nwait 300\nsettle\n{}cmd workbench.test.remote.kill\nwait-for 15000 /remote/state == \"disconnected\"\nwait 300\n{}",
        turn_done(0),
        dump(&e, "a.json"),
        dump(&e, "gone.json")
    );
    let (code, out) = run_remote(&e, &s, &["--agent", &p(&e.ws)], &[]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["mode"], "agent");
    let svc = &a["agentMode"]["services"];
    for k in ["tree", "finder", "git"] {
        assert_eq!(svc[k], "dormant", "{k}: {svc}");
    }
    assert_eq!(a["agentMode"]["project"]["host"], "WSL: Ubuntu", "{}", a["agentMode"]["project"]);
    let tr = transcript(&a);
    assert!(tr.contains("parent:ferrum-server") && tr.contains(&format!("cwd:{}", e.ws.display())) && tr.contains("done remotely"), "{tr}");
    let files = a["agent"]["review"].to_string();
    assert!(files.contains("notes.md"), "Review lists the turn's file: {}", a["agent"]["review"]);
    // the server started no service of the folder (its threads by name)
    let threads: Vec<String> = a["remote"]["serverThreads"].as_array().unwrap_or_else(|| panic!("{}", a["remote"])).iter().filter_map(|t| t.as_str().map(String::from)).collect();
    assert!(threads.iter().any(|t| t.starts_with("ferrum-agent")) || threads.len() > 2, "the server runs: {threads:?}");
    for bad in ["ferrum-finder", "ferrum-git", "ferrum-tree-loa", "ferrum-search"] {
        assert!(!threads.iter().any(|t| t.starts_with(bad)), "no {bad}* thread on the server: {threads:?}");
    }
    let g = state(&e, "gone.json");
    assert_eq!(g["agent"]["remote"]["unavailableKind"], "remoteOffline", "{}", g["agent"]["remote"]);
    assert_eq!(g["agentMode"]["project"]["host"], "WSL: Ubuntu", "the host tag stays");
    assert_eq!(g["mode"], "agent");
}

/// The fixture index: a chat of the remote project (its Claude Code session in the
/// distribution user's store) and one of a local project.
fn remote_fixture(e: &Env, local: &Path) {
    let day = 86_400_000;
    let entry = |folder: &str, id: &str, title: &str, age: i64| json!({"folder": folder, "agent": "claude-code", "id": id, "title": title, "created": now_ms() - age, "updated": now_ms() - age, "messages": 2});
    let rkey = format!("WSL: Ubuntu:{}", e.ws.display());
    let ix = json!({"version": 1, "entries": [
        entry(&p(local), "11111111-1111-4111-8111-111111111111", "Local work", 60_000),
        entry(&rkey, SESSION, "Remote work", day),
    ], "hidden": [], "cleared": {}, "open": {}});
    std::fs::create_dir_all(e.root.join("state")).unwrap();
    std::fs::write(e.root.join("state/chat-history.json"), ix.to_string()).unwrap();
    let enc: String = e.ws.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let dir = e.root.join("home/.claude/projects").join(enc);
    std::fs::create_dir_all(&dir).unwrap();
    let f = e.ws.to_string_lossy();
    let mut s = json!({"type": "user", "cwd": f, "sessionId": SESSION, "timestamp": "2026-11-01T10:00:00.000Z", "message": {"role": "user", "content": "work on the remote"}}).to_string() + "\n";
    s += &(json!({"type": "assistant", "cwd": f, "sessionId": SESSION, "message": {"role": "assistant", "content": [{"type": "text", "text": "Answer from the remote"}]}}).to_string() + "\n");
    std::fs::write(dir.join(format!("{SESSION}.jsonl")), s).unwrap();
}

/// An Agent Mode window started on this machine (no `--remote`), able to reach the direct
/// test host (`FERRUM_TEST_SERVER`), with the temporary HOME of both sides.
fn run_local_agent(e: &Env, script: &str, args: &[&str], extra: &[(&str, &str)]) -> (i32, String) {
    let script_path = e.root.join("script.txt");
    std::fs::write(&script_path, script).unwrap();
    std::fs::create_dir_all(e.root.join("home")).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render")
        .arg("--script")
        .arg(&script_path)
        .arg("--agent")
        .args(args)
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_SCRATCH_DIR", e.root.join("scratch"))
        .env("FERRUM_TEST_SERVER", server_bin())
        .env("FERRUM_LOG", "warn")
        .env("HOME", e.root.join("home"))
        .env("SHELL", "/bin/sh")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env("XDG_DATA_HOME", e.root.join("xdg"))
        .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()));
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let out = common::output(&mut cmd);
    (out.status.code().unwrap_or(-1), format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

/// A remote chat picked in the nav while a local project is open: the host switch (the
/// folder opens light on the remote host), the chat's transcript from the store THERE,
/// nothing started; the next message resumes it on the host with `--resume <id>`.
#[test]
fn a_remote_chat_picked_in_the_nav_switches_host_and_resumes_there() {
    let e = env_claude(true, json!({"turns": [[{"parent": true}, {"pwd": true}, {"text": "Resumed remotely"}]]}));
    let local = e.root.join("local");
    std::fs::create_dir_all(&local).unwrap();
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &local, true).unwrap();
    remote_fixture(&e, &local);
    let rkey = format!("WSL: Ubuntu:{}", e.ws.display());
    let open = json!({"do": "open", "folder": rkey, "agent": "claude-code", "id": SESSION});
    let s = format!(
        "settle\n{}cmd ferrum.agentMode.chatAction {open}\nwait-for 30000 /remote/state == \"connected\"\nwait-for 30000 /agent/history/restored/id == \"{SESSION}\"\nsettle\n{}\
         wait-for 30000 /agent/availKind/claude-code == \"ready\"\ncmd workbench.action.chat.submit {{\"text\": \"go on\"}}\n{}{}",
        dump(&e, "local.json"),
        dump(&e, "switched.json"),
        turn_done(0),
        dump(&e, "resumed.json")
    );
    let (code, out) = run_local_agent(&e, &s, &[&p(&local)], &[]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "local.json")["agentMode"]["project"]["root"], p(&local));
    let sw = state(&e, "switched.json");
    assert_eq!(sw["mode"], "agent");
    assert_eq!(sw["agentMode"]["project"]["root"], p(&e.ws), "{}", sw["agentMode"]["project"]);
    assert_eq!(sw["agentMode"]["project"]["host"], "WSL: Ubuntu");
    for k in ["tree", "finder", "git"] {
        assert_eq!(sw["agentMode"]["services"][k], "dormant", "{k}");
    }
    assert!(sw["agent"]["history"]["restored"]["transcript"].to_string().contains("work on the remote"), "{}", sw["agent"]["history"]["restored"]);
    assert_eq!(sw["agent"]["conns"].as_array().map(Vec::len), Some(0), "nothing started");
    let log = std::fs::read_to_string(e.root.join("bin/claude.log")).unwrap_or_default();
    let spawn = log.lines().find(|l| l.contains("stream-json")).unwrap_or_default();
    assert!(spawn.contains(&format!("\"--resume\",\"{SESSION}\"")), "{log}");
    let tr = transcript(&state(&e, "resumed.json"));
    assert!(tr.contains("parent:ferrum-server") && tr.contains(&format!("cwd:{}", e.ws.display())), "resumed on the host, in the folder: {tr}");
}

/// `@` in a remote project: the server lists the folder (`AgentPaths`) with the fuzzy
/// matcher; the window's finder stays dormant. An older server (without `agent-paths`):
/// the files the chat named, and the reconnect line.
#[test]
fn remote_at_mentions_come_from_the_server_and_an_old_server_says_to_reconnect() {
    for old in [false, true] {
        let e = env_claude(true, json!({"turns": []}));
        std::fs::create_dir_all(e.ws.join("src/deep")).unwrap();
        for f in ["src/main.rs", "src/deep/maintain.rs", "README.md"] {
            std::fs::write(e.ws.join(f), "x\n").unwrap();
        }
        let wait = if old { "wait 800\n".to_string() } else { "wait-for 15000 /agentMode/attach/answered == \"\"\n".to_string() };
        let typed = if old { String::new() } else { // The whole list comes once and the pick narrows it itself, so there is
            // no answer for "mainrs" to wait for (it asked the server per keystroke before)
            "type mainrs\nwait-for 15000 /quickInput/items/0 == \"main.rs\"\nsettle\n".to_string() };
        let s = format!("{OPEN_CLAUDE}cmd workbench.action.chat.attachFile\n{wait}{typed}{}key enter\nsettle\n{}", dump(&e, "pick.json"), dump(&e, "after.json"));
        let env: &[(&str, &str)] = if old { &[("FERRUM_SERVER_WITHOUT_CAPS", "agent-paths")] } else { &[] };
        let (code, out) = run_remote(&e, &s, &["--agent", &p(&e.ws)], env);
        assert_eq!(code, 0, "{out}");
        let pick = state(&e, "pick.json");
        let q = &pick["quickInput"];
        assert_eq!(pick["agentMode"]["services"]["finder"], "dormant");
        if old {
            assert_eq!(q["message"], "Reconnect to update the Ferrum server to search all files", "{q}");
            assert_eq!(pick["agentMode"]["attach"]["queries"], 0);
            assert_eq!(pick["agentMode"]["attach"]["fallback"], true);
        } else {
            assert_eq!(q["items"][0], "main.rs", "{q}");
            assert_eq!(q["ids"][0], p(&e.ws.join("src/main.rs")), "{q}");
            assert!(q["items"].to_string().contains("maintain.rs"), "{q}");
            // Was ">= 2" (one question per keystroke); now one question, the rest is local
            assert_eq!(pick["agentMode"]["attach"]["queries"], 1, "{}", pick["agentMode"]["attach"]);
            let after = state(&e, "after.json");
            assert!(after["chat"]["attachments"].to_string().contains("main.rs") || after["agent"].to_string().contains("main.rs"), "attached: {}", after["chat"]);
        }
    }
}

/// The same remote project through the SSH and container launchers (the fake `ssh` /
/// `docker` of `remote_fakes` run the server on this machine as the "remote user"): Agent
/// Mode with dormant services, the agent on the host, the host tag of the project.
#[test]
fn ssh_and_container_projects_open_in_agent_mode_the_same_way() {
    use agent_env::remote_fakes::Launcher;
    for l in [Launcher::Ssh, Launcher::Container] {
        let e = env_claude(true, json!({"turns": [[{"parent": true}, {"pwd": true}, {"text": "done there"}]]}));
        let key = format!("{}:{}", l.key_prefix(), e.ws.display());
        ferrum::trust::record_key_to(&e.cfg.join("workspace-trust.json"), &key, ferrum::trust::identity_full(&e.ws), true, None).unwrap();
        let script_path = e.root.join("script.txt");
        let s = format!(
            "wait-for 30000 /remote/state == \"connected\"\nwait-for 20000 /workspace != null\nsettle\n{OPEN_CLAUDE}{SUBMIT}{}{}",
            turn_done(0),
            dump(&e, "a.json")
        );
        std::fs::write(&script_path, s).unwrap();
        let fakes = agent_env::remote_fakes::install(&e.root.join("fakebin"));
        std::fs::create_dir_all(e.root.join("run")).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
        cmd.arg("--no-render")
            .arg("--script")
            .arg(&script_path)
            .arg("--agent")
            .arg("--remote")
            .arg(l.authority())
            .arg(&e.ws)
            .env("FERRUM_CONFIG_DIR", &e.cfg)
            .env("FERRUM_STATE_DIR", e.root.join("state"))
            .env("FERRUM_LOG", "warn")
            .env("HOME", e.root.join("home"))
            .env("SHELL", "/bin/sh")
            .env("XDG_DATA_HOME", e.root.join("xdg"))
            .env("PATH", format!("{}:{}:/usr/bin:/bin", fakes.display(), e.root.join("bin").display()))
            .env("FAKE_REMOTE_HOME", e.root.join("home"))
            .env("FAKE_REMOTE_LOG", e.root.join("remote.log"))
            .env("FERRUM_SERVER_BIN", server_bin())
            .env("XDG_RUNTIME_DIR", e.root.join("run"));
        let out = common::output(&mut cmd);
        assert_eq!(out.status.code(), Some(0), "{l:?}: {}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        let a = state(&e, "a.json");
        assert_eq!(a["mode"], "agent", "{l:?}");
        assert_eq!(a["agentMode"]["project"]["host"], l.label(), "{l:?}: {}", a["agentMode"]["project"]);
        for k in ["tree", "finder", "git"] {
            assert_eq!(a["agentMode"]["services"][k], "dormant", "{l:?} {k}");
        }
        let tr = transcript(&a);
        assert!(tr.contains("parent:ferrum-server") && tr.contains("done there"), "{l:?}: {tr}");
    }
}

// ---------------------------------------------------------------- the Projects page

fn projects_fixture(e: &Env) -> (PathBuf, PathBuf) {
    let other = e.root.join("other");
    let scratch = e.root.join("scratch").join("20261130-a1b2c3");
    std::fs::create_dir_all(&other).unwrap();
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &other, true).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::set_permissions(e.root.join("scratch"), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&scratch, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let day = 86_400_000;
    let entry = |folder: &str, id: &str, title: &str, age: i64| json!({"folder": folder, "agent": "claude-code", "id": id, "title": title, "created": now_ms() - age, "updated": now_ms() - age, "messages": 2});
    let ix = json!({"version": 1, "entries": [
        entry(&p(&e.ws), "11111111-1111-4111-8111-111111111111", "One", 60_000),
        entry(&p(&e.ws), "22222222-2222-4222-8222-222222222222", "Two", day),
        entry(&p(&other), "33333333-3333-4333-8333-333333333333", "Three", 3 * day),
        entry(&p(&scratch), "44444444-4444-4444-8444-444444444444", "Scratch", 120_000),
        entry("WSL: Ubuntu:/home/u/proj", "55555555-5555-4555-8555-555555555555", "Remote", 2 * day),
    ], "hidden": [], "cleared": {}, "open": {}});
    std::fs::create_dir_all(e.root.join("state")).unwrap();
    std::fs::write(e.root.join("state/chat-history.json"), ix.to_string()).unwrap();
    (other, scratch)
}

fn names(st: &Value) -> Vec<String> {
    st["agentMode"]["projects"]["rows"].as_array().unwrap_or_else(|| panic!("no rows: {}", st["agentMode"]["projects"])).iter().map(|r| r["name"].as_str().unwrap_or("").to_string()).collect()
}

/// The Projects page: its sources (the index's folders and the recent lists, no scratch
/// folder), order (pinned first, then last activity), the host tag, "N chats"; Pin, Remove
/// from list (gone from the page and from the nav's by-project sections, back when used
/// again), New chat here (the project opens light, the chat page shows an empty chat), and
/// Add project (Open folder... shows the folder dialog).
#[test]
fn the_projects_page_lists_orders_pins_removes_and_starts_chats() {
    let e = env_claude(true, json!({"turns": []}));
    let (other, _scratch) = projects_fixture(&e);
    let added = e.root.join("added");
    std::fs::create_dir_all(&added).unwrap();
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &added, true).unwrap();
    let ws_name = e.ws.file_name().unwrap().to_string_lossy().into_owned();
    let pin = json!({"do": "pin", "key": p(&other)});
    let remove = json!({"do": "remove", "key": "WSL: Ubuntu:/home/u/proj"});
    let s = format!(
        "settle\ncmd ferrum.agentMode.showProjects\nsettle\n{}cmd ferrum.agentMode.projectAction {pin}\nsettle\n{}cmd ferrum.agentMode.projectAction {remove}\ncmd ferrum.agentMode.groupBy {{\"by\": \"project\"}}\nsettle\n{}\
         wait-for 30000 /agent/availKind/claude-code == \"ready\"\nkey down\nkey enter\nsettle\nkey enter\nsettle\n{}cmd ferrum.agentMode.showProjects\ncmd ferrum.agentMode.projectAction {{\"do\": \"openFolder\"}}\nsettle\n{}\
         dialog pick {}\nwait-for 15000 /agentMode/project/root == \"{}\"\ncmd ferrum.agentMode.showProjects\nsettle\n{}",
        dump(&e, "page.json"),
        dump(&e, "pinned.json"),
        dump(&e, "removed.json"),
        dump(&e, "newchat.json"),
        dump(&e, "add.json"),
        p(&added),
        p(&added),
        dump(&e, "added.json")
    );
    let (code, out) = run_local_agent(&e, &s, &[&p(&e.ws)], &[]);
    assert_eq!(code, 0, "{out}");
    let page = state(&e, "page.json");
    assert_eq!(page["agentMode"]["page"], "projects");
    assert_eq!(names(&page), vec![ws_name.clone(), "proj".to_string(), "other".to_string()], "by last activity, no scratch folder: {}", page["agentMode"]["projects"]);
    let rows = page["agentMode"]["projects"]["rows"].as_array().unwrap();
    assert_eq!(rows[0]["chats"], 2);
    assert_eq!(rows[1]["tag"], "WSL: Ubuntu");
    assert_eq!(rows[1]["parent"], "/home/u");
    assert!(rows[0]["rect"].is_array(), "painted: {}", rows[0]);
    assert_eq!(rows[0]["focused"], true, "the first row has the keyboard");
    assert!(page["agentMode"]["projects"]["add"].is_array());
    let pinned = state(&e, "pinned.json");
    assert_eq!(names(&pinned)[0], "other", "pinned first: {:?}", names(&pinned));
    assert_eq!(pinned["agentMode"]["projects"]["rows"][0]["pinned"], true);
    let removed = state(&e, "removed.json");
    assert_eq!(names(&removed), vec!["other".to_string(), ws_name.clone()], "removed from the list");
    let sections: Vec<String> = removed["agentMode"]["nav"]["sections"].as_array().unwrap().iter().map(|s| s["title"].as_str().unwrap_or("").to_string()).collect();
    assert!(!sections.iter().any(|t| t == "proj"), "the nav's section is gone too: {sections:?}");
    // the chats stay in the index
    let ix = std::fs::read_to_string(e.root.join("state/chat-history.json")).unwrap();
    assert!(ix.contains("55555555-5555-4555-8555-555555555555") && ix.contains("hiddenProjects"), "{ix}");
    // Down + Enter: the agent menu opens at the second row's +; it does not start the chat by
    // itself; the second Enter picks the highlighted agent: a new chat in that project ({ws}), back on the chat page
    let nc = state(&e, "newchat.json");
    assert_eq!(nc["agentMode"]["page"], "chat");
    assert_eq!(nc["agentMode"]["project"]["root"], p(&e.ws), "{}", nc["agentMode"]["project"]);
    assert_eq!(nc["agent"]["history"]["restored"], Value::Null, "an empty chat");
    let add = state(&e, "add.json");
    assert_eq!(add["dialog"]["open"], true, "Add project > Open folder... shows the folder dialog: {}", add["dialog"]);
    assert_eq!(add["dialog"]["purpose"], "openFolder");
    // the folder picked becomes the chat's project, and a row of the page (a recent folder
    // without chats yet)
    let added_st = state(&e, "added.json");
    assert_eq!(added_st["agentMode"]["page"], "projects");
    assert!(names(&added_st).contains(&"added".to_string()), "{:?}", names(&added_st));
}

/// "New chat here" on a remote project row: the host switch, the folder light there, an
/// empty chat.
#[test]
fn new_chat_here_on_a_remote_project_opens_it_on_its_host() {
    let e = env_claude(true, json!({"turns": []}));
    let local = e.root.join("local");
    std::fs::create_dir_all(&local).unwrap();
    remote_fixture(&e, &local);
    let rkey = format!("WSL: Ubuntu:{}", e.ws.display());
    let s = format!(
        "settle\ncmd ferrum.agentMode.showProjects\nsettle\n{}cmd ferrum.agentMode.projectAction {}\nwait-for 30000 /remote/state == \"connected\"\nwait-for 30000 /agentMode/project/root == \"{}\"\nsettle\n{}",
        dump(&e, "page.json"),
        json!({"do": "newChat", "key": rkey}),
        p(&e.ws),
        dump(&e, "remote.json")
    );
    let (code, out) = run_local_agent(&e, &s, &[], &[]);
    assert_eq!(code, 0, "{out}");
    let page = state(&e, "page.json");
    assert!(names(&page).contains(&"ws".to_string()), "{:?}", names(&page));
    let r = state(&e, "remote.json");
    assert_eq!(r["agentMode"]["page"], "chat");
    assert_eq!(r["agentMode"]["project"]["host"], "WSL: Ubuntu");
    assert_eq!(r["agentMode"]["services"]["finder"], "dormant");
    assert_eq!(r["agent"]["history"]["restored"], Value::Null, "an empty chat");
}

// ---------------------------------------------------------------- the scratch host (12 Q1)

/// Where the agents are: `local` puts `claude` on the editor's PATH (`bin`), `wsl` on the
/// distribution user's login PATH (`wslbin`, set by `home/.profile`).
fn scratch_host_env(local: bool, wsl: bool, extra: Value) -> Env {
    let mut settings = json!({"ferrum.agent.defaultAgent": "claude-code", "ferrum.agent.addedAgents": ["claude-code"]});
    if let (Some(s), Some(x)) = (settings.as_object_mut(), extra.as_object()) {
        for (k, v) in x {
            s.insert(k.clone(), v.clone());
        }
    }
    let e = env_with(false, "generic", json!([]), json!({}));
    // only Claude Code is added (not the custom fake agent of `env`, which is on this machine)
    std::fs::write(e.cfg.join("settings.json"), settings.to_string()).unwrap();
    let script = json!({"turns": [[{"parent": true}, {"pwd": true}, {"text": "scratch reply"}]]});
    std::fs::create_dir_all(e.root.join("bin")).unwrap();
    if local {
        claude_in(&e.root.join("bin"), &script);
    }
    let wslbin = e.root.join("wslbin");
    std::fs::create_dir_all(&wslbin).unwrap();
    if wsl {
        claude_in(&wslbin, &script);
    }
    std::fs::create_dir_all(e.root.join("home")).unwrap();
    std::fs::write(e.root.join("home/.profile"), format!("PATH={}:/usr/bin:/bin\nexport PATH\n", wslbin.display())).unwrap();
    e
}

fn scratch_case(e: &Env, name: &str) -> Value {
    let s = format!(
        "{NEW_NO_PROJECT}cmd workbench.action.chat.open\nwait-for 30000 /agent/availKind/claude-code != \"detecting\"\nsettle\n{}{SUBMIT}wait 6000\n{}{}{}",
        dump(e, &format!("{name}-before.json")),
        dump(e, &format!("{name}-mid.json")),
        turn_done(0),
        dump(e, &format!("{name}.json"))
    );
    let (code, out) = run_local_agent(e, &s, &[], &[("FERRUM_TEST_WSL_DISTROS", "Ubuntu")]);
    if code != 0 {
        let m = state(e, &format!("{name}-mid.json"));
        eprintln!("MID scratch {} remote {} avail {} unavailable {} project {} conns {}", m["agentMode"]["scratch"], m["remote"], m["agent"]["availKind"], m["agent"]["unavailable"], m["agentMode"]["project"], m["agent"]["conns"]);
        eprintln!("MID agent {}", m["agent"].to_string().chars().take(3000).collect::<String>());
    }
    assert_eq!(code, 0, "{name}: {out}");
    state(e, &format!("{name}.json"))
}

/// Agents only on this machine, only in WSL,
/// in both. The default ("auto") picks this machine when an added agent is installed here,
/// otherwise the WSL distribution where one is; the server makes the scratch folder there
/// with the scratch-folder rules and the window recognises it from the server's answer.
#[test]
fn the_scratch_host_is_this_machine_when_an_agent_is_here_otherwise_wsl() {
    let root_of = |e: &Env| e.root.join("scratch");
    // 1. only on this machine
    let e = scratch_host_env(true, false, json!({}));
    let a = scratch_case(&e, "local");
    assert_eq!(a["agentMode"]["scratch"]["host"], "local", "{}", a["agentMode"]["scratch"]);
    assert_eq!(a["agentMode"]["scratch"]["why"], "local agents");
    assert_eq!(a["remote"]["host"], "local", "no connection: {}", a["remote"]);
    let tr = transcript(&a);
    assert!(tr.contains("scratch reply") && tr.contains(&format!("cwd:{}", root_of(&e).display())), "{tr}");
    assert!(!tr.contains("parent:ferrum-server"), "{tr}");
    eprintln!("only local: host {} ({})", a["agentMode"]["scratch"]["host"], a["agentMode"]["scratch"]["why"]);
    // 2. only in WSL
    let e = scratch_host_env(false, true, json!({}));
    let b = scratch_case(&e, "wsl");
    let before = state(&e, "wsl-before.json");
    assert_eq!(before["agent"]["availKind"]["claude-code"], "notInstalled", "not on this machine: {}", before["agent"]["availKind"]);
    assert_eq!(b["agentMode"]["scratch"]["host"], "test+Ubuntu", "{}", b["agentMode"]["scratch"]);
    assert_eq!(b["agentMode"]["scratch"]["why"], "agents in WSL: Ubuntu");
    assert_eq!(b["remote"]["state"], "connected");
    let pr = &b["agentMode"]["project"];
    assert_eq!(pr["host"], "WSL: Ubuntu", "{pr}");
    assert_eq!(pr["scratch"], true, "the server says it is a scratch folder: {pr}");
    assert_eq!(pr["trusted"], false, "{pr}");
    assert_eq!(pr["agentsTrusted"], true, "{pr}");
    let folder = pr["root"].as_str().unwrap().to_string();
    assert!(folder.starts_with(&p(&root_of(&e))), "{folder}");
    let tr = transcript(&b);
    assert!(tr.contains("parent:ferrum-server") && tr.contains(&format!("cwd:{folder}")) && tr.contains("scratch reply"), "the agent runs in WSL, in the scratch folder: {tr}");
    assert_eq!(b["modal"], Value::Null, "no trust prompt: {}", b["modal"]);
    for k in ["tree", "finder", "git"] {
        assert_eq!(b["agentMode"]["services"][k], "dormant", "{k}");
    }
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&folder).unwrap().permissions().mode() & 0o777, 0o700);
    }
    eprintln!("only WSL: host {} ({})", b["agentMode"]["scratch"]["host"], b["agentMode"]["scratch"]["why"]);
    // 3. in both: this machine
    let e = scratch_host_env(true, true, json!({}));
    let c = scratch_case(&e, "both");
    assert_eq!(c["agentMode"]["scratch"]["host"], "local", "{}", c["agentMode"]["scratch"]);
    assert_eq!(c["remote"]["host"], "local");
    assert!(!transcript(&c).contains("parent:ferrum-server"));
    eprintln!("both: host {} ({})", c["agentMode"]["scratch"]["host"], c["agentMode"]["scratch"]["why"]);
}

/// The setting names the host: `ferrum.agentMode.scratchHost: "test+Ubuntu"` sends a chat
/// without a project to WSL although the agent is also here; `"local"` keeps it here
/// although only WSL has one (the chat then shows "Not installed" and makes no folder).
#[test]
fn the_scratch_host_setting_wins_over_the_automatic_choice() {
    let e = scratch_host_env(true, true, json!({"ferrum.agentMode.scratchHost": "test+Ubuntu"}));
    let a = scratch_case(&e, "set-wsl");
    assert_eq!(a["agentMode"]["scratch"]["host"], "test+Ubuntu", "{}", a["agentMode"]["scratch"]);
    assert_eq!(a["agentMode"]["scratch"]["why"], "setting");
    assert!(transcript(&a).contains("parent:ferrum-server"));
    let e = scratch_host_env(false, true, json!({"ferrum.agentMode.scratchHost": "local"}));
    let s = format!("{NEW_NO_PROJECT}cmd workbench.action.chat.open\nwait-for 30000 /agent/availKind/claude-code != \"detecting\"\nsettle\n{SUBMIT}wait 1500\nsettle\n{}", dump(&e, "set-local.json"));
    let (code, out) = run_local_agent(&e, &s, &[], &[("FERRUM_TEST_WSL_DISTROS", "Ubuntu")]);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "set-local.json");
    assert_eq!(b["agentMode"]["scratch"]["host"], "local", "{}", b["agentMode"]["scratch"]);
    assert_eq!(b["remote"]["host"], "local");
}

/// A server without `agent-scratch` (an older build) with the setting naming its host: the
/// message comes back into the input box with the reconnect sentence; nothing is made.
#[test]
fn an_old_server_makes_no_scratch_folder_and_says_to_reconnect() {
    let e = scratch_host_env(false, true, json!({"ferrum.agentMode.scratchHost": "test+Ubuntu"}));
    let s = format!("{NEW_NO_PROJECT}cmd workbench.action.chat.open\nwait 500\n{SUBMIT}wait-for 30000 /remote/state == \"connected\"\nwait 1500\nsettle\n{}", dump(&e, "old.json"));
    let (code, out) = run_local_agent(&e, &s, &[], &[("FERRUM_SERVER_WITHOUT_CAPS", "agent-scratch")]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "old.json");
    assert_eq!(a["agentMode"]["scratch"]["held"], Value::Null);
    assert_eq!(a["workspace"], Value::Null, "no folder: {}", a["agentMode"]["project"]);
    assert!(a["agent"].to_string().contains("Reconnect to update it"), "{}", a["agent"]["extras"]);
    assert!(std::fs::read_dir(e.root.join("scratch")).map(|d| d.count() == 0).unwrap_or(true), "nothing made");
}

// ---------------------------------------------------------------- screenshots

/// The real binary rendering offscreen (`--screenshot`), with both sides' environment.
fn run_shot(e: &Env, script: &str, args: &[&str], extra: &[(&str, &str)]) -> (i32, String) {
    let sp = e.root.join("script.txt");
    std::fs::write(&sp, script).unwrap();
    std::fs::create_dir_all(e.root.join("home")).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--size").arg("1440x900").arg("--screenshot").arg(e.root.join("unused.png")).arg("--script").arg(&sp).arg("--agent").args(args);
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_SCRATCH_DIR", e.root.join("scratch"))
        .env("FERRUM_TEST_SERVER", server_bin())
        .env("FERRUM_LOG", "warn")
        .env("HOME", e.root.join("home"))
        .env("SHELL", "/bin/sh")
        .env("XDG_DATA_HOME", e.root.join("xdg"))
        .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()));
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let o = common::output(&mut cmd);
    (o.status.code().unwrap_or(-1), format!("{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

/// `FERRUM_SHOTS=<dir> cargo test -p ferrum --test agent_mode_remote -- --ignored screenshots`
#[test]
#[ignore]
fn screenshots() {
    let dir = PathBuf::from(std::env::var("FERRUM_SHOTS").unwrap_or_else(|_| "/tmp/ferrum-agent-mode-a6".into()));
    std::fs::create_dir_all(&dir).unwrap();
    let shot = |n: &str| format!("shot {}\n", dir.join(format!("{n}.png")).display());
    // the Projects page: local projects, a WSL one, a pinned one, the keyboard on a row
    let e = env_claude(true, json!({"turns": []}));
    let (other, _) = projects_fixture(&e);
    let pin = json!({"do": "pin", "key": p(&other)});
    let s = format!("settle\ncmd ferrum.agentMode.projectAction {pin}\ncmd ferrum.agentMode.showProjects\nkey down\nsettle\nwait 200\nsettle\n{}", shot("agent-mode-projects"));
    let (code, out) = run_shot(&e, &s, &[&p(&e.ws)], &[]);
    assert_eq!(code, 0, "{out}");
    // a WSL project's chat after a turn, then the remote @ pick
    let e = env_claude(true, json!({"turns": [[{"text": "The build script lives in scripts/build.sh; I left it as it was."}]]}));
    for f in ["src/main.rs", "src/deep/maintain.rs", "scripts/build.sh", "README.md"] {
        std::fs::create_dir_all(e.ws.join(f).parent().unwrap()).unwrap();
        std::fs::write(e.ws.join(f), "x\n").unwrap();
    }
    let s = format!(
        "wait-for 30000 /remote/state == \"connected\"\nwait-for 20000 /workspace != null\nsettle\n{OPEN_CLAUDE}cmd workbench.action.chat.submit {{\"text\": \"Where is the build script?\"}}\n{}settle\nwait 200\nsettle\n{}\
         cmd workbench.action.chat.attachFile\nwait-for 15000 /agentMode/attach/answered == \"\"\ntype main\nwait-for 15000 /agentMode/attach/answered == \"main\"\nsettle\nwait 200\nsettle\n{}",
        turn_done(0),
        shot("agent-mode-remote-chat"),
        shot("agent-mode-remote-at")
    );
    let (code, out) = run_shot(&e, &s, &["--remote", "test+direct:Ubuntu", &p(&e.ws)], &[]);
    assert_eq!(code, 0, "{out}");
    // a chat without a project whose agent is only in WSL: its scratch folder there
    let e = scratch_host_env(false, true, json!({}));
    let s = format!(
        "{NEW_NO_PROJECT}cmd workbench.action.chat.open\nwait-for 30000 /agent/availKind/claude-code != \"detecting\"\nsettle\n{SUBMIT}{}settle\nwait 200\nsettle\n{}",
        turn_done(0),
        shot("agent-mode-scratch-in-wsl")
    );
    let (code, out) = run_shot(&e, &s, &[], &[("FERRUM_TEST_WSL_DISTROS", "Ubuntu")]);
    assert_eq!(code, 0, "{out}");
}

/// The Projects page's add menu offers the connection entry only with Remote on (its command is core,
/// so with Remote off the entry would do nothing).
#[test]
fn the_projects_add_menu_lists_connect_only_with_remote_on() {
    let menu = |remote_off: bool| -> Value {
        let e = env_claude(true, json!({"turns": []}));
        if remote_off {
            let path = e.cfg.join("settings.json");
            let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_else(|_| "{}".into())).unwrap();
            v["ferrum.features.remote"] = json!(false);
            std::fs::write(&path, v.to_string()).unwrap();
        }
        let s = format!("settle\ncmd ferrum.agentMode.showProjects\nsettle\nclick-at /agentMode/projects/add\nsettle\n{}", dump(&e, "menu.json"));
        let (code, out) = run_local_agent(&e, &s, &[&p(&e.ws)], &[]);
        assert_eq!(code, 0, "{out}");
        state(&e, "menu.json")["contextMenu"].clone()
    };
    let on = menu(false).to_string();
    assert!(on.contains("Connect to WSL") && on.contains("Open folder"), "{on}");
    let off = menu(true).to_string();
    assert!(off.contains("Open folder") && !off.contains("Connect to WSL"), "{off}");
}

/// `@` in a remote (WSL) window is the same popup at the input as a local folder's, fed by the
/// server's list (`AgentPaths`, asked once per opening and narrowed here per keystroke): it
/// opens at the input, narrows as you type, Enter accepts a file without sending, a folder is
/// accepted as a folder reference. A server without `agent-paths` keeps the centred pick.
#[test]
fn remote_at_is_a_popup_at_the_input_fed_by_the_server() {
    let e = env_claude(true, json!({"turns": []}));
    std::fs::create_dir_all(e.ws.join("src/deep")).unwrap();
    for f in ["src/main.rs", "src/deep/maintain.rs", "README.md"] {
        std::fs::write(e.ws.join(f), "x\n").unwrap();
    }
    let s = format!(
        "{OPEN_CLAUDE}type @\nwait-for 15000 /agent/view/at/items contains \"main.rs\"\n{}type mainrs\nwait-for 15000 /agent/view/at/items/0 == \"main.rs\"\n{}key enter\nsettle\n{}type @de\nwait-for 15000 /agent/view/at/items/0 == \"deep/\"\nkey enter\nsettle\n{}",
        dump(&e, "open.json"),
        dump(&e, "narrow.json"),
        dump(&e, "file.json"),
        dump(&e, "folder.json"),
    );
    let (code, out) = run_remote(&e, &s, &["--agent", &p(&e.ws)], &[]);
    assert_eq!(code, 0, "{out}");
    let o = state(&e, "open.json");
    let at = &o["agent"]["view"]["at"];
    assert!(o["quickInput"].is_null(), "not the centred pick: {}", o["quickInput"]);
    assert_eq!(o["agentMode"]["services"]["finder"], "dormant");
    let items = at["items"].to_string();
    assert!(items.contains("main.rs") && items.contains("src/") && items.contains("README.md"), "files and folders from the server: {items}");
    let (pop, input) = (at["rect"].as_array().unwrap(), at["inputRect"].as_array().unwrap());
    let f = |v: &Value| v.as_f64().unwrap();
    assert!(f(&pop[1]) + f(&pop[3]) <= f(&input[1]) + 1.0 || f(&pop[1]) >= f(&input[1]) + f(&input[3]) - 1.0, "at the input: popup {pop:?} input {input:?}");
    assert_eq!(o["agent"]["attach"]["source"], "remote");
    let n = state(&e, "narrow.json");
    assert_eq!(n["agent"]["view"]["at"]["items"][0], "main.rs", "{}", n["agent"]["view"]["at"]);
    let file = state(&e, "file.json");
    assert_eq!(file["agent"]["view"]["attachments"], json!(["main.rs"]), "{}", file["agent"]["view"]);
    assert_eq!(file["agent"]["view"]["attachmentKinds"][0]["path"], p(&e.ws.join("src/main.rs")), "the host's Linux path");
    assert_eq!(file["agent"]["view"]["input"], "", "the @query became the chip");
    let d = state(&e, "folder.json");
    assert_eq!(d["agent"]["view"]["attachmentKinds"][1]["dir"], true, "a folder reference: {}", d["agent"]["view"]["attachmentKinds"]);
    // The folder chip reads "deep/" like a local one, and no path has a backslash
    assert_eq!(d["agent"]["view"]["attachments"][1], "deep/", "{}", d["agent"]["view"]["attachments"]);
    assert!(!d["agent"]["view"]["attachmentKinds"].to_string().contains("\\\\"), "a Linux path: {}", d["agent"]["view"]["attachmentKinds"]);
    // nothing was sent
    let log = std::fs::read_to_string(e.root.join("bin/claude.log")).unwrap_or_default();
    assert!(!log.contains("\"type\":\"user\""), "Enter accepted, it did not send: {log}");
    // a server that cannot list: the centred pick, as before
    let e2 = env_claude(true, json!({"turns": []}));
    std::fs::write(e2.ws.join("a.rs"), "x\n").unwrap();
    let s = format!("{OPEN_CLAUDE}type @\nwait 800\nsettle\n{}", dump(&e2, "old.json"));
    let (code, out) = run_remote(&e2, &s, &["--agent", &p(&e2.ws)], &[("FERRUM_SERVER_WITHOUT_CAPS", "agent-paths")]);
    assert_eq!(code, 0, "{out}");
    let old = state(&e2, "old.json");
    assert_eq!(old["agent"]["view"]["at"]["open"], false);
    assert!(!old["quickInput"].is_null(), "the pick: {}", old["quickInput"]);
}

/// A remote folder too long to list whole: the first list is cut and the popup says so;
/// a query is then narrowed by the server, one question at a time; a server that cannot answer
/// is stated, never silent. (The cut is a test hook: 3 files, not 20 000.)
#[test]
fn remote_at_in_a_long_folder_says_it_is_cut_and_asks_the_server_per_query() {
    let e = env_claude(true, json!({"turns": []}));
    for i in 0..10 {
        std::fs::write(e.ws.join(format!("f{i}.rs")), "x\n").unwrap();
    }
    std::fs::write(e.ws.join("zebra.md"), "x\n").unwrap();
    let s = format!(
        "{OPEN_CLAUDE}type @\nwait-for 15000 /agent/view/at/message == \"Showing the first 3; type to narrow\"\n{}type zeb\nwait-for 15000 /agent/view/at/items/0 == \"zebra.md\"\n{}",
        dump(&e, "cut.json"),
        dump(&e, "asked.json"),
    );
    let (code, out) = run_remote(&e, &s, &["--agent", &p(&e.ws)], &[("FERRUM_TEST_AT_LIST_CAP", "3")]);
    assert_eq!(code, 0, "{out}");
    let c = state(&e, "cut.json");
    assert_eq!(c["agent"]["view"]["at"]["items"].as_array().unwrap().len(), 3, "the first 3: {}", c["agent"]["view"]["at"]);
    assert_eq!(c["agent"]["attach"]["asks"], 0, "the empty query asks nothing more");
    let a = state(&e, "asked.json");
    assert!(a["agent"]["attach"]["asks"].as_u64().unwrap() >= 1, "the server narrowed it: {}", a["agent"]["attach"]);
    assert!(a["agent"]["attach"]["asks"].as_u64().unwrap() <= 3, "one question at a time, the newest wins: {}", a["agent"]["attach"]);
}

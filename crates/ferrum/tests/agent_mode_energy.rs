//! Energy and cost of Agent Mode: an idle
//! Agent Mode window costs zero wakes, redraws and timers (the chat shown, and with an
//! idle connected agent); the reference turn (the fake agent streams 2 000 chunks,
//! rewrites 40 Rust files with announced diffs and floods 3 000 tool updates) costs the UI
//! process less CPU in Agent Mode than in the IDE on the same folder, leaves it within the
//! absolute RSS target, and starts no language server and no `git`.
#![cfg(target_os = "linux")]

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};

const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"go\"}\n";

fn n(v: &Value, ptr: &str) -> u64 {
    v.pointer(ptr).and_then(Value::as_u64).unwrap_or_else(|| panic!("{ptr} missing in {}", v["process"]))
}

#[test]
fn an_idle_agent_mode_window_with_the_chat_shown_costs_zero_wakes() {
    let e = env(true, "claude", json!([]));
    std::fs::write(e.ws.join("a.rs"), "fn a() {}\n").unwrap();
    let s = format!("settle\n{OPEN}settle\nblur\nwait 300\nsettle\n{}wait 3000\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s, &["--agent", &p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(b["mode"], "agent");
    assert_eq!(a["wakes"], b["wakes"], "an idle Agent Mode window woke");
    assert_eq!(a["redraws"], b["redraws"]);
    assert_eq!(b["timers"], json!([]), "no timer armed while idle: {}", b["timers"]);
    eprintln!("idle Agent Mode window (headless): {} threads {:?}, RSS {} kB", n(&b, "/process/threads"), b["process"]["threadNames"], n(&b, "/process/rssKb"));
}

#[test]
fn an_idle_connected_agent_in_agent_mode_costs_zero_wakes() {
    let e = env(true, "claude", json!([[{"text": "hi"}]]));
    let s = format!(
        "{OPEN}{SUBMIT}{}wait-for 10000 /agent/conns/0/turns/0/scanned == true\nsettle\nwait 500\nblur\nwait 300\nsettle\n{}wait 3000\n{}",
        turn_done(0),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s, &["--agent", &p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(b["mode"], "agent");
    assert_eq!(b["agent"]["conns"][0]["ready"], true);
    assert_eq!(a["wakes"], b["wakes"], "idle agent woke the UI");
    assert_eq!(a["redraws"], b["redraws"]);
    assert_eq!(a["agent"]["conns"][0]["stats"]["wakes"], b["agent"]["conns"][0]["stats"]["wakes"]);
    assert_eq!(a["agent"]["conns"][0]["stats"]["ticks"], b["agent"]["conns"][0]["stats"]["ticks"], "the connection's timer thread slept");
    assert_eq!(b["timers"], a["timers"], "no timer armed while idle: {}", b["timers"]);
}

/// The reference turn Rust files of this repository.
fn reference(e: &Env) -> Value {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    let mut dirs = vec![src];
    while let Some(d) = dirs.pop() {
        let mut entries: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.path()).collect();
        entries.sort();
        for p in entries {
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x == "rs") {
                files.push(p);
            }
        }
    }
    files.sort_by_key(|p| std::cmp::Reverse(std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)));
    // 40 mid-sized files (the largest ones are kept out: the turn is about many files)
    let pick: Vec<_> = files.into_iter().skip(20).take(40).collect();
    assert_eq!(pick.len(), 40);
    std::fs::create_dir_all(e.ws.join("src")).unwrap();
    let mut steps = vec![json!({"text": "streaming "}), json!({"chunks": {"count": 2000, "text": "token "}})];
    for (i, f) in pick.iter().enumerate() {
        let text = std::fs::read_to_string(f).unwrap();
        let name = format!("src/f{i:02}.rs");
        std::fs::write(e.ws.join(&name), &text).unwrap();
        steps.push(json!({"write_disk": {"path": format!("$ROOT/{name}"), "content": format!("// edited by the agent\n{text}")}}));
    }
    steps.push(json!({"update_flood": {"count": 3000, "id": "f", "path_prefix": "$ROOT/f", "pause_every": 20}}));
    steps.push(json!({"text": "done"}));
    json!([steps])
}

// The IDE side of the comparison highlights the 40 rewritten Rust files; without the grammars inside
// the binary they come from `FERRUM_TEST_GRAMMAR_PACK` (`grammars_env`), or the IDE would do less
// and the ratio would measure something else.
#[test]
fn the_reference_turn_costs_less_cpu_and_memory_in_agent_mode() {
    let mut results = Vec::new();
    for mode in ["--ide", "--agent"] {
        let e = env(true, "claude", json!([]));
        let turns = reference(&e);
        // the fake agent's script with the turn (env() wrote it with no turns)
        let script = json!({ "profile": "claude", "turns": turns }).to_string().replace("$ROOT", &e.ws.to_string_lossy());
        std::fs::write(e.root.join("fake.json"), script).unwrap();
        let s = format!(
            "settle\n{OPEN}settle\n{}{SUBMIT}{}wait-for 60000 /agent/conns/0/turns/0/scanned == true\nsettle\n{}",
            dump(&e, "before.json"),
            turn_done(0),
            dump(&e, "after.json")
        );
        let grammars = grammars_env(&e.root);
        let grammars: Vec<(&str, &str)> = grammars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let (code, out) = run_local_env(&e, &s, &[mode, &p(&e.ws)], &grammars);
        assert_eq!(code, 0, "{mode}: {out}");
        let (a, b) = (state(&e, "before.json"), state(&e, "after.json"));
        assert!(b["agent"]["conns"][0]["stats"]["in"].as_u64().unwrap() > 5000, "{mode}: the flood happened");
        // the script driver's own state dumps (each wait-for poll) are not the window's cost
        let harness = n(&b, "/process/harnessCpuMs") - n(&a, "/process/harnessCpuMs");
        eprintln!("{mode}: script dumps {harness} ms of UI-thread CPU (left out)");
        let cpu = (n(&b, "/process/cpuMs") - n(&a, "/process/cpuMs")).saturating_sub(harness);
        let rss = n(&b, "/process/rssKb");
        eprintln!(
            "{mode}: UI process CPU during the turn {cpu} ms, chat frames {}, RSS after {:.1} MB, threads after {} {:?}, children {:?}",
            n(&b, "/agent/chatFrames") - n(&a, "/agent/chatFrames"),
            rss as f64 / 1024.0,
            n(&b, "/process/threads"),
            b["process"]["threadNames"],
            b["process"]["children"]
        );
        eprintln!("{mode}: thread CPU after {}", b["process"]["threadCpuMs"]);
        let phases: Vec<String> = b["process"]["uiPhasesUs"]
            .as_object()
            .map(|o| o.iter().map(|(k, v)| format!("{k}={}ms", (v.as_u64().unwrap_or(0) - a["process"]["uiPhasesUs"][k].as_u64().unwrap_or(0)) / 1000)).collect())
            .unwrap_or_default();
        eprintln!("{mode}: UI phases during the turn {}", phases.join(" "));
        if mode == "--ide" {
            assert_ide_highlighted(&b);
        }
        results.push((cpu, rss, b));
    }
    let (ide_cpu, ide_rss, _) = results[0];
    let (agent_cpu, agent_rss, ref after) = results[1];
    eprintln!("Agent Mode / IDE: CPU {:.2}, RSS {:.1} MB less", agent_cpu as f64 / ide_cpu.max(1) as f64, (ide_rss as f64 - agent_rss as f64) / 1024.0);
    // section 8.2: "UI-process CPU during the reference turn <= 80 % of the IDE's in the same
    // run series" (asserted with room for noise)
    assert!((agent_cpu as f64) <= 0.85 * ide_cpu as f64, "turn CPU: Agent Mode {agent_cpu} ms, IDE {ide_cpu} ms (target 0.80, asserted 0.85)");
    // section 8.2: "RSS after the reference turn, headless <= 60 MB": an absolute bound on
    // Agent Mode itself. (The old "20 MB below the IDE" was the design's estimate of the
    // difference while the IDE kept 87 MB after the turn; the memory work since then made
    // the IDE side small too, so a difference no longer measures Agent Mode.)
    assert!(agent_rss <= 60 * 1024, "RSS after the turn: Agent Mode {agent_rss} kB (target at most 60 MB)");
    assert!(agent_rss < ide_rss, "Agent Mode is not larger than the IDE after the same turn: {agent_rss} kB vs {ide_rss} kB");
    // section 8.2: "language-server, git and shell processes: 0, asserted"; none of the IDE
    // services' threads existed after the turn either
    let svc = &after["agentMode"]["services"];
    assert_eq!(svc["git"], "dormant", "{svc}");
    assert_eq!(svc["finder"], "dormant", "{svc}");
    assert_eq!(svc["tree"], "dormant", "{svc}");
    assert_eq!(svc["lsp"], "gated", "{svc}");
    assert_eq!(svc["lspServers"], 0, "{svc}");
    assert_eq!(svc["syntaxThreads"], 0, "{svc}");
    let children: Vec<&str> = after["process"]["children"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(!children.iter().any(|c| *c == "git" || c.contains("lsp") || c.contains("analyzer") || c.ends_with("sh")), "no git, language server or shell: {children:?}");
    let threads: Vec<&str> = after["process"]["threadNames"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    for bad in ["ferrum-git", "ferrum-finder", "ferrum-tree-loa", "ferrum-syntax", "lsp-", "ferrum-term"] {
        assert!(!threads.iter().any(|t| t.starts_with(bad)), "no {bad}* thread in Agent Mode: {threads:?}");
    }
}

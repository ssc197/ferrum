//! Measurements of the native bridges in the app
//! (both kinds): typing latency while the built-in bridge floods (fake `codex` / `claude` on
//! PATH: 200 000 message deltas, and for Codex 50 000 command output lines, in one turn),
//! and an idle connected session. Wall-clock numbers are PRINTED only (they depend on the
//! machine's load); the assertions are load-independent: zero wakes while idle, every
//! delta arrives, and the flood's UI wakes stay coalesced (far fewer than messages).

mod fake_program;
#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};

const FAKE_CODEX: &str = env!("CARGO_BIN_EXE_ferrum-fake-codex");
const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");

fn on_path(e: &Env, fake: &str, name: &str, script: Value) {
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    fake_program::install(fake, bin.join(name)).unwrap();
    std::fs::write(bin.join(format!("{name}.json")), script.to_string()).unwrap();
}

fn measure(agent: &str, fake: &str, name: &str, turn: Value) {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": agent}));
    on_path(&e, fake, name, json!({"turns": [[{"text": "ready"}], turn]}));
    std::fs::write(e.ws.join("a.txt"), "x\n").unwrap();
    let s = format!(
        "settle\ncmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/{agent} == \"ready\"\ncmd workbench.action.chat.submit {{\"text\": \"hi\"}}\n{}wait-for 10000 /agent/conns/0/turns/0/scanned == true\nsettle\nwait 500\nblur\nwait 300\n{}wait 3000\n{}cmd workbench.action.focusActiveEditorGroup\nbench-type-busy 150 8\n{}cmd workbench.action.chat.submit {{\"text\": \"go\"}}\nwait-for 15000 /agent/conns/0/turns/1/running == true\nbench-type-busy 150 8\n{}{}{}",
        turn_done(0),
        dump(&e, "idle0.json"),
        dump(&e, "idle1.json"),
        dump(&e, "quiet.json"),
        dump(&e, "flood.json"),
        turn_done(1),
        dump(&e, "end.json")
    );
    let t0 = std::time::Instant::now();
    let (code, out) = run(&e, &s, &[&p(&e.ws), &p(&e.ws.join("a.txt"))]);
    assert_eq!(code, 0, "{out}");
    let (i0, i1) = (state(&e, "idle0.json"), state(&e, "idle1.json"));
    let (q, f, end) = (state(&e, "quiet.json"), state(&e, "flood.json"), state(&e, "end.json"));
    let idle_wakes = i1["wakes"].as_u64().unwrap_or(0).saturating_sub(i0["wakes"].as_u64().unwrap_or(0));
    assert_eq!(i0["agent"]["conns"][0]["stats"]["wakes"], i1["agent"]["conns"][0]["stats"]["wakes"], "connection wakes while idle ({agent})");
    assert_eq!(i0["agent"]["conns"][0]["stats"]["ticks"], i1["agent"]["conns"][0]["stats"]["ticks"], "timer ticks while idle ({agent})");
    let (pq, pf) = (q["benchType"]["p95_ms"].as_f64().unwrap_or(-1.0), f["benchType"]["p95_ms"].as_f64().unwrap_or(-1.0));
    let msgs_in = end["agent"]["conns"][0]["stats"]["in"].as_u64().unwrap_or(0);
    let flood_wakes = f["benchType"]["wakes"].as_u64().unwrap_or(0);
    let (cq, cf) = (q["benchType"]["cpu_p95_ms"].as_f64().unwrap_or(-1.0), f["benchType"]["cpu_p95_ms"].as_f64().unwrap_or(-1.0));
    let per_wake = f["benchType"]["max_events_per_wake"].as_u64().unwrap_or(0);
    let wake_cpu = f["benchType"]["wake_cpu_p95_ms"].as_f64().unwrap_or(-1.0);
    eprintln!(
        "NATIVE {agent}: idle 3 s wakes {idle_wakes}; typing key->paint p95 quiet {pq:.2} ms, during the flood {pf:.2} ms (wall clock, load-dependent); UI-thread CPU p95 quiet {cq:.3} ms, flood {cf:.3} ms (of it in the wake: p95 {wake_cpu:.3} ms); at most {per_wake} messages per wake; flood wakes {flood_wakes}; agent messages in {msgs_in}; run {:?}",
        t0.elapsed()
    );
    assert!(per_wake <= 150, "a wake handles at most POLL_BATCH messages ({agent}): {per_wake}");
    assert_eq!(idle_wakes, 0, "a connected idle native session wakes nothing ({agent}): {}", i1["wakes"]);
    assert!(end["agent"]["conns"][0]["transcript"].to_string().contains("9 "), "the flood arrived");
    assert!(msgs_in > 1000 && flood_wakes < msgs_in / 10, "UI wakes are coalesced: {flood_wakes} wakes for {msgs_in} messages");
}

#[test]
fn native_codex_flood_and_idle() {
    measure("codex", FAKE_CODEX, "codex", json!([{"flood": 200000}, {"output_flood": 50000}, {"text": "done"}]));
}

#[test]
fn native_claude_flood_and_idle() {
    measure("claude-code", FAKE_CLAUDE, "claude", json!([{"flood": 200000}, {"text": "done"}]));
}

/// The dot before "Working…" moves while a turn runs and its chat is on screen in the window that
/// has the focus, and stands still (no timer, no wake) otherwise. What it costs is printed.
#[test]
fn the_working_dot_moves_only_while_it_is_seen() {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    on_path(&e, FAKE_CLAUDE, "claude", json!({"turns": [[{"text": "on it"}, {"sleep_ms": 16000}, {"text": "done"}]]}));
    // (a script's `wait` runs timers and paints nothing: each step is painted by hand)
    let frames = "wait 250\nsettle\n".repeat(16);
    let s = format!(
        "settle\ncmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\ncmd workbench.action.chat.submit {{\"text\": \"hi\"}}\nwait-for 15000 /agent/conns/0/transcript contains \"on it\"\nsettle\nwait 700\n{}wait 4000\n{}cmd workbench.test.caretBlink\nfocus\nmove 5 5\nwait 300\n{}{frames}{}blur\nwait 400\n{}wait 1000\n{}focus\nmove 6 6\nwait 300\n{}{}wait 500\n{}",
        dump(&e, "still0.json"),
        dump(&e, "still1.json"),
        dump(&e, "moves0.json"),
        dump(&e, "moves1.json"),
        dump(&e, "blur0.json"),
        dump(&e, "blur1.json"),
        dump(&e, "back.json"),
        turn_done(0),
        dump(&e, "end.json")
    );
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let at = |n: &str| state(&e, n);
    let num = |v: &Value, p: &str| v.pointer(p).and_then(Value::as_u64).unwrap_or(0);
    let armed = |n: &str| at(n)["agent"]["pulse"]["armed"] == true;
    let cpu = |a: &str, b: &str| {
        let d = |p: &str| num(&at(b), p) - num(&at(a), p);
        d("/process/cpuMs").saturating_sub(d("/process/harnessCpuMs"))
    };
    let paints = num(&at("moves1.json"), "/agent/chatPaints") - num(&at("moves0.json"), "/agent/chatPaints");
    eprintln!(
        "WORKING DOT: 4 s still {} ms CPU, 4 s moving {} ms CPU, {paints} chat paints; RSS still {} KB, moving {} KB",
        cpu("still0.json", "still1.json"),
        cpu("moves0.json", "moves1.json"),
        num(&at("still1.json"), "/process/rssKb"),
        num(&at("moves1.json"), "/process/rssKb")
    );
    assert!(armed("moves0.json") && armed("moves1.json") && armed("back.json"), "it moves while it is seen");
    assert!((12..=70).contains(&paints), "it is painted while it moves: {paints} paints in 4 s");
    assert!(!armed("blur0.json") && !armed("blur1.json"), "another window has the focus: it stands still");
    assert_eq!(at("blur1.json")["agent"]["pulse"]["step"], 0, "and is drawn as a still dot");
    // (a state dump paints once itself, so the frames asked for are compared, not the paints)
    assert!(at("blur0.json")["redraws"].is_u64(), "the count is in the dump");
    assert_eq!(at("blur0.json")["redraws"], at("blur1.json")["redraws"], "no frame is asked for it");
    assert!(!armed("still1.json") && !armed("end.json"), "no timer when no turn runs");
}

//! Energy and latency of the agent integration (extends `tests/energy.rs`): no agent ⇒
//! nothing exists; an idle connected agent ⇒ zero wakes; a streaming turn repaints at a
//! bounded rate and only while the chat is visible; an activity flood leaves typing in
//! the editor responsive (key→paint p95 with and without the flood).

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};

const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"go\"}\n";

fn n(v: &Value, ptr: &str) -> u64 {
    v.pointer(ptr).and_then(Value::as_u64).unwrap_or_else(|| panic!("{ptr} missing in {}", v["agent"]))
}

#[test]
fn no_agent_means_no_threads_no_detection_and_no_wakes() {
    let e = env(true, "claude", json!([]));
    std::fs::write(e.ws.join("a.txt"), "hello\n").unwrap();
    let s = format!("blur\nsettle\n{}wait 2000\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws), &p(&e.ws.join("a.txt"))]);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(b["agent"]["detectRuns"], 0, "no detection until the chat is used");
    assert_eq!(b["agent"]["agentThreads"], 0);
    assert_eq!(b["agent"]["conns"], json!([]));
    assert_eq!(a["wakes"], b["wakes"]);
    assert_eq!(a["redraws"], b["redraws"]);
}

#[test]
fn an_idle_connected_agent_with_the_chat_open_costs_zero_wakes() {
    let e = env(true, "claude", json!([[{"text": "hi"}]]));
    // idle = after the turn and its grace period (the folder comparison of the turn ran)
    let s = format!("{OPEN}{SUBMIT}{}wait-for 10000 /agent/conns/0/turns/0/scanned == true\nsettle\nwait 500\nblur\nwait 300\n{}wait 3000\n{}", turn_done(0), dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(b["agent"]["conns"][0]["ready"], true);
    assert_eq!(a["wakes"], b["wakes"], "idle agent woke the UI");
    assert_eq!(a["redraws"], b["redraws"]);
    assert_eq!(a["agent"]["conns"][0]["stats"]["wakes"], b["agent"]["conns"][0]["stats"]["wakes"]);
    assert_eq!(a["agent"]["conns"][0]["stats"]["ticks"], b["agent"]["conns"][0]["stats"]["ticks"], "the connection's timer thread slept");
    assert_eq!(b["timers"], a["timers"], "no timer armed while idle: {}", b["timers"]);
}

fn flood_turn(count: u64) -> Value {
    json!([[
        {"text": "streaming "},
        {"chunks": {"count": 2000, "text": "token "}},
        {"update_flood": {"count": count, "id": "f", "path_prefix": "$ROOT/f", "pause_every": 20}},
        {"text": "done"}
    ]])
}

#[test]
fn streaming_repaints_are_rate_bounded_and_hidden_chats_never_repaint() {
    for visible in [true, false] {
        let e = env(true, "claude", flood_turn(3000));
        let hide = if visible { "" } else { "cmd workbench.action.toggleAuxiliaryBar\n" };
        let s = format!(
            "{OPEN}{hide}wait 200\n{}{SUBMIT}wait-for 15000 /agent/conns/0/turns >= 1\n{}{}",
            dump(&e, "a.json"),
            turn_done(0),
            dump(&e, "b.json")
        );
        let t0 = std::time::Instant::now();
        let (code, out) = run(&e, &s, &[&p(&e.ws)]);
        let secs = t0.elapsed().as_secs_f64();
        assert_eq!(code, 0, "{out}");
        let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
        let frames = n(&b, "/agent/chatFrames") - n(&a, "/agent/chatFrames");
        let redraws = n(&b, "/redraws") - n(&a, "/redraws");
        let msgs = n(&b, "/agent/conns/0/stats/in");
        eprintln!("visible={visible}: {msgs} agent messages, {frames} chat frames, {redraws} window frames in {secs:.1} s of run");
        assert!(msgs > 5000, "the flood happened: {msgs}");
        if visible {
            // at most one chat frame per REPAINT_MS (50 ms) of the run
            assert!(frames as f64 <= secs * 20.0 + 3.0, "{frames} frames in {secs:.1} s");
            assert!(frames >= 1);
        } else {
            assert_eq!(frames, 0, "a hidden chat never repaints");
            // the status item's step count changes at most once a second: a fixed handful of
            // frames (turn start / end, the toggle) plus at most one per second of the run
            let allowed = 8 + secs as u64;
            assert!(redraws <= allowed, "{redraws} window frames while the chat was hidden (allowed {allowed} in {secs:.1} s)");
        }
    }
}

#[test]
fn typing_latency_is_unaffected_by_an_activity_flood() {
    let e = env(true, "claude", flood_turn(20000));
    std::fs::write(e.ws.join("a.txt"), "x\n").unwrap();
    let s = format!(
        "settle\n{OPEN}cmd workbench.action.focusActiveEditorGroup\nbench-type-busy 150 8\n{}{SUBMIT}wait-for 15000 /agent/conns/0/turns/0/running == true\nbench-type-busy 150 8\n{}",
        dump(&e, "quiet.json"),
        dump(&e, "flood.json")
    );
    let (code, out) = run(&e, &s, &[&p(&e.ws), &p(&e.ws.join("a.txt"))]);
    assert_eq!(code, 0, "{out}");
    let (q, f) = (state(&e, "quiet.json"), state(&e, "flood.json"));
    let (pq, pf) = (q["benchType"]["p95_ms"].as_f64().unwrap(), f["benchType"]["p95_ms"].as_f64().unwrap());
    let (cq, cf) = (q["benchType"]["cpu_p95_ms"].as_f64().unwrap(), f["benchType"]["cpu_p95_ms"].as_f64().unwrap());
    let per_wake = f["benchType"]["max_events_per_wake"].as_u64().unwrap();
    // Wall clock is a report only: it includes waiting for a CPU when the machine is busy.
    eprintln!(
        "typing key->paint p95 (wall, report): quiet {pq:.2} ms, during flood {pf:.2} ms; UI-thread CPU p95: quiet {cq:.3} ms, flood {cf:.3} ms; at most {per_wake} agent messages per wake (wakes during flood bench: {})",
        f["benchType"]["wakes"]
    );
    assert!(f["agent"]["conns"][0]["stats"]["in"].as_u64().unwrap() > 1000, "the flood was running");
    // Load-independent: the UI thread's own CPU time per key (a key plus the wake it
    // handles first) stays well within a frame, and every wake handles a bounded batch.
    // (one 60 Hz frame: under heavy parallel load the same keys cost the thread more CPU
    // time, cache and frequency effects; the batch bound below is what keeps it bounded)
    assert!(cf < 16.7_f64.max(2.0 * cq + 2.0), "typing during a flood costs the UI thread less than a frame (or twice the same run's quiet tail) per key: CPU p95 {cf:.3} ms (quiet {cq:.3} ms)");
    assert!(per_wake as usize <= 150, "a wake handles at most POLL_BATCH (150) agent messages: {per_wake}");
    assert!(per_wake > 0, "the flood reached the UI during the bench");
}

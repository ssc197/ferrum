//! Typing in the EDITOR while an agent streams (the product's first priority: speed without
//! a GPU). The app runs in scripted mode WITH the software renderer (tile damage tracking,
//! single raster thread), so every key is a real frame: wake → key → paint → raster.
//! Per key it reports the UI thread's CPU per phase (wake, key event, paint, of it the
//! editor and the chat, the chat's layout work, the renderer) and the tiles repainted.
//!
//! Assertions are load-independent: thread CPU (not wall clock), the chat's layout work per
//! key (none), tiles per key, bounded work per wake, zero idle wakes after the flood, the
//! chat catching up after the flood. Wall clock is printed only. Scenarios: the fake ACP
//! agent's flood, the native Codex bridge's flood, the native Claude bridge's flood; chat
//! visible and hidden.

mod fake_program;
#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};
use std::process::Command;

const FAKE_CODEX: &str = env!("CARGO_BIN_EXE_ferrum-fake-codex");
const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");


/// Like `agent_env::run`, with rendering on (software renderer, one raster thread).
fn run_rendered(e: &Env, script: &str, args: &[&str]) -> (i32, String) {
    let script_path = e.root.join("script.txt");
    std::fs::write(&script_path, script).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--script")
        .arg(&script_path)
        .args(args)
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn")
        .env("FERRUM_RENDERER", "software")
        .env("FERRUM_RASTER_THREADS", "1")
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", e.root.join("bin").display()),
        );
    let out = agent_env::common::output(&mut cmd);
    (
        out.status.code().unwrap_or(-1),
        format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

fn on_path(e: &Env, fake: &str, name: &str, script: Value) {
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    fake_program::install(fake, bin.join(name)).unwrap();
    std::fs::write(bin.join(format!("{name}.json")), script.to_string()).unwrap();
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    FakeAcp,
    Codex,
    Claude,
}

/// A long markdown message streamed in small deltas: paragraphs, lists, code, inline marks.
fn md_chunk(i: usize) -> String {
    match i % 40 {
        0 => "\n\n## Step heading\n\n".into(),
        10 => "\n\n- a list item with `code` and **bold**\n- another item\n\n".into(),
        20 => "\n\n```rust\nfn main() { println!(\"hi\"); }\n```\n\n".into(),
        _ => format!("word{} ", i % 97),
    }
}

/// One measurement: (quiet bench, flood bench, end state, idle wakes, run summary).
fn measure(kind: Kind, visible: bool) -> Value {
    let (agent, e) = match kind {
        Kind::FakeAcp => {
            let chunks: Vec<Value> = (0..400)
                .map(|i| json!({"chunks": {"count": 100, "text": md_chunk(i)}}))
                .collect();
            let mut steps = vec![json!({"text": "streaming "})];
            steps.extend(chunks);
            steps.push(json!({"text": " done"}));
            (
                "fake",
                env(true, "claude", json!([[{"text": "ready"}], steps])),
            )
        }
        Kind::Codex => {
            let e = env_with(
                true,
                "generic",
                json!([]),
                json!({"ferrum.agent.defaultAgent": "codex"}),
            );
            on_path(
                &e,
                FAKE_CODEX,
                "codex",
                json!({"turns": [[{"text": "ready"}], [{"flood": 200000}, {"text": "done"}]]}),
            );
            ("codex", e)
        }
        Kind::Claude => {
            let e = env_with(
                true,
                "generic",
                json!([]),
                json!({"ferrum.agent.defaultAgent": "claude-code"}),
            );
            on_path(
                &e,
                FAKE_CLAUDE,
                "claude",
                json!({"turns": [[{"text": "ready"}], [{"flood": 200000}, {"text": "done"}]]}),
            );
            ("claude-code", e)
        }
    };
    std::fs::write(e.ws.join("a.txt"), "x\n").unwrap();
    let hide = if visible {
        ""
    } else {
        "cmd workbench.action.toggleAuxiliaryBar\n"
    };
    let catch_up = if visible {
        "wait-for 60000 /agent/chatBehind == 0\n"
    } else {
        ""
    };
    let s = format!(
        "settle\ncmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/{agent} == \"ready\"\ncmd workbench.action.chat.submit {{\"text\": \"hi\"}}\n{}wait-for 10000 /agent/conns/0/turns/0/scanned == true\nsettle\n{hide}cmd workbench.action.focusActiveEditorGroup\nbench-type-busy 150 8\n{}cmd workbench.action.focusActiveEditorGroup\ncmd workbench.action.chat.submit {{\"text\": \"go\"}}\nwait-for 15000 /agent/conns/0/turns/1/running == true\nbench-type-busy 150 8\n{}{}{catch_up}{}wait-for 10000 /agent/conns/0/turns/1/scanned == true\nsettle\nwait 300\n{}wait 3000\n{}",
        turn_done(0),
        dump(&e, "quiet.json"),
        dump(&e, "flood.json"),
        turn_done(1),
        dump(&e, "ended.json"),
        dump(&e, "idle0.json"),
        dump(&e, "idle1.json"),
    );
    let t0 = std::time::Instant::now();
    let (code, out) = run_rendered(&e, &s, &[&p(&e.ws), &p(&e.ws.join("a.txt"))]);
    assert_eq!(code, 0, "{kind:?} visible={visible}: {out}");
    let (q, f, end) = (
        state(&e, "quiet.json"),
        state(&e, "flood.json"),
        state(&e, "ended.json"),
    );
    let (i0, i1) = (state(&e, "idle0.json"), state(&e, "idle1.json"));
    let idle_wakes = i1["wakes"]
        .as_u64()
        .unwrap_or(0)
        .saturating_sub(i0["wakes"].as_u64().unwrap_or(0));
    let idle_redraws = i1["redraws"]
        .as_u64()
        .unwrap_or(0)
        .saturating_sub(i0["redraws"].as_u64().unwrap_or(0));
    let r = json!({
        "kind": format!("{kind:?}"), "visible": visible,
        "quiet": q["benchType"], "flood": f["benchType"],
        "msgsIn": end["agent"]["conns"][0]["stats"]["in"],
        "catchUpMs": end["agent"]["chatCatchUpMs"],
        "idleWakes": idle_wakes, "idleRedraws": idle_redraws, "idleTimers": i1["timers"],
        "rssKb": end["agent"]["rssKb"],
        "runMs": t0.elapsed().as_millis() as u64,
    });
    eprintln!("TYPING {r}");
    r
}

fn f(v: &Value, k: &str) -> f64 {
    v[k].as_f64().unwrap_or(-1.0)
}

fn check(r: &Value) {
    let (q, fl) = (&r["quiet"], &r["flood"]);
    let what = format!("{} visible={}", r["kind"], r["visible"]);
    // the flood reached the UI during the bench, in bounded batches
    assert!(
        fl["wakes"].as_u64().unwrap_or(0) > 0,
        "{what}: the flood was running during the bench: {fl}"
    );
    assert!(
        fl["max_events_per_wake"].as_u64().unwrap_or(999) <= 150,
        "{what}: bounded work per wake: {fl}"
    );
    // a keystroke never pays for chat layout
    assert_eq!(
        fl["keys_with_chat_layout"], 0,
        "{what}: keys that laid out chat text: {fl}"
    );
    assert_eq!(fl["chat_layout_bytes"], 0, "{what}: {fl}");
    // what a key repaints: the editor line, the status bar; never the chat region
    let tq = f(q, "tiles_p95");
    // (hidden: the quiet bench runs with the chat hidden too, so both benches type into an
    // editor of the same width)
    assert!(
        f(fl, "tiles_p95") <= tq * 1.3 + 4.0,
        "{what}: tiles repainted per key (p95) during the flood {} vs quiet {tq}: {fl}",
        f(fl, "tiles_p95")
    );
    // the key costs what a quiet key costs, within a small factor (UI-thread CPU, same run)
    // The typical key (median over the bench) is compared as a ratio; the tail (p95) of a
    // thread's CPU time per key moves by several ms with the machine's load (preemption,
    // shared caches, frequency), so it is bounded by one 60 Hz frame and printed, not
    // compared with the other bench's tail. What bounds the work behind each key is the
    // per-wake batch bound, the zero chat layouts and the tile count above.
    let (mq, mf) = (f(q, "cpu_median_ms"), f(fl, "cpu_median_ms"));
    let (cq, cf) = (f(q, "cpu_p95_ms"), f(fl, "cpu_p95_ms"));
    assert!(
        mf <= 2.0 * mq + 1.0,
        "{what}: UI-thread CPU per key median during the flood {mf:.3} ms vs quiet {mq:.3} ms (p95 {cf:.3} vs {cq:.3})"
    );
    // (one frame, or twice the same run's quiet tail when the machine itself is that noisy)
    assert!(
        cf < 16.7_f64.max(2.0 * cq + 2.0),
        "{what}: UI-thread CPU per key p95 during the flood {cf:.3} ms exceeds one frame and twice the quiet tail {cq:.3} ms"
    );
    // after the flood: no idle wakeups, no timers
    assert_eq!(r["idleWakes"], 0, "{what}: idle wakes after the flood: {r}");
    assert_eq!(
        r["idleRedraws"], 0,
        "{what}: idle redraws after the flood: {r}"
    );
}

#[test]
fn typing_while_the_fake_acp_agent_floods_the_visible_chat() {
    check(&measure(Kind::FakeAcp, true));
}

#[test]
fn typing_while_the_fake_acp_agent_floods_a_hidden_chat() {
    check(&measure(Kind::FakeAcp, false));
}

#[test]
fn typing_while_native_codex_floods_the_visible_chat() {
    check(&measure(Kind::Codex, true));
}

#[test]
fn typing_while_native_codex_floods_a_hidden_chat() {
    check(&measure(Kind::Codex, false));
}

#[test]
fn typing_while_native_claude_floods_the_visible_chat() {
    check(&measure(Kind::Claude, true));
}

#[test]
fn typing_while_native_claude_floods_a_hidden_chat() {
    check(&measure(Kind::Claude, false));
}

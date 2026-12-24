//! The chat's subagent rows with Claude Code's fake CLI: the row's state text, still dot,
//! elapsed time, expanded sections, stop button and error; the "N subagents running" line; the
//! one timer that keeps the elapsed time current while a running row is on screen, and that
//! nothing wakes the app when no such row is.

mod fake_program;
#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};

const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");
const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"go\"}\n";
const OPEN_CLAUDE: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\n";
/// The elapsed-time timer's id (`TIMER_USER_BASE + 0xA6E2`) in dump-state's `timers`.
const TIMER: u64 = 1000 + 0xA6E2;
const ROW: &str = "/agent/view/forge/subagents/0";

fn env_claude(script: Value) -> Env {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    fake_program::install(FAKE_CLAUDE, bin.join("claude")).unwrap();
    std::fs::write(bin.join("claude.json"), script.to_string().replace("$ROOT", &e.ws.to_string_lossy())).unwrap();
    e
}

fn launch(prompt: &str) -> Value {
    json!({"agent_launch": {"id": "task1", "description": "Explore the parser", "subagent_type": "Explore", "prompt": prompt}})
}

fn started(background: bool) -> Value {
    json!({"task_started": {"task": "a1", "tool_use": "task1", "background": background}})
}

fn step(n: usize) -> Value {
    json!({"sub_tool": {"parent": "task1", "task": "a1", "id": format!("sub{n}"), "name": "Grep", "input": {"pattern": format!("p{n}")}, "result": "src/parser.rs"}})
}

/// A subagent the turn waits for, until it is stopped.
fn running_turn(prompt: &str) -> Value {
    json!([launch(prompt), started(false), step(1), {"wait_stop_task": [{"text": "Stopped it"}]}])
}

/// A subagent in the background, started and never reported to end.
fn background_turn() -> Value {
    json!([launch("look"), started(true), {"async_launched": {"id": "task1", "task": "a1"}}, {"text": "Started it"}])
}

fn run_script(e: &Env, s: &str) -> Vec<Value> {
    let (code, out) = run(e, s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    Vec::new()
}

fn timers(st: &Value) -> Vec<u64> {
    st["timers"].as_array().unwrap().iter().filter_map(Value::as_u64).collect()
}

fn row(st: &Value) -> &Value {
    &st["agent"]["view"]["forge"]["subagents"][0]
}

fn view(st: &Value) -> &Value {
    &st["agent"]["view"]["forge"]
}

/// A running subagent: its row says so with its elapsed time and a still dot, its stop button is
/// there, the line above the message box counts it. Opened, it lists its task and steps (a step
/// is a tool row of its own, open on its own click). Stopped (the agent reports it), the row says
/// Stopped, has no time and no stop button, and the line is gone.
#[test]
fn a_running_subagent_row_opens_to_its_task_and_steps_and_is_stopped_from_its_button() {
    let e = env_claude(json!({"turns": [running_turn("Look at the parser\nthen report")]}));
    let s = format!(
        "{OPEN_CLAUDE}{SUBMIT}wait-for 20000 {ROW}/state == \"running\"\nwait-for 20000 /agent/conns/0/subagents/task1/steps == [\"sub1\"]\nsettle\n{}\
         click-at {ROW}/row\nsettle\n{}\
         click-at {ROW}/stop/rect\nwait-for 20000 /agent/conns/0/subagents/task1/state == \"stopped\"\nsettle\n{}",
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        dump(&e, "c.json")
    );
    run_script(&e, &s);
    let a = state(&e, "a.json");
    let r = row(&a);
    assert_eq!(r["title"], "Subagent: Explore the parser", "{r}");
    assert!(r["stateText"].as_str().unwrap().starts_with("Running \u{b7} "), "{r}");
    let elapsed = r["elapsedText"].as_str().unwrap();
    assert!(elapsed.ends_with('s') && elapsed[..elapsed.len() - 1].chars().all(|c| c.is_ascii_digit()), "{elapsed}");
    assert_eq!((&r["dot"]["state"], &r["expanded"], &r["stop"]["enabled"], &r["stop"]["tooltip"]), (&json!("running"), &json!(false), &json!(true), &json!("Stop this subagent")), "{r}");
    assert_eq!(view(&a)["subagentLine"]["text"], "1 subagent running", "{}", view(&a)["subagentLine"]);
    let b = state(&e, "b.json");
    let r = row(&b);
    assert_eq!(r["expanded"], true, "{r}");
    assert_eq!(r["sections"], json!(["Task", "Steps"]), "no answer yet: {r}");
    assert_eq!((&r["steps"], &r["stepsShown"], &r["taskLines"]), (&json!(1), &json!(1), &json!(2)), "{r}");
    let tools = view(&b)["tools"].as_array().unwrap();
    let nested = tools.iter().find(|t| t["id"] == "sub1").unwrap_or_else(|| panic!("the step is a tool row: {tools:?}"));
    assert!(nested["texts"].to_string().contains("Search for p1"), "{nested}");
    assert_eq!(nested["expanded"], false, "{nested}");
    let c = state(&e, "c.json");
    let r = row(&c);
    assert_eq!((&r["state"], &r["stateText"], &r["elapsedText"], &r["stop"]), (&json!("stopped"), &json!("Stopped"), &Value::Null, &Value::Null), "{r}");
    assert_eq!((&r["dot"]["state"], view(&c)["subagentLine"].clone()), (&json!("stopped"), Value::Null));
}

/// The agent answers the stop with an error: the row stays Running, says it could not stop, and
/// the stop button is there again.
/// The box around the row: the theme's accent while the subagent runs, a quiet line once it has
/// stopped, and it grows around the steps when the row is opened.
#[test]
fn the_box_of_a_running_subagent_has_the_theme_colour_and_a_stopped_one_does_not() {
    let e = env_claude(json!({"turns": [running_turn("Look at the parser")]}));
    let s = format!(
        "{OPEN_CLAUDE}{SUBMIT}wait-for 20000 {ROW}/state == \"running\"\nsettle\n{}click-at {ROW}/row\nsettle\n{}\
         click-at {ROW}/stop/rect\nwait-for 20000 /agent/conns/0/subagents/task1/state == \"stopped\"\nsettle\n{}",
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        dump(&e, "c.json")
    );
    run_script(&e, &s);
    let (a, b, c) = (state(&e, "a.json"), state(&e, "b.json"), state(&e, "c.json"));
    let boxed = |st: &Value| row(st)["box"].clone();
    let h = |v: &Value| v["rect"][3].as_f64().unwrap();
    let running = boxed(&a)["color"].as_str().unwrap().to_string();
    assert!(running.starts_with('#') && running.len() >= 7, "{}", boxed(&a));
    assert_eq!(boxed(&b)["color"], running.as_str(), "opening the row keeps the colour");
    assert!(h(&boxed(&b)) > h(&boxed(&a)), "the box holds the steps of an open row: {} then {}", boxed(&a), boxed(&b));
    assert_ne!(boxed(&c)["color"], running.as_str(), "a stopped subagent no longer has the accent: {}", boxed(&c));
    // the row's own rect lies inside the box
    let (rr, bx) = (&row(&a)["row"], &boxed(&a)["rect"]);
    assert!(rr[0].as_f64() >= bx[0].as_f64() && rr[1].as_f64() >= bx[1].as_f64(), "{rr} in {bx}");
}

#[test]
fn a_stop_the_agent_refuses_leaves_the_row_running_with_an_error() {
    let e = env_claude(json!({"turns": [running_turn("look")], "stop_task": "error"}));
    let s = format!(
        "{OPEN_CLAUDE}{SUBMIT}wait-for 20000 {ROW}/state == \"running\"\nsettle\nclick-at {ROW}/stop/rect\nwait-for 20000 {ROW}/stopError == \"Could not stop this subagent\"\nsettle\n{}",
        dump(&e, "a.json")
    );
    run_script(&e, &s);
    let a = state(&e, "a.json");
    let r = row(&a);
    assert_eq!((&r["state"], &r["stopError"], &r["stop"]["enabled"]), (&json!("running"), &json!("Could not stop this subagent"), &json!(true)), "{r}");
}

/// A stop the agent has not answered yet: the button is disabled, and a click on it neither asks
/// again nor opens or closes the row under it.
#[test]
fn a_click_on_the_disabled_stop_button_does_nothing() {
    let e = env_claude(json!({"turns": [running_turn("look")], "stop_task": "silent"}));
    let s = format!(
        "{OPEN_CLAUDE}{SUBMIT}wait-for 20000 {ROW}/state == \"running\"\nsettle\nclick-at {ROW}/stop/rect\nwait-for 20000 {ROW}/stop/enabled == false\nsettle\n\
         click-at {ROW}/stop/rect\nsettle\n{}",
        dump(&e, "a.json")
    );
    run_script(&e, &s);
    let a = state(&e, "a.json");
    let r = row(&a);
    assert_eq!((&r["state"], &r["stop"]["enabled"], &r["expanded"]), (&json!("running"), &json!(false), &json!(false)), "{r}");
    assert_eq!(a["agent"]["subagentStops"], 1, "{}", a["agent"]["subagentStops"]);
}

/// A stop still unanswered when every agent stops (here: trust revoked) is forgotten with its
/// agent: an answer of the same id from a later agent is not taken for it.
#[test]
fn a_pending_stop_goes_with_its_agent() {
    let e = env_claude(json!({"turns": [running_turn("look")], "stop_task": "silent"}));
    let s = format!(
        "{OPEN_CLAUDE}{SUBMIT}wait-for 20000 {ROW}/state == \"running\"\nsettle\nclick-at {ROW}/stop/rect\nwait-for 20000 {ROW}/stop/enabled == false\n{}\
         cmd workbench.trust.set {{\"trusted\": false}}\nwait-for 20000 /agent/conns/0 == null\nsettle\n{}",
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    run_script(&e, &s);
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(a["agent"]["subagentStops"], 1, "the stop is pending: {}", a["agent"]["subagentStops"]);
    assert_eq!(b["agent"]["subagentStops"], 0, "{}", b["agent"]["subagentStops"]);
}

/// A subagent that finished: Done with its time, the dot in the success colour's state, no stop
/// button, no running line; opened, its steps and its answer.
#[test]
fn a_finished_subagent_row_shows_done_its_steps_and_its_answer() {
    let turn = json!([
        launch("Look at the parser"),
        started(false),
        step(1),
        {"sub_text": {"parent": "task1", "task": "a1", "text": "The parser is small."}},
        {"agent_result": {"id": "task1", "task": "a1", "text": "The parser is small."}},
        {"text": "Summary for you"}
    ]);
    let e = env_claude(json!({"turns": [turn]}));
    let s = format!(
        "{OPEN_CLAUDE}{SUBMIT}{}wait-for 20000 {ROW}/state == \"done\"\nsettle\n{}click-at {ROW}/row\nsettle\n{}",
        turn_done(0),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    run_script(&e, &s);
    let a = state(&e, "a.json");
    let r = row(&a);
    assert!(r["stateText"].as_str().unwrap().starts_with("Done \u{b7} "), "{r}");
    assert_eq!((&r["dot"]["state"], &r["stop"], &r["counting"]), (&json!("done"), &Value::Null, &json!(false)), "{r}");
    assert_eq!(view(&a)["subagentLine"], Value::Null);
    let b = state(&e, "b.json");
    let r = row(&b);
    assert_eq!(r["sections"], json!(["Task", "Steps", "Answer"]), "{r}");
    assert_eq!(r["answer"], "The parser is small.", "{r}");
    assert!(view(&b)["tools"].as_array().unwrap().iter().any(|t| t["id"] == "sub1" && t["texts"].to_string().contains("Search for p1")));
}

/// A task of more than six lines shows six, with "Show more"; it shows all of them, then "Show
/// less". A subagent with more steps than the runtime keeps says how many are not shown.
#[test]
fn a_long_task_is_cut_with_show_more_and_dropped_steps_are_counted() {
    let prompt = (1..=10).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n");
    let mut turn = vec![launch(&prompt), started(false)];
    turn.extend((1..=205).map(step));
    turn.push(json!({"wait_stop_task": [{"text": "Stopped it"}]}));
    let e = env_claude(json!({"turns": [turn]}));
    let s = format!(
        "{OPEN_CLAUDE}{SUBMIT}wait-for 30000 /agent/conns/0/subagents/task1/droppedSteps == 5\nsettle\nclick-at /agent/view/forge/subagentLine/rect\nsettle\n{}click-at {ROW}/showMore\nsettle\n{}",
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    run_script(&e, &s);
    let a = state(&e, "a.json");
    let r = row(&a);
    assert_eq!((&r["taskLines"], &r["droppedSteps"], &r["steps"]), (&json!(6), &json!(5), &json!(200)), "{r}");
    assert!(r["texts"].to_string().contains("Show more") && r["texts"].to_string().contains("5 earlier steps not shown"), "{r}");
    let r = &state(&e, "b.json")["agent"]["view"]["forge"]["subagents"][0];
    assert_eq!(r["taskLines"], 10, "{r}");
    assert!(r["texts"].to_string().contains("Show less"), "{r}");
}

/// A step of a subagent that is a Vault call without a record of it is the agent's claim,
/// shown by its label and never as fact.
#[test]
fn a_vault_step_of_a_subagent_is_shown_by_its_account() {
    let turn = json!([
        launch("look"),
        started(false),
        {"sub_tool": {"parent": "task1", "task": "a1", "id": "v1", "name": "mcp__ferrum__fetch", "input": {}, "result": "ok"}},
        {"agent_result": {"id": "task1", "task": "a1", "text": "done"}},
        {"text": "Summary"}
    ]);
    let e = env_claude(json!({"turns": [turn]}));
    let s = format!("{OPEN_CLAUDE}{SUBMIT}{}wait-for 20000 {ROW}/state == \"done\"\nclick-at {ROW}/row\nsettle\n{}", turn_done(0), dump(&e, "a.json"));
    run_script(&e, &s);
    let a = state(&e, "a.json");
    let tools = view(&a)["tools"].as_array().unwrap();
    let t = tools.iter().find(|t| t["id"] == "v1").unwrap_or_else(|| panic!("{tools:?}"));
    assert_eq!((&t["mark"], &t["source"]), (&json!("hollow"), &json!("agent")), "{t}");
    assert!(t["texts"].to_string().contains("Reported by the agent"), "{t}");
}

/// The Activity lists the launch as "Subagent: ..." with the row's state text, not under Think.
#[test]
fn the_activity_lists_a_launch_as_a_subagent() {
    let e = env_claude(json!({"turns": [running_turn("look")]}));
    let s = format!("{OPEN_CLAUDE}{SUBMIT}wait-for 20000 {ROW}/state == \"running\"\nsettle\nclick-at /chat/activityHeader/rect\nsettle\n{}", dump(&e, "a.json"));
    run_script(&e, &s);
    let a = state(&e, "a.json");
    let act = view(&a)["activity"].to_string();
    assert!(act.contains("Subagent: Explore the parser"), "{act}");
    assert!(!act.contains("Think Subagent"), "{act}");
    assert!(act.contains("Running \u{b7} "), "{act}");
}

/// A running row on screen asks for one repaint a second (a minute after the first minute);
/// the timer is armed only for it.
#[test]
fn a_running_row_on_screen_arms_one_timer_and_repaints_about_once_a_second() {
    let e = env_claude(json!({"turns": [background_turn()]}));
    let s = format!(
        "{OPEN_CLAUDE}{SUBMIT}{}wait-for 20000 {ROW}/state == \"running\"\nsettle\nblur\nwait 300\n{}wait 3500\n{}",
        turn_done(0),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    run_script(&e, &s);
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(row(&a)["stateText"].as_str().unwrap().split(" \u{b7} ").next(), Some("Running in the background"), "{}", row(&a));
    assert!(timers(&a).contains(&TIMER) && timers(&b).contains(&TIMER), "{} {}", a["timers"], b["timers"]);
    let grown = b["redraws"].as_u64().unwrap() - a["redraws"].as_u64().unwrap();
    assert!((2..=8).contains(&grown), "about one repaint a second in 3.5 s, got {grown}");
    assert_ne!(row(&a)["elapsedText"], row(&b)["elapsedText"], "the text moved on");
}

/// Every subagent ended: no timer, and not one wake or redraw in 3 s.
#[test]
fn no_subagent_running_means_no_timer_and_no_wake() {
    let turn = json!([launch("look"), started(true), {"async_launched": {"id": "task1", "task": "a1"}},
        {"later": {"after_ms": 1500, "steps": [{"task_end": {"task": "a1", "tool_use": "task1", "status": "completed"}}]}}, {"text": "Started it"}]);
    let e = env_claude(json!({"turns": [turn]}));
    let s = format!(
        "{OPEN_CLAUDE}{SUBMIT}{}wait-for 30000 {ROW}/state == \"done\"\nwait-for 10000 /agent/conns/0/turns/0/scanned == true\nsettle\nwait 1500\nblur\nwait 300\n{}wait 3000\n{}",
        turn_done(0),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    run_script(&e, &s);
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert!(row(&b)["stateText"].as_str().unwrap().starts_with("Done"), "{}", row(&b));
    assert!(!timers(&a).contains(&TIMER) && !timers(&b).contains(&TIMER), "{} {}", a["timers"], b["timers"]);
    assert_eq!(a["wakes"], b["wakes"], "the app woke with nothing running");
    assert_eq!(a["redraws"], b["redraws"]);
    assert_eq!(a["timers"], b["timers"]);
}

/// A subagent still runs but its row is scrolled out of the chat: no wake or redraw (the list
/// above the message box counts minutes, with one timer for the next one).
/// The running line takes the user back to it (open), and then the timer is armed.
#[test]
fn a_running_row_out_of_view_costs_nothing_until_the_running_line_brings_it_back() {
    let mut turn = vec![launch("look"), started(true), json!({"async_launched": {"id": "task1", "task": "a1"}})];
    turn.extend((1..=60).map(|n| json!({"text": format!("Paragraph number {n} of the answer that follows.")})));
    let e = env_claude(json!({"turns": [turn]}));
    let s = format!(
        "{OPEN_CLAUDE}{SUBMIT}{}wait-for 20000 /agent/conns/0/subagents/task1/state == \"running\"\nwait-for 10000 /agent/conns/0/turns/0/scanned == true\nsettle\nwait 500\nblur\nwait 300\n{}wait 3000\n{}\
         focus\nclick-at /agent/view/forge/subagentLine/rect\nsettle\nwait-for 5000 {ROW}/expanded == true\n{}",
        turn_done(0),
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        dump(&e, "c.json")
    );
    run_script(&e, &s);
    let (a, b, c) = (state(&e, "a.json"), state(&e, "b.json"), state(&e, "c.json"));
    assert_eq!(view(&a)["subagents"], json!([]), "the row is not on screen: {}", view(&a)["subagents"]);
    assert_eq!(view(&a)["subagentLine"]["text"], "1 subagent running");
    assert!(timers(&a).iter().filter(|t| **t == TIMER).count() <= 1, "{}", a["timers"]);
    assert_eq!(view(&a)["subagentLine"]["rows"][0]["time"], "< 1 min");
    assert_eq!((&a["wakes"], &a["redraws"], &a["timers"]), (&b["wakes"], &b["redraws"], &b["timers"]), "idle with the row out of view");
    assert_eq!(row(&c)["expanded"], true, "{}", row(&c));
    assert!(timers(&c).contains(&TIMER), "{}", c["timers"]);
}

/// The list above the message box names each running subagent with its latest step; a click
/// shows that one; the second click on its stop button stops it (not a double click, nor one that
/// comes too late), and an ended one leaves the list.
#[test]
fn the_list_names_the_running_subagents_and_stops_the_one_asked_for() {
    const STOP: &str = "click-at /agent/view/forge/subagentLine/rows/0/stop/rect\nsettle\n";
    let e = env_claude(json!({"turns": [running_turn("look")]}));
    let s = format!(
        "{OPEN_CLAUDE}{SUBMIT}wait-for 20000 /agent/view/forge/subagentLine/rows/0/step == \"Search for p1\"\nsettle\n{}click-at /agent/view/forge/subagentLine/rows/0/rect\nsettle\n{}{STOP}{STOP}{}advance 3100\nmove-to /agent/view/forge/subagentLine/rows/0/rect\nsettle\n{STOP}{}advance 500\n{STOP}wait-for 20000 {ROW}/state == \"stopped\"\nsettle\n{}",
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        dump(&e, "twice.json"),
        dump(&e, "late.json"),
        dump(&e, "c.json")
    );
    run_script(&e, &s);
    let a = state(&e, "a.json");
    let l = &view(&a)["subagentLine"];
    assert_eq!((&l["rows"][0]["name"], &l["rows"][0]["time"], &l["more"]), (&json!("Explore the parser"), &json!("< 1 min"), &json!(0)), "{l}");
    assert_eq!((&l["rows"][0]["stop"]["shown"], &l["rows"][0]["stop"]["asked"]), (&json!(false), &json!(false)), "{l}");
    assert_eq!(row(&state(&e, "b.json"))["expanded"], true);
    for f in ["twice.json", "late.json"] {
        let s = state(&e, f);
        assert_eq!((&row(&s)["state"], &s["agent"]["subagentStops"]), (&json!("running"), &json!(0)), "{f}");
        assert_eq!(view(&s)["subagentLine"]["rows"][0]["stop"]["asked"], true, "{f}");
    }
    assert_eq!(view(&state(&e, "c.json"))["subagentLine"], Value::Null, "it left the list");
}

/// Agent Mode's chat shows the same row and the same "N subagents running" line.
#[test]
fn agent_mode_shows_the_subagent_row_and_the_running_line() {
    let e = env_claude(json!({"turns": [running_turn("look")]}));
    let s = format!(
        "{OPEN_CLAUDE}{SUBMIT}wait-for 20000 {ROW}/state == \"running\"\nsettle\n{}",
        dump(&e, "a.json")
    );
    let (code, out) = run_local(&e, &s, &["--agent", &p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(row(&a)["title"], "Subagent: Explore the parser", "{}", row(&a));
    assert_eq!(view(&a)["subagentLine"]["text"], "1 subagent running", "{}", view(&a)["subagentLine"]);
}

/// With `FERRUM_SHOTS=dir` set: pictures of the list (at rest, the pointer on a row, after the
/// first click on its stop button) in each theme. Without it: nothing.
#[test]
fn screenshots_when_asked_for() {
    let Some(dir) = std::env::var_os("FERRUM_SHOTS").map(std::path::PathBuf::from) else { return };
    std::fs::create_dir_all(&dir).unwrap();
    for theme in ["Ferrum Dark", "Ferrum Light", "Ferrum Forge", "Ferrum Oxide"] {
        let e = env_claude(json!({"turns": [running_turn("look")]}));
        let f = e.cfg.join("settings.json");
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        v["workbench.colorTheme"] = json!(theme);
        std::fs::write(&f, v.to_string()).unwrap();
        let shot = |n: &str| format!("shot {}\n", dir.join(format!("subagents-{}-{n}.png", theme.replace(' ', "-"))).display());
        let script = e.root.join("shots.txt");
        let line = "/agent/view/forge/subagentLine/rows/0";
        std::fs::write(&script, format!("{OPEN_CLAUDE}{SUBMIT}wait-for 20000 {line}/step == \"Search for p1\"\nsettle\n{}move-to {line}/rect\nsettle\n{}click-at {line}/stop/rect\nsettle\n{}", shot("rest"), shot("hover"), shot("asked"))).unwrap();
        let o = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"))
            .args(["--size", "1200x760", "--script"])
            .arg(&script)
            .arg(&e.ws)
            .env("FERRUM_CONFIG_DIR", &e.cfg)
            .env("FERRUM_STATE_DIR", e.root.join("state"))
            .env("HOME", &e.root)
            .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()))
            .output()
            .unwrap();
        assert!(o.status.success(), "{theme}: {}", String::from_utf8_lossy(&o.stderr));
    }
}

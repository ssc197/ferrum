//! The chat panel in Forge style:
//! the header (Chat / Review / History, `+`, `···`), the permission card without a primary
//! option, queued messages, the composer's context gauge and the "is editing" line tag, on
//! the real `ferrum` binary with the fake ACP agent. Positions come from dump-state.
//!
//! `FERRUM_SHOTS=<dir> cargo test -p ferrum --test forge_chat -- --ignored screenshots`
//! writes the screenshots.

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};

fn submit(text: &str) -> String {
    format!("cmd workbench.action.chat.submit {{\"text\": \"{text}\"}}\n")
}

/// A turn that reports usage, then waits on a permission card for an edit of `a.txt`.
fn card_turn(used: u64) -> Value {
    json!([[
        {"text": "I'll tighten the separator branch in `a.txt`."},
        {"tool": {"id": "r1", "kind": "read", "title": "Read a.txt", "status": "completed", "locations": [{"path": "$ROOT/a.txt", "line": 1}]}},
        {"usage": {"used": used, "size": 200000}},
        {"tool": {"id": "t1", "kind": "edit", "title": "Edit a.txt", "status": "pending", "locations": [{"path": "$ROOT/a.txt", "line": 2}],
            "content": [{"type": "diff", "path": "$ROOT/a.txt", "oldText": "one\ntwo\n", "newText": "one\n2\n"}]}},
        {"permission": {"tool_id": "t1", "tool_call": {"kind": "edit", "title": "Edit a.txt"}, "then_write_disk": {"path": "$ROOT/a.txt", "content": "one\n2\n"}}},
        {"tool_update": {"id": "t1", "status": "completed"}},
        {"text": "Done."}
    ], [{"text": "second done"}]])
}

fn files(e: &Env) {
    std::fs::write(e.ws.join("a.txt"), "one\ntwo\nthree\n").unwrap();
}

fn ok(e: &Env, s: &str, args: &[&str]) {
    let (code, out) = run(e, s, args);
    assert_eq!(code, 0, "{out}");
}

#[test]
fn header_has_chat_review_history_new_and_more_in_keyboard_order() {
    let e = env(true, "claude", json!([]));
    ok(&e, &format!("{OPEN}settle\n{}", dump(&e, "h.json")), &[&p(&e.ws)]);
    let st = state(&e, "h.json");
    let h = &st["chat"]["header"];
    assert_eq!(h["tabs"].as_array().map(|t| t.iter().map(|x| x["label"].clone()).collect::<Vec<_>>()), Some(vec![json!("Agent"), json!("Review"), json!("History")]), "{h}");
    assert_eq!(h["tabs"][0]["active"], true, "{h}");
    assert_eq!(h["tabs"][2]["active"], false, "History is underlined only while its list shows: {h}");
    let acts: Vec<String> = st["agent"]["view"]["acts"].as_array().unwrap().iter().map(|a| a["act"].as_str().unwrap().to_string()).collect();
    let head: Vec<&str> = acts.iter().map(String::as_str).filter(|a| ["ReviewTab", "History", "Follow", "NewChat", "More", "Hide", "Review", "Handoff"].contains(a)).collect();
    assert_eq!(head, ["ReviewTab", "History", "NewChat", "More"], "Follow, Review, Handoff and Hide live in the ··· menu: {acts:?}");
    // the header is 44 px with the divider at its bottom
    let r = h["rect"].as_array().unwrap();
    assert_eq!(r[3].as_f64(), Some(44.0), "{h}");
}

#[test]
fn the_more_menu_holds_follow_review_and_hide() {
    let e = env(true, "claude", json!([]));
    let s = format!("{OPEN}settle\nclick-at /chat/header/more\nsettle\n{}key escape\ncmd agent.followInSideGroup\nsettle\n{}click-at /chat/header/more\nsettle\nkey up\nkey enter\nsettle\n{}", dump(&e, "menu.json"), dump(&e, "follow.json"), dump(&e, "hidden.json"));
    ok(&e, &s, &[&p(&e.ws)]);
    assert_eq!(state(&e, "menu.json")["contextMenu"], json!(["Follow Agent", "Review Changes", "Hide Chat"]), "no session yet: no handoff");
    let f = state(&e, "follow.json");
    assert_eq!(f["chat"]["header"]["follow"], true, "the eye shows while following: {}", f["chat"]["header"]);
    assert!(f["agent"]["view"]["acts"].to_string().contains("\"Follow\""), "the eye is an action");
    let h = state(&e, "hidden.json");
    assert_eq!(h["auxVisible"], false, "the last entry hides the chat");
}

#[test]
fn header_tabs_switch_the_container_and_history_opens_the_list_in_the_panel() {
    let e = env(true, "claude", json!([[{"text": "hello"}]]));
    let s = format!(
        "{OPEN}{}{}settle\nclick-at /chat/header/tabs/1/rect\nsettle\n{}click-at /chat/header/tabs/0/rect\nsettle\n{}click-at /chat/header/tabs/2/rect\nwait-for 10000 /chat/historyTab != null\nsettle\n{}",
        submit("hi"),
        turn_done(0),
        dump(&e, "review.json"),
        dump(&e, "chat.json"),
        dump(&e, "history.json")
    );
    ok(&e, &s, &[&p(&e.ws)]);
    assert_eq!(state(&e, "review.json")["chat"]["view"], "workbench.view.agentReview");
    assert_eq!(state(&e, "chat.json")["chat"]["view"], "workbench.panel.chat");
    let h = state(&e, "history.json");
    assert_eq!(h["quickInput"], Value::Null, "History shows the list in the panel, not the Quick Pick");
    assert_eq!(h["chat"]["header"]["tabs"][2]["active"], true, "{}", h["chat"]["header"]);
    assert_eq!(h["chat"]["view"], "workbench.panel.chat");
}

#[test]
fn the_permission_card_offers_no_primary_option_and_shows_the_gauge() {
    let e = env(true, "claude", card_turn(76000));
    files(&e);
    let s = format!("{OPEN}{}wait-for 15000 /agent/cards >= 1\nsettle\n{}", submit("go"), dump(&e, "c.json"));
    ok(&e, &s, &[&p(&e.ws)]);
    let st = state(&e, "c.json");
    let cards = st["chat"]["cards"].as_array().unwrap_or_else(|| panic!("{}", st["chat"]));
    let opts = cards[0]["options"].as_array().unwrap_or_else(|| panic!("{}", cards[0]));
    assert!(opts.len() >= 2, "{opts:?}");
    assert_eq!(opts[0]["label"], "Deny");
    assert!(opts.iter().all(|o| o["primary"] == false), "nothing nudges towards allowing: {opts:?}");
    assert_eq!(st["chat"]["gauge"]["pct"], 38, "{}", st["chat"]);
    assert_eq!(st["chat"]["gauge"]["warning"], false);
    assert_eq!(st["chat"]["gauge"]["tooltip"], "Context used: 76k of 200k tokens");
    // the guard is unchanged: options are not taken before it elapses
    assert_eq!(cards[0]["guarded"], true);
}

#[test]
fn the_gauge_is_hidden_until_usage_and_warns_at_the_threshold() {
    let e = env(true, "claude", json!([]));
    ok(&e, &format!("{OPEN}settle\n{}", dump(&e, "none.json")), &[&p(&e.ws)]);
    assert_eq!(state(&e, "none.json")["chat"]["gauge"], Value::Null);
    let e = env(true, "claude", card_turn(182000));
    files(&e);
    ok(&e, &format!("{OPEN}{}wait-for 15000 /agent/cards >= 1\nsettle\n{}", submit("go"), dump(&e, "w.json")), &[&p(&e.ws)]);
    let g = &state(&e, "w.json")["chat"]["gauge"];
    assert_eq!(g["pct"], 91, "{g}");
    assert_eq!(g["warning"], true, "at or above 90 %: {g}");
}

#[test]
fn a_queued_message_shows_its_tag_and_remove_removes_it() {
    let e = env(true, "claude", card_turn(1000));
    files(&e);
    let s = format!(
        "{OPEN}{}wait-for 15000 /agent/cards >= 1\n{}wait-for 5000 /agent/send/queued >= 1\nsettle\n{}click-at /chat/queued/0/remove\nsettle\n{}",
        submit("go"),
        submit("Also update the docs comment"),
        dump(&e, "q.json"),
        dump(&e, "r.json")
    );
    ok(&e, &s, &[&p(&e.ws)]);
    let q = &state(&e, "q.json")["chat"]["queued"];
    assert_eq!(q[0]["tag"], "Queued", "{q}");
    assert_eq!(q[0]["text"], "Also update the docs comment", "{q}");
    let r = state(&e, "r.json");
    assert_eq!(r["chat"]["queued"], json!([]), "{}", r["chat"]);
    assert_eq!(r["agent"]["send"]["queued"], json!([]), "{}", r["agent"]["send"]);
}

/// While a permission card waits, a queued message's row can lie partly below the conversation (the
/// card is held where it is). The buttons are hit only where they are in the conversation: the
/// dump reports the visible part (its middle presses Remove), and the part outside, where the
/// activity header lies, presses nothing of the row.
#[test]
fn a_queued_messages_remove_is_pressed_only_where_it_is_in_the_conversation() {
    let steps = |e: &Env, tail: &str| {
        format!(
            "{OPEN}{}wait-for 15000 /agent/cards >= 1\n{}wait-for 5000 /agent/send/queued >= 1\nsettle\n{}{tail}",
            submit("go"),
            submit("Also update the docs comment"),
            dump(e, "q.json")
        )
    };
    let e = env(true, "claude", card_turn(1000));
    files(&e);
    ok(&e, &steps(&e, ""), &[&p(&e.ws)]);
    let st = state(&e, "q.json");
    let rect = |v: &Value| -> Vec<f64> { v.as_array().unwrap().iter().map(|n| n.as_f64().unwrap()).collect() };
    let tr = rect(&st["agent"]["view"]["transcriptRect"]);
    let rm = rect(&st["chat"]["queued"][0]["remove"]);
    assert!(rm[1] >= tr[1] - 0.5 && rm[1] + rm[3] <= tr[1] + tr[3] + 0.5, "the dumped Remove lies in the conversation: {rm:?} {tr:?}");
    // (a row wholly in view would have its whole 22 px button here: the test needs the cut one)
    assert!(rm[3] < 22.0 - 0.5, "the row is only partly in view while the card is held: {rm:?}");
    let (x, y) = (rm[0] + rm[2] * 0.5, tr[1] + tr[3] + 4.0);
    let e = env(true, "claude", card_turn(1000));
    files(&e);
    ok(&e, &steps(&e, &format!("click {x} {y}\nsettle\n{}", dump(&e, "after.json"))), &[&p(&e.ws)]);
    let after = state(&e, "after.json");
    // (the click opens the Activity section that lies there, so the row may scroll out)
    assert_eq!(after["agent"]["send"]["queued"].as_array().map(Vec::len), Some(1), "a click below the conversation, under the cut button, did not remove the message: {}", after["agent"]["send"]);
}

#[test]
fn the_composer_is_plus_gauge_mode_model_and_send_then_stop() {
    let e = env(true, "claude", card_turn(1000));
    files(&e);
    let s = format!("{OPEN}settle\n{}{}wait-for 15000 /agent/cards >= 1\nsettle\n{}", dump(&e, "idle.json"), submit("go"), dump(&e, "busy.json"));
    ok(&e, &s, &[&p(&e.ws)]);
    let idle = &state(&e, "idle.json")["chat"]["composer"];
    assert_eq!(idle["placeholder"], "Message Fake Agent \u{2014} @ to add context, / for commands", "{idle}");
    assert_eq!(idle["send"]["enabled"], false, "empty input: Send is disabled: {idle}");
    assert_eq!(idle["stop"], Value::Null);
    let busy = state(&e, "busy.json");
    let c = &busy["chat"]["composer"];
    assert!(c["stop"]["rect"].is_array(), "Stop while a turn runs: {c}");
    let stops = busy["agent"]["view"]["acts"].as_array().unwrap().iter().filter(|a| a["act"] == "Stop").count();
    assert_eq!(stops, 1, "one Stop, in the message box");
    assert!(c["send"]["rect"].is_array(), "Send stays (it queues): {c}");
    let acts: Vec<Value> = c["chips"].as_array().map(|a| a.iter().map(|x| x["act"].clone()).collect()).unwrap_or_default();
    // no agent picker: the agent is fixed per chat; `+` (attach) first, the mode, then
    // the model the fake agent offers
    assert_eq!(acts.first(), Some(&json!("Attach")), "{c}");
    assert!(!acts.contains(&json!("PickAgent")), "{c}");
    let mode = acts.iter().position(|a| *a == "PickMode").expect("mode dropdown");
    let model = acts.iter().position(|a| *a == "PickModel").expect("model dropdown");
    assert!(mode < model, "{c}");
    let (sx, mx) = (c["send"]["rect"][0].as_f64().unwrap(), c["chips"][model]["rect"][0].as_f64().unwrap());
    assert!(mx < sx, "the dropdowns are left of Send: {c}");
}

/// Two agents can start a chat: New Chat shows "Start a chat with..." with a card per
/// agent (the chat's agent preselected); a pick is the new chat's agent and is remembered
/// as the next default; the first message fixes it and the choice goes.
#[test]
fn new_chat_with_two_agents_offers_the_choice_and_remembers_it() {
    let e = env(true, "claude", json!([[{"text": "from b"}]]));
    let mut st: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
    let mut b = st["ferrum.agent.customAgents"][0].clone();
    b["id"] = json!("fakeb");
    b["name"] = json!("Fake B");
    st["ferrum.agent.customAgents"].as_array_mut().unwrap().push(b);
    std::fs::write(e.cfg.join("settings.json"), st.to_string()).unwrap();
    let s = format!(
        "{OPEN}wait-for 60000 /agent/availKind/fakeb == \"ready\"\ncmd workbench.action.chat.newChat {{\"agent\": \"fake\"}}\nsettle\n{}click-at /chat/choice/cards/1/rect\nsettle\n{}{}wait-for 15000 /agent/conns contains \"from b\"\nsettle\n{}cmd workbench.action.chat.newChat\nsettle\n{}",
        dump(&e, "offer.json"),
        dump(&e, "picked.json"),
        submit("hi"),
        dump(&e, "sent.json"),
        dump(&e, "again.json")
    );
    ok(&e, &s, &[&p(&e.ws)]);
    let o = state(&e, "offer.json");
    assert_eq!(o["chat"]["choosing"], "NewChat", "{}", o["chat"]);
    let cards = &o["chat"]["choice"]["cards"];
    assert_eq!(cards.as_array().map(|c| c.iter().map(|x| x["id"].clone()).collect::<Vec<_>>()), Some(vec![json!("fake"), json!("fakeb")]), "{cards}");
    assert_eq!(cards[0]["selected"], true, "the chat's agent is preselected");
    assert!(o["chat"]["composer"]["placeholder"].as_str().unwrap().contains("Fake Agent"), "the composer stays");
    let pk = state(&e, "picked.json");
    assert_eq!(pk["chat"]["agent"], "fakeb");
    assert_eq!(pk["chat"]["lastChoice"], "fakeb");
    assert!(pk["chat"]["composer"]["placeholder"].as_str().unwrap().contains("Fake B"), "{}", pk["chat"]["composer"]);
    let sent = state(&e, "sent.json");
    assert_eq!(sent["chat"]["choosing"], Value::Null, "the first message fixes the agent");
    let again = state(&e, "again.json");
    // New Chat with no argument opens the agent menu (no cards, nothing
    // starts by itself); "the last choice is the default" is now "the last choice is the highlighted row"
    assert_eq!(again["chat"]["choosing"], Value::Null, "the menu starts nothing: {}", again["chat"]);
    assert_eq!(again["chat"]["agent"], "fakeb", "the chat on screen is unchanged");
    assert_eq!(again["dropdown"]["rows"][2]["label"], "Fake B", "{}", again["dropdown"]);
    assert_eq!(again["dropdown"]["selected"], 2, "the last choice's row is highlighted: {}", again["dropdown"]);
}

/// One agent can start a chat: New Chat naming it starts with it, no question (the script names the agent;
/// New Chat with no argument opens the menu, see the next test).
#[test]
fn new_chat_with_one_agent_starts_directly() {
    let e = env(true, "claude", json!([]));
    ok(&e, &format!("{OPEN}cmd workbench.action.chat.newChat {{\"agent\": \"fake\"}}\nsettle\n{}", dump(&e, "n.json")), &[&p(&e.ws)]);
    let n = state(&e, "n.json");
    assert_eq!(n["chat"]["available"], json!(["fake"]), "{}", n["chat"]);
    assert_eq!(n["chat"]["choosing"], Value::Null);
    assert_eq!(n["chat"]["choice"], Value::Null);
    assert_eq!(n["chat"]["agent"], "fake");
}

/// The + button shows the menu even with one agent; Terminal is
/// always a second choice; nothing starts until a row is picked.
#[test]
fn the_plus_button_shows_the_menu_even_with_one_agent() {
    let e = env(true, "claude", json!([]));
    ok(&e, &format!("{OPEN}click-at /chat/header/newChat\nsettle\n{}", dump(&e, "n.json")), &[&p(&e.ws)]);
    let n = state(&e, "n.json");
    let labels: Vec<&str> = n["dropdown"]["rows"].as_array().unwrap_or_else(|| panic!("{n}")).iter().map(|r| r["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["Terminal", "Fake Agent", "+ Add more agents"]);
    assert_eq!(n["chat"]["choosing"], Value::Null);
    assert_eq!(n["agent"]["terminal"]["chats"].as_array().map(Vec::len), Some(0));
}

#[test]
fn the_line_the_agent_edits_is_tagged_in_the_editor() {
    let turns = json!([[
        {"tool": {"id": "e1", "kind": "edit", "title": "Edit a.txt", "status": "in_progress", "locations": [{"path": "$ROOT/a.txt", "line": 2}]}},
        {"sleep_ms": 4000},
        {"tool_update": {"id": "e1", "status": "completed"}},
        {"text": "done"}
    ]]);
    let e = env(true, "claude", turns);
    files(&e);
    let s = format!(
        "{OPEN}cmd agent.followInSideGroup\n{}wait-for 15000 /agent/follow/shown/doing == \"Writing\"\nwait 300\nsettle\n{}{}settle\n{}",
        submit("go"),
        dump(&e, "w.json"),
        turn_done(0),
        dump(&e, "end.json")
    );
    ok(&e, &s, &[&p(&e.ws), &p(&e.ws.join("a.txt"))]);
    let w = state(&e, "w.json");
    let tags = &w["active"]["display"]["lineTags"];
    assert_eq!(tags[0]["line"], 2, "{tags} {}", w["agent"]["follow"]);
    assert_eq!(tags[0]["text"], "Fake Agent is editing", "{tags}");
    assert_eq!(state(&e, "end.json")["active"]["display"]["lineTags"], json!([]), "the tag goes when the turn ends");
}

/// Frame cost with the chat open (a transcript, a permission card, the gauge): run on
/// demand, against another build with `FERRUM_BENCH_BIN=<path to ferrum>`; prints the
/// `bench-paint` line.
/// `FERRUM_BENCH_BIN=target/release/ferrum cargo test -p ferrum --test forge_chat -- --ignored bench_paint_chat --nocapture`
#[test]
#[ignore]
fn bench_paint_chat() {
    let bin = std::env::var("FERRUM_BENCH_BIN").unwrap_or_else(|_| env!("CARGO_BIN_EXE_ferrum").to_string());
    let e = env(true, "claude", card_turn(76000));
    files(&e);
    let sp = e.root.join("bench.txt");
    std::fs::write(&sp, format!("{OPEN}{}wait-for 15000 /agent/cards >= 1\nwait 500\nsettle\nbench-paint 60\nbench-paint 60\n", submit("go"))).unwrap();
    let mut cmd = std::process::Command::new(bin);
    cmd.arg("--size").arg("1440x900").arg("--screenshot").arg(e.root.join("b.png")).arg("--script").arg(&sp).arg(&e.ws).arg(e.ws.join("a.txt"));
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", e.root.join("state")).env("FERRUM_LOG", "warn").env("PATH", "/usr/bin:/bin");
    let o = cmd.output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    for l in out.lines().filter(|l| l.starts_with("bench-paint")) {
        println!("{l}");
    }
    assert!(o.status.success(), "{out}{}", String::from_utf8_lossy(&o.stderr));
}

/// Screenshots for review (not golden images): the transcript with a permission card, a
/// queued message and the gauge; the editing highlight; the first-run agent picker; the
/// empty chat.
#[test]
#[ignore]
fn screenshots() {
    let dir = std::path::PathBuf::from(std::env::var("FERRUM_SHOTS").unwrap_or_else(|_| "/tmp/ferrum-forge-chat".into()));
    std::fs::create_dir_all(&dir).unwrap();
    let shot = |n: &str| format!("shot {}\n", dir.join(format!("{n}.png")).display());
    let run_shot = |e: &Env, s: &str, args: &[&str]| {
        let script_path = e.root.join("shots.txt");
        std::fs::write(&script_path, s).unwrap();
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"));
        cmd.arg("--size").arg("1440x900").arg("--screenshot").arg(dir.join("unused.png")).arg("--script").arg(&script_path).args(args);
        cmd.env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", e.root.join("state")).env("FERRUM_LOG", "warn").env("PATH", "/usr/bin:/bin");
        let o = cmd.output().unwrap();
        assert!(o.status.success(), "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    };
    // transcript, card, queue, gauge
    let e = env(true, "claude", card_turn(76000));
    files(&e);
    run_shot(
        &e,
        &format!(
            "{OPEN}{}settle\n{}{}wait-for 15000 /agent/cards >= 1\n{}wait-for 5000 /agent/send/queued >= 1\nwait 500\nsettle\n{}",
            shot("chat-empty"),
            "",
            submit("Tighten the separator branch and add a test"),
            submit("Also update the docs comment"),
            shot("chat-card-queue")
        ),
        &[&p(&e.ws), &p(&e.ws.join("a.txt"))],
    );
    // the editing highlight
    let turns = json!([[
        {"text": "Editing the second line."},
        {"tool": {"id": "e1", "kind": "edit", "title": "Edit a.txt", "status": "in_progress", "locations": [{"path": "$ROOT/a.txt", "line": 2}]}},
        {"sleep_ms": 5000},
        {"text": "done"}
    ]]);
    let e = env(true, "claude", turns);
    files(&e);
    run_shot(
        &e,
        &format!("{OPEN}cmd agent.followInSideGroup\n{}wait-for 15000 /agent/follow/shown/doing == \"Writing\"\nwait 500\nsettle\n{}", submit("go"), shot("chat-editing")),
        &[&p(&e.ws), &p(&e.ws.join("a.txt"))],
    );
    // first-run agent picker (nothing chosen)
    let e = env_with(true, "claude", json!([]), json!({"ferrum.agent.defaultAgent": ""}));
    run_shot(&e, &format!("cmd workbench.action.chat.open\nwait-for 15000 /agent/detecting == false\nwait 300\nsettle\n{}", shot("chat-first-run")), &[&p(&e.ws)]);
    // New Chat with two agents: "Start a chat with..."
    let e = env(true, "claude", json!([]));
    let mut st: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
    let mut b = st["ferrum.agent.customAgents"][0].clone();
    b["id"] = json!("fakeb");
    b["name"] = json!("Fake B");
    st["ferrum.agent.customAgents"].as_array_mut().unwrap().push(b);
    std::fs::write(e.cfg.join("settings.json"), st.to_string()).unwrap();
    run_shot(&e, &format!("{OPEN}wait-for 60000 /agent/availKind/fakeb == \"ready\"\ncmd workbench.action.chat.newChat {{\"agent\": \"fake\"}}\nsettle\n{}", shot("chat-new-choice")), &[&p(&e.ws)]);
}

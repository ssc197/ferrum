//! Terminal agents, Review by folder snapshot
//! the folder is snapshotted before the program starts and
//! compared when it exits and when the user opens Review or presses Refresh (never on a timer);
//! every difference is listed as "not attributed", control files first, with no Keep, Undo or
//! hunk action.
#![cfg(unix)]

mod term_env;

use serde_json::Value;
use std::path::Path;
use term_env::*;

const TITLE: &str = "Start Fake CLI (terminal agent) in this folder?";
const HEADING: &str = "Changed since this terminal chat started \u{2014} not attributed";
const NOTE: &str = "Other chats, other programs and you may have made some of these.";
const PARTIAL: &str = "This folder is too large to compare completely; some changes may be missing.";
const REVIEW_ID: &str = "workbench.view.agentReview";

/// The first start of the default fake in a fresh world, up to its spawn.
fn start() -> String {
    format!(
        "cmd workbench.action.chat.open\n\
         wait-for 20000 /agent/terminal/agents/0/state != \"checking\"\n\
         cmd agent.test.welcome {{\"do\": \"pick\", \"agent\": \"term:fake\"}}\n\
         wait-for 20000 /modal/message == \"{TITLE}\"\nsettle\n\
         advance 500\nscroll-at /modal/summary/listRect 20\nsettle\nscroll-at /modal/summary/listRect 20\nsettle\nscroll-at /modal/summary/listRect 20\nsettle\nadvance 500\nclick-at /modal/rects/0\nsettle\n\
         wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\nadvance 500\nclick-at /modal/rects/0\nsettle\n\
         wait-for 30000 /agent/terminal/counts/spawns == 1\n"
    )
}

/// Snapshots completed so far: `n`.
fn snapshots(n: u32) -> String {
    format!("wait-for 20000 /agent/terminal/counts/snapshots == {n}\nsettle\n")
}

fn script(e: &Env, steps: &str) {
    std::fs::write(&e.fake_script, steps).unwrap();
}

fn review(st: &Value) -> &Value {
    &chat(st, 0)["review"]
}

/// (path relative to the folder, change, dangerous) of each row.
fn rows(e: &Env, st: &Value) -> Vec<(String, String, bool)> {
    let ws = format!("{}/", e.ws.display());
    review(st)["rows"]
        .as_array()
        .expect("review.rows")
        .iter()
        .map(|r| (r["path"].as_str().unwrap().trim_start_matches(&ws).to_string(), r["change"].as_str().unwrap().to_string(), !r["dangerous"].is_null() && r["dangerous"] != false))
        .collect()
}

/// The Review view's state in a dump (its section as painted).
fn view(st: &Value) -> &Value {
    let v = st["auxViews"].as_array().expect("auxViews").iter().find(|v| v["id"] == REVIEW_ID).expect("the Review view");
    &v["state"]["terminal"]
}

/// The index of the Review view among the dump's `auxViews` (a click needs a fixed pointer).
const VIEW_AT: usize = 1;

fn assert_view_at(st: &Value) {
    assert_eq!(st["auxViews"][VIEW_AT]["id"], REVIEW_ID, "VIEW_AT moved");
}

fn read(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

#[test]
fn files_the_program_wrote_are_listed_after_it_exits() {
    let e = env();
    // a fixture repository under the folder
    std::fs::create_dir_all(e.ws.join("proj/.git")).unwrap();
    std::fs::write(e.ws.join("proj/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
    script(&e, "write a.txt hello\nwrite proj/.git/hooks/pre-commit zq7canary-not-a-secret\nexit 0\n");
    let st = run(&e, &format!("{}{}", start(), snapshots(2)));
    let r = rows(&e, &st);
    // (the hooks directory the program made is a row of its own, also dangerous)
    assert_eq!(r.len(), 3, "{}", review(&st));
    assert_eq!(r[0], ("proj/.git/hooks".into(), "created".into(), true), "{r:?}");
    assert_eq!(r[1], ("proj/.git/hooks/pre-commit".into(), "created".into(), true), "the hook before the plain file, dangerous: {r:?}");
    assert_eq!(r[2], ("a.txt".into(), "created".into(), false), "{r:?}");
    assert_eq!(review(&st)["partial"], false);
    assert!(review(&st)["at"].as_i64().unwrap() > 0);
    assert_eq!(chat(&st, 0)["state"], "exited");
}

#[test]
fn review_can_be_refreshed_while_it_runs() {
    let e = env();
    script(&e, "read-key\n");
    let b = e.ws.join("b.txt");
    let c = e.ws.join("c.txt");
    let d = e.dir.path().join("mid.json");
    let first = e.dir.path().join("first.json");
    let st = run(
        &e,
        &format!(
            "{}dump-state {}\n{}write-file {} hi\ncmd agent.reviewLastTurn\n{}dump-state {}\nwrite-file {} hi\nclick-at /auxViews/{VIEW_AT}/state/terminal/refresh\n{}",
            start(),
            first.display(),
            snapshots(1),
            b.display(),
            snapshots(2),
            d.display(),
            c.display(),
            snapshots(3)
        ),
    );
    // the "before" snapshot was complete when the process started (the spawn waited for it)
    assert_eq!(read(&first)["agent"]["terminal"]["counts"]["snapshots"], 1);
    // opening Review compared once: b.txt, the program still running
    let mid = read(&d);
    assert_eq!(rows(&e, &mid), vec![("b.txt".to_string(), "created".to_string(), false)]);
    assert_eq!(chat(&mid, 0)["state"], "running");
    assert_view_at(&st);
    // the Refresh button compared again: both
    let r = rows(&e, &st);
    assert_eq!(r.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), vec!["b.txt", "c.txt"], "{r:?}");
    assert_eq!(chat(&st, 0)["state"], "running");
}

#[test]
fn nothing_is_snapshotted_on_a_timer() {
    let e = env();
    script(&e, "read-key\n");
    let d = e.dir.path().join("idle-a.json");
    let st = run(&e, &format!("{}{}settle\ndump-state {}\nwait 3000\n", start(), snapshots(1), d.display()));
    let a = read(&d);
    assert_eq!(a["agent"]["terminal"]["counts"]["snapshots"], 1);
    assert_eq!(st["agent"]["terminal"]["counts"]["snapshots"], 1, "a snapshot was taken while the chat idled");
    assert_eq!(a["timers"], st["timers"], "a timer was armed while idle");
    assert_eq!(a["wakes"], st["wakes"], "the idle window woke: {} -> {}", a["wakes"], st["wakes"]);
}

#[test]
fn the_list_says_it_is_not_attributed_and_offers_no_undo() {
    let e = env();
    script(&e, "write a.txt hello\nexit 0\n");
    let d = e.dir.path().join("tab.json");
    let st = run(&e, &format!("{}{}settle\ndump-state {}\ncmd agent.reviewLastTurn\nsettle\n", start(), snapshots(2), d.display()));
    let v = view(&st);
    assert_eq!(v["heading"], HEADING);
    assert_eq!(v["note"], NOTE);
    let buttons: Vec<&str> = v["buttons"].as_array().unwrap().iter().map(|b| b["label"].as_str().unwrap()).collect();
    assert!(buttons.contains(&"Refresh") && buttons.contains(&"Open File"), "{buttons:?}");
    for no in ["Keep", "Revert This Turn", "Revert File", "Revert", "Undo", "Mark Reviewed", "Mark Unread", "Replay"] {
        assert!(!buttons.iter().any(|b| b.starts_with(no)), "{no} in {buttons:?}");
    }
    assert!(v["rows"][0]["text"].as_str().unwrap().contains("a.txt"), "{v}");
    // the tab's pill shows the row count after the exit
    assert_eq!(read(&d)["chat"]["header"]["reviewCount"], 1, "{}", read(&d)["chat"]);
    let ids: Vec<&Value> = st["auxViews"].as_array().unwrap().iter().map(|v| &v["id"]).collect();
    assert!(ids.contains(&&Value::from(REVIEW_ID)), "{ids:?}");
    assert!(!st.to_string().contains(CANARY));
}

#[test]
fn a_deleted_and_a_created_file_are_both_listed() {
    let e = env();
    std::fs::write(e.ws.join("old.txt"), "old\n").unwrap();
    script(&e, "write new.txt fresh\nrm old.txt\nexit 0\n");
    let st = run(&e, &format!("{}{}", start(), snapshots(2)));
    let mut r = rows(&e, &st);
    r.sort();
    assert_eq!(r, vec![("new.txt".to_string(), "created".to_string(), false), ("old.txt".to_string(), "deleted".to_string(), false)]);
}

#[test]
fn a_partial_snapshot_says_so_in_the_first_row() {
    let e = env();
    for i in 0..6 {
        std::fs::write(e.ws.join(format!("f{i}.txt")), "x\n").unwrap();
    }
    script(&e, "write g.txt x\nexit 0\n");
    let steps = format!("{}{}cmd agent.reviewLastTurn\nsettle\n", start(), snapshots(2));
    let st = run_args(&e, &steps, &[], &[("FERRUM_TEST_SNAPSHOT_MAX_ENTRIES", "3")]);
    assert_eq!(review(&st)["partial"], true, "{}", review(&st));
    let v = view(&st);
    assert_eq!(v["rows"][0]["text"], PARTIAL, "{v}");
}


/// The chat's state line while the start waits for the folder's "before" snapshot.
const WAIT_TEXT: &str = "Comparing the folder before the start\u{2026}";
/// A terminal chat's Review sentence for a "before" snapshot that is the folder's last complete
/// one (its own sentence, not the turns').
const APPROX: &str = "This folder's file system does not report changes (a WSL or network folder opened from Windows), so the start did not wait for a new snapshot: the comparison starts from Ferrum's last snapshot of the folder, and changes made before this chat started may be listed too. Reopen the folder in WSL for exact, fast snapshots.";

/// A chat of the default fake is picked (the chat view open, the agent resolved).
const PICK: &str = "cmd workbench.action.chat.open\n\
     wait-for 20000 /agent/terminal/agents/0/state != \"checking\"\n\
     cmd agent.test.welcome {\"do\": \"pick\", \"agent\": \"term:fake\"}\n";

/// A later chat of the default fake (approved, the folder answered).
const PICK_AGAIN: &str = "cmd agent.test.welcome {\"do\": \"pick\", \"agent\": \"term:fake\"}\n";

/// The start waits for its "before" snapshot.
const WAITING: &str = "wait-for 20000 /agent/terminal/chats/0/stateText contains \"Comparing the folder before\"\nsettle\n";

/// The first-run dialog read and started, the folder's question up (not answered).
fn approve_to_gate() -> String {
    format!(
        "wait-for 30000 /modal/message == \"{TITLE}\"\nsettle\n\
         advance 500\nscroll-at /modal/summary/listRect 20\nsettle\nscroll-at /modal/summary/listRect 20\nsettle\nscroll-at /modal/summary/listRect 20\nsettle\nadvance 500\nclick-at /modal/rects/0\nsettle\n\
         wait-for 30000 /modal/message contains \"Ferrum does not know which files\"\nsettle\n"
    )
}

const GATE_START: &str = "advance 500\nclick-at /modal/rects/0\nsettle\n";

fn dump(p: &Path) -> String {
    format!("dump-state {}\n", p.display())
}

/// The folder's snapshot is taken first; the resolution, the first-run dialog
/// and the folder's gate come after it. A control file that appears while the snapshot is taken
/// is in the gate's scan: the user is asked with it listed, and nothing starts before the answer.
#[test]
fn the_gate_scans_after_the_snapshot_so_a_file_added_during_it_is_asked_about() {
    let e = env();
    let d = e.dir.path();
    let (wait, gate) = (d.join("wait.json"), d.join("gate.json"));
    let settings = e.ws.join(".claude/settings.json");
    let steps = format!(
        "{PICK}{WAITING}{}mkdir {}\nwrite-file {} {{\"hooks\": {{}}}}\n{}{}{GATE_START}wait-for 30000 /agent/terminal/counts/spawns == 1\n",
        dump(&wait),
        e.ws.join(".claude").display(),
        settings.display(),
        approve_to_gate(),
        dump(&gate),
    );
    let st = run_args(&e, &steps, &[], &[("FERRUM_TEST_UNWATCHED_WALK_MS", "3000")]);
    let w = read(&wait);
    let t = &w["agent"]["terminal"];
    assert_eq!(t["counts"]["spawns"], 0);
    assert_eq!(t["counts"]["snapshots"], 0);
    // nothing of the start runs before the snapshot: no resolution, no dialog
    assert_eq!(t["counts"]["startResolves"], 0, "the program was resolved before the snapshot");
    assert!(w["modal"].is_null() || w["modal"]["message"].is_null(), "a dialog before the snapshot: {}", w["modal"]);
    assert_eq!(chat(&w, 0)["stateText"], WAIT_TEXT);
    let g = read(&gate);
    assert_eq!(g["agent"]["terminal"]["counts"]["snapshots"], 1);
    assert_eq!(g["agent"]["terminal"]["counts"]["spawns"], 0, "started before the folder's answer");
    assert!(g["modal"].to_string().contains(".claude"), "the file added during the snapshot is not in the question: {}", g["modal"]);
    assert_eq!(chat(&st, 0)["state"], "running");
}

/// The program starts only after its "before" snapshot (deterministic: a walk
/// of 3 s, the definition approved and the folder answered in an earlier run).
#[test]
fn the_program_starts_only_after_the_snapshot() {
    let e = env();
    run(&e, &format!("{}{}", start(), "cmd workbench.action.chat.terminal.stop\nsettle\n"));
    let mid = e.dir.path().join("mid.json");
    // (chats/0 is the first run's past chat)
    let waiting = WAITING.replace("chats/0", "chats/1");
    let st = run_args(&e, &format!("{PICK}{waiting}{}wait-for 30000 /agent/terminal/counts/spawns == 1\n", dump(&mid)), &[], &[("FERRUM_TEST_UNWATCHED_WALK_MS", "3000")]);
    let m = read(&mid);
    assert_eq!(m["agent"]["terminal"]["counts"]["spawns"], 0);
    assert!(chat(&m, 1)["pid"].is_null(), "{}", chat(&m, 1));
    assert_eq!(m["agent"]["terminal"]["counts"]["snapshots"], 0);
    assert!(m["modal"].is_null() || m["modal"]["message"].is_null(), "{}", m["modal"]);
    assert_eq!(st["agent"]["terminal"]["counts"]["snapshots"], 1);
    assert_eq!(chat(&st, 1)["state"], "running");
}

/// The wait shows its line in the chat; Start Again does nothing more; Stop ends
/// it, and nothing starts when the snapshot would have come.
#[test]
fn stop_during_the_snapshot_wait_starts_nothing() {
    let e = env();
    let d = e.dir.path();
    let (wait, stopped) = (d.join("wait.json"), d.join("stopped.json"));
    let steps = format!(
        "{PICK}{WAITING}cmd workbench.action.chat.terminal.startAgain\nsettle\n{}cmd workbench.action.chat.terminal.stop\nsettle\n{}wait 4500\nsettle\n",
        dump(&wait),
        dump(&stopped)
    );
    let st = run_args(&e, &steps, &[], &[("FERRUM_TEST_UNWATCHED_WALK_MS", "3000")]);
    let w = read(&wait);
    assert_eq!(w["chat"]["terminal"]["status"], WAIT_TEXT, "{}", w["chat"]["terminal"]);
    assert_eq!(chat(&w, 0)["state"], "confirming");
    assert_eq!(w["agent"]["terminal"]["counts"]["startResolves"], 0);
    assert_eq!(w["agent"]["terminal"]["chats"].as_array().unwrap().len(), 1);
    let s = read(&stopped);
    assert_eq!(chat(&s, 0)["state"], "ended");
    assert_eq!(chat(&s, 0)["error"], "Stopped.");
    assert!(s["chat"]["terminal"]["status"].is_null());
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0, "started after Stop");
    assert_eq!(st["agent"]["terminal"]["counts"]["snapshots"], 0, "the dropped snapshot was used");
    assert!(st["modal"].is_null() || st["modal"]["message"].is_null(), "{}", st["modal"]);
    assert_eq!(chat(&st, 0)["state"], "ended");
}

/// A folder switch drops the snapshot on its way; the next folder's start does
/// not wait behind it.
#[test]
fn a_folder_switch_during_the_wait_does_not_hold_up_the_next_folder() {
    let e = env();
    let other = e.dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &other, true).unwrap();
    let steps = format!(
        "{PICK}{WAITING}cmd workbench.action.files.openFolder\nwait-for 5000 /dialog/open == true\ndialog pick {}\nwait-for 20000 /agent/terminal/chats == []\nsettle\n\
         {PICK}wait-for 20000 /agent/terminal/chats/0/stateText contains \"Comparing the folder before\"\nsettle\n",
        other.display()
    );
    let st = run_args(&e, &steps, &[], &[("FERRUM_TEST_UNWATCHED_WALK_MS", "6000")]);
    let t = &st["agent"]["terminal"];
    assert_eq!(t["snapshotFor"], chat(&st, 0)["id"], "the new folder's snapshot waits behind the old one: {t}");
    assert_eq!(t["counts"]["spawns"], 0);
}

/// An after-snapshot of the previous run is not written into the new run's list;
/// a "before" snapshot that is the folder's last one says so.
#[test]
fn an_earlier_runs_comparison_is_not_the_new_runs_and_an_old_snapshot_says_so() {
    let e = env();
    script(&e, "write a.txt hi\nread-key\n");
    let d = e.dir.path();
    let (mid, late) = (d.join("mid.json"), d.join("late.json"));
    let steps = format!(
        "{}cmd workbench.action.chat.terminal.stop\nsettle\ncmd workbench.action.chat.terminal.startAgain\nwait-for 30000 /agent/terminal/counts/spawns == 2\nsettle\n{}{}{}cmd agent.reviewLastTurn\nsettle\n{}",
        start(),
        dump(&mid),
        snapshots(2),
        dump(&late),
        snapshots(3)
    );
    let st = run_args(&e, &steps, &[], &[("FERRUM_TEST_UNWATCHED_WALK_MS", "3000")]);
    // the new run started while the old run's after-snapshot was still being taken
    assert_eq!(read(&mid)["agent"]["terminal"]["counts"]["snapshots"], 1);
    let l = read(&late);
    assert!(review(&l).is_null(), "the old run's comparison is in the new run's list: {}", review(&l));
    assert_eq!(chat(&l, 0)["state"], "running");
    assert_eq!(view(&st)["approx"], APPROX, "{}", view(&st));
}

/// The first run's snapshot was taken for it: no note.
#[test]
fn a_snapshot_taken_for_the_start_has_no_note() {
    let e = env();
    script(&e, "exit 0\n");
    let st = run(&e, &format!("{}{}cmd agent.reviewLastTurn\nsettle\n", start(), snapshots(2)));
    assert!(view(&st)["approx"].is_null(), "{}", view(&st));
}

/// Names the program made are escaped in the painted rows and the dump.
#[test]
fn hostile_file_names_are_escaped_in_the_list_and_the_dump() {
    let e = env();
    let marked = e.dir.path().join("marked");
    script(&e, &format!("mark {}\nread-key\n", marked.display()));
    let ws = e.ws.clone();
    let mut deep = ws.join("deep");
    for i in 0..15 {
        deep = deep.join(format!("{i:02}{}", "d".repeat(238)));
    }
    let deep2 = deep.clone();
    let maker = std::thread::spawn(move || {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !marked.exists() {
            assert!(std::time::Instant::now() < end, "the fake did not start");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        for n in ["esc\x1b[31mred.txt", "evil\u{202E}txt.exe", "line\nbreak.txt"] {
            std::fs::write(ws.join(n), "x\n").unwrap();
        }
        std::fs::create_dir_all(&deep2).unwrap();
        std::fs::write(deep2.join("leaf.txt"), "x\n").unwrap();
    });
    let st = run(&e, &format!("{}wait 2500\ncmd agent.reviewLastTurn\nsettle\n{}settle\n", start(), snapshots(2)));
    maker.join().unwrap();
    let paths: Vec<String> = review(&st)["rows"].as_array().unwrap().iter().map(|r| r["path"].as_str().unwrap().to_string()).collect();
    let texts: Vec<String> = view(&st)["rows"].as_array().unwrap().iter().filter_map(|r| r["text"].as_str().map(str::to_string)).collect();
    for want in ["esc\\u{001B}[31mred.txt", "evil\\u{202E}txt.exe", "line\\nbreak.txt"] {
        assert!(paths.iter().any(|p| p.ends_with(want)), "{want} not in {paths:?}");
        assert!(texts.iter().any(|t| t.contains(want)), "{want} not in {texts:?}");
    }
    assert!(paths.iter().any(|p| p.ends_with("leaf.txt") && p.len() > 3000), "the long path: {paths:?}");
    for s in paths.iter().chain(texts.iter()) {
        assert!(!s.chars().any(|c| c == '\x1b' || c == '\u{202E}' || c == '\n'), "a raw control or bidi character: {s:?}");
    }
}

/// At most 8 chats keep their "before" snapshot; the oldest ended one goes first and says so.
#[test]
fn snapshots_are_kept_for_eight_chats_at_most() {
    let e = env();
    let mut steps = start();
    steps.push_str("cmd workbench.action.chat.terminal.stop\nsettle\n");
    steps.push_str(&snapshots(2));
    for i in 1..9 {
        steps.push_str(&format!("{PICK_AGAIN}wait-for 30000 /agent/terminal/counts/spawns == {}\nsettle\n", i + 1));
        if i < 8 {
            steps.push_str("cmd workbench.action.chat.terminal.stop\nsettle\n");
            steps.push_str(&snapshots(2 * (i as u32) + 2));
        }
    }
    let st = run(&e, &steps);
    let chats = st["agent"]["terminal"]["chats"].as_array().unwrap();
    assert_eq!(chats.len(), 9);
    assert_eq!(chats[0]["reviewSnapshot"], false, "the oldest ended chat kept its snapshot");
    for c in &chats[1..] {
        assert_eq!(c["reviewSnapshot"], true, "{c}");
    }
    assert_eq!(chats[8]["state"], "running");
}

/// Refresh pressed while the comparison runs is remembered (one more after it).
#[test]
fn refresh_pressed_during_a_comparison_runs_once_more_after_it() {
    let e = env();
    let steps = format!(
        "{}cmd agent.reviewLastTurn\nsettle\nwrite-file {} x\nclick-at /auxViews/{VIEW_AT}/state/terminal/refresh\nsettle\nclick-at /auxViews/{VIEW_AT}/state/terminal/refresh\nsettle\n{}wait 4000\nsettle\n",
        start(),
        e.ws.join("x.txt").display(),
        snapshots(3)
    );
    let st = run_args(&e, &steps, &[], &[("FERRUM_TEST_UNWATCHED_WALK_MS", "2000")]);
    assert_view_at(&st);
    assert_eq!(st["agent"]["terminal"]["counts"]["snapshots"], 3, "one more, not a queue");
    assert!(rows(&e, &st).iter().any(|r| r.0 == "x.txt"), "{}", review(&st));
}

/// Turning the feature off keeps the count of snapshots.
#[test]
fn turning_the_feature_off_keeps_the_snapshot_count() {
    let e = env();
    let steps = format!(
        "{}cmd ferrum.features.disable {{\"id\": \"terminalAgents\"}}\nwait-for 20000 /modal/message contains \"Stop the running terminal\"\nsettle\nadvance 500\nclick-at /modal/rects/0\nsettle\nwait-for 20000 /agent/terminal/feature == \"off\"\nsettle\n",
        start()
    );
    let st = run(&e, &steps);
    // (the "before" snapshot; turning off drops the chats' snapshots first, so no comparison)
    assert_eq!(st["agent"]["terminal"]["counts"]["snapshots"], 1, "{}", st["agent"]["terminal"]["counts"]);
}

/// A directory's row has no Open File.
#[test]
fn a_directory_row_has_no_open_file() {
    let e = env();
    script(&e, "write sub/f.txt x\nexit 0\n");
    let st = run(&e, &format!("{}{}cmd agent.reviewLastTurn\nsettle\n", start(), snapshots(2)));
    let r = rows(&e, &st);
    assert_eq!(r.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), vec!["sub", "sub/f.txt"], "{r:?}");
    let opens = view(&st)["buttons"].as_array().unwrap().iter().filter(|b| b["label"] == "Open File").count();
    assert_eq!(opens, 1, "{}", view(&st)["buttons"]);
}

/// With a terminal chat shown, Keep and Revert of the turns do not act on the hidden ACP chat.
#[test]
fn keep_and_revert_of_a_turn_do_nothing_while_a_terminal_chat_is_shown() {
    let e = env();
    let acp = e.dir.path().join("acp.json");
    std::fs::write(&acp, serde_json::json!({"profile": "claude", "turns": [[{"text": "hello from acp"}]]}).to_string()).unwrap();
    std::fs::write(e.ws.join("AGENTS.md"), "be nice\n").unwrap();
    let extra = serde_json::json!({"ferrum.agent.defaultAgent": "acp", "ferrum.agent.customAgents": [{"id": "acp", "name": "Fake ACP", "command": env!("CARGO_BIN_EXE_ferrum-fake-acp-agent"), "args": [acp.to_string_lossy()], "preferredMode": "default", "usesClientFs": false, "usesClientTerminal": false}]});
    let mut s: Value = serde_json::from_str(&std::fs::read_to_string(&e.user).unwrap()).unwrap();
    for (k, v) in extra.as_object().unwrap() {
        s[k] = v.clone();
    }
    std::fs::write(&e.user, s.to_string()).unwrap();
    let steps = format!(
        "cmd workbench.action.chat.open\nwait-for 60000 /agent/availKind/acp == \"ready\"\ncmd workbench.action.chat.submit {{\"text\": \"go\"}}\nsettle\n\
         wait-for 20000 /modal/buttons/0 == \"Start Agent\"\nsettle\nadvance 500\nclick-at /modal/rects/0\nsettle\nwait-for 20000 /agent/conns/0/turns/0/running == false\nsettle\n\
         cmd workbench.action.chat.newChat {{\"agent\": \"acp\"}}\nsettle\n{}cmd agent.keepTurn\nsettle\ncmd agent.revertTurn\nsettle\n",
        start()
    );
    let st = run(&e, &steps);
    assert_eq!(chat(&st, 0)["shown"], true);
    assert!(st["agent"]["review"]["lastAction"].is_null(), "{}", st["agent"]["review"]["lastAction"]);
}


/// The first-run dialog read and started (the folder's gate not reached yet).
fn approve() -> String {
    format!(
        "wait-for 30000 /modal/message == \"{TITLE}\"\nsettle\n\
         advance 500\nscroll-at /modal/summary/listRect 20\nsettle\nscroll-at /modal/summary/listRect 20\nsettle\nscroll-at /modal/summary/listRect 20\nsettle\nadvance 500\nclick-at /modal/rects/0\nsettle\n"
    )
}

fn dump_painted(p: &Path) -> String {
    format!("dump-painted {}\n", p.display())
}

/// The texts a `dump-painted` file holds: (text, x, y).
fn painted(p: &Path) -> Vec<(String, f64, f64)> {
    read(p).as_array().expect("painted items").iter().filter(|i| i["kind"] == "text").map(|i| (i["text"].as_str().unwrap_or("").to_string(), i["x"].as_f64().unwrap(), i["y"].as_f64().unwrap())).collect()
}

/// Is `(x, y)` inside the dump rectangle `r` (`[x, y, w, h]`)?
fn inside(r: &Value, x: f64, y: f64) -> bool {
    let n = |i: usize| r[i].as_f64().unwrap_or_else(|| panic!("a rect: {r}"));
    x >= n(0) && x <= n(0) + n(2) && y >= n(1) && y <= n(1) + n(3)
}

/// Start Again on a past chat's page (the first start of a session walks the folder): the
/// wait line is painted where the page's buttons were, they are gone meanwhile, and Stop ends it.
#[test]
fn the_wait_line_is_painted_on_a_past_chats_page_and_stop_ends_it() {
    let e = env();
    run(&e, &start());
    let d = e.dir.path();
    let (wait, wait_p, stopped, stopped_p) = (d.join("wait.json"), d.join("wait-painted.json"), d.join("stopped.json"), d.join("stopped-painted.json"));
    let steps = format!(
        "cmd workbench.action.chat.open\nwait-for 20000 /agent/terminal/chats/0/past == true\nsettle\nadvance 500\nclick-at /chat/terminal/page/startAgain\nsettle\n{WAITING}{}{}cmd workbench.action.chat.terminal.stop\nsettle\n{}{}wait 4500\nsettle\n",
        dump(&wait),
        dump_painted(&wait_p),
        dump(&stopped),
        dump_painted(&stopped_p)
    );
    let st = run_args(&e, &steps, &[], &[("FERRUM_TEST_UNWATCHED_WALK_MS", "3000")]);
    let w = read(&wait);
    assert_eq!(chat(&w, 0)["state"], "confirming");
    assert_eq!(chat(&w, 0)["past"], true);
    let t = &w["chat"]["terminal"];
    assert_eq!(t["page"]["note"], WAIT_TEXT, "{t}");
    assert!(t["page"]["startAgain"].is_null() && t["page"]["continue"].is_null(), "the page's buttons during the wait: {t}");
    assert_eq!(t["status"], WAIT_TEXT, "{t}");
    let line: Vec<_> = painted(&wait_p).into_iter().filter(|p| p.0 == WAIT_TEXT).collect();
    assert_eq!(line.len(), 1, "the wait line is not painted: {:?}", painted(&wait_p));
    assert!(inside(&t["rect"], line[0].1, line[0].2), "the line is not on the page: {line:?} {}", t["rect"]);
    let s = read(&stopped);
    assert_eq!(chat(&s, 0)["state"], "ended");
    assert_eq!(chat(&s, 0)["error"], "Stopped.");
    assert_eq!(s["chat"]["terminal"]["page"]["note"], "Stopped.");
    assert!(s["chat"]["terminal"]["page"]["startAgain"].is_array(), "{}", s["chat"]["terminal"]);
    assert!(s["chat"]["terminal"]["status"].is_null());
    assert!(!painted(&stopped_p).iter().any(|p| p.0 == WAIT_TEXT), "the wait line after Stop");
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0, "started after Stop");
    assert_eq!(st["agent"]["terminal"]["counts"]["snapshots"], 0, "the dropped snapshot was used");
}

/// Start Again over an exited chat's kept screen while its snapshot is walked: the wait line
/// is painted in the banner's slot, without the banner's buttons, and Stop ends it.
#[test]
fn the_wait_line_is_painted_over_a_kept_screen_and_stop_ends_it() {
    let e = env();
    let d = e.dir.path();
    let (wait, wait_p, stopped, stopped_p) = (d.join("wait.json"), d.join("wait-painted.json"), d.join("stopped.json"), d.join("stopped-painted.json"));
    let steps = format!(
        "{}cmd workbench.action.chat.terminal.stop\nsettle\n{}cmd workbench.action.chat.terminal.startAgain\nsettle\n{WAITING}{}{}cmd workbench.action.chat.terminal.stop\nsettle\n{}{}wait 4500\nsettle\n",
        start(),
        snapshots(2),
        dump(&wait),
        dump_painted(&wait_p),
        dump(&stopped),
        dump_painted(&stopped_p)
    );
    let st = run_args(&e, &steps, &[], &[("FERRUM_TEST_UNWATCHED_WALK_MS", "3000"), ("FERRUM_TEST_TERMINAL_FRESH_BEFORE", "1")]);
    let w = read(&wait);
    assert_eq!(chat(&w, 0)["state"], "confirming");
    let t = &w["chat"]["terminal"];
    assert!(t["screen"].is_string(), "the kept screen is gone: {t}");
    assert!(t["page"].is_null(), "{t}");
    assert_eq!(t["banner"]["text"], WAIT_TEXT, "{t}");
    assert!(t["banner"]["startAgain"].is_null() && t["banner"]["continue"].is_null(), "buttons during the wait: {t}");
    assert_eq!(t["status"], WAIT_TEXT, "{t}");
    let line: Vec<_> = painted(&wait_p).into_iter().filter(|p| p.0 == WAIT_TEXT).collect();
    assert_eq!(line.len(), 1, "the wait line is not painted: {:?}", painted(&wait_p));
    assert!(inside(&t["banner"]["rect"], line[0].1, line[0].2), "the line is not in the banner's slot: {line:?} {}", t["banner"]["rect"]);
    let s = read(&stopped);
    assert_eq!(chat(&s, 0)["state"], "ended");
    assert_eq!(s["chat"]["terminal"]["banner"]["text"], "Stopped.");
    assert!(s["chat"]["terminal"]["banner"]["startAgain"].is_array(), "{}", s["chat"]["terminal"]);
    assert!(s["chat"]["terminal"]["status"].is_null());
    assert!(!painted(&stopped_p).iter().any(|p| p.0 == WAIT_TEXT), "the wait line after Stop");
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 1, "started after Stop");
    assert_eq!(st["agent"]["terminal"]["counts"]["snapshots"], 2, "the dropped snapshot was used");
}

/// A snapshot that reports a missed control entry (forced) for one chat does not drop the
/// gate pass in flight of another chat of the same agent: that chat gets its gate's answer (here
/// the scan's time-out) and ends with it, instead of waiting forever.
#[test]
fn a_missed_snapshot_of_one_chat_does_not_drop_another_chats_gate_pass() {
    let e = env();
    let mid = e.dir.path().join("mid.json");
    let steps = format!(
        "{PICK}{}wait-for 20000 /agent/terminal/chats/0/state == \"gating\"\nsettle\n{PICK_AGAIN}wait-for 20000 /agent/terminal/chats/1/state == \"ended\"\nsettle\n{}wait-for 30000 /agent/terminal/chats/0/state == \"ended\"\nsettle\n",
        approve(),
        dump(&mid)
    );
    let st = run_args(&e, &steps, &[], &[("FERRUM_TEST_TERMINAL_GATE_TIMES_OUT_MS", "5000"), ("FERRUM_TEST_SNAPSHOT_MISSED", "1")]);
    let m = read(&mid);
    // the second chat's snapshot (missed) arrived while the first chat's scan ran
    assert_eq!(chat(&m, 0)["state"], "gating", "{}", chat(&m, 0));
    assert_eq!(m["agent"]["terminal"]["counts"]["snapshots"], 2);
    assert_eq!(chat(&m, 1)["error"], "Another terminal agent is waiting for your answer. Answer it first, then start this one again.");
    assert_eq!(chat(&st, 0)["error"], "Ferrum could not check this folder's agent configuration in time; nothing was started. Start it again to retry.");
    assert!(st["agent"]["terminal"]["gating"].is_null(), "{}", st["agent"]["terminal"]["gating"]);
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
}

/// The cap drops a chat's snapshot, not its last list: the list is still shown, with the
/// dropped line and no Refresh.
#[test]
fn a_dropped_snapshot_keeps_its_last_list_without_refresh() {
    let e = env();
    script(&e, "write a.txt hi\nread-key\n");
    let mut steps = start();
    steps.push_str("cmd workbench.action.chat.terminal.stop\nsettle\n");
    steps.push_str(&snapshots(2));
    for i in 1..9 {
        steps.push_str(&format!("{PICK_AGAIN}wait-for 30000 /agent/terminal/counts/spawns == {}\nsettle\n", i + 1));
        if i < 8 {
            steps.push_str("cmd workbench.action.chat.terminal.stop\nsettle\n");
            steps.push_str(&snapshots(2 * (i as u32) + 2));
        }
    }
    steps.push_str("cmd agent.test.history {\"do\": \"open\", \"agent\": \"term:fake\", \"of\": \"firstTerminal\"}\nsettle\nwait-for 20000 /agent/terminal/chats/0/shown == true\ncmd agent.reviewLastTurn\nsettle\nwait 500\nsettle\n");
    let st = run(&e, &steps);
    assert_eq!(chat(&st, 0)["reviewSnapshot"], false, "the oldest ended chat kept its snapshot");
    assert_view_at(&st);
    let v = view(&st);
    assert_eq!(v["status"], "The snapshot for this chat was dropped to save memory. This list is the last comparison; it cannot be refreshed.", "{v}");
    assert!(v["refresh"].is_null(), "{v}");
    assert!(!v["buttons"].as_array().unwrap().iter().any(|b| b["label"] == "Refresh"), "{v}");
    assert!(v["rows"].as_array().unwrap().iter().any(|r| r["text"].as_str().is_some_and(|t| t.contains("a.txt created"))), "the last list is gone: {v}");
    assert!(rows(&e, &st).iter().any(|r| r.0 == "a.txt" && r.1 == "created"), "{}", review(&st));
    // nothing was compared again for it (2 per stopped chat, 1 for the running one)
    assert_eq!(st["agent"]["terminal"]["counts"]["snapshots"], 17);
}

/// A chat that never had a snapshot (its start was stopped during the wait) says so.
#[test]
fn a_chat_that_never_had_a_snapshot_says_so() {
    let e = env();
    let steps = format!("{PICK}{WAITING}cmd workbench.action.chat.terminal.stop\nsettle\ncmd agent.reviewLastTurn\nsettle\nwait 4500\nsettle\n");
    let st = run_args(&e, &steps, &[], &[("FERRUM_TEST_UNWATCHED_WALK_MS", "3000")]);
    assert_view_at(&st);
    assert_eq!(view(&st)["status"], "No snapshot of the folder was taken for this chat.", "{}", view(&st));
}

/// With a terminal chat shown, Revert File, Revert Hunk and Replay do not act on the hidden
/// ACP chat's turn: its file and its document are unchanged and no replay opens.
#[test]
fn revert_file_revert_hunk_and_replay_do_nothing_while_a_terminal_chat_is_shown() {
    let e = env();
    let a = e.ws.join("a.txt");
    std::fs::write(&a, "old\n").unwrap();
    // (the ACP agent's first message asks the folder's gate about it)
    std::fs::write(e.ws.join("AGENTS.md"), "be nice\n").unwrap();
    let acp = e.dir.path().join("acp.json");
    let turn = serde_json::json!([[{"write_disk": {"path": a.to_string_lossy(), "content": "new\n"}}, {"sleep_ms": 900}, {"text": "changed a.txt"}]]);
    std::fs::write(&acp, serde_json::json!({"profile": "claude", "turns": turn}).to_string()).unwrap();
    let extra = serde_json::json!({"ferrum.agent.defaultAgent": "acp", "ferrum.agent.customAgents": [{"id": "acp", "name": "Fake ACP", "command": env!("CARGO_BIN_EXE_ferrum-fake-acp-agent"), "args": [acp.to_string_lossy()], "preferredMode": "default", "usesClientFs": false, "usesClientTerminal": false}]});
    let mut s: Value = serde_json::from_str(&std::fs::read_to_string(&e.user).unwrap()).unwrap();
    for (k, v) in extra.as_object().unwrap() {
        s[k] = v.clone();
    }
    std::fs::write(&e.user, s.to_string()).unwrap();
    let before = e.dir.path().join("before.json");
    let path = a.display();
    let steps = format!(
        "cmd workbench.test.open {{\"path\": \"{path}\"}}\nwait-for 15000 /active/loaded == true\n\
         cmd workbench.action.chat.open\nwait-for 60000 /agent/availKind/acp == \"ready\"\ncmd workbench.action.chat.submit {{\"text\": \"go\"}}\nsettle\n\
         wait-for 20000 /modal/buttons/0 == \"Start Agent\"\nsettle\nadvance 500\nclick-at /modal/rects/0\nsettle\nwait-for 20000 /agent/conns/0/turns/0/running == false\nsettle\n\
         wait-for 120000 /agent/conns/0/turns/0/scanned == true\nwait-for 120000 /agent/attribution/records >= 1\nwait-for 20000 /active/text contains \"new\"\nsettle\n\
         cmd workbench.action.chat.newChat {{\"agent\": \"acp\"}}\nsettle\n{}{}\
         cmd agent.revertFile {{\"path\": \"{path}\"}}\nsettle\ncmd agent.revertHunk {{\"path\": \"{path}\", \"hunk\": 0}}\nsettle\ncmd agent.replayTurn {{\"step\": 0}}\nsettle\ncmd agent.replayTurn {{\"delta\": 1}}\nsettle\n",
        start(),
        dump(&before)
    );
    let st = run(&e, &steps);
    assert_eq!(chat(&st, 0)["shown"], true);
    assert!(st["agent"]["review"]["lastAction"].is_null(), "{}", st["agent"]["review"]["lastAction"]);
    let docs = |v: &Value| v["docs"].as_array().unwrap().iter().find(|d| d["path"].as_str().is_some_and(|p| p.ends_with("a.txt"))).cloned().expect("a.txt's document");
    let (b, now) = (docs(&read(&before)), docs(&st));
    assert_eq!(now["text"], "new\n", "{now}");
    assert_eq!(now["dirty"], false, "{now}");
    assert_eq!((now["version"].clone(), now["undo"].clone()), (b["version"].clone(), b["undo"].clone()), "the document changed: {b} -> {now}");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "new\n");
    assert!(!st["docs"].to_string().contains("step 1/") && !st["tabs"].to_string().contains("step "), "a replay opened: {}", st["tabs"]);
}

/// A row whose name is not UTF-8 has no Open Changes (its name is never handed to a command as
/// a lossy string); Open File stays, as in a turn's Review (its path goes to the editor whole).
#[test]
fn a_name_that_is_not_utf8_has_no_open_changes() {
    use std::os::unix::ffi::OsStrExt;
    let e = env();
    let st = std::process::Command::new("/usr/bin/git").arg("init").arg("-q").arg(&e.ws).status().unwrap();
    assert!(st.success());
    let marked = e.dir.path().join("marked");
    script(&e, &format!("mark {}\nread-key\n", marked.display()));
    let ws = e.ws.clone();
    let maker = std::thread::spawn(move || {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !marked.exists() {
            assert!(std::time::Instant::now() < end, "the fake did not start");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::fs::write(ws.join("ok.txt"), "x\n").unwrap();
        std::fs::write(ws.join(std::ffi::OsStr::from_bytes(b"bad\xff.txt")), "x\n").unwrap();
    });
    let st = run(&e, &format!("{}wait 2500\ncmd agent.reviewLastTurn\nsettle\n{}settle\n", start(), snapshots(2)));
    maker.join().unwrap();
    let v = view(&st);
    let rows: Vec<&Value> = v["rows"].as_array().unwrap().iter().filter(|r| r["partial"].is_null()).collect();
    assert!(rows.iter().any(|r| r["text"].as_str().unwrap().contains("ok.txt")), "{v}");
    assert!(rows.iter().any(|r| r["text"].as_str().unwrap().contains("bad")), "{v}");
    let count = |label: &str| v["buttons"].as_array().unwrap().iter().filter(|b| b["label"] == label).count();
    assert_eq!(count("Open Changes"), rows.len() - 1, "only the row that is not UTF-8 has none: {v}");
    assert!(count("Open File") >= 2, "{v}");
}

/// The definition changes while the start waits for its
/// snapshot: the first-run dialog shows again and nothing starts on the old approval.
#[test]
fn a_definition_changed_during_the_snapshot_wait_asks_again() {
    let e = env();
    run(&e, &start());
    let d = e.dir.path();
    let (changed, asked) = (d.join("changed.json"), d.join("asked.json"));
    let new = serde_json::json!({"ferrum.agent.terminalAgents": [{"id": "fake", "name": "Fake CLI", "command": FAKE_TERM, "args": [e.fake_script.to_string_lossy(), "extra"]}]});
    // (chats/0 is the first run's past chat)
    let waiting = WAITING.replace("chats/0", "chats/1");
    let steps = format!(
        "{PICK}{waiting}write-file {} {new}\nwait-for 20000 /agent/terminal/agents/0/args/1 == \"extra\"\nsettle\n{}wait-for 30000 /modal/message == \"{TITLE}\"\nsettle\n{}wait 500\nsettle\n",
        e.user.display(),
        dump(&changed),
        dump(&asked)
    );
    let st = run_args(&e, &steps, &[], &[("FERRUM_TEST_UNWATCHED_WALK_MS", "3000")]);
    // the change landed while the start waited
    let c = read(&changed);
    assert_eq!(chat(&c, 1)["stateText"], WAIT_TEXT, "{}", chat(&c, 1));
    let a = read(&asked);
    assert_eq!(a["agent"]["terminal"]["counts"]["spawns"], 0, "started on the old approval");
    assert_eq!(chat(&a, 1)["state"], "confirming");
    assert_eq!(a["modal"]["message"], TITLE);
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
}

// ---------------------------------------------------------------- a start stopped while its program is resolved

/// The chat's line while its start resolves the program (no dialog up).
const RESOLVING_TEXT: &str = "Checking the program before the start\u{2026}";

/// G1, G3: Stop while the program is resolved after the folder's gate ends the start; the late
/// answer of that resolution starts nothing; Start Again at once is a new start that runs (not
/// refused as busy, not held by the old resolution).
#[test]
fn stop_while_the_program_is_resolved_after_the_gate_ends_the_start() {
    let e = env();
    run(&e, &start());
    let d = e.dir.path();
    let (mid, mid_p, stopped, late) = (d.join("mid.json"), d.join("mid-painted.json"), d.join("stopped.json"), d.join("late.json"));
    // (chats/0 is the first run's past chat; chats/1 the new one)
    let steps = format!(
        "{PICK}wait-for 30000 /agent/terminal/chats/1/state == \"gating\"\nwait-for 30000 /agent/terminal/chats/1/resolving == true\nsettle\n{}{}\
         cmd workbench.action.chat.terminal.stop\nsettle\n{}cmd workbench.action.chat.terminal.startAgain\nsettle\nwait 3500\nsettle\n{}\
         wait-for 30000 /agent/terminal/counts/spawns == 1\nsettle\nwait 3500\nsettle\n",
        dump(&mid),
        dump_painted(&mid_p),
        dump(&stopped),
        dump(&late)
    );
    let st = run_args(&e, &steps, &[], &[("FERRUM_TEST_TERMINAL_RESOLVE_MS", "3000")]);
    let m = read(&mid);
    assert_eq!(chat(&m, 1)["stateText"], RESOLVING_TEXT, "{}", chat(&m, 1));
    assert_eq!(m["chat"]["terminal"]["status"], RESOLVING_TEXT, "{}", m["chat"]["terminal"]);
    let line: Vec<_> = painted(&mid_p).into_iter().filter(|p| p.0 == RESOLVING_TEXT).collect();
    assert_eq!(line.len(), 1, "the line is not painted: {:?}", painted(&mid_p));
    assert!(inside(&m["chat"]["terminal"]["rect"], line[0].1, line[0].2), "{line:?}");
    let s = read(&stopped);
    assert_eq!(chat(&s, 1)["state"], "ended");
    assert_eq!(chat(&s, 1)["error"], "Stopped.");
    assert_eq!(chat(&s, 1)["resolving"], false);
    assert!(s["agent"]["terminal"]["gating"].is_null(), "the gate still held: {}", s["agent"]["terminal"]["gating"]);
    assert!(s["chat"]["terminal"]["status"].is_null());
    // the stopped start's resolution answered meanwhile: nothing started, no dialog
    let l = read(&late);
    assert_eq!(l["agent"]["terminal"]["counts"]["spawns"], 0, "the late answer started the program");
    assert!(l["modal"].is_null() || l["modal"]["message"].is_null(), "{}", l["modal"]);
    // the new start ran through to its own spawn, once
    assert_eq!(chat(&st, 1)["state"], "running", "{}", chat(&st, 1));
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 1);
}

/// G2: the line is painted on a past chat's page and in the banner's slot over a kept screen
/// while the program is resolved; Stop ends both starts.
#[test]
fn the_resolution_line_is_painted_on_a_past_page_and_over_a_kept_screen() {
    let e = env();
    let slow = [("FERRUM_TEST_TERMINAL_RESOLVE_MS", "3000")];
    run_args(&e, &start(), &[], &slow);
    let d = e.dir.path();
    // a past chat's page
    let (page, page_p) = (d.join("page.json"), d.join("page-painted.json"));
    let steps = format!(
        "cmd workbench.action.chat.open\nwait-for 20000 /agent/terminal/chats/0/past == true\nsettle\nadvance 500\nclick-at /chat/terminal/page/startAgain\nsettle\nwait-for 30000 /agent/terminal/chats/0/resolving == true\nsettle\n{}{}cmd workbench.action.chat.terminal.stop\nsettle\nwait 3500\nsettle\n",
        dump(&page),
        dump_painted(&page_p)
    );
    let st = run_args(&e, &steps, &[], &slow);
    let p = read(&page);
    let t = &p["chat"]["terminal"];
    assert_eq!(t["page"]["note"], RESOLVING_TEXT, "{t}");
    assert!(t["page"]["startAgain"].is_null(), "{t}");
    assert_eq!(t["status"], RESOLVING_TEXT, "{t}");
    let line: Vec<_> = painted(&page_p).into_iter().filter(|x| x.0 == RESOLVING_TEXT).collect();
    assert_eq!(line.len(), 1, "{:?}", painted(&page_p));
    assert!(inside(&t["rect"], line[0].1, line[0].2), "{line:?}");
    assert_eq!(chat(&st, 0)["state"], "ended");
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
    // a kept screen
    let (kept, kept_p) = (d.join("kept.json"), d.join("kept-painted.json"));
    let steps = format!(
        "{PICK}wait-for 60000 /agent/terminal/counts/spawns == 1\nsettle\ncmd workbench.action.chat.terminal.stop\nsettle\ncmd workbench.action.chat.terminal.startAgain\nsettle\nwait-for 30000 /agent/terminal/chats/1/resolving == true\nsettle\n{}{}cmd workbench.action.chat.terminal.stop\nsettle\nwait 3500\nsettle\n",
        dump(&kept),
        dump_painted(&kept_p)
    );
    let st = run_args(&e, &steps, &[], &slow);
    let k = read(&kept);
    let t = &k["chat"]["terminal"];
    assert!(t["screen"].is_string() && t["page"].is_null(), "{t}");
    assert_eq!(t["banner"]["text"], RESOLVING_TEXT, "{t}");
    assert!(t["banner"]["startAgain"].is_null(), "{t}");
    assert_eq!(t["status"], RESOLVING_TEXT, "{t}");
    let line: Vec<_> = painted(&kept_p).into_iter().filter(|x| x.0 == RESOLVING_TEXT).collect();
    assert_eq!(line.len(), 1, "{:?}", painted(&kept_p));
    assert!(inside(&t["banner"]["rect"], line[0].1, line[0].2), "{line:?}");
    assert_eq!(chat(&st, 1)["state"], "ended");
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 1, "started after Stop");
}

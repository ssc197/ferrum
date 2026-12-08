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

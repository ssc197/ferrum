//! Terminal agents in Agent Mode: a terminal chat is a row of the nav with its
//! mark and its state, its terminal fills the centre, a chat without a project gets its scratch
//! folder when it starts and goes through the same first-run dialog and folder's question there,
//! the project switch asks while terminal chats run and stops them on "Stop and Switch", the row
//! menu stops exactly one chat, and nothing of the Vault reaches the program.
//!
//! Every program is the fake terminal agent (`ferrum-fake-term-agent`); nothing here starts a real
//! agent. Each run has its own config, state and scratch folders (`term_env`).
#![cfg(unix)]

mod term_env;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use term_env::*;

const TITLE: &str = "Start Fake CLI (terminal agent) in this folder?";
/// The folder's question for a terminal agent (`guard::terminal_message`), its first sentence.
const GATE: &str = "Ferrum does not know which files Fake CLI (terminal agent) loads from this folder.";
/// The gate's extra sentence in a scratch folder (`guard::SCRATCH_SENTENCE`).
const SCRATCH_SENTENCE: &str = "This is a scratch folder of Ferrum: these files were written during this chat.";
const PICK: &str = "cmd agent.test.welcome {\"do\": \"pick\", \"agent\": \"term:fake\"}\n";
const NO_PROJECT: &str = "cmd ferrum.agentMode.newChatNoProject\nsettle\n";

fn resolved() -> &'static str {
    "wait-for 20000 /agent/terminal/agents/0/state != \"checking\"\n"
}

/// Read the first-run dialog's list to its end with the wheel, then click Start after its guard.
fn read_and_start() -> String {
    format!("advance 500\n{}advance 500\nclick-at /modal/rects/0\nsettle\n", "scroll-at /modal/summary/listRect 20\nsettle\n".repeat(3))
}

/// The folder's question is up: Start after its guard.
const GATE_START: &str = "wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\nadvance 500\nclick-at /modal/rects/0\nsettle\n";

/// The first start of the default fake in this folder: the chat view, the pick, the first-run
/// dialog, the folder's question, then `spawns` processes started in all.
fn first_start(spawns: u32) -> String {
    format!(
        "cmd workbench.action.chat.open\n{}{PICK}wait-for 20000 /modal/message == \"{TITLE}\"\nsettle\n{}{GATE_START}wait-for 60000 /agent/terminal/counts/spawns == {spawns}\nsettle\n",
        resolved(),
        read_and_start()
    )
}

/// A later start of the same definition in the same folder (approved, the folder's answer
/// remembered): no dialog; `spawns` processes in all.
fn again(spawns: u32) -> String {
    format!("{}{PICK}wait-for 60000 /agent/terminal/counts/spawns == {spawns}\nsettle\n", resolved())
}

/// The fake's script for the next start (a script step of the editor writes it).
fn next_script(e: &Env, steps: &str) -> String {
    assert!(!steps.contains('\\'), "the editor's write-file step turns \\n into a line break");
    format!("write-file {} {}\n", e.fake_script.display(), steps.replace('\n', "\\n"))
}

fn chats(st: &Value) -> &Vec<Value> {
    st["agent"]["terminal"]["chats"].as_array().expect("/agent/terminal/chats")
}

fn nav_rows(st: &Value) -> Vec<Value> {
    st["agentMode"]["nav"]["sections"].as_array().unwrap_or_else(|| panic!("no nav: {}", st["agentMode"])).iter().flat_map(|s| s["rows"].as_array().unwrap().clone()).collect()
}

fn term_rows(st: &Value) -> Vec<Value> {
    nav_rows(st).into_iter().filter(|r| r["agent"] == "term:fake").collect()
}

fn rect(v: &Value) -> [f64; 4] {
    let a = v.as_array().unwrap_or_else(|| panic!("not a rect: {v}"));
    [a[0].as_f64().unwrap(), a[1].as_f64().unwrap(), a[2].as_f64().unwrap(), a[3].as_f64().unwrap()]
}

fn inside(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] >= b[0] - 0.5 && a[1] >= b[1] - 0.5 && a[0] + a[2] <= b[0] + b[2] + 0.5 && a[1] + a[3] <= b[1] + b[3] + 0.5
}

fn read_json(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))).unwrap()
}

/// [`env`] whose scratch root is private (0700), as a scratch root must be.
fn scratch_env() -> Env {
    use std::os::unix::fs::PermissionsExt;
    let e = env();
    std::fs::set_permissions(&e.scratch, std::fs::Permissions::from_mode(0o700)).unwrap();
    e
}

/// The folders in the scratch root.
fn scratch_folders(e: &Env) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(&e.scratch).map(|d| d.flatten().map(|x| x.path()).collect()).unwrap_or_default();
    v.sort();
    v
}

fn mode_of(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777
}

/// The pid a `pid-to` step wrote.
fn pid_in(p: &Path) -> u32 {
    wait_file(p).unwrap_or_else(|| panic!("no pid in {}", p.display())).trim().parse().unwrap()
}

/// Whether the process whose pid a `pid-to` step writes to `pid_file` ended before `marker` was
/// written (by a step of the editor's script): watched from a thread while the editor runs, as
/// the editor's own quit at the end of its script ends every program anyway.
fn ended_before(pid_file: PathBuf, marker: PathBuf) -> std::thread::JoinHandle<bool> {
    std::thread::spawn(move || {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(120);
        let pid = loop {
            if let Some(p) = std::fs::read_to_string(&pid_file).ok().and_then(|s| s.trim().parse::<u32>().ok()) {
                break p;
            }
            if std::time::Instant::now() > end {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        loop {
            let marked = marker.exists();
            if pid_gone(pid, std::time::Duration::ZERO) {
                return !marked;
            }
            if marked || std::time::Instant::now() > end {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    })
}

/// The editor's script step that writes `marker` after the programs had time to end (the hangup,
/// the kill 500 ms later).
fn mark_after_wait(marker: &Path) -> String {
    format!("wait 2500\nwrite-file {} x\n", marker.display())
}

/// The menu entries a dump shows (`/contextMenu`).
fn menu(st: &Value) -> Vec<String> {
    st["contextMenu"].as_array().unwrap_or_else(|| panic!("no menu: {}", st["contextMenu"])).iter().map(|v| v.as_str().unwrap_or("").to_string()).collect()
}

/// The JSON pointer of the nav row of a terminal chat whose state is `state` (the first one).
fn row_ptr(st: &Value, state: &str) -> String {
    for (si, s) in st["agentMode"]["nav"]["sections"].as_array().unwrap().iter().enumerate() {
        for (ri, r) in s["rows"].as_array().unwrap().iter().enumerate() {
            if r["agent"] == "term:fake" && r["state"] == state {
                return format!("/agentMode/nav/sections/{si}/rows/{ri}");
            }
        }
    }
    panic!("no {state} row: {}", st["agentMode"]["nav"]);
}

// ------------------------------------------------------------------ rows, the centre

/// Three terminal chats of one project: one ended, one waiting (its bell, now hidden), one running
/// (its progress, in the centre). Each is a row with the terminal mark painted inside it, its state
/// in the dump, in the label and in the slot, and its title ends 8 px before the slot.
#[test]
fn a_terminal_chat_is_a_row_with_its_mark_and_state() {
    let e = env();
    std::fs::write(&e.fake_script, "exit 0\n").unwrap();
    let painted = e.dir.path().join("painted.json");
    let st = run_agent_mode(
        &e,
        &format!(
            "{}wait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n{}{}wait-for 20000 /agent/terminal/chats/1/attention == \"waiting\"\n{}{}wait-for 20000 /agent/terminal/chats/2/attention == \"working\"\nsettle\nwait-for 20000 /agentMode/nav/totalRows == 3\nsettle\ndump-painted {}\n",
            first_start(1),
            next_script(&e, "bell\nread-key\n"),
            again(2),
            next_script(&e, "osc 9;4;1;50\nread-key\n"),
            again(3),
            painted.display()
        ),
    );
    let rows = term_rows(&st);
    assert_eq!(rows.len(), 3, "{rows:?}");
    let mut states: Vec<&str> = rows.iter().map(|r| r["state"].as_str().unwrap()).collect();
    states.sort();
    assert_eq!(states, ["ended", "running", "waiting"], "{rows:?}");
    let p = read_json(&painted);
    let items = p.as_array().expect("painted items");
    for r in &rows {
        let label = r["label"].as_str().unwrap();
        let want = match r["state"].as_str().unwrap() {
            "waiting" => ", waiting for you",
            "running" => ", running",
            _ => ", ended",
        };
        assert!(label.ends_with(want), "{label}");
        assert!(label.contains("Fake CLI (terminal)"), "the mark's label names the agent: {label}");
        // the mark is the terminal mark, painted inside the row
        assert_eq!(r["mark"]["kind"], "terminal", "{r}");
        let (row, mark) = (rect(&r["rect"]), rect(&r["mark"]["rect"]));
        assert!(inside(mark, row), "{r}");
        // the title: the widest text right of the mark in the row; it ends 8 px before the slot
        let texts: Vec<&Value> = items.iter().filter(|i| i["kind"] == "text" && i["x"].as_f64().is_some_and(|x| x >= mark[0] + mark[2] && x < row[0] + row[2]) && i["y"].as_f64().is_some_and(|y| y >= row[1] - 2.0 && y < row[1] + row[3])).collect();
        let title = texts.iter().max_by(|a, b| a["width"].as_f64().partial_cmp(&b["width"].as_f64()).unwrap()).unwrap_or_else(|| panic!("no title painted in {r}"));
        let end = title["x"].as_f64().unwrap() + title["width"].as_f64().unwrap();
        assert!(end + 8.0 <= rect(&r["more"])[0] + 0.5, "the title ends at {end}: {r}");
        for o in texts.iter().filter(|o| o["x"].as_f64().unwrap() > title["x"].as_f64().unwrap()) {
            assert!(o["x"].as_f64().unwrap() >= end + 8.0 - 0.5, "the slot's word starts at {} ({r})", o["x"]);
        }
    }
    // the ended row says so in its slot
    let ended = rows.iter().find(|r| r["state"] == "ended").unwrap();
    let er = rect(&ended["rect"]);
    assert!(items.iter().any(|i| i["kind"] == "text" && i["text"] == "ended" && i["y"].as_f64().is_some_and(|y| y >= er[1] - 2.0 && y < er[1] + er[3])), "no \"ended\" in the ended row");
    // the running chat is the one in the centre; the waiting one is not on screen
    let c = chats(&st);
    assert_eq!((c[2]["shown"].as_bool(), c[1]["shown"].as_bool()), (Some(true), Some(false)));
    assert_eq!(c[1]["visibility"], "Hidden");
    no_canary(&st);
}

/// The terminal is the whole centre under the Agent header (no composer), it has the keyboard and
/// the program gets the keys.
#[test]
fn the_terminal_fills_the_centre_and_takes_keys() {
    let e = env();
    let got = e.dir.path().join("keys");
    std::fs::write(&e.fake_script, format!("raw\nprint fake-ready\\n\nread-bytes 3 {}\nread-key\n", got.display())).unwrap();
    let st = run_agent_mode(&e, &format!("{}wait-for 20000 /chat/terminal/screen contains \"fake-ready\"\nsettle\ntype ab\nkey tab\nsettle\n", first_start(1)));
    assert_eq!(wait_file(&got).expect("the program got its keys"), "616209");
    let t = &st["chat"]["terminal"];
    assert!(st["chat"]["composer"].is_null(), "{}", st["chat"]);
    assert_eq!(t["focused"], true, "{}", st["focus"]);
    // the terminal (and its strip under it) fills the centre panel below the Agent header
    let (tr, aux) = (rect(&t["rect"]), rect(&st["layout"]["aux"]));
    let header = rect(&st["chat"]["agentHeader"]["titleRect"]);
    assert!(inside(tr, aux), "{tr:?} in {aux:?}");
    assert!(tr[1] >= header[1] + header[3] - 0.5, "the terminal is under the header: {tr:?} {header:?}");
    assert!(tr[2] >= aux[2] * 0.8, "the terminal is as wide as the centre: {tr:?} {aux:?}");
    assert!(tr[3] >= (aux[1] + aux[3] - header[1] - header[3]) * 0.6, "and most of its height: {tr:?} {aux:?}");
    no_canary(&st);
}

// ------------------------------------------------------------------ scratch folders

/// "No project": the chat's scratch folder is made when the chat starts (0700, under the scratch
/// root), it is the window's folder, the program runs there, and nothing of Ferrum's own
/// environment (`FERRUM_SCRATCH_DIR`, a Vault address) reaches it.
#[test]
fn a_chat_without_a_project_gets_a_scratch_folder_and_runs_there() {
    let e = scratch_env();
    let (cwdf, envf) = (e.dir.path().join("cwd"), e.dir.path().join("env"));
    std::fs::write(&e.fake_script, format!("cwd-to {}\nenv-to {}\nread-key\n", cwdf.display(), envf.display())).unwrap();
    let before = e.dir.path().join("before.json");
    let gate = e.dir.path().join("gate.json");
    let st = run_args(
        &e,
        &format!(
            "settle\n{NO_PROJECT}cmd workbench.action.chat.open\n{}dump-state {}\n{PICK}wait-for 20000 /modal/message == \"{TITLE}\"\nsettle\n{}wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\ndump-state {}\nadvance 500\nclick-at /modal/rects/0\nsettle\nwait-for 60000 /agent/terminal/chats/0/state == \"running\"\nsettle\n",
            resolved(),
            before.display(),
            read_and_start(),
            gate.display()
        ),
        &["--agent"],
        &[("FERRUM_VAULT_URL", "http://127.0.0.1:9/zq7canary-vault")],
    );
    let b = read_json(&before);
    assert_eq!(b["agentMode"]["scratch"]["pending"], true, "{}", b["agentMode"]);
    assert_eq!(b["agentMode"]["scratch"]["created"], 0, "nothing is made before the start");
    assert!(b["agentMode"]["project"]["root"].is_null());
    let folders = scratch_folders(&e);
    assert_eq!(folders.len(), 1, "{folders:?}");
    let folder = &folders[0];
    assert_eq!(mode_of(folder), 0o700);
    let cwd = wait_file(&cwdf).expect("the program's folder");
    assert_eq!(Path::new(cwd.trim()), folder.as_path(), "it runs in its scratch folder");
    assert_ne!(Path::new(cwd.trim()), e.home.as_path());
    assert_eq!(st["agentMode"]["project"]["scratch"], true, "{}", st["agentMode"]);
    assert_eq!(st["agentMode"]["project"]["agentsTrusted"], true);
    assert_eq!(st["agentMode"]["project"]["trusted"], false);
    // the folder's question ran there, with the scratch sentence
    let g = read_json(&gate);
    let msg = g["modal"]["message"].as_str().unwrap();
    assert!(msg.starts_with(GATE) && msg.contains(SCRATCH_SENTENCE), "{msg}");
    // no FERRUM_ name of the editor's (the scratch root, the Vault address) reaches the program
    let env_text = std::fs::read_to_string(&envf).unwrap();
    assert!(!env_text.lines().any(|l| l.to_ascii_uppercase().starts_with("FERRUM_")), "{env_text}");
    assert!(!env_text.contains("zq7canary"), "the Vault address leaked");
    // the chat is a row of "No project"
    let rows = term_rows(&st);
    assert_eq!(rows.len(), 1, "{}", st["agentMode"]["nav"]);
    no_canary(&st);
}

/// A scratch folder gets the same first-run dialog and folder's question, never skipped: a file
/// the program wrote there (AGENTS.md) makes the next start ask again, with the scratch sentence
/// and the file listed; nothing runs before the click.
#[test]
fn the_first_run_dialog_and_the_gate_run_in_a_scratch_folder_too() {
    let e = scratch_env();
    let (m1, m2) = (e.dir.path().join("m1"), e.dir.path().join("m2"));
    std::fs::write(&e.fake_script, format!("mark {}\nwrite AGENTS.md be careful\nexit 0\n", m1.display())).unwrap();
    let asked = e.dir.path().join("asked.json");
    let st = run_agent_mode(
        &e,
        &format!(
            "settle\n{NO_PROJECT}{}wait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n{}cmd workbench.action.chat.terminal.startAgain\nwait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\ndump-state {}\nadvance 500\nclick-at /modal/rects/0\nsettle\nwait-for 60000 /agent/terminal/chats/0/state == \"running\"\nsettle\n",
            first_start(1),
            next_script(&e, &format!("mark {}\nread-key\n", m2.display())),
            asked.display()
        ),
    );
    assert!(m1.exists());
    let a = read_json(&asked);
    let msg = a["modal"]["message"].as_str().unwrap();
    assert!(msg.starts_with(GATE) && msg.ends_with(SCRATCH_SENTENCE), "{msg}");
    assert!(a["modal"].to_string().contains("AGENTS.md"), "the file is listed: {}", a["modal"]);
    assert_eq!(a["agent"]["terminal"]["counts"]["spawns"], 1, "nothing runs before the click");
    assert_eq!(a["agentMode"]["project"]["scratch"], true);
    assert!(m2.exists(), "it runs after the click");
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 2);
    assert_eq!(scratch_folders(&e).len(), 1, "Start Again uses the chat's scratch folder");
}

/// Two chats without a project: two scratch folders, each asked about on its first start (the
/// decision is per folder), the first-run dialog only once (the definition is approved).
#[test]
fn every_new_scratch_folder_asks_on_its_first_start() {
    let e = scratch_env();
    std::fs::write(&e.fake_script, "exit 0\n").unwrap();
    let (q1, q2) = (e.dir.path().join("q1.json"), e.dir.path().join("q2.json"));
    let st = run_agent_mode(
        &e,
        &format!(
            "settle\n{NO_PROJECT}cmd workbench.action.chat.open\n{}{PICK}wait-for 20000 /modal/message == \"{TITLE}\"\nsettle\n{}wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\ndump-state {}\nadvance 500\nclick-at /modal/rects/0\nsettle\nwait-for 60000 /agent/terminal/counts/spawns == 1\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n\
             {NO_PROJECT}{}{PICK}wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\ndump-state {}\nadvance 500\nclick-at /modal/rects/0\nsettle\nwait-for 60000 /agent/terminal/counts/spawns == 2\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n",
            resolved(),
            read_and_start(),
            q1.display(),
            resolved(),
            q2.display()
        ),
    );
    let folders = scratch_folders(&e);
    assert_eq!(folders.len(), 2, "{folders:?}");
    for q in [&q1, &q2] {
        let m = read_json(q);
        let msg = m["modal"]["message"].as_str().unwrap();
        assert!(msg.starts_with(GATE) && msg.ends_with(SCRATCH_SENTENCE), "{msg}");
        assert_eq!(m["modal"]["buttons"], json!(["Start", "Cancel"]));
    }
    // the two questions were about two folders
    assert_ne!(read_json(&q1)["agentMode"]["project"]["root"], read_json(&q2)["agentMode"]["project"]["root"]);
    assert_eq!(st["agentMode"]["project"]["scratch"], true);
}

// ------------------------------------------------------------------ several chats, the switch, the row menu

/// The definition of the fake whose hangup is written to `hup` (`wait-hup`), its pid to the file
/// the script names; the script itself is [`Env::fake_script`], rewritten before each start.
fn env_with_hup() -> (Env, PathBuf) {
    let e = env();
    let hup = e.dir.path().join("hup");
    let mut agent = fake_agent(&e.fake_script);
    agent["env"] = json!({"FAKE_TERM_HUP": hup.to_string_lossy()});
    std::fs::write(&e.user, json!({"ferrum.agent.terminalAgents": [agent]}).to_string()).unwrap();
    (e, hup)
}

/// Two chats of one project started one after the other, each writing its pid (`pa`, `pb`); the
/// first rings the bell (waiting), the second reports progress (running).
fn two_running(e: &Env, pa: &Path, pb: &Path) -> String {
    format!(
        "{}{}{}{}wait-for 20000 /agent/terminal/chats/1/attention == \"working\"\nwait-for 20000 /agent/terminal/chats/0/attention == \"waiting\"\nsettle\n",
        next_script(e, &format!("pid-to {}\nbell\nwait-hup\nblock\n", pa.display())),
        first_start(1),
        next_script(e, &format!("pid-to {}\nosc 9;4;1;50\nwait-hup\nblock\n", pb.display())),
        again(2)
    )
}

#[test]
fn two_terminal_chats_of_one_project_both_run_and_both_show_state() {
    let e = env();
    let (pa, pb) = (e.dir.path().join("pa"), e.dir.path().join("pb"));
    let st = run_agent_mode(&e, &format!("{}wait-for 20000 /agentMode/nav/totalRows == 2\nsettle\n", two_running(&e, &pa, &pb)));
    let c = chats(&st);
    assert_eq!(c.len(), 2);
    assert!(c.iter().all(|c| c["state"] == "running" && c["pid"].is_u64()), "{c:?}");
    assert_ne!(pid_in(&pa), pid_in(&pb));
    let mut states: Vec<String> = term_rows(&st).iter().map(|r| r["state"].as_str().unwrap().to_string()).collect();
    states.sort();
    assert_eq!(states, ["running", "waiting"]);
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 2);
}

/// Another project (a past chat of it, opened from the nav) while two terminal chats run: the
/// switch asks with the existing question; Cancel keeps both running in this project; Stop and
/// Switch ends both (their hangups) and opens the other project.
#[test]
fn switching_to_another_project_asks_and_then_stops_them() {
    for answer in ["cancel", "stop"] {
        let (e, hup) = env_with_hup();
        let other = e.dir.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &other, true).unwrap();
        // a chat of the other project in the index (a past terminal chat: opening it starts nothing)
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        let entry = json!({"folder": other.to_string_lossy(), "agent": "term:fake", "agentName": "Fake CLI", "id": "t-00000000000000b1", "title": "Elsewhere", "created": now - 600_000, "updated": now - 600_000});
        std::fs::write(e.state.join("chat-history.json"), json!({"version": 1, "entries": [entry], "hidden": [], "cleared": {}, "open": {}}).to_string()).unwrap();
        let (pa, pb, marker) = (e.dir.path().join("pa"), e.dir.path().join("pb"), e.dir.path().join("marker"));
        let (wa, wb) = (ended_before(pa.clone(), marker.clone()), ended_before(pb.clone(), marker.clone()));
        let asked = e.dir.path().join("asked.json");
        let click = if answer == "stop" { "click-at /modal/rects/0\n" } else { "click-at /modal/rects/2\n" };
        let open_other = format!("cmd ferrum.agentMode.chatAction {{\"do\": \"open\", \"folder\": \"{}\", \"agent\": \"term:fake\", \"id\": \"t-00000000000000b1\"}}\n", other.display());
        let st = run_agent_mode(
            &e,
            &format!("{}{open_other}wait-for 5000 /modal != null\nsettle\ndump-state {}\nadvance 1000\n{click}settle\n{}settle\n", two_running(&e, &pa, &pb), asked.display(), mark_after_wait(&marker)),
        );
        let (a, b) = (wa.join().unwrap(), wb.join().unwrap());
        let m = &read_json(&asked)["modal"];
        assert_eq!(m["message"], "Fake CLI (terminal agent) and 1 other terminal are still working in ws.", "{m}");
        assert_eq!(m["buttons"], json!(["Stop and Switch", "Open in New Window", "Cancel"]), "{m}");
        assert_eq!(m["default"], "Cancel");
        match answer {
            "cancel" => {
                assert_eq!(st["agentMode"]["project"]["root"], e.ws.to_string_lossy().as_ref(), "this project stays");
                assert!(chats(&st).iter().all(|c| c["state"] == "running" && c["pid"].is_u64()), "{:?}", chats(&st));
                assert!(!a && !b, "both still run");
            }
            _ => {
                assert_eq!(st["agentMode"]["project"]["root"], other.to_string_lossy().as_ref(), "switched");
                assert!(a && b, "both ended");
                assert_eq!(wait_file(&hup).as_deref().map(str::trim), Some("hup"), "they got the hangup");
                assert!(chats(&st).iter().all(|c| c["state"] != "running"), "{:?}", chats(&st));
                assert_eq!(st["agent"]["terminal"]["counts"]["stops"], 2);
            }
        }
    }
}

/// The row menu of a running terminal chat has "Stop Terminal Agent", and it stops exactly that
/// chat; an ended chat's menu has none.
#[test]
fn the_row_menu_stops_a_running_terminal_chat() {
    let e = env();
    let (pa, pb, marker) = (e.dir.path().join("pa"), e.dir.path().join("pb"), e.dir.path().join("marker"));
    let (wa, wb) = (ended_before(pa.clone(), marker.clone()), ended_before(pb.clone(), marker.clone()));
    let (m0, m1, m2) = (e.dir.path().join("menu0.json"), e.dir.path().join("menu1.json"), e.dir.path().join("menu2.json"));
    // the newest chat is the first row: the first chat (waiting) is row 1
    let waiting = "/agentMode/nav/sections/0/rows/1";
    let st = run_agent_mode(
        &e,
        &format!(
            "{}wait-for 20000 /agentMode/nav/totalRows == 2\nsettle\ndump-state {}\nrclick-at {waiting}/rect\nsettle\ndump-state {}\nkey up\nkey enter\nsettle\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n{}settle\nrclick-at {waiting}/rect\nsettle\ndump-state {}\nkey escape\nsettle\n",
            two_running(&e, &pa, &pb),
            m0.display(),
            m1.display(),
            mark_after_wait(&marker),
            m2.display()
        ),
    );
    assert_eq!(row_ptr(&read_json(&m0), "waiting"), waiting, "the first chat's row");
    let first = menu(&read_json(&m1));
    assert_eq!(first, ["Pin", "Rename...", "Open in New Window", "Open in Editor", "Delete...", "Stop Terminal Agent"], "{first:?}");
    assert!(wa.join().unwrap(), "the chat of that row stopped");
    assert!(!wb.join().unwrap(), "the other one still runs");
    let c = chats(&st);
    assert_eq!((c[0]["state"].as_str(), c[1]["state"].as_str()), (Some("exited"), Some("running")), "{c:?}");
    assert_eq!(c[0]["stopped"], "Stopped.");
    // the row of the stopped chat (now "ended") has no Stop
    let after = read_json(&m2);
    assert_eq!(after["agentMode"]["nav"]["sections"][0]["rows"][1]["state"], "ended");
    assert!(!menu(&after).iter().any(|x| x == "Stop Terminal Agent"), "{:?}", menu(&after));
}

/// A chat that is not on screen rings: its row says waiting, the focus and the chat on screen stay.
#[test]
fn a_hidden_chats_bell_marks_its_row_and_takes_no_focus() {
    let e = env();
    std::fs::write(&e.fake_script, "raw\nread-key\nbell\nread-key\n").unwrap();
    // What hides the chat is an ACP chat started by name, so one ACP agent is configured
    let acp_script = e.dir.path().join("acp.json");
    std::fs::write(&acp_script, json!({"profile": "generic", "turns": []}).to_string()).unwrap();
    let acp = json!([{"id": "acp", "name": "Fake ACP", "command": env!("CARGO_BIN_EXE_ferrum-fake-acp-agent"), "args": [acp_script.to_string_lossy()], "preferredMode": "default", "usesClientFs": false, "usesClientTerminal": false}]);
    std::fs::write(&e.user, json!({"ferrum.agent.terminalAgents": [fake_agent(&e.fake_script)], "ferrum.agent.defaultAgent": "acp", "ferrum.agent.customAgents": acp}).to_string()).unwrap();
    let before = e.dir.path().join("before.json");
    let st = run_agent_mode(
        &e,
        &format!(
            "{}wait-for 20000 /agent/terminal/chats/0/state == \"running\"\nsettle\nwait-for 60000 /agent/availKind/acp == \"ready\"\ncmd workbench.action.chat.newChat {{\"agent\": \"acp\"}}\nsettle\ndump-state {}\nchat-term-send x\nwait-for 20000 /agent/terminal/chats/0/attention == \"waiting\"\nsettle\n",
            first_start(1),
            before.display()
        ),
    );
    let b = read_json(&before);
    assert_eq!(b["agent"]["terminal"]["chats"][0]["shown"], false, "the chat left the screen");
    assert_eq!(st["agent"]["terminal"]["chats"][0]["shown"], false, "it is not brought back");
    assert_eq!(st["focus"], b["focus"], "the focus stays");
    assert_eq!(term_rows(&st)[0]["state"], "waiting");
    assert_eq!(st["agent"]["terminal"]["chats"][0]["visibility"], "Hidden");
}

// ------------------------------------------------------------------ the Vault, the feature switch

/// Agent Mode attaches no Vault to a terminal chat: no hub attachment, no server, no local
/// address; the program's environment has no Vault address even when the editor has one.
#[test]
fn the_vault_is_never_attached_in_agent_mode_either() {
    let e = env();
    let envf = e.dir.path().join("env");
    std::fs::write(&e.fake_script, format!("env-to {}\nread-key\n", envf.display())).unwrap();
    let st = run_args(&e, &format!("{}wait-for 20000 /agent/terminal/chats/0/state == \"running\"\nsettle\n", first_start(1)), &["--agent"], &[("FERRUM_VAULT_URL", "http://127.0.0.1:9/zq7canary-vault")]);
    let hub = &st["vault"]["hub"];
    assert_eq!(hub["attached"], json!([]), "{hub}");
    assert_eq!(hub["servers"], 0, "{hub}");
    assert_eq!(hub["local"], json!([]), "{hub}");
    let env_text = wait_file(&envf).unwrap();
    assert!(!env_text.to_ascii_uppercase().contains("FERRUM_VAULT_URL") && !env_text.contains("zq7canary"), "{env_text}");
    no_canary(&st);
}

/// With the feature Terminal agents off: no terminal agent is offered for a new chat (Select
/// Agent...), a pick of one starts nothing and makes no scratch folder, a past terminal chat is
/// still a row, and its menu has no Stop.
#[test]
fn agent_mode_with_the_feature_off_offers_and_starts_none() {
    let e = env_feature_off();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&e.scratch, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mark = e.dir.path().join("mark");
    std::fs::write(&e.fake_script, format!("mark {}\nread-key\n", mark.display())).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let entry = json!({"folder": e.ws.to_string_lossy(), "agent": "term:fake", "agentName": "Fake CLI", "id": "t-00000000000000c1", "title": "Earlier", "created": now - 60_000, "updated": now - 60_000});
    std::fs::write(e.state.join("chat-history.json"), json!({"version": 1, "entries": [entry], "hidden": [], "cleared": {}, "open": {}}).to_string()).unwrap();
    let (pick, menu1) = (e.dir.path().join("pick.json"), e.dir.path().join("menu.json"));
    let st = run_agent_mode(
        &e,
        &format!(
            "settle\nwait-for 20000 /agentMode/nav/totalRows == 1\nsettle\nrclick-at /agentMode/nav/sections/0/rows/0/rect\nsettle\ndump-state {}\nkey escape\nsettle\n{NO_PROJECT}cmd workbench.action.chat.open\ncmd workbench.action.chat.selectAgent\nsettle\ndump-state {}\nkey escape\nsettle\n{PICK}settle\nwait 500\nsettle\n",
            menu1.display(),
            pick.display()
        ),
    );
    assert!(!menu(&read_json(&menu1)).iter().any(|x| x == "Stop Terminal Agent"));
    let p = read_json(&pick);
    let items = p["quickInput"].to_string();
    assert!(!items.contains("(terminal)") && !items.contains("Fake CLI"), "{items}");
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
    assert_eq!(st["agent"]["terminal"]["counts"]["startResolves"], 0);
    assert!(scratch_folders(&e).is_empty(), "no scratch folder: {:?}", scratch_folders(&e));
    assert_eq!(st["agentMode"]["scratch"]["created"], 0);
    assert!(!mark.exists());
    assert!(st["modal"].is_null(), "{}", st["modal"]);
}

// ------------------------------------------------------------------ carried: Open File, the nav's hover

/// Agent Mode's Open File of a Review row opens that very file, also when its name is not UTF-8:
/// never a lossy spelling of it (which can name another file, here `bad\u{fffd}.txt`).
#[test]
fn open_file_in_agent_mode_opens_the_exact_file() {
    use std::os::unix::ffi::OsStrExt;
    let e = env();
    // the lossy spelling of the name names this other file, there before the chat started
    std::fs::write(e.ws.join("bad\u{fffd}.txt"), "zz decoy\n").unwrap();
    let marked = e.dir.path().join("marked");
    std::fs::write(&e.fake_script, format!("mark {}\nread-key\n", marked.display())).unwrap();
    let ws = e.ws.clone();
    let maker = std::thread::spawn(move || {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !marked.exists() {
            assert!(std::time::Instant::now() < end, "the fake did not start");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::fs::write(ws.join(std::ffi::OsStr::from_bytes(b"bad\xff.txt")), "the real one\n").unwrap();
    });
    let listed = e.dir.path().join("listed.json");
    let st = run_agent_mode(
        &e,
        &format!(
            "{}wait 2500\ncmd ferrum.agentMode.toggleChanges\nsettle\nwait-for 20000 /agent/terminal/counts/snapshots == 2\nsettle\nwait-for 20000 /agentMode/pane/terminal/buttons/1 != null\nsettle\ndump-state {}\nclick-at /agentMode/pane/terminal/buttons/1/rect\nsettle\nwait 500\nsettle\n",
            first_start(1),
            listed.display()
        ),
    );
    maker.join().unwrap();
    let l = read_json(&listed);
    let t = &l["agentMode"]["pane"]["terminal"];
    assert_eq!(t["buttons"][1]["label"], "Open File", "{t}");
    assert_eq!(t["rows"].as_array().map(Vec::len), Some(1), "only the new file: {t}");
    assert_eq!(st["mode"], "ide", "Open File went to the editor");
    let texts: Vec<&str> = st["docs"].as_array().unwrap().iter().filter_map(|d| d["text"].as_str()).collect();
    assert!(!texts.contains(&"zz decoy\n"), "the lossy name's file was opened: {}", st["docs"]);
    assert!(texts.contains(&"the real one\n"), "the row's file is open: {}", st["docs"]);
}

/// The pointer leaves a hovered nav row for a place the nav does not get the move for (the title
/// bar, outside the window): the row's hover goes.
#[test]
fn the_nav_rows_hover_goes_when_the_pointer_leaves() {
    let e = env();
    let st = run_agent_mode(
        &e,
        &format!(
            "{}wait-for 20000 /agentMode/nav/totalRows == 1\nsettle\nmove-to /agentMode/nav/sections/0/rows/0/rect\nsettle\ndump-state {}\nmousemove 400 5\nsettle\ndump-state {}\nmove-to /agentMode/nav/sections/0/rows/0/rect\nsettle\nmouseleave\nsettle\n",
            first_start(1),
            e.dir.path().join("h0.json").display(),
            e.dir.path().join("h1.json").display()
        ),
    );
    assert!(!read_json(&e.dir.path().join("h0.json"))["agentMode"]["nav"]["hover"].is_null(), "the row is hovered");
    assert!(read_json(&e.dir.path().join("h1.json"))["agentMode"]["nav"]["hover"].is_null(), "moved to the title bar");
    assert!(st["agentMode"]["nav"]["hover"].is_null(), "left the window");
}


/// The folders of the scratch root when `marker` appears (a step of the editor's script writes
/// it); `drop`: a file is written into each of them first (a user's or a program's file).
fn folders_when(e: &Env, marker: PathBuf, drop: bool) -> std::thread::JoinHandle<Vec<PathBuf>> {
    let root = e.scratch.clone();
    std::thread::spawn(move || {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while !marker.exists() {
            assert!(std::time::Instant::now() < end, "no marker");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let mut v: Vec<PathBuf> = std::fs::read_dir(&root).map(|d| d.flatten().map(|x| x.path()).collect()).unwrap_or_default();
        v.sort();
        if drop {
            for f in &v {
                std::fs::write(f.join("notes.txt"), "mine\n").unwrap();
            }
        }
        v
    })
}

/// The editor's step that writes `marker`.
fn mark(marker: &Path) -> String {
    format!("write-file {} x\nsettle\n", marker.display())
}

/// A chat without a project, its terminal agent picked: the first-run dialog is up.
fn no_project_dialog() -> String {
    format!("settle\n{NO_PROJECT}cmd workbench.action.chat.open\n{}{PICK}wait-for 20000 /modal/message == \"{TITLE}\"\nsettle\n", resolved())
}

/// Agent Mode's New Chat (in a scratch chat: a chat without a project).
const NEW_CHAT: &str = "cmd ferrum.agentMode.newChat\nsettle\n";

/// The program is there when the list is resolved and gone when the start resolves it (its
/// resolution waits 1500 ms): the start is refused after the scratch folder was made. New Chat
/// then leaves no folder; the next start makes one again (at most one at a time).
#[test]
fn a_start_whose_program_is_not_found_leaves_no_scratch_folder() {
    let e = scratch_env();
    let prog = e.bin.join("fakeprog");
    std::os::unix::fs::symlink(FAKE_TERM, &prog).unwrap();
    let mut agent = fake_agent(&e.fake_script);
    agent["command"] = json!(prog.to_string_lossy());
    std::fs::write(&e.user, json!({"ferrum.agent.terminalAgents": [agent]}).to_string()).unwrap();
    let (gone, m1, m2) = (e.dir.path().join("gone"), e.dir.path().join("m1"), e.dir.path().join("m2"));
    let p2 = prog.clone();
    let g2 = gone.clone();
    let remover = std::thread::spawn(move || {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while !g2.exists() {
            assert!(std::time::Instant::now() < end, "no marker");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::fs::remove_file(&p2).unwrap();
    });
    let (at1, at2) = (folders_when(&e, m1.clone(), false), folders_when(&e, m2.clone(), false));
    let refused = e.dir.path().join("refused.json");
    let st = run_args(
        &e,
        &format!(
            "settle\n{NO_PROJECT}cmd workbench.action.chat.open\n{}{PICK}{}wait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nsettle\ndump-state {}\n{}{NEW_CHAT}{}{PICK}wait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nsettle\n",
            resolved(),
            mark(&gone),
            refused.display(),
            mark(&m1),
            mark(&m2),
        ),
        &["--agent"],
        &[("FERRUM_TEST_TERMINAL_RESOLVE_MS", "1500")],
    );
    remover.join().unwrap();
    let r = read_json(&refused);
    assert_eq!(r["agentMode"]["scratch"]["created"], 1, "a folder was made for the start");
    assert!(chats(&r)[0]["error"].as_str().is_some_and(|s| !s.is_empty()), "{:?}", chats(&r));
    assert_eq!(r["agent"]["terminal"]["counts"]["spawns"], 0);
    assert_eq!(at1.join().unwrap().len(), 1, "the refused chat's folder is there while it is shown");
    assert!(at2.join().unwrap().is_empty(), "New Chat removed it");
    assert_eq!(st["agent"]["terminal"]["counts"]["scratchRemoved"], 1);
    assert!(scratch_folders(&e).is_empty(), "{:?}", scratch_folders(&e));
}

/// A program the window's list could not find: nothing is made, the chat says why.
#[test]
fn a_program_known_missing_makes_no_scratch_folder() {
    let e = scratch_env();
    let mut agent = fake_agent(&e.fake_script);
    agent["command"] = json!(e.bin.join("nosuchprog").to_string_lossy());
    std::fs::write(&e.user, json!({"ferrum.agent.terminalAgents": [agent]}).to_string()).unwrap();
    let st = run_agent_mode(&e, &format!("settle\n{NO_PROJECT}cmd workbench.action.chat.open\n{}{PICK}wait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nsettle\n", resolved()));
    assert_eq!(st["agent"]["terminal"]["agents"][0]["state"], "notFound", "{}", st["agent"]["terminal"]["agents"]);
    let why = chats(&st)[0]["error"].as_str().unwrap_or("").to_string();
    assert!(!why.is_empty() && why != "Open a folder to start a terminal agent.", "{why}");
    assert_eq!(st["agentMode"]["scratch"]["created"], 0);
    assert!(scratch_folders(&e).is_empty());
}

/// Cancel in the first-run dialog, then New Chat: no folder; with a file dropped into it first,
/// the folder stays.
#[test]
fn a_cancelled_first_run_dialog_leaves_no_scratch_folder_unless_a_file_was_added() {
    for drop in [false, true] {
        let e = scratch_env();
        let (m1, m2) = (e.dir.path().join("m1"), e.dir.path().join("m2"));
        let (at1, at2) = (folders_when(&e, m1.clone(), drop), folders_when(&e, m2.clone(), false));
        let st = run_agent_mode(
            &e,
            &format!("{}advance 500\nclick-at /modal/rects/1\nsettle\nwait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nsettle\n{}wait 300\nsettle\n{NEW_CHAT}{}", no_project_dialog(), mark(&m1), mark(&m2)),
        );
        let before = at1.join().unwrap();
        assert_eq!(before.len(), 1, "{before:?}");
        let after = at2.join().unwrap();
        match drop {
            false => {
                assert!(after.is_empty(), "{after:?}");
                assert_eq!(st["agent"]["terminal"]["counts"]["scratchRemoved"], 1);
            }
            true => {
                assert_eq!(after, before, "a folder with a file in it is kept");
                assert!(before[0].join("notes.txt").exists());
                assert_eq!(st["agent"]["terminal"]["counts"]["scratchRemoved"], 0);
            }
        }
    }
}

/// Cancel in the folder's question (the gate), then New Chat: no folder.
#[test]
fn a_cancelled_gate_leaves_no_scratch_folder() {
    let e = scratch_env();
    let m = e.dir.path().join("m");
    let at = folders_when(&e, m.clone(), false);
    let st = run_agent_mode(
        &e,
        &format!(
            "{}{}wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\nadvance 500\nclick-at /modal/rects/1\nsettle\nwait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nsettle\n{NEW_CHAT}{}",
            no_project_dialog(),
            read_and_start(),
            mark(&m)
        ),
    );
    assert_eq!(st["agentMode"]["scratch"]["created"], 1);
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
    assert!(at.join().unwrap().is_empty());
    assert_eq!(st["agent"]["terminal"]["counts"]["scratchRemoved"], 1);
}

/// Quit with a refused chat on screen: its folder goes; a chat that ran keeps its folder and its
/// entry in the index.
#[test]
fn quit_removes_the_folder_of_a_start_that_never_ran_and_keeps_one_that_ran() {
    let e = scratch_env();
    let m = e.dir.path().join("m");
    let at = folders_when(&e, m.clone(), false);
    run_agent_mode(&e, &format!("{}advance 500\nclick-at /modal/rects/1\nsettle\nwait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nsettle\n{}", no_project_dialog(), mark(&m)));
    assert_eq!(at.join().unwrap().len(), 1);
    assert!(scratch_folders(&e).is_empty(), "{:?}", scratch_folders(&e));

    let e = scratch_env();
    std::fs::write(&e.fake_script, "exit 0\n").unwrap();
    let st = run_agent_mode(&e, &format!("settle\n{NO_PROJECT}{}wait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n", first_start(1)));
    let f = scratch_folders(&e);
    assert_eq!(f.len(), 1, "the folder a chat ran in is kept");
    assert_eq!(st["agent"]["terminal"]["counts"]["scratchRemoved"], 0);
    let ix = std::fs::read_to_string(e.state.join("chat-history.json")).unwrap();
    assert!(ix.contains(&*f[0].to_string_lossy()), "its entry: {ix}");
}

/// An agent that is not configured; a scratch host setting that names a remote host: the
/// refusal's own sentence and no folder.
#[test]
fn a_refused_start_says_its_own_reason_and_makes_no_folder() {
    let e = scratch_env();
    let st = run_agent_mode(&e, &format!("settle\n{NO_PROJECT}cmd workbench.action.chat.open\n{}cmd agent.test.welcome {{\"do\": \"pick\", \"agent\": \"term:nosuch\"}}\nsettle\n", resolved()));
    assert_eq!(chats(&st)[0]["error"], "This terminal agent is no longer in your settings.");
    assert_eq!(st["agentMode"]["scratch"]["created"], 0);
    assert!(scratch_folders(&e).is_empty());

    let e = env_with(Value::Null, json!({"ferrum.agentMode.scratchHost": "wsl+Ubuntu"}));
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&e.scratch, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let st = run_agent_mode(&e, &format!("settle\n{NO_PROJECT}cmd workbench.action.chat.open\n{}{PICK}settle\n", resolved()));
    assert_eq!(chats(&st)[0]["error"], "Open a folder to start a terminal agent.");
    assert_eq!(st["agentMode"]["scratch"]["created"], 0);
    assert!(st["agentMode"]["project"]["root"].is_null());
    assert!(scratch_folders(&e).is_empty());
}

/// A window connected to a remote host with no folder: no folder is made anywhere and the
/// chat says why.
#[test]
fn a_remote_window_without_a_folder_makes_no_scratch_folder_for_a_terminal_agent() {
    let e = scratch_env();
    let server = PathBuf::from(env!("CARGO_BIN_EXE_ferrum")).with_file_name("ferrum-server");
    assert!(server.is_file(), "build ferrum-server first: {}", server.display());
    let dump = e.dir.path().join("dump.json");
    let sp = e.dir.path().join("script.txt");
    std::fs::write(
        &sp,
        format!(
            "wait-for 30000 /remote/state == \"connected\"\nsettle\ncmd ferrum.agentMode.test.newChatNoProject\nsettle\ncmd workbench.action.chat.open\nsettle\n{PICK}settle\nwait 500\nsettle\ndump-state {}\n",
            dump.display()
        ),
    )
    .unwrap();
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--script").arg(&sp).arg("--agent").arg("--remote").arg("test+direct:Ubuntu");
    cmd.env_clear()
        .env("PATH", test_path(&e))
        .env("HOME", &e.home)
        .env("LANG", "C.UTF-8")
        .env("SHELL", "/bin/sh")
        .env("XDG_CONFIG_HOME", e.dir.path().join("xdg-config"))
        .env("XDG_DATA_HOME", e.dir.path().join("xdg"))
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", &e.state)
        .env("FERRUM_SCRATCH_DIR", &e.scratch)
        .env("FERRUM_LOG", "warn")
        .env("FERRUM_TEST_SERVER", &server);
    let out = term_env::common::output(&mut cmd);
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{text}");
    let st = read_json(&dump);
    assert_eq!(st["remote"]["state"], "connected");
    assert!(st["workspace"].is_null(), "{}", st["workspace"]);
    assert_eq!(chats(&st)[0]["error"], "Open a folder to start a terminal agent.", "{:?}", chats(&st));
    assert_eq!(st["agentMode"]["scratch"]["created"], 0);
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
    assert!(scratch_folders(&e).is_empty());
}

/// An index row of another project that names a running chat's id shows no state and no Stop.
#[test]
fn a_row_of_another_project_with_a_running_chats_id_shows_no_state_and_no_stop() {
    let e = env();
    std::fs::write(&e.fake_script, "bell\nblock\n").unwrap();
    let other = e.dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let (d0, forged, menu1) = (e.dir.path().join("d0.json"), e.dir.path().join("forged"), e.dir.path().join("menu.json"));
    let (ix, other2, d02, f2) = (e.state.join("chat-history.json"), other.clone(), d0.clone(), forged.clone());
    let forger = std::thread::spawn(move || {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while !d02.exists() {
            assert!(std::time::Instant::now() < end, "no dump");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        let d: Value = serde_json::from_str(&std::fs::read_to_string(&d02).unwrap()).unwrap();
        let id = d["agent"]["terminal"]["chats"][0]["id"].as_str().unwrap().to_string();
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&ix).unwrap()).unwrap();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        v["entries"].as_array_mut().unwrap().push(json!({"folder": other2.to_string_lossy(), "agent": "term:fake", "agentName": "Fake CLI", "id": id, "title": "Forged", "created": now, "updated": now}));
        std::fs::write(&ix, v.to_string()).unwrap();
        std::fs::write(&f2, "x").unwrap();
    });
    let st = run_agent_mode(
        &e,
        &format!(
            "{}wait-for 20000 /agent/terminal/chats/0/attention == \"waiting\"\nsettle\ndump-state {}\nwait 1500\nfocus\nsettle\nwait-for 20000 /agentMode/nav/totalRows == 2\nsettle\n",
            first_start(1),
            d0.display()
        ),
    );
    forger.join().unwrap();
    assert!(forged.exists());
    let rows = nav_rows(&st);
    let f = rows.iter().find(|r| r["title"] == "Forged").unwrap_or_else(|| panic!("{rows:?}"));
    let real = rows.iter().find(|r| r["title"] != "Forged").unwrap();
    assert_eq!(real["state"], "waiting", "{real}");
    assert_eq!(f["state"], "idle", "{f}");
    assert!(!f["label"].as_str().unwrap().contains("waiting"), "{f}");
    let ptr = row_ptr_titled(&st, "Forged");
    let st2 = run_agent_mode(&e, &format!("settle\nwait-for 20000 /agentMode/nav/totalRows == 2\nsettle\nrclick-at {ptr}/rect\nsettle\ndump-state {}\nkey escape\nsettle\n", menu1.display()));
    let _ = st2;
    assert!(!menu(&read_json(&menu1)).iter().any(|x| x == "Stop Terminal Agent"), "{:?}", menu(&read_json(&menu1)));
}

/// The pointer of the nav row titled `title`.
fn row_ptr_titled(st: &Value, title: &str) -> String {
    for (si, s) in st["agentMode"]["nav"]["sections"].as_array().unwrap().iter().enumerate() {
        for (ri, r) in s["rows"].as_array().unwrap().iter().enumerate() {
            if r["title"] == title {
                return format!("/agentMode/nav/sections/{si}/rows/{ri}");
            }
        }
    }
    panic!("no row {title}");
}

/// The pending scratch state of a chat without a project survives Open in Editor: a terminal
/// pick in the IDE layout makes the scratch folder there (as an ACP message does, `before_send`),
/// and the first-run dialog and the gate still ask.
#[test]
fn a_terminal_pick_after_open_in_editor_makes_the_scratch_folder_in_the_ide() {
    let e = scratch_env();
    let asked = e.dir.path().join("asked.json");
    let st = run_agent_mode(
        &e,
        &format!("settle\n{NO_PROJECT}cmd ferrum.mode.openInEditor\nsettle\ncmd workbench.action.chat.open\n{}{PICK}wait-for 20000 /modal/message == \"{TITLE}\"\nsettle\ndump-state {}\n{}{GATE_START}wait-for 60000 /agent/terminal/counts/spawns == 1\nsettle\n", resolved(), asked.display(), read_and_start()),
    );
    let a = read_json(&asked);
    assert_eq!(a["mode"], "ide");
    assert_eq!(a["agentMode"]["scratch"]["created"], 1);
    assert_eq!(a["agentMode"]["project"]["scratch"], true);
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 1);
    assert_eq!(scratch_folders(&e).len(), 1);
}

/// An ACP turn and a terminal chat run: the question names both; Escape keeps both running;
/// Stop and Switch stops both.
#[test]
fn the_switch_question_names_an_acp_turn_and_the_terminal_chats() {
    for answer in ["escape", "stop"] {
        let e = env();
        let script = e.dir.path().join("acp.json");
        std::fs::write(&script, json!({"profile": "generic", "turns": [[{"text": "working"}, {"wait_cancel": true}]]}).to_string()).unwrap();
        let acp = json!([{"id": "acp", "name": "Fake ACP", "command": env!("CARGO_BIN_EXE_ferrum-fake-acp-agent"), "args": [script.to_string_lossy()], "preferredMode": "default", "usesClientFs": false, "usesClientTerminal": false}]);
        std::fs::write(&e.user, json!({"ferrum.agent.terminalAgents": [fake_agent(&e.fake_script)], "ferrum.agent.defaultAgent": "acp", "ferrum.agent.customAgents": acp}).to_string()).unwrap();
        let other = e.dir.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &other, true).unwrap();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        let entry = json!({"folder": other.to_string_lossy(), "agent": "term:fake", "agentName": "Fake CLI", "id": "t-00000000000000b1", "title": "Elsewhere", "created": now - 600_000, "updated": now - 600_000});
        std::fs::write(e.state.join("chat-history.json"), json!({"version": 1, "entries": [entry], "hidden": [], "cleared": {}, "open": {}}).to_string()).unwrap();
        let (pa, marker) = (e.dir.path().join("pa"), e.dir.path().join("marker"));
        let wa = ended_before(pa.clone(), marker.clone());
        std::fs::write(&e.fake_script, format!("pid-to {}\nblock\n", pa.display())).unwrap();
        let asked = e.dir.path().join("asked.json");
        let keys = if answer == "stop" { "click-at /modal/rects/0\n" } else { "key escape\n" };
        let open_other = format!("cmd ferrum.agentMode.chatAction {{\"do\": \"open\", \"folder\": \"{}\", \"agent\": \"term:fake\", \"id\": \"t-00000000000000b1\"}}\n", other.display());
        let st = run_agent_mode(
            &e,
            &format!(
                "{}wait-for 60000 /agent/availKind/acp == \"ready\"\ncmd workbench.action.chat.newChat {{\"agent\": \"acp\"}}\nsettle\ncmd workbench.action.chat.submit {{\"text\": \"go\"}}\nwait-for 20000 /agent/conns/0/turns/0/running == true\nsettle\n{open_other}wait-for 5000 /modal != null\nsettle\ndump-state {}\nadvance 1000\n{keys}settle\n{}settle\n",
                first_start(1),
                asked.display(),
                mark_after_wait(&marker)
            ),
        );
        let ended = wa.join().unwrap();
        let m = &read_json(&asked)["modal"];
        assert_eq!(m["message"], "Fake ACP and 1 terminal are still working in ws.", "{m}");
        assert!(m["detail"].as_str().unwrap_or("").contains("stops them"), "{m}");
        match answer {
            "escape" => {
                assert!(st["modal"].is_null());
                assert_eq!(st["agentMode"]["project"]["root"], e.ws.to_string_lossy().as_ref());
                assert!(!ended, "the terminal chat still runs");
                assert_eq!(st["agent"]["conns"][0]["turns"][0]["running"], true, "the turn still runs");
            }
            _ => {
                assert_eq!(st["agentMode"]["project"]["root"], other.to_string_lossy().as_ref());
                assert!(ended, "the terminal chat ended");
                assert!(st["agent"]["conns"].as_array().is_none_or(|c| c.iter().all(|c| c["turns"].as_array().is_none_or(|t| t.iter().all(|t| t["running"] != true)))), "{}", st["agent"]["conns"]);
            }
        }
    }
}

// ------------------------------------------------------------------ in a scratch folder

/// Agent Mode, a chat without a project: Cancel in the first-run dialog, then Start Again: the
/// dialog again in its scratch folder; nothing runs.
#[test]
fn cancel_then_start_again_in_a_scratch_folder_asks_the_first_run_dialog_again() {
    let e = scratch_env();
    let st = run_agent_mode(
        &e,
        &format!(
            "settle\n{NO_PROJECT}cmd workbench.action.chat.open\n{}{PICK}wait-for 20000 /modal/message == \"{TITLE}\"\nsettle\nadvance 500\nclick-at /modal/rects/1\nsettle\nwait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nsettle\ncmd workbench.action.chat.terminal.startAgain\nsettle\nwait-for 20000 /modal/message != null\nsettle\n",
            resolved()
        ),
    );
    assert_eq!(st["modal"]["message"], TITLE, "the first-run dialog again: {}", st["modal"]["message"]);
    assert_eq!(st["agent"]["terminal"]["confirm"]["shown"], 2);
    assert_eq!(st["agent"]["terminal"]["confirm"]["confirmed"], json!({}), "nothing approved");
    assert_eq!(st["agent"]["gate"]["dialogs"], 0);
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
    assert_eq!(st["agentMode"]["project"]["scratch"], true, "{}", st["agentMode"]["project"]);
}

// ------------------------------------------------------------------ icon tooltips (after the merge of main)

/// A terminal chat's row in the nav: its icon-only `···` button names itself on hover ("More
/// actions"), as every chat row's does (main's rule: every icon-only button has a tooltip).
#[test]
fn a_terminal_chat_rows_more_button_says_more_actions() {
    let setup = format!("{}wait-for 20000 /agentMode/nav/totalRows == 1\nsettle\n", first_start(1));
    // each run a fresh world: the first start asks the same questions in both
    let st = run_agent_mode(&env(), &setup);
    let row = row_ptr(&st, "idle");
    let st = run_agent_mode(&env(), &format!("{setup}move 640 400\nwait 50\nmove-to {row}/rect\nsettle\nmove-to {row}/more\nwait 700\n"));
    assert_eq!(st["tooltip"]["shown"], "More actions", "{}", st["tooltip"]);
    assert_eq!(st["tooltip"]["armed"], false);
}

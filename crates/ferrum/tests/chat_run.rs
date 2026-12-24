//! The Run button of a shell command in an agent's message: a press runs it once, in a new
//! terminal; what needs a look first is shown whole in a dialog; what may not run has no button.
//! The real `ferrum` in scripted headless mode with the fake `claude`.
#![cfg(unix)]

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};

const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");
const HELLO: &str = "cmd workbench.action.chat.submit {\"text\": \"hello user\"}\n";
const TERM: &str = "/panelViews/1/state/tabs";

fn env_of(trusted: bool, reply: &str) -> Env {
    let e = env_with(trusted, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code", "terminal.integrated.shell.linux": "/bin/sh"}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(FAKE_CLAUDE, bin.join("claude")).unwrap();
    std::fs::write(bin.join("claude.json"), json!({"turns": [[{"text": reply}]]}).to_string()).unwrap();
    e
}

fn setup() -> String {
    format!("cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\n{HELLO}{}settle\nwait 500\nsettle\n", turn_done(0))
}

fn go(e: &Env, script: &str) -> Value {
    let (code, out) = run(e, &format!("{script}{}", dump(e, "end.json")), &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    state(e, "end.json")
}

/// The Run buttons on screen, as positions in the list of actions.
fn runs(st: &Value) -> Vec<usize> {
    st["agent"]["view"]["acts"].as_array().unwrap().iter().enumerate().filter(|(_, a)| a["act"].as_str().unwrap().starts_with("RunCode(")).map(|(i, _)| i).collect()
}

fn press(e: &Env) -> String {
    let r = runs(&go(e, &setup()));
    assert_eq!(r.len(), 1, "one Run button");
    // (past the button's input guard)
    format!("{}advance 1000\nsettle\nclick-at /agent/view/acts/{}/rect\n", setup(), r[0])
}

fn tabs(st: &Value) -> usize {
    st["panelViews"][1]["state"]["tabs"].as_array().map_or(0, Vec::len)
}

fn ran(e: &Env) -> usize {
    ["ran-it", "ran-too"].iter().filter(|d| e.ws.join(d).is_dir()).count()
}

#[test]
fn a_press_runs_the_command_once_in_a_new_terminal() {
    let e = env_of(true, "Do this:\n\n```bash\n! mkdir ran-it\n```\n\nThen tell me.");
    let click = press(&e);
    let again = click.lines().last().unwrap().to_string();
    let st = go(&e, &format!("{click}{again}\nwait 3000\nsettle\n"));
    assert_eq!(ran(&e), 1, "a double press is one run: {} {} {}", st["modal"], st["toasts"], st["panelViews"][1]["state"]["screen"]);
    assert_eq!(tabs(&st), 1);
}

#[test]
fn an_open_terminal_is_left_alone() {
    let e = env_of(true, "```bash\nmkdir ran-it\n```");
    let open = format!("cmd workbench.action.terminal.toggleTerminal\nwait-for 15000 {TERM}/0/pid > 0\nwait 500\n");
    let i = runs(&go(&e, &format!("{open}{}", setup())));
    let st = go(&e, &format!("{open}{}advance 1000\nsettle\nclick-at /agent/view/acts/{}/rect\nwait 3000\nsettle\ncmd workbench.action.terminal.focusPrevious\nsettle\n", setup(), i[0]));
    assert_eq!((ran(&e), tabs(&st)), (1, 2));
    let screen = st["panelViews"][1]["state"]["screen"].to_string();
    assert!(!screen.contains("ran-it"), "{screen}");
}

#[test]
fn a_risky_command_is_shown_first_and_cancel_runs_nothing() {
    for cmd in ["rm -rf ./x; mkdir ran-it", "mkdir ran-it\nmkdir ran-too"] {
        let e = env_of(true, &format!("```bash\n{cmd}\n```"));
        let click = press(&e);
        let st = go(&e, &format!("{click}settle\n"));
        let modal = st["modal"].to_string();
        assert!(modal.contains("Run this in a new terminal?"), "{modal}");
        assert!(modal.contains(cmd.lines().last().unwrap()), "the whole command: {modal}");
        // Enter at once, and after the guard, is Cancel
        let st = go(&e, &format!("{click}settle\nadvance 1000\nkey enter\nwait 1000\nsettle\n"));
        assert!(st["modal"].is_null(), "{}", st["modal"]);
        assert_eq!((ran(&e), tabs(&st)), (0, 0), "{cmd}");
    }
}

#[test]
fn run_in_the_dialog_runs_every_line() {
    let e = env_of(true, "```bash\nmkdir ran-it\nmkdir ran-too\n```");
    let st = go(&e, &format!("{}settle\nadvance 1000\nsettle\nclick-at /modal/rects/0\nwait 3000\nsettle\n", press(&e)));
    assert_eq!((ran(&e), tabs(&st)), (2, 1), "{}", st["modal"]);
}

#[test]
fn a_long_script_cannot_run_before_all_of_it_was_on_screen() {
    let e = env_of(true, &format!("```bash\nmkdir ran-it\n{}rm -rf ./last\n```", "echo a line\n".repeat(80)));
    let i = runs(&go(&e, &format!("{}advance 1000\nsettle\n", setup())));
    // the button is at the top of the block, which is longer than the view
    let up = "scroll-at /chat/transcript/lines/3/rect -4000\nsettle\nadvance 1000\nsettle\n";
    let click = if i.is_empty() {
        let i = runs(&go(&e, &format!("{}{up}", setup())));
        format!("{}{up}click-at /agent/view/acts/{}/rect\nsettle\nadvance 1000\nsettle\n", setup(), i[0])
    } else {
        format!("{}advance 1000\nsettle\nclick-at /agent/view/acts/{}/rect\nsettle\nadvance 1000\nsettle\n", setup(), i[0])
    };
    let st = go(&e, &click);
    assert_eq!(st["modal"]["enabled"], json!([false, true]), "{}", st["modal"]);
    let st = go(&e, &format!("{click}click-at /modal/rects/0\nwait 1000\nsettle\n"));
    assert_eq!((ran(&e), tabs(&st)), (0, 0));
    let read = "scroll-at /modal/summary/listRect 200\nsettle\n".repeat(20);
    let st = go(&e, &format!("{click}{read}"));
    assert_eq!(st["modal"]["enabled"], json!([true, true]), "{}", st["modal"]);
}

#[test]
fn hidden_characters_are_refused() {
    let e = env_of(true, "```bash\nmkdir ran-it \u{202e}x\n```");
    let st = go(&e, &format!("{}wait 1000\nsettle\n", press(&e)));
    assert!(st["modal"].is_null());
    assert!(st["toasts"].to_string().contains("hidden characters"), "says why: {}", st["toasts"]);
    assert_eq!((ran(&e), tabs(&st)), (0, 0));
}

#[test]
fn a_press_before_the_guard_does_nothing() {
    let e = env_of(true, "```bash\nmkdir ran-it\n```");
    let st = go(&e, &format!("{}wait 1000\nsettle\n", press(&e).replace("advance 1000\nsettle\n", "")));
    assert_eq!((ran(&e), tabs(&st)), (0, 0));
}

/// A press taken back by moving off the button does nothing, also not at the next Space or Enter;
/// after a run the keyboard is not on the button either.
#[test]
fn a_press_taken_back_leaves_no_key_that_runs_it() {
    let e = env_of(true, "```bash\nmkdir ran-it\n```");
    let st = go(&e, &setup());
    let r = &st["agent"]["view"]["acts"][runs(&st)[0]]["rect"];
    let at = |i: usize| r[i].as_f64().unwrap_or_else(|| panic!("{r}"));
    let (x, y) = (at(0) + at(2) / 2.0, at(1) + at(3) / 2.0);
    let st = go(&e, &format!("{}advance 1000\nsettle\ndrag {x} {y} {} {}\nsettle\nadvance 1500\ntype a b\nkey space\nkey enter\nwait 1500\nsettle\n", setup(), x - 120.0, y + 60.0));
    assert_eq!((ran(&e), tabs(&st)), (0, 0));
    assert!(st["modal"].is_null(), "{}", st["modal"]);
    let click = press(&e);
    let st = go(&e, &format!("{click}wait 1500\ncmd workbench.action.chat.open\nsettle\nadvance 3000\nkey space\nwait 1500\nsettle\n"));
    assert_eq!((ran(&e), tabs(&st)), (1, 1), "one run");
}

#[test]
fn other_text_and_the_users_own_message_have_no_button() {
    let e = env_of(true, "```\nRSA  SHA256:abc\n```\n\n```rust\nfn a() {}\n```\n\n`ls`");
    assert!(runs(&go(&e, &setup())).is_empty());
    let e = env_of(true, "fine");
    let own = setup().replace("hello user", "```bash\\nls\\n```");
    assert!(runs(&go(&e, &own)).is_empty());
}

#[test]
fn a_running_turn_and_agent_mode_have_no_button() {
    let e = env_of(true, "```bash\nls\n```");
    assert_eq!(runs(&go(&e, &setup())).len(), 1);
    let st = go(&e, &format!("{}cmd ferrum.mode.agent\nsettle\nwait 500\nsettle\n", setup()));
    assert!(runs(&st).is_empty(), "Agent Mode has no terminal of the user's");
}

/// With `FERRUM_SHOTS=dir` set: pictures of the button and the dialog. Without it: nothing.
#[test]
fn screenshots_when_asked_for() {
    let Some(dir) = std::env::var_os("FERRUM_SHOTS").map(std::path::PathBuf::from) else { return };
    std::fs::create_dir_all(&dir).unwrap();
    let e = env_of(true, "Sign in first:\n\n```\n! gh auth login --hostname git.example.com\n```\n\nThen clean up:\n\n```bash\ncd build\nrm -rf ./out\n```\n\nTell me when it is done.");
    let r = runs(&go(&e, &setup()));
    assert_eq!(r.len(), 2);
    let shot = |n: &str| dir.join(n).display().to_string();
    let script = e.root.join("shots.txt");
    std::fs::write(&script, format!("{}advance 1000\nsettle\nshot {}\nclick-at /agent/view/acts/{}/rect\nsettle\nshot {}\n", setup(), shot("run.png"), r[1], shot("ask.png"))).unwrap();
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
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

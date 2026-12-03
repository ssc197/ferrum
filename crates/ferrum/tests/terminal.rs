//! Integrated terminal through the app with `/bin/bash` (Unix); the Windows (ConPTY,
//! PowerShell / cmd) equivalents are in `terminal_windows.rs`.
#![cfg(unix)]

//! Integrated terminal end-to-end tests: the real `ferrum` binary in scripted headless
//! mode driving a real bash on a real pty. Every wait has a deadline (`wait-term`,
//! `wait-state`), nothing sleeps for a fixed time to "let things happen".

mod common;

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
}

fn env() -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).expect("canonical tempdir");
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    // A deterministic shell: plain bash, no user rc files.
    std::fs::write(
        cfg.join("settings.json"),
        r#"{ "terminal.integrated.shell.linux": "/bin/bash", "terminal.integrated.shellArgs.linux": ["--norc", "--noprofile"] }"#,
    )
    .unwrap();
    // Restricted Mode (decision recorded: no trust prompt). The shell comes from the
    // user settings above, which apply either way.
    record_trust(&cfg, &ws, false);
    Env { _dir: dir, root, ws, cfg }
}

/// Record a workspace-trust decision for `ws` (a folder with no decision gets the trust
/// prompt on first open).
fn record_trust(cfg: &Path, ws: &Path, trusted: bool) {
    // Decisions carry the folder's identity (device + inode); written by the app's own code.
    let store = cfg.join("workspace-trust.json");
    let _ = std::fs::remove_file(&store);
    ferrum::trust::record_to(&store, ws, trusted).unwrap();
}

/// Opens the terminal, waits for the shell and installs a recognisable prompt.
const PRELUDE: &str = "key ctrl+`\nwait-term 20000 $\ntype export PS1='T> '\\n\nwait-term 10000 \\nT>\n";

struct Out {
    code: i32,
    stderr: String,
    state: Value,
}

impl Out {
    fn tab(&self, i: usize) -> &Value {
        &self.state["panelViews"][1]["state"]["tabs"][i]
    }
    fn tabs(&self) -> usize {
        self.state["panelViews"][1]["state"]["tabs"].as_array().map_or(0, |a| a.len())
    }
}

fn run(e: &Env, script: &str, extra: &[&str]) -> Out {
    run_env(e, script, extra, &[])
}

fn run_env(e: &Env, script: &str, extra: &[&str], envs: &[(&str, &str)]) -> Out {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let state = e.root.join(format!("state-{n}.json"));
    let script_path = e.root.join(format!("script-{n}.txt"));
    std::fs::write(&script_path, format!("{script}\ndump-state {}\n", state.display())).unwrap();
    let out = common::output(Command::new(env!("CARGO_BIN_EXE_ferrum"))
        .arg("--script")
        .arg(&script_path)
        .args(extra)
        .arg(&e.ws)
        .env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", std::path::Path::new(&e.cfg).join("state"))
        .env("FERRUM_LOG", "warn")
        .envs(envs.iter().copied())
        );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let state = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    Out { code: out.status.code().unwrap_or(-1), stderr, state }
}

fn ok(o: &Out) {
    assert_eq!(o.code, 0, "script failed: {}", o.stderr);
}

#[test]
fn toggle_opens_terminal_and_echo_output_appears() {
    let e = env();
    let o = run(
        &e,
        &format!("{PRELUDE}type echo hello-from-term\\n\nwait-term 10000 \\nhello-from-term\nassert-state /panelVisible true\nassert-state /focus \"panel\""),
        &["--no-render"],
    );
    ok(&o);
    assert_eq!(o.tabs(), 1);
    assert_eq!(o.state["panelActive"], "terminal");
}

#[test]
fn no_pty_until_the_panel_is_shown() {
    let e = env();
    let o = run(&e, "wait 200", &["--no-render"]);
    ok(&o);
    assert_eq!(o.tabs(), 0, "no terminal may be spawned at startup");
}

#[test]
fn typed_command_runs_in_the_workspace() {
    let e = env();
    let o = run(
        &e,
        &format!("{PRELUDE}type echo $((6*7))\\n\nwait-term 10000 \\n42\ntype pwd\\n\nwait-term 10000 \\n{}", e.ws.display()),
        &["--no-render"],
    );
    ok(&o);
}

#[test]
fn resize_changes_stty_size() {
    let e = env();
    let sizes = |o: &Out| -> Vec<(u32, u32)> {
        o.state["panelViews"][1]["state"]["screen"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|l| {
                let l = l.as_str()?;
                let (r, c) = l.split_once(' ')?;
                Some((r.parse().ok()?, c.parse().ok()?))
            })
            .collect()
    };
    let o = run(
        &e,
        &format!(
            "{PRELUDE}type stty size; echo STTY-$((1+1))\\n\nwait-term 10000 STTY-2\ncmd workbench.action.toggleMaximizedPanel\nwait 300\ntype stty size; echo STTY-$((2+2))\\n\nwait-term 10000 STTY-4\n"
        ),
        &["--no-render", "--size", "1000x600"],
    );
    ok(&o);
    // Both `stty size` outputs are still on screen: the pty was resized between them and
    // the last one matches the grid the view reports.
    let v = sizes(&o);
    assert_eq!(v.len(), 2, "{:?}", o.state["panelViews"][1]["state"]["screen"]);
    assert!(v[1].0 > v[0].0, "rows must grow when the panel is maximized: {v:?}");
    assert_eq!(v[1], (o.tab(0)["ptyRows"].as_u64().unwrap() as u32, o.tab(0)["ptyCols"].as_u64().unwrap() as u32));
}

#[test]
fn ctrl_c_interrupts_sleep() {
    let e = env();
    let o = run(
        &e,
        &format!("{PRELUDE}type sleep 60\\n\nwait 300\nkey ctrl+c\ntype echo interrupted-ok\\n\nwait-term 10000 \\ninterrupted-ok"),
        &["--no-render"],
    );
    ok(&o);
}

#[test]
fn selection_copy_and_paste() {
    let e = env();
    // The maximized panel makes the geometry independent of the window height. `clear` is
    // followed by a marker echo so the wait cannot be satisfied by the pre-clear screen
    // (rows afterwards: 0 marker, 1 prompt + echo command, 2 its output).
    let o = run(
        &e,
        &format!(
            "cmd workbench.action.toggleMaximizedPanel\n{PRELUDE}type clear; echo CLR-DONE\\n\nwait-term 10000 CLR-DONE\\nT>\ntype echo COPYME-123\\n\nwait-term 10000 \\nCOPYME-123\ntdblclick 2 3\nassert-state /panelViews/1/state/tabs/0/selection \"COPYME-123\"\nkey ctrl+shift+c\ntype echo\nkey space\nkey ctrl+shift+v\nkey enter\nwait-term 10000 \\nCOPYME-123\\nT> echo COPYME-123\\nCOPYME-123"
        ),
        &["--no-render"],
    );
    ok(&o);
}

#[test]
fn triple_click_selects_a_line() {
    let e = env();
    let o = run(
        &e,
        &format!(
            "cmd workbench.action.toggleMaximizedPanel\n{PRELUDE}type clear; echo CLR-DONE\\n\nwait-term 10000 CLR-DONE\\nT>\ntype echo WHOLE-LINE-XYZ\\n\nwait-term 10000 \\nWHOLE-LINE-XYZ\nttripleclick 2 3\nassert-state /panelViews/1/state/tabs/0/selection \"WHOLE-LINE-XYZ\\n\""
        ),
        &["--no-render"],
    );
    ok(&o);
}

#[test]
fn second_terminal_and_switching() {
    let e = env();
    let o = run(
        &e,
        &format!(
            "{PRELUDE}type echo ONE-marker\\n\nwait-term 10000 \\nONE-marker\nkey ctrl+shift+`\nwait-term 20000 $\ntype export PS1='U> '\\n\nwait-term 10000 \\nU>\ntype echo TWO-marker\\n\nwait-term 10000 \\nTWO-marker\nassert-state /panelViews/1/state/active 1\nassert-no-term-text ONE-marker\nkey ctrl+pageup\nassert-state /panelViews/1/state/active 0\nassert-term-text ONE-marker\nassert-no-term-text TWO-marker\ncmd workbench.action.terminal.focusNext\nassert-state /panelViews/1/state/active 1\nassert-term-text TWO-marker"
        ),
        &["--no-render"],
    );
    ok(&o);
    assert_eq!(o.tabs(), 2);
}

#[test]
fn kill_command_closes_the_active_terminal() {
    let e = env();
    let o = run(
        &e,
        &format!("{PRELUDE}key ctrl+shift+`\nwait-term 20000 $\ncmd workbench.action.terminal.kill\nassert-state /panelViews/1/state/active 0"),
        &["--no-render"],
    );
    ok(&o);
    assert_eq!(o.tabs(), 1);
}

#[test]
fn exit_closes_the_terminal_and_hides_the_panel() {
    let e = env();
    let o = run(&e, &format!("{PRELUDE}type exit\\n\nwait-state 20000 /panelVisible false"), &["--no-render"]);
    ok(&o);
    assert_eq!(o.tabs(), 0);
    assert_eq!(o.state["focus"], "editor");
}

#[test]
fn nonzero_exit_keeps_a_banner_until_a_key_is_pressed() {
    let e = env();
    let o = run(
        &e,
        &format!("{PRELUDE}type exit 3\\n\nwait-term 20000 [Process exited with code 3]\nassert-state /panelViews/1/state/tabs/0/exited 3\nkey a\nwait-state 5000 /panelVisible false"),
        &["--no-render"],
    );
    ok(&o);
    assert_eq!(o.tabs(), 0);
}

#[test]
fn colors_render_in_the_screenshot() {
    // Truecolor backgrounds: cells (0,0) red, (0,1) green, (0,2) blue; (0,6) is the default
    // background, `terminal.background` of the default theme (Ferrum Forge #141210).
    let e = env();
    let script = r#"printf '\033[48;2;255;0;0m \033[48;2;0;255;0m \033[48;2;0;0;255m \033[0m\n'; echo COLORS-DONE"#;
    std::fs::write(e.root.join("colors.sh"), script).unwrap();
    let o = run(
        &e,
        &format!(
            "{PRELUDE}type clear; bash {}\\n\nwait-term 10000 COLORS-DONE\nassert-term-pixel 0 0 255 0 0\nassert-term-pixel 0 1 0 255 0\nassert-term-pixel 0 2 0 0 255\nassert-term-pixel 0 6 20 18 16",
            e.root.join("colors.sh").display()
        ),
        &["--size", "1000x600"],
    );
    ok(&o);
}

#[test]
fn osc8_hover_shows_the_real_target_and_foreign_schemes_are_refused() {
    let e = env();
    std::fs::write(
        e.root.join("link.sh"),
        r#"printf '\033]8;;https://example.org/real\033\\link text\033]8;;\033\\ file:///etc/passwd\n'
"#,
    )
    .unwrap();
    let o = run(
        &e,
        &format!(
            "cmd workbench.action.toggleMaximizedPanel\n{PRELUDE}type clear; bash {}\\n\nwait-term 10000 link text\ntctrlmove 0 3\nassert-state /statusById/terminal.link \"Ctrl+Click to open: https://example.org/real  (shown as \\\"link text\\\")\"\ntctrlclick 0 20\nassert-state /notifications/0 \"Only http and https links can be opened from the terminal.\"",
            e.root.join("link.sh").display()
        ),
        &["--no-render"],
    );
    ok(&o);
}

#[test]
fn osc52_is_blocked_with_a_single_notification() {
    let e = env();
    std::fs::write(e.root.join("osc52.sh"), "printf '\\033]52;c;aGVsbG8=\\a'\n").unwrap();
    let o = run(
        &e,
        &format!("{PRELUDE}type bash {0}; bash {0}; echo OSC-DONE\\n\nwait-term 10000 \\nOSC-DONE\nwait-for 10000 /notifications/0 contains \"OSC 52\"", e.root.join("osc52.sh").display()),
        &["--no-render"],
    );
    ok(&o);
    let n = o.state["notifications"].as_array().unwrap();
    assert_eq!(n.len(), 1, "{n:?}");
    assert!(n[0].as_str().unwrap().contains("OSC 52"));
}

#[test]
fn title_and_cwd_events_update_the_tab() {
    let e = env();
    std::fs::write(e.root.join("title.sh"), "printf '\\033]0;my-title\\a\\033]7;file://localhost/tmp\\a'\n").unwrap();
    let o = run(
        &e,
        &format!("{PRELUDE}type bash {}; echo TITLE-DONE\\n\nwait-term 10000 \\nTITLE-DONE\nwait-state 10000 /panelViews/1/state/tabs/0/title \"my-title\"", e.root.join("title.sh").display()),
        &["--no-render"],
    );
    ok(&o);
    assert_eq!(o.tab(0)["cwd"], "/tmp");
}

#[test]
fn mouse_reporting_goes_to_the_application_and_shift_selects_instead() {
    let e = env();
    std::fs::write(
        e.root.join("mouse.sh"),
        "printf '\\033[?1000h\\033[?1006h'\nIFS= read -rsn 9 x\nprintf '\\033[?1000l\\033[?1006l'\necho\nprintf '%s' \"$x\" | od -c | head -1\necho MOUSE-DONE\n",
    )
    .unwrap();
    let o = run(
        &e,
        &format!(
            "cmd workbench.action.toggleMaximizedPanel\n{PRELUDE}type clear; bash {}\\n\nwait 800\ntclick 5 9\nwait-term 10000 MOUSE-DONE\nassert-term-text <   0   ;   1   0   ;   6\nassert-state /panelViews/1/state/tabs/0/selection null",
            e.root.join("mouse.sh").display()
        ),
        &["--no-render"],
    );
    ok(&o);
}

#[test]
fn full_screen_app_uses_the_alternate_screen_and_wheel_sends_arrows() {
    let e = env();
    std::fs::write(e.root.join("long.txt"), (1..=200).map(|i| format!("line number {i}\n")).collect::<String>()).unwrap();
    let o = run(
        &e,
        &format!(
            "cmd workbench.action.toggleMaximizedPanel\n{PRELUDE}type less -N {}\\n\nwait-term 10000 line number 1\nwait-state 5000 /panelViews/1/state/tabs/0/altScreen true\nscroll 650 300 120\nwait-term 10000 line number 30\ntype q\nwait-state 5000 /panelViews/1/state/tabs/0/altScreen false",
            e.root.join("long.txt").display()
        ),
        &["--no-render"],
    );
    ok(&o);
}

#[test]
fn flood_keeps_the_app_responsive_and_the_shell_usable() {
    let e = env();
    let o = run(
        &e,
        &format!(
            "{PRELUDE}type yes | head -n 1000000; echo FLOOD-END\\n\nbench-paint 20\nwait-term 60000 FLOOD-END\ntype echo after-flood\\n\nwait-term 10000 \\nafter-flood"
        ),
        &["--no-render"],
    );
    ok(&o);
    // Output was coalesced: far fewer UI wakeups than output chunks.
    assert!(o.tab(0)["wakes"].as_u64().unwrap() < 5000, "wakes: {}", o.tab(0)["wakes"]);
}

#[test]
fn find_in_terminal_highlights_and_closes() {
    let e = env();
    let o = run(
        &e,
        &format!(
            "cmd workbench.action.toggleMaximizedPanel\n{PRELUDE}type seq 1 60 | sed 's/^/findme-/'\\n\nwait-term 10000 findme-60\nkey ctrl+f\ntype findme-12\nkey enter\nassert-state /panelViews/1/state/find/open true\nassert-state /panelViews/1/state/find/match true\nkey escape\nassert-state /panelViews/1/state/find/open false",
        ),
        &["--no-render"],
    );
    ok(&o);
}

#[test]
fn reserved_workbench_chords_still_work_while_the_terminal_has_focus() {
    let e = env();
    let o = run(&e, &format!("{PRELUDE}key ctrl+shift+p\nassert-state /quickInput/mode \"commands\""), &["--no-render"]);
    ok(&o);
}

#[test]
fn shell_keys_reach_the_shell_instead_of_the_workbench() {
    let e = env();
    // ctrl+w deletes a word in readline (the workbench binds it to "close editor").
    let o = run(
        &e,
        &format!("{PRELUDE}type echo keep-this drop-this\nkey ctrl+w\nkey enter\nwait-term 10000 \\nkeep-this\nassert-no-term-text drop-this"),
        &["--no-render"],
    );
    ok(&o);
}

#[test]
fn skip_shell_list_decides_which_chords_the_workbench_keeps() {
    let e = env();
    // ctrl+t (showAllSymbols in the workbench) transposes characters in readline: it must
    // reach the shell; ctrl+p (quickOpen) is on the skip list and stays with the workbench.
    let o = run(
        &e,
        &format!("{PRELUDE}type echo ab\nkey ctrl+t\nkey enter\nwait-term 10000 \\nba\nassert-no-term-text unknown\nkey ctrl+p\nassert-state /quickInput/mode \"files\""),
        &["--no-render"],
    );
    ok(&o);
}

#[test]
fn run_selected_text_without_a_terminal_creates_one_and_sends_the_text() {
    let e = env();
    let o = run(
        &e,
        "cmd workbench.action.files.newUntitledFile\ntype echo RUNSEL_$((6*7))\ncmd workbench.action.terminal.runSelectedText\nwait-term 30000 \\nRUNSEL_42",
        &["--no-render"],
    );
    ok(&o);
}

#[test]
fn quit_stops_stubborn_shells_concurrently_within_one_bound() {
    // Three shells that ignore SIGHUP. Sequentially each costs a full grace period (300 ms);
    // shutting them down together under one 500 ms bound costs at most the bound.
    let e = env();
    let out = e.root.join("quit-ms.txt");
    let mut script = String::new();
    for _ in 0..3 {
        script += "cmd workbench.action.terminal.new\nwait-term 20000 $\ntype trap '' HUP; exec sleep 1000\\n\nwait 200\n";
    }
    let o = run_env(&e, &script, &["--no-render"], &[("FERRUM_REPORT_QUIT_MS_TO", out.to_str().unwrap())]);
    ok(&o);
    let ms: u64 = std::fs::read_to_string(&out).unwrap().trim().parse().unwrap();
    // Sequential shutdown of three stubborn shells needs >= 900 ms; the bound is 500 ms.
    assert!(ms < 850, "shutdown waited {ms} ms");
}

#[test]
fn scrollback_commands_and_keys() {
    let e = env();
    let o = run(
        &e,
        &format!(
            "cmd workbench.action.toggleMaximizedPanel\n{PRELUDE}type seq 1 100; echo SEQ-$((1+1))\\n\nwait-term 10000 SEQ-2\nassert-state /panelViews/1/state/tabs/0/scrollOffset 0\nkey shift+pageup\nkey ctrl+home\nwait-term 10000 \\n1\\n2\\n3\nkey ctrl+end\nassert-state /panelViews/1/state/tabs/0/scrollOffset 0\nscroll 600 300 -170"
        ),
        &["--no-render", "--size", "1000x600"],
    );
    ok(&o);
    assert!(o.tab(0)["scrollOffset"].as_u64().unwrap() > 0, "wheel up must scroll into the history");
}

#[test]
fn tab_list_click_switches_and_trash_kills() {
    let e = env();
    // Maximized panel at 1000x600: the tab list is the right-hand column (its rows and kill
    // buttons come from dump-state).
    let t = "/panelViews/1/state";
    let o = run(
        &e,
        &format!(
            "cmd workbench.action.toggleMaximizedPanel\n{PRELUDE}key ctrl+shift+`\nwait-term 20000 $\nassert-state {t}/active 1\nclick-at {t}/listRows/0\nassert-state {t}/active 0\nclick-at {t}/listRows/1\nassert-state {t}/active 1\nclick-at {t}/killButtons/1"
        ),
        &["--no-render", "--size", "1000x600"],
    );
    ok(&o);
    assert_eq!(o.tabs(), 1);
}

/// What a flood measurement saw between its two dumps.
struct Flood {
    wakes: u64,
    paints: u64,
    /// Real time between the two dumps (the runner's own clock).
    elapsed_ms: u64,
}

/// Floods tab 0 with `yes`, applies `hide`, then measures pty wakes / terminal paints between two
/// dumps taken around `window` (a script step), then applies `show`, checks that the flood is
/// still alive (wakes resume, within a deadline), stops it and checks the terminal still works.
///
/// Nothing here depends on how fast the machine is: a window is either a fixed pause (only used
/// to prove that something does NOT happen, where a slow machine can only make fewer things
/// happen) or a `wait-delta` on a counter (progress-driven; its deadline only bounds a hang).
fn flood_window(hide: &str, window: &str, show: &str) -> Flood {
    let e = env();
    let (a, b) = (e.root.join("a.json"), e.root.join("b.json"));
    let o = run(
        &e,
        &format!(
            "{PRELUDE}type yes\\n\nwait-term 10000 y\\ny\\ny\\ny\n{hide}\nwait 300\ndump-state {}\n{window}\ndump-state {}\n{show}\nwait-delta 30000 /panelViews/1/state/tabs/0/wakes 10\nkey ctrl+c\ntype echo SHOWN-$((20+22))\\n\nwait-term 10000 \\nSHOWN-42\nassert-term-text y\\ny\\ny",
            a.display(),
            b.display()
        ),
        &["--no-render"],
    );
    ok(&o);
    let read = |p: &PathBuf| -> Value { serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap() };
    let (a, b) = (read(&a), read(&b));
    let w = |v: &Value| v["panelViews"][1]["state"]["tabs"][0]["wakes"].as_u64().unwrap();
    let p = |v: &Value| v["panelViews"][1]["state"]["paints"].as_u64().unwrap();
    let t = |v: &Value| v["nowMs"].as_u64().unwrap();
    Flood { wakes: w(&b) - w(&a), paints: p(&b) - p(&a), elapsed_ms: t(&b) - t(&a) }
}

/// A fixed pause, for windows that only prove something does NOT happen.
const PAUSE: &str = "wait 1500";
const WAKES: &str = "/panelViews/1/state/tabs/0/wakes";

#[test]
fn flooding_terminal_visible_wakes_often() {
    // Control: proves the measurement sees the flood when the terminal is on screen. The window
    // ends once the terminal has woken the UI 60 times (progress, not elapsed time); a terminal
    // whose wakes were suppressed never gets there and the step's deadline fails the run.
    let f = flood_window("", &format!("wait-delta 30000 {WAKES} 60"), "");
    assert!(f.wakes >= 60, "visible flood: {} wakes, {} paints in {} ms", f.wakes, f.paints, f.elapsed_ms);
    // ...and never faster than the 8 ms rate limit (a bound that a slow machine only loosens).
    assert!(f.wakes <= f.elapsed_ms / 8 + 5, "visible flood: {} wakes in {} ms", f.wakes, f.elapsed_ms);
}

#[test]
fn hidden_panel_flood_does_not_wake_or_paint() {
    // Upper bounds over a fixed pause hold on any machine (load only means fewer events); that the
    // flood really ran is proved by `flood_window` seeing wakes resume once the panel is shown.
    let f = flood_window("cmd workbench.action.terminal.toggleTerminal", PAUSE, "cmd workbench.action.terminal.toggleTerminal");
    assert!(f.wakes <= 3 && f.paints == 0, "hidden panel: {} wakes, {} paints", f.wakes, f.paints);
}

#[test]
fn inactive_terminal_tab_flood_does_not_wake_or_paint() {
    let f = flood_window("key ctrl+shift+`\nwait-term 20000 $", PAUSE, "key ctrl+pageup");
    assert!(f.wakes <= 3, "inactive tab: {} wakes", f.wakes);
    // Only the new, active tab paints (its own prompt); the flooding tab stays quiet. The
    // counter is the view's, so allow the few paints of the new tab appearing.
    assert!(f.paints <= 12, "inactive tab: {} paints", f.paints);
}

#[test]
fn other_panel_tab_flood_does_not_wake_or_paint() {
    let f = flood_window("cmd workbench.actions.view.problems", PAUSE, "cmd workbench.action.terminal.toggleTerminal");
    assert!(f.wakes <= 3 && f.paints == 0, "other panel active: {} wakes, {} paints", f.wakes, f.paints);
}

#[test]
fn unfocused_window_flood_is_throttled() {
    // The window ends once 5 throttled wakes have happened (progress, not elapsed time). Wakes are
    // at least 250 ms apart, so 5 of them span at least 4 gaps (1 s): a lower bound on elapsed
    // time, which a loaded machine can only lengthen. The wakes did come (not suppressed), just
    // slowly.
    let f = flood_window("blur", &format!("wait-delta 30000 {WAKES} 5"), "focus");
    assert!(f.wakes >= 5, "unfocused window: {} wakes", f.wakes);
    assert!(f.elapsed_ms >= 900, "unfocused window: {} wakes in only {} ms (throttle is 4 Hz)", f.wakes, f.elapsed_ms);
}

/// A Powerline prompt, one row:
/// col 0 ' ', 1 U+F111 (Font Awesome circle), 2 ' ', 3-4 "ws", 5 ' ' on Ember;
/// 6 U+E0B0 (Ember on blue); 7 ' ', 8 U+E0A0 (branch, JetBrains Mono has it), 9 ' ',
/// 10-13 "main", 14 ' ' on blue; 15 U+E0B4 (blue half circle); 16 ' ', 17 U+F07B (folder),
/// 18 ' ', 19 U+E0B1 (outline arrow).
const POWERLINE_PROMPT: &str = r#"printf '\033[48;2;200;85;31m\033[38;2;255;255;255m \357\204\221 ws \033[38;2;200;85;31m\033[48;2;40;80;160m\356\202\260\033[38;2;255;255;255m \356\202\240 main \033[0m\033[38;2;40;80;160m\356\202\264\033[0m \357\201\273 \356\202\261\n'; echo PL-DONE
"#;

/// Prints the prompt, takes a screenshot (into `FERRUM_SHOTS` when set), runs `extra_script`.
fn powerline_run(e: &Env, extra_script: &str, envs: &[(&str, &str)], shot: &str) -> Out {
    std::fs::write(e.root.join("prompt.sh"), POWERLINE_PROMPT).unwrap();
    let shot = match std::env::var_os("FERRUM_SHOTS") {
        Some(d) => Path::new(&d).join(shot),
        None => e.root.join(shot),
    };
    run_env(
        e,
        &format!(
            "{PRELUDE}type clear; bash {}\\n\nwait-term 10000 PL-DONE\nsettle\nshot {}\n{extra_script}",
            e.root.join("prompt.sh").display(),
            shot.display()
        ),
        &["--size", "1000x600"],
        envs,
    )
}

/// dump-state's report of the glyph in row 0, column `col`.
fn glyph(o: &Out, col: u64) -> &Value {
    let g = &o.state["panelViews"][1]["state"]["glyphs"];
    g.as_array()
        .and_then(|a| a.iter().find(|c| c["row"] == 0 && c["col"] == col))
        .unwrap_or_else(|| panic!("no glyph report for column {col}: {g}"))
}

// the symbols come from the font inside the binary (the component font is tested in components_font)
#[cfg(feature = "bundled-symbols-font")]
#[test]
fn powerline_prompt_draws_separators_and_bundled_symbols_without_boxes() {
    let e = env();
    let o = powerline_run(
        &e,
        // Separator centres take the foreground; the circle icon is solid white at its
        // centre (a missing-glyph box is hollow); the cell right of the arrow is blue.
        "assert-term-pixel 0 1 255 255 255\nassert-term-pixel 0 5 200 85 31\nassert-term-pixel 0 6 200 85 31\nassert-term-pixel 0 7 40 80 160\nassert-term-pixel 0 15 40 80 160",
        &[],
        "d9-powerline-prompt.png",
    );
    ok(&o);
    for col in [6, 15, 19] {
        assert_eq!(glyph(&o, col)["drawn"], "powerline", "{}", glyph(&o, col));
    }
    for col in [1, 17] {
        assert_eq!(glyph(&o, col)["font"], "Symbols Nerd Font Mono", "{}", glyph(&o, col));
    }
    assert_eq!(glyph(&o, 8)["font"], "JetBrains Mono", "the configured font has U+E0A0");
    let n = o.state["notifications"].as_array().unwrap();
    assert!(n.is_empty(), "no missing-symbol hint: {n:?}");
}

#[test]
fn without_a_symbol_font_the_cell_is_empty_and_the_hint_shows_once() {
    let e = env();
    // The prompt runs twice: the hint is shown once per window.
    let o = powerline_run(
        &e,
        &format!(
            "wait-for 10000 /notifications/0 contains \"Install a Nerd Font\"\nassert-term-pixel 0 1 200 85 31\nassert-term-pixel 0 17 20 18 16\ntype clear; bash {}\\n\nwait-term 10000 PL-DONE\nsettle",
            e.root.join("prompt.sh").display()
        ),
        &[("FERRUM_NO_SYMBOL_FALLBACK", "1")],
        "d9-no-symbol-font.png",
    );
    ok(&o);
    assert_eq!(glyph(&o, 6)["drawn"], "powerline", "separators never need a font");
    assert_eq!(glyph(&o, 1)["empty"], true, "{}", glyph(&o, 1));
    assert_eq!(glyph(&o, 8)["font"], "JetBrains Mono");
    let n = o.state["notifications"].as_array().unwrap();
    assert_eq!(n.len(), 1, "{n:?}");
    assert_eq!(
        n[0],
        "Your prompt uses symbols this font does not have. Install a Nerd Font or set terminal.integrated.fontFamily."
    );
}

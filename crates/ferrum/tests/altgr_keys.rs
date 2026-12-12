//! AltGr on Windows: the OS reports AltGr as Ctrl+Alt, so a Ctrl+Alt chord that produced a
//! character is typing, not a shortcut. The real `ferrum` binary in scripted headless mode;
//! `win-key` feeds a key press as Windows reports it through the window's own translation
//! (`ferrum_gfx::key_press_text`, unit-tested in `ferrum-gfx`).

mod common;

use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
}

fn env() -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).expect("tempdir");
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(cfg.join("settings.json"), "{}").unwrap();
    Env { _dir: dir, root, ws, cfg }
}

fn run(e: &Env, script: &str, args: &[&str]) {
    let script_path = e.root.join("script.txt");
    std::fs::write(&script_path, format!("wait-for 120000 /active/loaded == true\n{script}")).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render")
        .arg("--size")
        .arg("1000x700")
        .arg("--script")
        .arg(&script_path)
        .args(args)
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("FERRUM_LOG", "warn");
    let out = common::output(&mut cmd);
    assert_eq!(out.status.code(), Some(0), "{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
}

fn state(e: &Env, name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(e.root.join(name)).unwrap_or_default()).unwrap_or(Value::Null)
}

fn dump(e: &Env, name: &str) -> String {
    format!("dump-state {}\n", e.root.join(name).display())
}

/// German layout: AltGr+Q, AltGr+E, AltGr+8/9 type `@ € [ ]` into the editor and the quick
/// input, and AltGr+E does not switch to Agent Mode (`ctrl+alt+e`); on a US layout the same
/// chord produces no text and still switches.
#[test]
fn altgr_chords_type_text_and_ctrl_alt_e_still_switches_on_us() {
    let e = env();
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "").unwrap();
    let s = format!(
        "settle\nwin-key ctrl+alt+q @\nwin-key ctrl+alt+e €\nwin-key ctrl+alt+8 [\nwin-key ctrl+alt+9 ]\nsettle\n{}\
         key ctrl+p\nsettle\nwin-key ctrl+alt+q @\nsettle\n{}key escape\nsettle\n\
         win-key ctrl+alt+e\nsettle\n{}",
        dump(&e, "typed.json"),
        dump(&e, "quick.json"),
        dump(&e, "us.json"),
    );
    run(&e, &s, &[&f.to_string_lossy()]);
    let t = state(&e, "typed.json");
    assert_eq!(t["mode"], "ide", "AltGr+E is the euro sign, not Agent Mode");
    assert_eq!(t["active"]["text"], "@€[]", "{}", t["active"]);
    let q = state(&e, "quick.json");
    assert_eq!(q["quickInput"]["text"], "@", "{}", q["quickInput"]);
    assert_eq!(state(&e, "us.json")["mode"], "agent", "US Ctrl+Alt+E (no text) is still the shortcut");
}

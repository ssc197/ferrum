use crate::connections_env::*;
use serde_json::Value;

#[test]
fn the_secret_prompt_shows_no_text_in_dump_state() {
    let e = env();
    let s = format!("cmd connections.test.secretPrompt {{}}\nwait-for 5000 /quickInput/mode == \"secret\"\ntext sk-canary-0123456789\n{}key enter\nwait 200\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = std::fs::read_to_string(e.root.join("a.json")).unwrap();
    assert!(!a.contains("canary"), "the whole dump holds no part of the value");
    let a: Value = serde_json::from_str(&a).unwrap();
    assert_eq!(a["quickInput"]["len"], 20);
    assert_eq!(a["quickInput"]["text"], "");
    assert_eq!(state(&e, "b.json")["connections"]["testSecretLen"], 20, "the callback got the value");
}

#[test]
fn a_rejected_secret_keeps_the_prompt_and_escape_closes_it() {
    let e = env();
    let s = format!(
        "cmd connections.test.secretPrompt {{}}\nwait-for 5000 /quickInput/mode == \"secret\"\nkey c x z y shift+c\nkey enter\nwait 100\n{}key escape\nwait 100\n{}",
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["quickInput"]["mode"], "secret", "the prompt stays open");
    assert_eq!(a["quickInput"]["len"], 5, "real keypresses (KeyDown with text) are typed, c x z y and Shift+C too; the value is kept to be fixed");
    let msg = a["quickInput"]["message"].as_str().unwrap_or_default();
    assert!(msg.contains("too short"), "the reason replaces the message: {msg}");
    let b = state(&e, "b.json");
    assert!(b["quickInput"].is_null(), "Escape closes it");
    assert!(b["connections"]["testSecretLen"].is_null(), "nothing was accepted");
}

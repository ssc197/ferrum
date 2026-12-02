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

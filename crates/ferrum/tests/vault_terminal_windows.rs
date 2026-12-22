//! Vault terminals on Windows: the real `ferrum.exe` in scripted headless mode, Command Prompt on
//! a ConPTY, and `curl.exe` started there calling the address in its own `FERRUM_VAULT_URL`.
//! Every service is `ferrum_vault::fake_http::FakeServer` on `127.0.0.1`, and the vault's key is in
//! the test key store. (`vault_terminal.rs` has the same with bash on Linux, and more.)
#![cfg(windows)]

mod vault_env;

use ferrum_vault::fake_http::{FakeServer, Script};
use ferrum_vault::hub as say;
use ferrum_vault::model::Auth;
use ferrum_vault::seal::TerminalUse;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::time::{Duration, Instant};
use vault_env::*;

const NAME: &str = "staging-api";
const KEY: &str = "sk-canary-4417-terminal-0123456789";
const OPEN: &str = "cmd workbench.action.terminal.newWithVault\nwait-for 20000 /vault/terminals/open == 1\nwait-term 30000 >\n";

/// A trusted folder, Command Prompt, and one key, on for this folder's Vault terminals or not.
fn setup(srv: &FakeServer, on: bool) -> Env {
    let e = env();
    settings(&e, json!({"terminal.integrated.defaultProfile.windows": "Command Prompt"}));
    let t = ferrum_vault::model::quick_template(NAME, &format!("{}/api", srv.origin()), Auth::Bearer { token: "token".into() }, true).expect("a quick template");
    seed(&e, &[t], &[(&format!("{NAME}/default"), &[("token", KEY)])]);
    edit_copy(&e, |c, folder| {
        c.edit_terminal(folder, NAME, |u| *u = TerminalUse { on, address: Some("STRIPE_BASE_URL".into()), dummy: Some("STRIPE_API_KEY".into()) });
    });
    e
}

/// Write `name`.cmd and run it in the terminal, to its end.
fn batch(e: &Env, name: &str, lines: &[String]) -> String {
    let body = format!("@echo off\r\ncd /d \"{}\"\r\n{}\r\necho ended-{name}\r\n", e.root.display(), lines.join("\r\n"));
    std::fs::write(e.root.join(format!("{name}.cmd")), body).unwrap();
    let path = e.root.join(format!("{name}.cmd")).display().to_string().replace('\\', "/");
    format!("type \"{path}\"\\n\nwait-term 60000 ended-{name}\n")
}

fn curl(out: &str, rest: &str) -> String {
    format!("curl.exe -sS -i --noproxy * --max-time 30 -o {out} {rest}")
}

fn read(e: &Env, name: &str) -> String {
    std::fs::read_to_string(e.root.join(name)).unwrap_or_else(|x| panic!("{name}: {x}"))
}

/// The answer's status and Ferrum's own code and words in it.
fn refusal(answer: &str) -> (u16, String, String) {
    let status = answer.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or_default();
    let body: Value = answer.split_once("\r\n\r\n").and_then(|(_, b)| serde_json::from_str(b).ok()).unwrap_or_default();
    let s = |k: &str| body["ferrum_error"][k].as_str().unwrap_or_default().to_string();
    (status, s("code"), s("message"))
}

fn t<'a>(s: &'a Value, k: &str) -> &'a Value {
    &s["vault"]["terminals"][k]
}

fn passes((code, out): (i32, String)) -> String {
    assert_eq!(code, 0, "{out}");
    out
}

/// A request of this test's own process, which no terminal started. None: the port is closed.
fn ask_from_outside(url: &str) -> Option<String> {
    let (at, path) = url.strip_prefix("http://").and_then(|u| u.split_once('/')).unwrap_or_else(|| panic!("{url}"));
    let mut s = std::net::TcpStream::connect(at).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    s.write_all(format!("GET /{path} HTTP/1.1\r\nHost: {at}\r\n\r\n").as_bytes()).ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    Some(out)
}

fn wait_for_line(e: &Env, name: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if let Ok(s) = std::fs::read_to_string(e.root.join(name))
            && s.ends_with('\n')
        {
            return s.trim().to_string();
        }
        assert!(Instant::now() < deadline, "{name} was not written");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A program of the terminal, and one a program of the terminal started, read with the key and
/// belong to it; neither holds the key. A change is refused.
#[test]
fn programs_in_a_vault_terminal_read_and_never_hold_the_key() {
    let srv = FakeServer::start(Script::default()).expect("the fake server");
    let e = setup(&srv, true);
    let s = format!(
        "{SHOWN}{OPEN}{}{}",
        batch(&e, "go", &[
            curl("a.txt", "\"%STRIPE_BASE_URL%/echo\""),
            // the app sends its fake key, as it would the real one; and what Node's fetch adds
            curl("b.txt", "-H \"Authorization: Bearer %STRIPE_API_KEY%\" -H \"Sec-Fetch-Mode: cors\" \"%FERRUM_VAULT_URL%/staging-api/echo\""),
            format!("powershell.exe -NoProfile -Command \"& {{ {} }}\"", curl("c.txt", "($env:STRIPE_BASE_URL + '/echo')").replace("--noproxy *", "--noproxy '*'")),
            curl("post.txt", "-X POST -H \"Content-Type: application/json\" -d {} \"%STRIPE_BASE_URL%/items\""),
            "set > env.txt".into(),
        ]),
        dump(&e, "s.json"),
    );
    let out = passes(run(&e, &s));
    for f in ["a.txt", "b.txt", "c.txt"] {
        assert!(read(&e, f).contains(" 200 "), "{f}: {}", read(&e, f));
    }
    assert_eq!(refusal(&read(&e, "post.txt")), (403, "denied".into(), say::TERMINAL_READS_ONLY.into()));
    let sent = srv.requests();
    assert_eq!(sent.len(), 3, "the change was not sent");
    assert!(sent.iter().all(|r| r.header("authorization") == Some(&format!("Bearer {KEY}"))), "Ferrum added the key");
    let s = state(&e, "s.json");
    let env = read(&e, "env.txt");
    assert!(env.contains("FERRUM_VAULT_URL=http://127.0.0.1:") && env.contains(&format!("STRIPE_API_KEY={}", ferrum::vault::terminals::FAKE_KEY)));
    for text in [&env, &read(&e, "a.txt"), &read(&e, "c.txt"), &out, &s.to_string()] {
        assert!(!text.contains(KEY));
    }
    assert_eq!((t(&s, "open"), t(&s, "strangers"), t(&s, "unknown")), (&json!(1), &json!(0), &json!(0)), "all of them belong to the terminal");
}

/// On Windows a caller from outside is counted, and served.
#[test]
fn a_caller_from_outside_is_counted() {
    let srv = FakeServer::start(Script::default()).expect("the fake server");
    let e = setup(&srv, true);
    let s = format!("{SHOWN}{OPEN}{}wait-for 60000 /vault/terminals/strangers == 1\nwait-for 20000 /vault/terminals/requests == 1\nsettle\n{}", batch(&e, "url", &[">url.txt echo %STRIPE_BASE_URL%/echo".into()]), dump(&e, "s.json"));
    let answer = std::thread::scope(|sc| {
        let app = sc.spawn(|| run(&e, &s));
        let answer = ask_from_outside(&wait_for_line(&e, "url.txt"));
        passes(app.join().expect("the app's runner"));
        answer
    });
    assert!(answer.is_some_and(|a| a.contains(" 200 ")));
    let s = state(&e, "s.json");
    assert_eq!((t(&s, "strangers"), t(&s, "unknown")), (&json!(1), &json!(0)));
}

/// The switch off: nothing is sent, and a stored key in a request still ends the address.
#[test]
fn a_key_that_is_off_still_ends_the_address_when_the_real_key_is_sent() {
    let srv = FakeServer::start(Script::default()).expect("the fake server");
    let e = setup(&srv, false);
    let url = "\"%FERRUM_VAULT_URL%/staging-api/echo\"";
    let s = format!(
        "{SHOWN}{OPEN}{}{}",
        batch(&e, "go", &[curl("off.txt", url), curl("key.txt", &format!("-H \"Authorization: Bearer {KEY}\" {url}"))]),
        dump(&e, "s.json")
    );
    passes(run(&e, &s));
    assert_eq!(refusal(&read(&e, "off.txt")).0, 404);
    assert_eq!(refusal(&read(&e, "key.txt")), (403, "secret_in_request".into(), say::TERMINAL_KEY_SENT.into()));
    assert!(srv.requests().is_empty());
}

/// An app that still sends the real key: nothing is sent, the address ends, and the user is told.
#[test]
fn a_program_that_sends_the_real_key_ends_the_address() {
    let srv = FakeServer::start(Script::default()).expect("the fake server");
    let e = setup(&srv, true);
    let url = "\"%STRIPE_BASE_URL%/echo\"";
    let s = format!(
        "{SHOWN}{OPEN}{}{}",
        batch(&e, "go", &[curl("key.txt", &format!("-H \"Authorization: Bearer {KEY}\" {url}")), curl("after.txt", url)]),
        dump(&e, "s.json")
    );
    passes(run(&e, &s));
    assert_eq!(refusal(&read(&e, "key.txt")), (403, "secret_in_request".into(), say::TERMINAL_KEY_SENT.into()));
    assert_eq!(refusal(&read(&e, "after.txt")).0, 404);
    assert!(srv.requests().is_empty());
    let s = state(&e, "s.json");
    assert_eq!(t(&s, "open"), 0);
    assert!(s["notifications"].to_string().contains("sent a stored key itself"));
}

/// The shell's end and the tab's end close the port.
#[test]
fn the_address_ends_with_the_terminal() {
    let srv = FakeServer::start(Script::default()).expect("the fake server");
    for end in ["type exit\\n\n", "cmd workbench.action.terminal.kill\n"] {
        let e = setup(&srv, true);
        let s = format!(
            "{SHOWN}{OPEN}{}{end}wait-for 20000 /vault/terminals/open == 0\nwait-for 20000 /vault/terminals/listening == false\nwrite-file {} x\nwait 1500\n",
            batch(&e, "url", &[">url.txt echo %STRIPE_BASE_URL%/echo".into()]),
            e.root.join("gone").display()
        );
        let answer = std::thread::scope(|sc| {
            let app = sc.spawn(|| run(&e, &s));
            let deadline = Instant::now() + Duration::from_secs(90);
            while !e.root.join("gone").exists() && !app.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            let answer = ask_from_outside(&wait_for_line(&e, "url.txt"));
            passes(app.join().expect("the app's runner"));
            answer
        });
        assert_eq!(answer, None, "{end}");
    }
    assert!(srv.requests().is_empty());
}

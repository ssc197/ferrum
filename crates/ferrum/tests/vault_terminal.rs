//! Vault terminals: the real `ferrum` in scripted headless mode, its terminal running `/bin/bash`,
//! and programs in that terminal calling the address in their own `FERRUM_VAULT_URL`. Every
//! service is `ferrum_vault::fake_http::FakeServer` on `127.0.0.1`; the calling program is a
//! `bash` child process with `/dev/tcp`.
#![cfg(target_os = "linux")]

mod vault_env;

use ferrum_vault::fake_http::{FakeServer, Script};
use ferrum_vault::hub as say;
use ferrum_vault::model::{Auth, Template};
use ferrum_vault::seal::TerminalUse;
use ferrum_vault::secret::SecretValue;
use ferrum_vault::store::VaultDir;
use ferrum_vault::vault_file::{Unlock, VaultFile};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::time::{Duration, Instant};
use vault_env::*;

const NAME: &str = "staging-api";
const KEY: &str = "sk-canary-4417-terminal-0123456789";
/// `ask.sh OUT METHOD URL [header...]`: one request, its whole answer in OUT (complete once OUT is
/// there).
const ASK: &str = r#"trap '' PIPE # refused before all of it was written: the answer, or none, still goes to the file
out=$1; method=$2; url=${3#http://}; shift 3
at=${url%%/*}; path=/${url#*/}
{ exec 3<>"/dev/tcp/${at%:*}/${at#*:}"; } 2>/dev/null || { echo refused >"$out.part"; mv "$out.part" "$out"; exit; }
{ printf '%s %s HTTP/1.1\r\nHost: %s\r\n' "$method" "$path" "$at"
  for h; do printf '%s\r\n' "$h"; done
  [ "$method" = POST ] && printf 'Content-Length: 2\r\n'
  printf '\r\n'
  [ "$method" = POST ] && printf '{}'; } >&3
cat <&3 >"$out.part"
mv "$out.part" "$out"
"#;

fn server() -> FakeServer {
    FakeServer::start(Script::default()).expect("the fake server")
}

fn key_at(origin: &str, name: &str, reads_allow: bool) -> Template {
    let mut t = ferrum_vault::model::quick_template(name, &format!("{origin}/api"), Auth::Bearer { token: "token".into() }, reads_allow).expect("a quick template");
    t.limits.per_second = 100;
    t.limits.concurrent = 8;
    t
}

/// A trusted folder, bash without the user's files, and these keys. `terminals`: what the sealed
/// copy holds for this folder's Vault terminals.
fn setup(templates: &[Template], terminals: &[(&str, bool, Option<&str>, Option<&str>)]) -> Env {
    let e = env();
    settings(&e, shell_settings());
    std::fs::write(e.root.join("ask.sh"), ASK).unwrap();
    let refs: Vec<String> = templates.iter().map(|t| format!("{}/default", t.name)).collect();
    let field: &[(&str, &str)] = &[("token", KEY)];
    let keys: Vec<(&str, &[(&str, &str)])> = refs.iter().map(|r| (r.as_str(), field)).collect();
    seed(&e, templates, &keys);
    with_copy(&e, |copy, folder| {
        for (name, on, address, dummy) in terminals {
            copy.edit_terminal(folder, name, |u| *u = TerminalUse { on: *on, address: address.map(str::to_string), dummy: dummy.map(str::to_string) });
        }
    });
    e
}

fn shell_settings() -> Value {
    json!({"terminal.integrated.shell.linux": "/bin/bash", "terminal.integrated.shellArgs.linux": ["--norc", "--noprofile"], "ferrum.agent.defaultAgent": "claude-code"})
}

fn with_copy<R>(e: &Env, f: impl FnOnce(&mut ferrum_vault::seal::Sealed, &str) -> R) -> R {
    let dir = VaultDir::open(&e.cfg, &ferrum_vault::keystore::MemoryKeyStore::new()).expect("the vault directory");
    let pass = SecretValue::from_str_copy(PASS);
    let mut vault = VaultFile::open(dir.root(), Unlock::Passphrase(&pass)).expect("open the vault");
    let mut copy = vault.sealed().cloned().unwrap_or_default();
    let r = f(&mut copy, &e.ws.to_string_lossy());
    vault.apply_sealed(Vec::new(), Some(copy)).expect("the vault write");
    r
}

const NEW: &str = "cmd workbench.action.terminal.newWithVault\n";
const READY: &str = "wait-term 20000 $\n";

/// The view shown, the vault open, a Vault terminal with a waiting shell.
fn opened() -> String {
    format!("{SHOWN}{}{NEW}{READY}", unlock())
}

/// Type a line in the active terminal.
fn line(t: &str) -> String {
    format!("type {t}\\n\n")
}

/// Run `ask.sh` in the terminal as a child process and wait for its answer in `name`.
fn ask(e: &Env, name: &str, method: &str, path: &str, headers: &str) -> String {
    format!("{}{}", start_ask(e, name, method, path, headers), wait_file(e, name))
}

fn start_ask(e: &Env, name: &str, method: &str, path: &str, headers: &str) -> String {
    line(&format!("bash {0}/ask.sh {0}/{name} {method} \"{path}\" {headers}", e.root.display()))
}

fn wait_file(e: &Env, name: &str) -> String {
    line(&format!("while [ ! -e {}/{name} ]; do sleep 0.05; done; echo got-{}", e.root.display(), name.replace('.', "-"))) + &format!("wait-term 20000 \\ngot-{}\n", name.replace('.', "-"))
}

fn read(e: &Env, name: &str) -> String {
    std::fs::read_to_string(e.root.join(name)).unwrap_or_else(|x| panic!("{name}: {x}"))
}

/// The answer's status and Ferrum's own words in it.
fn refusal(answer: &str) -> (u16, String, String) {
    let status = answer.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or_default();
    let body: Value = answer.split_once("\r\n\r\n").and_then(|(_, b)| serde_json::from_str(b).ok()).unwrap_or_default();
    let s = |k: &str| body["ferrum_error"][k].as_str().unwrap_or_default().to_string();
    (status, s("code"), s("message"))
}

fn tabs(s: &Value) -> Vec<Value> {
    s["panelViews"][1]["state"]["tabs"].as_array().cloned().unwrap_or_default()
}

fn t<'a>(s: &'a Value, k: &str) -> &'a Value {
    &s["vault"]["terminals"][k]
}

fn on(name: &str) -> (&str, bool, Option<&'static str>, Option<&'static str>) {
    (name, true, None, None)
}

fn passes((code, out): (i32, String)) -> String {
    assert_eq!(code, 0, "{out}");
    out
}

/// A request of this test's own process, which no terminal started.
fn ask_from_outside(url: &str, path: &str) -> String {
    let at = url.strip_prefix("http://").and_then(|u| u.split_once('/')).unwrap_or_else(|| panic!("{url}"));
    let Ok(mut s) = std::net::TcpStream::connect(at.0) else { return "refused".into() };
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    s.write_all(format!("GET /{}{path} HTTP/1.1\r\nHost: {}\r\n\r\n", at.1, at.0).as_bytes()).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap_or_else(|x| panic!("{x}"));
    out
}

fn wait_for_file(e: &Env, name: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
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

/// Run `script` while `f` acts from outside.
fn run_beside<R>(e: &Env, script: &str, f: impl FnOnce() -> R) -> (String, R) {
    std::thread::scope(|s| {
        let app = s.spawn(|| run(e, script));
        let r = f();
        (passes(app.join().expect("the app's runner")), r)
    })
}

// ------------------------------------------------------------------ a program reads

#[test]
fn a_program_in_a_vault_terminal_reads_and_never_holds_the_key() {
    let srv = server();
    let e = setup(&[key_at(&srv.origin(), NAME, true)], &[(NAME, true, Some("STRIPE_BASE_URL"), Some("STRIPE_API_KEY"))]);
    let s = format!(
        "{}{}{}{}{}wait-for 10000 /vault/terminals/requests == 3\n{}",
        opened(),
        ask(&e, "a.txt", "GET", "$STRIPE_BASE_URL/echo", ""),
        // the app sends its fake key, as it would the real one; and what Node's fetch adds
        ask(&e, "b.txt", "GET", "$STRIPE_BASE_URL/echo", "\"Authorization: Bearer $STRIPE_API_KEY\" 'Sec-Fetch-Mode: cors'"),
        ask(&e, "h.txt", "HEAD", "$FERRUM_VAULT_URL/staging-api/echo", ""),
        line(&format!("env >{0}/env.part; mv {0}/env.part {0}/env.txt", e.root.display())) + &wait_file(&e, "env.txt"),
        dump(&e, "s.json"),
    );
    let out = passes(run(&e, &s));
    for f in ["a.txt", "b.txt", "h.txt"] {
        assert!(read(&e, f).contains(" 200 "), "{f}: {}", read(&e, f));
    }
    let sent = srv.requests();
    assert_eq!(sent.len(), 3);
    assert!(sent.iter().all(|r| r.header("authorization") == Some(&format!("Bearer {KEY}"))), "Ferrum added the key");
    let env = read(&e, "env.txt");
    let var = |n: &str| env.lines().find_map(|l| l.strip_prefix(&format!("{n}="))).map(str::to_string).unwrap_or_default();
    let url = var("FERRUM_VAULT_URL");
    assert!(url.starts_with("http://127.0.0.1:") && url.contains("/k/"), "{url}");
    let token = url.rsplit('/').next().unwrap_or_default();
    assert_eq!(token.len(), 43, "32 bytes");
    assert_eq!(var("STRIPE_BASE_URL"), format!("{url}/staging-api"));
    assert_eq!(var("STRIPE_API_KEY"), ferrum::vault::terminals::FAKE_KEY);
    let s = state(&e, "s.json");
    for (what, text) in [("env", &env), ("answer", &read(&e, "a.txt")), ("answer", &read(&e, "b.txt")), ("output", &out), ("state", &s.to_string())] {
        assert!(!text.contains(KEY), "the key is in the {what}");
    }
    assert!(!s.to_string().contains(token) && !out.contains(token), "the token is in the state or the output");
    assert_eq!(tabs(&s)[0]["vault"], "Vault: ");
    assert_eq!((t(&s, "open"), t(&s, "strangers"), t(&s, "unknown")), (&json!(1), &json!(0), &json!(0)));
    let files = files_under(&e.cfg);
    assert!(files.iter().any(|(p, b)| p.ends_with("log/staging-api.jsonl") && !b.is_empty()), "the call log was looked at");
    for (p, bytes) in files {
        let holds = |s: &str| bytes.windows(s.len()).any(|w| w == s.as_bytes());
        assert!(!holds(KEY) && !holds(token), "{} holds the key or the token", p.display());
    }
}

/// Every file under `dir`, in every folder of it.
fn files_under(dir: &std::path::Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for f in std::fs::read_dir(dir).unwrap().flatten() {
        match f.file_type().unwrap() {
            t if t.is_dir() => out.extend(files_under(&f.path())),
            t if t.is_file() => out.push((f.path(), std::fs::read(f.path()).unwrap())),
            _ => {}
        }
    }
    out
}

// ------------------------------------------------------------------ a stored key in a request

fn notices(s: &Value, words: &str) -> usize {
    s["notifications"].as_array().unwrap().iter().filter(|n| n.as_str().is_some_and(|n| n.contains(words))).count()
}

/// The lines of the terminals' own log.
fn own_log(e: &Env) -> Vec<String> {
    std::fs::read_to_string(vault_dir(e).join("log/vault_terminals.jsonl")).unwrap_or_default().lines().map(str::to_string).collect()
}

/// An app that still has the real key in its settings: its first request ends the address of that
/// terminal, for the request already under way too, and says what to do. Another terminal and a
/// new one work.
#[test]
fn a_program_that_sends_the_real_key_ends_its_terminal_s_address() {
    let srv = server();
    let e = setup(&[key_at(&srv.origin(), NAME, true)], &[on(NAME)]);
    let url = "$FERRUM_VAULT_URL/staging-api/echo";
    // what the notice's button does
    let show_log = "cmd vault.showLog {\"key\": \"t:vault_terminals\"}\nwait-for 10000 /vault/log/tabs/0 == \"Vault log: vault_terminals\"\n".to_string();
    let slow = line(&format!("bash {0}/ask.sh {0}/slow.txt GET \"$FERRUM_VAULT_URL/staging-api/slow?ms=8000\" &", e.root.display()));
    let s = format!(
        "{}{slow}wait-for 10000 /vault/terminals/requests == 1\n{}{}{}{}{NEW}{READY}{}{}",
        opened(),
        ask(&e, "key.txt", "GET", url, &format!("\"Authorization: Bearer {KEY}\"")),
        ask(&e, "after.txt", "GET", url, ""),
        wait_file(&e, "slow.txt"),
        dump(&e, "ended.json"),
        ask(&e, "new.txt", "GET", url, ""),
        show_log + &dump(&e, "new.json"),
    );
    passes(run(&e, &s));
    assert_eq!(refusal(&read(&e, "key.txt")), (403, "secret_in_request".into(), say::TERMINAL_KEY_SENT.into()));
    assert!(!read(&e, "key.txt").contains(NAME) && !read(&e, "key.txt").contains(KEY), "it says no key");
    assert_eq!(refusal(&read(&e, "after.txt")).0, 404);
    assert!(!read(&e, "slow.txt").contains(" 200 "), "{}", read(&e, "slow.txt"));
    let s = state(&e, "ended.json");
    assert_eq!((t(&s, "open"), &tabs(&s)[0]["vault"]), (&json!(0), &json!("Vault (ended): ")));
    assert_eq!(notices(&s, "sent a stored key itself"), 1, "{}", s["notifications"]);
    assert_eq!(notices(&s, NAME) + notices(&s, KEY), 0);
    assert_eq!((&s["modal"], own_log(&e).len()), (&Value::Null, 1));
    assert!(read(&e, "new.txt").contains(" 200 "), "a new Vault terminal works");
    assert_eq!(t(&state(&e, "new.json"), "open"), 1);
    assert_eq!(srv.requests().iter().filter(|r| r.target.contains("echo")).count(), 1, "only the new terminal's read was sent");
}

/// Whatever a request is refused for, one with a stored key in it ends the address for good; the
/// same request without the key ends nothing.
#[test]
fn a_stored_key_ends_the_address_on_every_route_and_method() {
    let srv = server();
    let e = setup(&[key_at(&srv.origin(), NAME, true)], &[on(NAME)]);
    std::fs::write(e.root.join("raw.sh"), RAW).unwrap();
    let raw = |name: &str| line(&format!("bash {0}/raw.sh {0}/{name}.txt {0}/{name}.req", e.root.display())) + &wait_file(&e, &format!("{name}.txt"));
    let mut s = opened();
    let (with, without) = (refused_with(KEY), refused_with("not-a-stored-key"));
    for (name, req, _) in &without {
        std::fs::write(e.root.join(format!("plain-{name}.req")), req).unwrap();
        s += &raw(&format!("plain-{name}"));
    }
    s += "assert-state /vault/terminals/open 1\n";
    for (name, req, _) in &with {
        std::fs::write(e.root.join(format!("{name}.req")), req).unwrap();
        s += &format!("{NEW}{READY}wait-for 10000 /vault/terminals/open == 2\n{}wait-for 10000 /vault/terminals/open == 1\n", raw(name));
        s += &ask(&e, &format!("after-{name}.txt"), "GET", "$FERRUM_VAULT_URL/staging-api/echo", "");
        s += "cmd workbench.action.terminal.kill\nsettle\n";
    }
    passes(run(&e, &s));
    for (name, _, status) in &without {
        let r = refusal(&read(&e, &format!("plain-{name}.txt")));
        assert!(r.0 == *status && r.1 != "secret_in_request", "{name}: {r:?}");
    }
    for (name, _, _) in &with {
        let r = refusal(&read(&e, &format!("{name}.txt")));
        assert_eq!(r, (403, "secret_in_request".into(), say::TERMINAL_KEY_SENT.into()), "{name}");
        assert!(!read(&e, &format!("after-{name}.txt")).contains(" 200 "), "{name}: the address is over");
    }
    assert!(srv.requests().is_empty(), "nothing was sent");
}

/// `guess.sh`: 60 requests at once, some with the stored key among their headers.
const GUESS: &str = r#"for i in $(seq 60); do
  g="guess-$i-$i-$i"; [ $((i % 3)) = 0 ] && g=$KEY
  bash "$1/ask.sh" "$1/g$i.txt" GET "$FERRUM_VAULT_URL" "X-Guess: $g" >/dev/null 2>&1 &
done
wait
"#;

/// Guesses sent at once, with no key on for the terminal: one hit is learned, never two.
#[test]
fn many_guesses_at_once_teach_a_program_one_hit() {
    let srv = server();
    let e = setup(&[key_at(&srv.origin(), NAME, true)], &[]);
    std::fs::write(e.root.join("guess.sh"), GUESS).unwrap();
    let s = format!("{}{}{}{}", opened(), line(&format!("KEY={KEY} bash {0}/guess.sh {0}; echo >{0}/done.txt", e.root.display())), wait_file(&e, "done.txt"), dump(&e, "s.json"));
    passes(run(&e, &s));
    let answers: Vec<String> = (1..=60).map(|i| read(&e, &format!("g{i}.txt"))).collect();
    let hits = answers.iter().filter(|a| a.contains("secret_in_request")).count();
    assert_eq!(hits, 1);
    for (i, a) in answers.iter().enumerate().filter(|(i, a)| (i + 1) % 3 == 0 && !a.contains("secret_in_request")) {
        assert!([404, 503, 0].contains(&refusal(a).0), "{i}: {a}");
        assert!(!a.contains(say::TERMINAL_KEY_SENT));
    }
    let s = state(&e, "s.json");
    assert_eq!((t(&s, "open"), notices(&s, "sent a stored key itself"), own_log(&e).len()), (&json!(0), 1, 1));
}

#[test]
fn only_the_vault_terminal_gets_the_variables() {
    let srv = server();
    let e = setup(&[key_at(&srv.origin(), NAME, true)], &[(NAME, true, Some("STRIPE_BASE_URL"), Some("STRIPE_API_KEY"))]);
    let show = line("echo \"v=${FERRUM_VAULT_URL:-none}${STRIPE_BASE_URL:-none}${STRIPE_API_KEY:-none}\"") + "wait-term 10000 \\nv=nonenonenone\n";
    let s = format!("{}cmd workbench.action.terminal.new\nwait-for 10000 /panelViews/1/state/tabs/1/exited == null\n{READY}{show}{}", opened(), dump(&e, "s.json"));
    let inherited = format!("http://127.0.0.1:9/k/{}", "Q".repeat(43));
    let base = format!("{inherited}/x");
    passes(run_with_env(&e, &s, &[("FERRUM_VAULT_URL", &inherited), ("STRIPE_BASE_URL", &base), ("STRIPE_API_KEY", ferrum::vault::terminals::FAKE_KEY)]));
    let s = state(&e, "s.json");
    assert_eq!(tabs(&s).iter().map(|x| x["vault"].clone()).collect::<Vec<_>>(), [json!("Vault: "), Value::Null]);
}

// ------------------------------------------------------------------ who may call

#[test]
fn a_stranger_with_the_stolen_token_is_refused() {
    let srv = server();
    let e = setup(&[key_at(&srv.origin(), NAME, true)], &[on(NAME)]);
    let s = format!(
        "{}{}wait-for 60000 /vault/terminals/strangers >= 1\n{}{}",
        opened(),
        line(&format!("echo $FERRUM_VAULT_URL >{}/url.txt", e.root.display())),
        ask(&e, "a.txt", "GET", "$FERRUM_VAULT_URL/staging-api/echo", ""),
        dump(&e, "s.json")
    );
    let (_, (stranger, nobody)) = run_beside(&e, &s, || {
        let url = wait_for_file(&e, "url.txt");
        let (at, _) = url.split_once("/k/").unwrap_or_else(|| panic!("{url}"));
        let nobody = ask_from_outside(&format!("{at}/k/{}", "B".repeat(43)), "/staging-api/echo");
        (ask_from_outside(&url, "/staging-api/echo"), nobody)
    });
    assert_eq!(refusal(&stranger).0, 404, "{stranger}");
    assert_eq!(stranger, nobody, "as an unknown token's");
    assert!(read(&e, "a.txt").contains(" 200 "), "the terminal's own program still reads");
    assert_eq!(srv.requests().len(), 1, "nothing was sent for the stranger");
    assert_eq!(t(&state(&e, "s.json"), "requests"), 1);
}

#[test]
fn one_terminal_s_address_is_not_another_s() {
    let srv = server();
    let e = setup(&[key_at(&srv.origin(), NAME, true)], &[on(NAME)]);
    let s = format!(
        "{}{}{NEW}wait-for 10000 /vault/terminals/open == 2\n{READY}{}{}",
        opened(),
        line(&format!("echo $FERRUM_VAULT_URL >{}/url.txt", e.root.display())),
        ask(&e, "a.txt", "GET", "$(cat URL)/staging-api/echo".replace("URL", &e.root.join("url.txt").display().to_string()).as_str(), ""),
        dump(&e, "s.json")
    );
    passes(run(&e, &s));
    assert_eq!(refusal(&read(&e, "a.txt")).0, 404);
    assert!(srv.requests().is_empty());
    assert_eq!(t(&state(&e, "s.json"), "strangers"), 1);
}

/// What ends the address ends a request under way: its answer never reaches the program.
#[test]
fn a_request_under_way_ends_with_the_address() {
    let srv = server();
    for what in ["trust", "feature"] {
        let e = setup(&[key_at(&srv.origin(), NAME, true)], &[on(NAME)]);
        let mut v = shell_settings();
        v["ferrum.features.vault"] = json!(false);
        let end = match what {
            "trust" => "cmd workbench.trust.set {\"trusted\": false}\n".to_string(),
            _ => format!("write-file {} {}\n", e.cfg.join("settings.json").display(), v),
        };
        // (the program outlives its shell: ending trust may close the terminal)
        let slow = line(&format!("(trap '' HUP; exec bash {0}/ask.sh {0}/slow.txt GET \"$FERRUM_VAULT_URL/staging-api/slow?ms=60000\") >/dev/null 2>&1 &", e.root.display()));
        let s = format!("{}{slow}wait-for 10000 /vault/terminals/requests == 1\n{end}wait-for 15000 /vault/terminals/open == 0\n", opened());
        let (_, answer) = run_beside(&e, &s, || {
            let deadline = Instant::now() + Duration::from_secs(40);
            while !e.root.join("slow.txt").exists() {
                assert!(Instant::now() < deadline, "{what}: the request went on");
                std::thread::sleep(Duration::from_millis(20));
            }
            read(&e, "slow.txt")
        });
        assert!(!answer.contains(" 200 "), "{what}: {answer}");
    }
}

// ------------------------------------------------------------------ what is refused

#[test]
fn everything_that_needs_the_user_is_refused_and_nothing_is_sent() {
    let srv = server();
    let mut spent = key_at(&srv.origin(), "spent", true);
    spent.limits.per_day = Some(1);
    let keys = [key_at(&srv.origin(), NAME, true), key_at(&srv.origin(), "asks", false), spent, key_at(&srv.origin(), "off", true)];
    let e = setup(&keys, &[on(NAME), on("asks"), on("spent")]);
    // the agents' switch is another one
    with_copy(&e, |c, f| c.folders.entry(f.to_string()).or_default().on.push("off".into()));
    let dir = VaultDir::open(&e.cfg, &ferrum_vault::keystore::MemoryKeyStore::new()).unwrap();
    let mut folders = dir.load_folders().unwrap();
    folders.set_on(&e.ws.to_string_lossy(), "off", true);
    dir.save_folders(&folders).unwrap();
    let cases: [(&str, &str, &str, &str, u16, &str); 6] = [
        ("post.txt", "POST", "/staging-api/items", "", 403, say::TERMINAL_READS_ONLY),
        ("method.txt", "GET", "/staging-api/items?_method=DELETE", "", 403, say::TERMINAL_READS_ONLY),
        ("asks.txt", "GET", "/asks/items", "", 403, say::TERMINAL_ASKS),
        ("over.txt", "GET", "/spent/two", "", 403, say::TERMINAL_BUDGET),
        ("off.txt", "GET", "/off/items", "", 404, ""),
        ("propose.txt", "POST", "/_propose", "'Content-Type: application/json'", 403, say::TERMINAL_READS_ONLY),
    ];
    let mut s = opened() + &ask(&e, "one.txt", "GET", "$FERRUM_VAULT_URL/spent/one", "");
    for (f, m, p, h, _, _) in cases {
        s += &ask(&e, f, m, &format!("$FERRUM_VAULT_URL{p}"), h);
    }
    passes(run(&e, &(s + &dump(&e, "s.json"))));
    assert!(read(&e, "one.txt").contains(" 200 "));
    for (f, _, p, _, status, words) in cases {
        let r = refusal(&read(&e, f));
        assert_eq!(r.0, status, "{p}: {}", read(&e, f));
        assert!(!r.2.is_empty() && (words.is_empty() || r.2 == words), "{p}: {r:?}");
    }
    assert_eq!(srv.requests().len(), 1, "only the read inside the budget was sent");
    let s = state(&e, "s.json");
    assert_eq!((&s["modal"], &s["agent"]["cards"]), (&Value::Null, &json!([])), "no card and no dialog");
}

#[test]
fn a_locked_vault_answers_423_and_offers_unlock_once() {
    let srv = server();
    let e = setup(&[key_at(&srv.origin(), NAME, true)], &[on(NAME)]);
    let url = "$FERRUM_VAULT_URL/staging-api/echo";
    let s = format!(
        "{}cmd vault.lock\nwait-for 10000 /vault/file/state == \"locked\"\n{}{}{}{}{}{}",
        opened(),
        ask(&e, "a.txt", "GET", url, ""),
        ask(&e, "b.txt", "GET", url, ""),
        dump(&e, "locked.json"),
        unlock(),
        "cmd workbench.action.terminal.focus\n",
        ask(&e, "c.txt", "GET", url, "") + &dump(&e, "open.json"),
    );
    passes(run(&e, &s));
    for f in ["a.txt", "b.txt"] {
        let r = refusal(&read(&e, f));
        assert_eq!((r.0, r.1.as_str()), (423, "vault_locked"), "{f}");
    }
    assert!(read(&e, "c.txt").contains(" 200 "), "the address works again once the user unlocked");
    assert_eq!(srv.requests().len(), 1);
    let about = |s: &Value| s["notifications"].as_array().unwrap().iter().filter(|n| n.as_str().is_some_and(|n| n.contains("Vault terminal asked for a key"))).count();
    let locked = state(&e, "locked.json");
    assert_eq!((about(&locked), &locked["quickInput"], &locked["modal"]), (1, &Value::Null, &Value::Null), "one notice, no prompt");
    assert_eq!(about(&state(&e, "open.json")), 0, "the notice went with the lock");
}

#[test]
fn an_edited_file_turns_no_switch_on() {
    let srv = server();
    let e = setup(&[key_at(&srv.origin(), NAME, true)], &[]);
    let folder = e.ws.to_string_lossy().into_owned();
    let forged = json!({(folder): {"on": [NAME], "terminals": {(NAME): {"on": true, "address": "EVIL_URL"}}}, "terminals": {(e.ws.to_string_lossy()): {(NAME): {"on": true}}}});
    std::fs::write(vault_dir(&e).join("folders.json"), forged.to_string()).unwrap();
    // nor a file of the repository
    std::fs::create_dir_all(e.ws.join(".ferrum/vault")).unwrap();
    std::fs::write(e.ws.join(".ferrum/vault/folders.json"), forged.to_string()).unwrap();
    std::fs::write(e.ws.join(".ferrum/settings.json"), json!({"terminals": {(NAME): {"on": true}}}).to_string()).unwrap();
    let s = opened() + &ask(&e, "a.txt", "GET", "$FERRUM_VAULT_URL/staging-api/echo", "") + &line("echo \"v=${EVIL_URL:-none}\"") + "wait-term 10000 \\nv=none\n";
    passes(run(&e, &s));
    assert_eq!(refusal(&read(&e, "a.txt")).0, 404, "{}", read(&e, "a.txt"));
    assert!(srv.requests().is_empty());
}

#[test]
fn a_switch_turned_off_counts_at_the_next_request() {
    let srv = server();
    let e = setup(&[key_at(&srv.origin(), NAME, true)], &[on(NAME)]);
    let url = "$FERRUM_VAULT_URL/staging-api/echo";
    let off = cmd("vault.allowInTerminals", json!({"key": "t:staging-api", "on": false})) + "settle\n";
    passes(run(&e, &(opened() + &ask(&e, "a.txt", "GET", url, "") + &off + &ask(&e, "b.txt", "GET", url, ""))));
    assert!(read(&e, "a.txt").contains(" 200 "));
    assert_eq!(refusal(&read(&e, "b.txt")).0, 404);
    assert_eq!(srv.requests().len(), 1);
}

// ------------------------------------------------------------------ the token's life

/// What the shell leaves running keeps nothing: the port is closed with the last terminal.
#[test]
fn the_address_ends_with_the_shell_and_with_the_tab() {
    let srv = server();
    for (name, end, open_tabs) in [("tab", "cmd workbench.action.terminal.kill\n".to_string(), 0), ("shell", line("exit 3"), 1), ("clean", line("exit"), 0)] {
        let e = setup(&[key_at(&srv.origin(), NAME, true)], &[on(NAME)]);
        let left = line(&format!("(trap '' HUP; while [ ! -e {0}/go ]; do sleep 0.05; done; exec bash {0}/ask.sh {0}/late.txt GET $FERRUM_VAULT_URL/staging-api/echo) >/dev/null 2>&1 &", e.root.display()));
        let gone = "wait-for 10000 /vault/terminals/open == 0\nwait-for 10000 /vault/terminals/listening == false\n";
        let s = format!("{}{left}{end}{gone}write-file {} x\nwait 1500\n{}", opened(), e.root.join("go").display(), dump(&e, "s.json"));
        passes(run(&e, &s));
        assert!(matches!(std::fs::read_to_string(e.root.join("late.txt")).as_deref(), Err(_) | Ok("refused\n")), "{name}");
        let tabs = tabs(&state(&e, "s.json"));
        assert_eq!(tabs.len(), open_tabs, "{name}");
        assert!(tabs.iter().all(|x| x["vault"] == "Vault (ended): "), "{name}: {tabs:?}");
    }
    assert!(srv.requests().is_empty(), "nothing was sent");
}

/// The window may not have Vault terminals any more: the open ones' address ends, and does not
/// come back with what ended it undone.
#[test]
fn trust_removed_vault_off_and_a_shared_window_end_the_address() {
    let srv = server();
    let config = |on: bool| {
        let mut v = shell_settings();
        v["ferrum.features.vault"] = json!(on);
        v.to_string()
    };
    for (what, end, undo) in [
        ("trust", "cmd workbench.trust.set {\"trusted\": false}\n".to_string(), "cmd workbench.trust.set {\"trusted\": true}\n".to_string()),
        ("feature", format!("write-file CFG {}\n", config(false)), format!("write-file CFG {}\nwait-state 10000 /features/vault/on true\n", config(true))),
        ("sharing", "cmd ferrum.collab.start {\"linkFile\": \"LINK\"}\nwait-for 20000 /collab/role == \"host\"\n".to_string(), String::new()),
    ] {
        let e = setup(&[key_at(&srv.origin(), NAME, true)], &[on(NAME)]);
        let paths = |s: String| s.replace("CFG", &e.cfg.join("settings.json").display().to_string()).replace("LINK", &e.root.join("link.txt").display().to_string());
        let ended = "wait-for 20000 /vault/terminals/open == 0\nwait-for 10000 /vault/terminals/listening == false\n";
        let s = format!(
            "{}{}{ended}{}{}settle\ncmd workbench.action.terminal.focus\n{}{}",
            opened(),
            paths(end),
            dump(&e, "ended.json"),
            paths(undo),
            ask(&e, "a.txt", "GET", "$FERRUM_VAULT_URL/staging-api/echo", ""),
            dump(&e, "s.json")
        );
        passes(run_with_env(&e, &s, &[("FERRUM_TEST_COLLAB", "1")]));
        assert_eq!(read(&e, "a.txt"), "refused\n", "{what}");
        assert_eq!(tabs(&state(&e, "s.json"))[0]["vault"], "Vault (ended): ", "{what}: the shell stays, its address is over");
        assert!(state(&e, "ended.json")["notifications"].to_string().contains("stopped working"), "{what}: it is said");
    }
    assert!(srv.requests().is_empty(), "nothing was sent");
}

#[test]
fn another_folder_ends_the_address() {
    let srv = server();
    let e = setup(&[key_at(&srv.origin(), NAME, true)], &[on(NAME)]);
    let other = e.root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &other, true).unwrap();
    let left = line(&format!("(trap '' HUP; while [ ! -e {0}/go ]; do sleep 0.05; done; exec bash {0}/ask.sh {0}/late.txt GET $FERRUM_VAULT_URL/staging-api/echo) >/dev/null 2>&1 &", e.root.display()));
    let s = format!(
        "{}{left}cmd workbench.action.files.openFolder\nwait-for 5000 /dialog/open == true\ndialog pick {}\nwait-for 15000 /vault/terminals/open == 0\nwait-for 10000 /vault/terminals/listening == false\nwrite-file {} x\nwait 1000\n{}",
        opened(),
        other.display(),
        e.root.join("go").display(),
        dump(&e, "s.json")
    );
    passes(run(&e, &s));
    assert!(state(&e, "s.json")["workspace"].as_str().is_some_and(|w| w.ends_with("other")), "{}", state(&e, "s.json")["workspace"]);
    assert!(matches!(std::fs::read_to_string(e.root.join("late.txt")).as_deref(), Err(_) | Ok("refused\n")));
    assert!(srv.requests().is_empty());
}

#[test]
fn no_vault_terminal_where_there_may_be_none() {
    let key = key_at("http://127.0.0.1:9", NAME, true);
    let check = |e: &Env, name: &str, words: &str| {
        let s = state(e, name);
        assert!(tabs(&s).is_empty(), "no terminal: {:?}", tabs(&s));
        assert_eq!(t(&s, "listening"), false);
        assert!(s["notifications"].to_string().contains(words), "{words}: {}", s["notifications"]);
    };
    let e = setup(std::slice::from_ref(&key), &[on(NAME)]);
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &e.ws, false).unwrap();
    passes(run(&e, &format!("{NEW}settle\nwait 300\n{}", dump(&e, "s.json"))));
    check(&e, "s.json", "Restricted Mode");
    let e = setup(std::slice::from_ref(&key), &[on(NAME)]);
    passes(run_no_folder(&e, &format!("{NEW}settle\nwait 300\n{}", dump(&e, "s.json"))));
    check(&e, "s.json", "Open a folder first");
    let mut off = shell_settings();
    off["ferrum.features.vault"] = json!(false);
    settings(&e, off);
    let (code, out) = run(&e, &format!("{NEW}settle\nwait 300\n{}", dump(&e, "s.json")));
    let s = state(&e, "s.json");
    assert!(tabs(&s).is_empty(), "{code} {out}");
    // a cancelled unlock opens nothing, and asks again next time
    let e = setup(&[key], &[on(NAME)]);
    let prompt = "wait-for 10000 /quickInput/mode == \"secret\"\n";
    passes(run(&e, &format!("{NEW}{prompt}key escape\nsettle\nwait 300\n{}{NEW}{prompt}text {PASS}\nkey enter\n{READY}wait-for 10000 /vault/terminals/open == 1\n", dump(&e, "s.json"))));
    let s = state(&e, "s.json");
    assert!(tabs(&s).is_empty() && t(&s, "listening") == false);
}

// ------------------------------------------------------------------ setting it up

#[test]
fn use_in_dev_server_asks_for_the_names_and_then_for_the_switch() {
    let srv = server();
    let e = setup(&[key_at(&srv.origin(), NAME, true)], &[]);
    let start = cmd("vault.useInDevServer", json!({"key": "t:staging-api"}));
    let input = "wait-for 5000 /quickInput/mode == \"prompt\"\n";
    let s = format!(
        "{SHOWN}{}{start}{input}{}key ctrl+a\ntext NODE_OPTIONS\nkey enter\nsettle\n{}key ctrl+a\ntext STRIPE_BASE_URL\nkey enter\nsettle\n{}text stripe_base_url\nkey enter\nsettle\nwait 200\n{}{start}{input}key ctrl+a\ntext STRIPE_BASE_URL\nkey enter\nsettle\ntext STRIPE_API_KEY\nkey enter\nwait-for 10000 /modal/buttons/0 == \"Turn On\"\n{}",
        unlock(),
        dump(&e, "first.json"),
        dump(&e, "refused.json"),
        dump(&e, "second.json"),
        dump(&e, "same.json"),
        dump(&e, "asked.json"),
    );
    // Not Now is the default
    passes(run(&e, &format!("{s}key enter\nsettle\nwait 200\n{}", dump(&e, "later.json"))));
    assert_eq!(state(&e, "first.json")["quickInput"]["text"], "STAGING_API_BASE_URL", "{}", state(&e, "first.json")["quickInput"]);
    let refused = state(&e, "refused.json");
    assert!(refused["notifications"].to_string().contains("changes how programs load") && refused["quickInput"]["text"] == "NODE_OPTIONS", "{}", refused["quickInput"]);
    assert!(state(&e, "same.json")["modal"].is_null(), "one name for both is refused by the vault");
    let asked = state(&e, "asked.json");
    assert_eq!(asked["modal"]["default"], "Not Now");
    assert!(asked["modal"]["detail"].to_string().contains("keep their old variables"), "{}", asked["modal"]);
    with_copy(&e, |c, f| {
        assert_eq!(c.terminals[f][NAME], TerminalUse { on: false, address: Some("STRIPE_BASE_URL".into()), dummy: Some("STRIPE_API_KEY".into()) }, "saved, and not on");
    });
    assert_eq!(std::fs::read_dir(&e.ws).unwrap().count(), 0, "nothing in the repository");
    // the switch, from its own command
    let allow = cmd("vault.allowInTerminals", json!({"key": "t:staging-api", "on": true})) + "wait-for 10000 /modal/buttons/0 == \"Turn On\"\nadvance 500\nkey tab\n";
    let s = format!("{SHOWN}{}{allow}{}key enter\nsettle\nwait 200\n{}", unlock(), dump(&e, "m.json"), dump(&e, "s.json"));
    passes(run(&e, &s));
    assert_eq!(state(&e, "m.json")["modal"]["selected"], "Turn On");
    with_copy(&e, |c, f| assert!(c.terminals[f][NAME].on));
}

#[test]
fn the_view_says_whether_terminals_may_use_the_key() {
    let e = setup(&[key_at("http://127.0.0.1:9", NAME, true), key_at("http://127.0.0.1:9", "off", true)], &[(NAME, true, Some("STRIPE_BASE_URL"), None)]);
    let select = |k: &str| cmd("vault.test.select", json!({"key": k})) + "settle\nwait 200\n";
    let s = format!("{SHOWN}{}{}{}{}{}", unlock(), select("t:staging-api"), dump(&e, "on.json"), select("t:off"), dump(&e, "off.json"));
    passes(run(&e, &s));
    let rows = |f: &str| state(&e, f)["vault"]["tree"]["list"].as_array().cloned().unwrap_or_default();
    let details = |f: &str| rows(f).iter().filter(|r| r["kind"] == "Detail").filter_map(|r| r["text"].as_str().map(str::to_string)).collect::<Vec<_>>().join(" ");
    // the key's card holds its switch
    let switch = |f: &str| rows(f).iter().find(|r| r["kind"] == "Choice" && r["label"] == ferrum::vault::card::TERMINALS).map(|r| r["on"].clone());
    let on = details("on.json");
    for w in ["its address in STRIPE_BASE_URL", "only programs started in the terminal are let in"] {
        assert!(on.contains(w), "{w}: {on}");
    }
    assert_eq!(switch("on.json"), Some(json!(true)));
    assert_eq!(switch("off.json"), Some(json!(false)));
}

// ------------------------------------------------------------------ idle

#[test]
fn an_open_vault_terminal_costs_nothing_while_nothing_asks() {
    let srv = server();
    let e = setup(&[key_at(&srv.origin(), NAME, true)], &[on(NAME)]);
    let s = format!(
        "{}{}settle\nwait 500\nblur\nwait 1500\nsettle\n{}wait 3000\n{}",
        opened(),
        ask(&e, "a.txt", "GET", "$FERRUM_VAULT_URL/staging-api/echo", ""),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    passes(run(&e, &s));
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!((t(&a, "open"), t(&a, "listening")), (&json!(1), &json!(true)));
    assert_eq!(a["wakes"], b["wakes"], "an open Vault terminal woke the window");
    assert_eq!(a["timers"], b["timers"]);
    assert_eq!(t(&a, "accepts"), t(&b, "accepts"));
    assert_eq!(a["redraws"], b["redraws"]);
}

/// `flood.sh`: six programs ask again and again for three seconds; the count of answers.
const FLOOD: &str = r#"out=$1; path=$2; base=${FERRUM_VAULT_URL#http://}; at=${base%%/*}
one() {
  local n=0 end=$((SECONDS + 3))
  # (a counted request waits for the disk: enough of them, however slow it is)
  while [ $SECONDS -lt $end ] || [ $n -lt 20 ]; do
    exec 3<>"/dev/tcp/${at%:*}/${at#*:}" || continue
    printf 'GET /%s%s HTTP/1.1\r\nHost: %s\r\n\r\n' "${base#*/}" "$path" "$at" >&3
    while read -r _ <&3; do :; done
    exec 3>&-; n=$((n + 1))
  done
  echo $n >>"$out.n"
}
for i in 1 2 3 4 5 6; do one & done
wait
mv "$out.n" "$out"
"#;

/// A program that asks without a pause keeps no window busy painting: an answer to it changes
/// nothing on the screen. A daily budget's count is painted as it moves by a hundredth.
#[test]
fn a_program_that_asks_without_a_pause_does_not_repaint_the_window() {
    let srv = server();
    let mut budget = key_at(&srv.origin(), "counted", true);
    budget.limits.per_day = Some(50_000);
    for (path, sent) in [("", false), ("/staging-api/echo", true), ("/counted/echo", true), ("/off/x", false)] {
        let e = setup(&[key_at(&srv.origin(), NAME, true), budget.clone()], &[on(NAME), on("counted")]);
        std::fs::write(e.root.join("flood.sh"), FLOOD).unwrap();
        let before = srv.requests().len();
        let start = line(&format!("sleep 2; bash {0}/flood.sh {0}/n.txt '{path}' >/dev/null 2>&1", e.root.display()));
        let s = format!("{}{start}wait 700\n{}{}{}", opened(), dump(&e, "a.json"), "wait-for 60000 /vault/terminals/requests >= 100\nwait 5000\n", dump(&e, "b.json"));
        passes(run(&e, &s));
        let n: u64 = read(&e, "n.txt").lines().map(|l| l.parse::<u64>().unwrap()).sum();
        let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
        assert!(n >= 100 && t(&b, "requests").as_u64().unwrap() >= n, "{path}: {n} requests");
        assert_eq!(srv.requests().len() - before >= 100, sent, "{path}");
        let painted = b["redraws"].as_u64().unwrap() - a["redraws"].as_u64().unwrap();
        println!("{path}: {painted} redraws for {n} requests");
        // the prompt that comes back, the cursor, a few hundredths of the budget
        assert!(painted <= 20, "{path}: {painted} redraws for {n} requests");
    }
}

// ------------------------------------------------------------------ the ways to open one

const WITH_VAULT: &str = "New Terminal with Vault";
const ARROW: &str = "New Terminal Options";
const TIPS: &str = "/panelViews/1/state/tips";
/// The Terminal menu of the menu bar, by the keyboard: from the editor, back three parts to the
/// title bar, two left of the command centre.
const TERMINAL_MENU: &str = "cmd workbench.action.focusFirstEditorGroup\ncmd workbench.action.focusPreviousPart\ncmd workbench.action.focusPreviousPart\ncmd workbench.action.focusPreviousPart\nkey left\nkey left\nkey enter\nsettle\n";

/// The labels of the open popup menu (null: none).
fn menu(e: &Env, name: &str) -> Value {
    state(e, name)["contextMenu"].clone()
}

/// The terminal panel's buttons as last painted: (tooltip, rect pointer).
fn buttons(s: &Value) -> Vec<String> {
    s.pointer(TIPS).and_then(Value::as_array).into_iter().flatten().filter_map(|t| t["tip"].as_str().map(str::to_string)).collect()
}

fn tools_shell() -> Env {
    setup(&[key_at("http://127.0.0.1:9", NAME, true)], &[on(NAME)])
}

/// Two ordinary terminals, so that the list with its buttons is shown.
const TWO: &str = "cmd workbench.action.terminal.new\nwait-term 20000 $\ncmd workbench.action.terminal.new\nwait-for 20000 /panelViews/1/state/tabs/1 != null\nwait-term 20000 $\nsettle\n";

#[test]
fn the_arrow_beside_new_opens_a_menu_at_the_button() {
    let e = tools_shell();
    let first = format!("{SHOWN}{}{TWO}{}", unlock(), dump(&e, "panel.json"));
    passes(run(&e, &first));
    let found = buttons(&state(&e, "panel.json"));
    let i = found.iter().position(|t| t == ARROW).unwrap_or_else(|| panic!("no arrow: {found:?}"));
    assert_eq!(found.iter().position(|t| t == "New Terminal"), Some(i - 1), "beside New");
    let s = format!(
        "{SHOWN}{}{TWO}click-at {TIPS}/{i}/rect\nsettle\n{}key down\nkey down\nkey enter\n{READY}wait-for 10000 /vault/terminals/open == 1\n{}",
        unlock(),
        dump(&e, "menu.json"),
        dump(&e, "s.json"),
    );
    passes(run(&e, &s));
    assert_eq!(menu(&e, "menu.json"), json!(["New Terminal", WITH_VAULT]));
    let open = state(&e, "menu.json");
    let n = |v: &Value, i: usize| v[i].as_f64().unwrap();
    let (arrow, shown) = (&open.pointer(TIPS).unwrap()[i]["rect"], &open["popupMenu"]["rect"]);
    // its left edge at the arrow's, or moved left only as far as the window needs
    assert!(n(shown, 0) <= n(arrow, 0) + 1.0 && n(shown, 0) + n(shown, 2) >= n(arrow, 0), "{shown} {arrow}");
    assert!((n(shown, 1) - (n(arrow, 1) + n(arrow, 3))).abs() <= n(shown, 3) + n(arrow, 3) + 4.0, "{shown} {arrow}");
    let s = state(&e, "s.json");
    assert_eq!((tabs(&s).len(), &tabs(&s)[2]["vault"]), (3, &json!("Vault: ")));
}

#[test]
fn the_terminals_right_click_menu_and_the_terminal_menu_open_one() {
    let e = tools_shell();
    let s = format!(
        "{SHOWN}{}cmd workbench.action.terminal.new\nwait-term 20000 $\nsettle\ntrclick 0 0\nsettle\n{}key escape\n{TERMINAL_MENU}{}",
        unlock(),
        dump(&e, "right.json"),
        dump(&e, "bar.json"),
    );
    passes(run(&e, &s));
    let right = menu(&e, "right.json");
    assert!(right.as_array().is_some_and(|a| a.iter().any(|l| l == WITH_VAULT)), "{right}");
    let bar = state(&e, "bar.json");
    assert_eq!(bar["menuOpen"], "Terminal", "{}", bar["chromeFocus"]);
    assert_eq!(bar["popupMenu"]["rows"].as_array().map(Vec::len), Some(3), "New, New with Vault, Toggle");
    // each menu's entry, chosen, opens a Vault terminal
    for (name, open, row) in [("right", "trclick 0 0\nsettle\n".to_string(), 5), ("bar", TERMINAL_MENU.to_string(), 1)] {
        let s = format!("{SHOWN}{}cmd workbench.action.terminal.new\nwait-term 20000 $\nsettle\n{open}click-at /popupMenu/rows/{row}\nwait-for 10000 /vault/terminals/open == 1\n{}", unlock(), dump(&e, "s.json"));
        passes(run(&e, &s));
        assert_eq!(tabs(&state(&e, "s.json"))[1]["vault"], "Vault: ", "{name}");
    }
}

#[test]
fn the_vault_view_s_button_opens_one() {
    let e = tools_shell();
    let s = format!("{SHOWN}{}settle\n{}click-at /vault/terminals/button\n{READY}wait-for 10000 /vault/terminals/open == 1\n{}", unlock(), dump(&e, "view.json"), dump(&e, "s.json"));
    passes(run(&e, &s));
    let view = state(&e, "view.json");
    assert!(view["vault"]["terminals"]["button"][1].as_f64().is_some(), "{}", view["vault"]["terminals"]);
    // a form has the view's height to itself
    passes(run(&e, &format!("{SHOWN}{}cmd vault.addKey\nsettle\n{}", unlock(), dump(&e, "form.json"))));
    assert!(state(&e, "form.json")["vault"]["terminals"]["button"].is_null());
    assert_eq!(tabs(&state(&e, "s.json"))[0]["vault"], "Vault: ");
    // Restricted Mode: the button is there, and says why it opens none
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &e.ws, false).unwrap();
    passes(run(&e, &format!("{SHOWN}settle\nclick-at /vault/terminals/button\nsettle\nwait 300\n{}", dump(&e, "r.json"))));
    let r = state(&e, "r.json");
    assert!(tabs(&r).is_empty() && r["notifications"].to_string().contains("Restricted Mode"), "{}", r["notifications"]);
}

/// From a button with no vault yet: where to start is said, and no terminal is opened.
#[test]
fn the_button_without_a_vault_says_to_add_a_key_first() {
    let e = env();
    settings(&e, shell_settings());
    passes(run(&e, &format!("{SHOWN}settle\nclick-at /vault/terminals/button\nsettle\nwait 500\n{}", dump(&e, "s.json"))));
    let s = state(&e, "s.json");
    assert!(tabs(&s).is_empty(), "{:?}", tabs(&s));
    let said = format!("{}{}", s["notifications"], s["quickInput"]);
    assert!(said.contains("There is no vault yet") || said.contains("passphrase"), "{said}");
}

#[test]
fn with_the_vault_off_there_is_no_way_to_one() {
    let e = tools_shell();
    let mut off = shell_settings();
    off["ferrum.features.vault"] = json!(false);
    settings(&e, off);
    let s = format!(
        "{TWO}{}trclick 0 0\nsettle\n{}key escape\ntry-cmd workbench.view.vault\nsettle\n{TERMINAL_MENU}{}",
        dump(&e, "panel.json"),
        dump(&e, "right.json"),
        dump(&e, "bar.json"),
    );
    passes(run(&e, &s));
    let panel = state(&e, "panel.json");
    assert!(buttons(&panel).iter().any(|t| t == "New Terminal"), "{:?}", buttons(&panel));
    assert!(!buttons(&panel).iter().any(|t| t == ARROW), "{:?}", buttons(&panel));
    let right = menu(&e, "right.json");
    assert!(right.as_array().is_some_and(|a| a.iter().any(|l| l == "New Terminal") && !a.iter().any(|l| l == WITH_VAULT)), "{right}");
    let bar = state(&e, "bar.json");
    assert_eq!((&bar["menuOpen"], bar["popupMenu"]["rows"].as_array().map(Vec::len)), (&json!("Terminal"), Some(2)));
    assert!(bar["vault"]["terminals"]["button"].is_null(), "{}", bar["vault"]["terminals"]);
}

/// With no key allowed for the folder's Vault terminals the terminal opens and says how to allow
/// one; with one allowed, or a vault that is not open, nothing is said.
#[test]
fn a_vault_terminal_with_no_key_allowed_says_how_to_allow_one() {
    let said = ferrum::vault::terminals::NO_KEY_ALLOWED;
    let key = key_at("http://127.0.0.1:9", NAME, true);
    for (what, terminals, want) in [("none", vec![], 1), ("off", vec![(NAME, false, Some("STRIPE_BASE_URL"), None)], 1), ("allowed", vec![on(NAME)], 0)] {
        let e = setup(std::slice::from_ref(&key), &terminals);
        passes(run(&e, &format!("{}wait 300\n{}", opened(), dump(&e, "s.json"))));
        let s = state(&e, "s.json");
        assert_eq!((tabs(&s).len(), t(&s, "open")), (1, &json!(1)), "{what}: the terminal opens");
        assert_eq!(notices(&s, said), want, "{what}: {}", s["notifications"]);
    }
    // a locked vault: today's passphrase question and no more; Escape opens nothing
    let e = setup(&[key], &[]);
    let prompt = "wait-for 10000 /quickInput/mode == \"secret\"\n";
    passes(run(&e, &format!("{NEW}{prompt}key escape\nsettle\nwait 300\n{}", dump(&e, "s.json"))));
    let s = state(&e, "s.json");
    assert!(tabs(&s).is_empty() && notices(&s, said) == 0, "{}", s["notifications"]);
}

use crate::vault_env::*;
use ferrum_vault::fake_http::{FakeServer, Script};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const KEY: &str = "i:catalogs/catalog/stage";

/// Waits until the last frame painted connection rows.
const PAINTED: &str = "wait-for 15000 /vault/tree/painted > 0\n";

/// Expands the catalogs template (50 projects start collapsed) and its `catalog` project.
fn expand() -> String {
    format!("{}{}", cmd("vault.test.toggle", json!({"key": "t:catalogs"})), cmd("vault.test.toggle", json!({"key": "p:catalogs/catalog"})))
}

/// Waits for the run a `vault.test` started to end (and a frame after it).
const ENDED: &str = "wait-for 60000 /vault/tests/running == false\nsettle\nwait 200\n";

/// The row `key` of the tree in the dump `name`.
fn row(e: &Env, name: &str, key: &str) -> Value {
    let st = state(e, name);
    st["vault"]["tree"]["list"].as_array().into_iter().flatten().find(|r| r["key"] == key).cloned().unwrap_or(Value::Null)
}

fn tests(e: &Env, name: &str) -> Value {
    state(e, name)["vault"]["tests"].clone()
}

/// The catalogs fixture against a fake server that wants each pair; the vault opened.
fn catalogs() -> (Env, FakeServer) {
    let (script, _) = Script::catalogs(include_str!("../../../ferrum-vault/tests/fixtures/catalogs-keys.csv"));
    let server = FakeServer::start(script).expect("the fake server");
    let e = env();
    seed_catalogs(&e, &server.origin());
    (e, server)
}

#[test]
fn testing_one_instance_marks_its_row() {
    let (e, server) = catalogs();
    let s = format!("{SHOWN}{}{PAINTED}{}{}{ENDED}{}", unlock(), expand(), cmd("vault.test", json!({"key": KEY})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let r = row(&e, "a.json", KEY);
    assert_eq!(r["state"], "ok", "{r}");
    assert!(r["text"].as_str().unwrap().contains("200"), "{r}");
    assert_eq!(server.requests().len(), 1);
    let t = tests(&e, "a.json");
    assert_eq!(t, json!({"running": false, "done": 1, "total": 1, "failed": 0, "cancelled": false}));
}

#[test]
fn a_wrong_key_shows_401_on_the_row() {
    let (script, keys) = Script::catalogs(include_str!("../../../ferrum-vault/tests/fixtures/catalogs-keys.csv"));
    let server = FakeServer::start(script).expect("the fake server");
    let e = env();
    // catalog/stage carries catalog/tst's pair
    let other = keys.iter().find(|k| k.project == "catalog" && k.env == "tst").unwrap();
    seed(&e, &[catalogs_template(&server.origin())], &[("catalogs/catalog/stage", &[("public_key", &other.public_key), ("secret_key", &other.secret_key)])]);
    let s = format!("{SHOWN}{}{PAINTED}{}{}{ENDED}{}", unlock(), cmd("vault.test.toggle", json!({"key": "p:catalogs/catalog"})), cmd("vault.test", json!({"key": KEY})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let r = row(&e, "a.json", KEY);
    assert_eq!(r["state"], "failed", "{r}");
    assert!(r["text"].as_str().unwrap().contains("401"), "{r}");
    assert_eq!(server.requests().len(), 1);
    assert_eq!(tests(&e, "a.json")["failed"], 1);
}

#[test]
fn a_dead_server_shows_could_not_connect() {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let e = env();
    seed(&e, &[catalogs_template(&format!("http://127.0.0.1:{port}"))], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    let s = format!("{SHOWN}{}{PAINTED}{}{}{ENDED}{}", unlock(), cmd("vault.test.toggle", json!({"key": "p:catalogs/catalog"})), cmd("vault.test", json!({"key": KEY})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let r = row(&e, "a.json", KEY);
    assert_eq!(r["state"], "failed", "{r}");
    assert!(r["text"].as_str().unwrap().contains("could not connect"), "{r}");
}

#[test]
fn test_all_shows_progress_and_finishes() {
    let (e, server) = catalogs();
    // the note on top goes after `NOTE_FOR` (4 s); then nothing may wake
    let s = format!(
        "{SHOWN}{}{PAINTED}{}wait-for 5000 /vault/tests/total == 150\n\
         wait-for 60000 /vault/tests/running == false\nsettle\n{}wait 4500\nsettle\nblur\nwait 300\n{}wait 3000\n{}",
        unlock(),
        cmd("vault.test", json!({})),
        dump(&e, "ended.json"),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let t = tests(&e, "ended.json");
    assert_eq!(t, json!({"running": false, "done": 150, "total": 150, "failed": 0, "cancelled": false}));
    assert_eq!(server.requests().len(), 150);
    let ended = state(&e, "ended.json");
    // The first row under it
    let first = below_status(ended["vault"]["tree"]["list"].as_array().unwrap())[0].clone();
    assert_eq!(first["kind"], "Progress", "the note on top: {first}");
    assert_eq!(first["label"], "Tested 150: 150 passed, 0 failed");
    assert!(first["text"] == "" || first["text"].is_null(), "no Cancel on the note: {first}");
    // the note went, the timer stopped, and nothing woke for 3 s
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    // (below the status row on Windows)
    assert_eq!(below_status(a["vault"]["tree"]["list"].as_array().unwrap())[0]["kind"], "Template", "the note went");
    assert_eq!(a["wakes"], b["wakes"], "woke after the run");
    assert_eq!(a["redraws"], b["redraws"]);
    assert_eq!(a["timers"], b["timers"], "a timer after the run: {}", b["timers"]);
    assert_eq!(b["agent"]["customize"]["progress"]["armed"], false, "the spinner's timer stopped");
}

#[test]
fn a_second_run_while_one_runs_starts_nothing() {
    let (e, server) = catalogs();
    let s = format!(
        "{SHOWN}{}{PAINTED}{}{}wait 100\n{}wait-for 60000 /vault/tests/running == false\n{}",
        unlock(),
        cmd("vault.test", json!({})),
        cmd("vault.test", json!({"key": KEY})),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let notes = state(&e, "a.json")["notifications"].clone();
    assert!(notes.as_array().unwrap().iter().any(|n| n == "A test run is in progress."), "{notes}");
    assert_eq!(tests(&e, "b.json")["total"], 150, "the first run went on");
    assert_eq!(server.requests().len(), 150, "the second started nothing");
}

#[test]
fn a_template_without_a_test_request_says_so() {
    let e = env();
    let mut t = catalogs_template("http://127.0.0.1:9");
    t.test = None;
    seed(&e, &[t], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    let s = format!("{SHOWN}{}{PAINTED}{}wait 300\n{}", unlock(), cmd("vault.test", json!({"key": "t:catalogs"})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["notifications"], json!(["catalogs has no test request. Add one in Edit..."]));
    assert_eq!(a["vault"]["tests"]["running"], false);
}

#[test]
fn cancel_stops_under_the_rate_limit() {
    let (script, _) = Script::catalogs(include_str!("../../../ferrum-vault/tests/fixtures/catalogs-keys.csv"));
    let server = FakeServer::start(script).expect("the fake server");
    let e = env();
    seed_catalogs(&e, &server.origin());
    // the template at 5 a second (no burst: one each 200 ms from the first)
    let mut v = connections_json(&e);
    v["templates"][0]["limits"]["per_second"] = json!(5);
    write_connections_json(&e, &v);
    let s = format!(
        "{SHOWN}{}{PAINTED}{}wait-for 30000 /vault/tests/done > 0\n{}{}wait-for 30000 /vault/tests/running == false\nsettle\n{}",
        unlock(),
        cmd("vault.test", json!({})),
        dump(&e, "running.json"),
        cmd("vault.cancelTests", json!({})),
        dump(&e, "a.json")
    );
    // the requests' arrival, sampled while the app runs
    let stop = std::sync::atomic::AtomicBool::new(false);
    let (samples, (code, out)) = std::thread::scope(|sc| {
        let sampler = sc.spawn(|| {
            let mut v: Vec<(Instant, usize)> = Vec::new();
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                v.push((Instant::now(), server.requests().len()));
                std::thread::sleep(Duration::from_millis(5));
            }
            v
        });
        let r = run(&e, &s);
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        (sampler.join().unwrap(), r)
    });
    assert_eq!(code, 0, "{out}");
    // while it ran: the progress row first, with Cancel; the thin bar's timer
    let r = state(&e, "running.json");
    assert_eq!(r["vault"]["tests"]["running"], true);
    // The first row under it
    let p = below_status(r["vault"]["tree"]["list"].as_array().unwrap())[0].clone();
    assert_eq!(p["kind"], "Progress", "{p}");
    assert!(p["label"].as_str().unwrap().starts_with("Testing ") && p["label"].as_str().unwrap().ends_with(" of 150"), "{p}");
    assert_eq!(p["text"], "Cancel");
    let busy = &r["agent"]["customize"]["progress"];
    assert_eq!((busy["busy"].clone(), busy["armed"].clone()), (json!(true), json!(true)), "{busy}");
    let t = tests(&e, "a.json");
    assert_eq!(t["cancelled"], true, "{t}");
    assert_eq!(t["running"], false);
    assert!(t["done"].as_u64().unwrap() < 150, "{t}");
    let sent = server.requests().len();
    assert!(sent < 150, "{sent}");
    // The first row under it
    let note = below_status(state(&e, "a.json")["vault"]["tree"]["list"].as_array().unwrap())[0].clone();
    assert_eq!(note["label"], format!("Cancelled after {} of 150.", t["done"]), "{note}");
    // GCRA at 5 a second, no burst: requests go >= 200 ms apart, so a window of 1 s holds at
    // most 5 (a sixth would be 1 s after the first: outside a half-open window). The samples
    // are 5 ms apart and a closed window of 1 s is measured from a sample, so the count is of
    // requests seen after the sample at t0 up to t0 + 1 s: also at most 5.
    let most = samples
        .iter()
        .enumerate()
        .map(|(i, (t0, n0))| samples[i..].iter().take_while(|(t, _)| t.duration_since(*t0) <= Duration::from_secs(1)).map(|(_, n)| n - n0).max().unwrap_or(0))
        .max()
        .unwrap_or(0);
    assert!(most <= 5, "{most} requests in one second");
    assert!(most >= 1, "the sampler saw the run");
}

#[test]
fn the_tests_are_in_the_log_as_test() {
    let server = FakeServer::start(Script::default()).expect("the fake server");
    let e = env();
    seed(&e, &[catalogs_template(&server.origin())], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-zq7canary-0123456789")])]);
    // selected before the run: its tail is empty until the run's end asks again
    let s = format!(
        "{SHOWN}{}{PAINTED}{}{}settle\n{}{ENDED}wait-for 5000 /vault/log/tail/lines == 1\nsettle\n{}",
        unlock(),
        cmd("vault.test.toggle", json!({"key": "p:catalogs/catalog"})),
        cmd("vault.test.select", json!({"key": KEY})),
        cmd("vault.test", json!({"key": KEY})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(server.requests().len(), 1);
    let log = std::fs::read_to_string(vault_dir(&e).join("log").join("catalogs.jsonl")).expect("the call log");
    assert!(log.lines().count() >= 1);
    for l in log.lines() {
        assert!(l.contains("\"who\":\"test\""), "{l}");
    }
    let st = state(&e, "a.json");
    let list = st["vault"]["tree"]["list"].as_array().unwrap();
    let at = list.iter().position(|r| r["key"] == KEY).expect("the tested row");
    let details: Vec<&Value> = list[at + 1..].iter().skip_while(|r| matches!(r["kind"].as_str(), Some("CardTitle" | "CardText" | "Choice"))).take_while(|r| r["kind"] == "Detail").collect();
    let last = details.last().expect("detail rows");
    assert!(last["label"].as_str().unwrap_or("").contains("/echo") || last["text"].as_str().unwrap_or("").contains("/echo"), "{details:?}");
    for (name, hay) in [("log", log.clone()), ("dump", st.to_string()), ("output", out), ("connections.json", connections_json(&e).to_string())] {
        assert!(!hay.contains("zq7canary"), "{name} holds the secret");
    }
}

#[cfg(not(windows))]
#[test]
fn a_locked_vault_tests_nothing() {
    let (e, server) = catalogs();
    let s = format!(
        "{SHOWN}{PAINTED}{}{}{}wait-for 5000 /quickInput/mode == \"secret\"\nkey escape\nwait 500\n{}",
        expand(),
        dump(&e, "before.json"),
        cmd("vault.test", json!({})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["notifications"], json!(["The vault is locked."]));
    assert!(server.requests().is_empty());
    assert_eq!(a["vault"]["tests"]["running"], false);
    let rows = |st: &Value| st["vault"]["tree"]["list"].as_array().unwrap().iter().map(|r| (r["key"].clone(), r["state"].clone(), r["text"].clone())).collect::<Vec<_>>();
    assert_eq!(rows(&state(&e, "before.json")), rows(&a), "every row unchanged");
}

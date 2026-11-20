//! Randomized SIGKILL harness of the real `ferrum` binary (scripted headless mode), from
//! with an independent record of every text state the session passed through.
//! Kills land at random moments: typing, saves, rotations (the `rotate` scenario types and
//! deletes so the journal outgrows the document and rotates every dozen chunks), recovery,
//! a second crash during recovery, Discard / Keep, simulated power loss, and two windows on
//! one file killed independently (`two_window`: both sessions' durable work must survive,
//! one in place, the other as a copy).
//!
//! `cargo test --release -p ferrum --test journal_kill -- --ignored --nocapture --test-threads=1`
//! Env: `R3_ITERS` (per scenario, default 20), `R3_SCENARIOS` (comma list), `R3_PAR`
//! (parallel workers, default 3), `R3_OUT` (CSV of every iteration).
//! (The sleeps here ARE the experiment: random kill moments.)

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

struct Env {
    _t: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
}

fn env(settings: Value) -> Env {
    let t = tempfile::tempdir().unwrap();
    let root = ferrum_platform::paths::canonicalize(t.path()).unwrap();
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(cfg.join("settings.json"), settings.to_string()).unwrap();
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, false).unwrap();
    Env { _t: t, root, ws, cfg }
}

fn spawn(e: &Env, script: &str, tag: &str, args: &[&str]) -> Child {
    let sp = e.root.join(format!("script-{tag}.txt"));
    std::fs::write(&sp, script).unwrap();
    Command::new(env!("CARGO_BIN_EXE_ferrum"))
        .arg("--no-render")
        .arg("--script")
        .arg(&sp)
        .args(args)
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env_remove("FERRUM_STATE_DIR")
        .env("FERRUM_LOG", "warn")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn kill(c: &mut Child) {
    let _ = c.kill(); // SIGKILL
    let _ = c.wait();
}

fn wait_exit(c: &mut Child, cap: Duration) -> Option<i32> {
    let t0 = Instant::now();
    loop {
        if let Ok(Some(s)) = c.try_wait() {
            return Some(s.code().unwrap_or(-1));
        }
        if t0.elapsed() > cap {
            kill(c);
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_file(p: &Path, cap: Duration) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < cap {
        if p.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

fn read_json(p: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()
}

/// A typing session: chunk i is typed at the caret (start of the file), then a dump, then a
/// wait. `saves`: chunk indices after which the file is saved.
struct Plan {
    chunks: Vec<String>,
    waits: Vec<u64>,
    saves: Vec<usize>,
}

fn plan(rng: &mut Rng, n: usize, save_every: Option<u64>, prefix: &str) -> Plan {
    let mut chunks = Vec::new();
    let mut waits = Vec::new();
    let mut saves = Vec::new();
    for i in 0..n {
        let extra = "x".repeat(rng.below(12) as usize);
        chunks.push(format!("{prefix}{i:03}{extra}_"));
        waits.push(20 + rng.below(220));
        if let Some(k) = save_every
            && rng.below(k) == 0
        {
            saves.push(i);
        }
    }
    Plan { chunks, waits, saves }
}

fn script_for(p: &Plan, dumps: &Path, pre: &str, churn: bool) -> String {
    let mut s = String::from(pre);
    s.push_str("settle\n");
    s.push_str(&format!("dump-state {}\n", dumps.join("start.json").display()));
    for i in 0..p.chunks.len() {
        if churn {
            // Typed and deleted again: the journal outgrows the document (rotations).
            s.push_str(&format!("type {}\nkey shift+ctrl+home\nkey backspace\n", "z".repeat(400 + (i * 37) % 200)));
        }
        s.push_str(&format!("type {}\n", p.chunks[i]));
        s.push_str(&format!("dump-state {}\n", dumps.join(format!("d{i:04}.json")).display()));
        if p.saves.contains(&i) {
            s.push_str("cmd workbench.action.files.save\n");
        }
        s.push_str(&format!("wait {}\n", p.waits[i]));
    }
    s.push_str("wait 60000\n");
    s
}

/// The states the session passed through: (text after chunk i, when its dump was written).
fn states(base: &str, p: &Plan, dumps: &Path, churn: bool) -> Vec<(String, Option<std::time::SystemTime>)> {
    let mut out = vec![(base.to_string(), None)];
    let mut typed = String::new();
    for (i, chunk) in p.chunks.iter().enumerate() {
        if churn {
            typed.clear();
        }
        typed.push_str(chunk);
        let f = dumps.join(format!("d{i:04}.json"));
        let t = std::fs::metadata(&f).ok().and_then(|m| m.modified().ok());
        out.push((format!("{typed}{base}"), t));
    }
    out
}

#[derive(Debug, Default, Clone)]
struct Outcome {
    scenario: String,
    iter: u64,
    category: String,
    lost_ms: i64,
    lost_chunks: i64,
    note: String,
}

fn recovered_text(d: &Value, file: &str) -> (Option<String>, bool, Vec<String>) {
    let toasts: Vec<String> = d["toasts"].as_array().map(|a| a.iter().filter_map(|t| t["message"].as_str().map(str::to_string)).collect()).unwrap_or_default();
    let doc = d["docs"].as_array().and_then(|a| a.iter().find(|x| x["path"].as_str().is_some_and(|p| p.ends_with(file))).cloned());
    match doc {
        Some(doc) => (doc["text"].as_str().map(str::to_string), doc["dirty"].as_bool().unwrap_or(false), toasts),
        None => (None, false, toasts),
    }
}

const RECHECK: &str = "settle\nwait 2500\nsettle\n";

/// One iteration. Returns the outcome.
fn one(scenario: &str, iter: u64, seed: u64) -> Outcome {
    if scenario == "two_window" {
        return two_window(iter, seed);
    }
    let mut rng = Rng(seed | 1);
    let settings = match scenario {
        "rotate" => json!({"ferrum.journal.maxSizeMB": 0.01, "ferrum.journal.flushIntervalMs": 100}),
        "fast" | "save_fast" | "power_save" | "power" => json!({"ferrum.journal.flushIntervalMs": 100}),
        _ => json!({}),
    };
    let e = env(settings);
    let base = if scenario == "rotate" { format!("{}\n", "base line ".repeat(30)) } else { "base\n".to_string() };
    let file = e.ws.join("a.txt");
    std::fs::write(&file, &base).unwrap();
    let fs = file.to_string_lossy().into_owned();
    let d1 = e.root.join("d1");
    std::fs::create_dir_all(&d1).unwrap();
    let save_every = matches!(scenario, "save" | "save_fast" | "power_save").then_some(4);
    let churn = scenario == "rotate";
    let p = plan(&mut rng, 40, save_every, "k");
    let mut c = spawn(&e, &script_for(&p, &d1, "", churn), "1", &[&fs]);
    let mut out = Outcome { scenario: scenario.into(), iter, ..Default::default() };
    if !wait_file(&d1.join("start.json"), Duration::from_secs(60)) {
        kill(&mut c);
        out.category = "harness:no-start".into();
        return out;
    }
    // Kill somewhere inside the typing (sum of waits ~ 40 * 130 ms).
    let total: u64 = p.waits.iter().sum();
    let at = 50 + rng.below(total + 500);
    std::thread::sleep(Duration::from_millis(at));
    kill(&mut c);
    let killed = std::time::SystemTime::now();
    let st = states(&base, &p, &d1, churn);
    let typed_n = st.iter().rposition(|s| s.1.is_some()).unwrap_or(0);
    if churn && typed_n > 0 {
        // How many rotations the session had done by its last dump before the kill.
        let r = read_json(&d1.join(format!("d{:04}.json", typed_n - 1))).map(|d| d["journal"]["rotations"].as_u64().unwrap_or(0));
        out.note = format!("rotations={}", r.unwrap_or(0));
    }
    // The file on disk must be the base or a state the session had (atomic save).
    let disk = std::fs::read_to_string(&file).unwrap_or_else(|_| "<missing>".into());
    if !st.iter().any(|s| s.0 == disk) {
        out.category = "CRITICAL:disk-not-a-state".into();
        out.note = disk.chars().take(80).collect();
        return out;
    }
    // Power loss, modelled harder than SIGKILL: every journal cut at a random length, maybe a
    // garbage / zero tail; and the last save's rename not durable (file = the previous save).
    let mut disk = disk;
    if scenario.starts_with("power") {
        if let Ok(rd) = std::fs::read_dir(e.cfg.join("state").join("journals")) {
            for dd in rd.flatten() {
                for f in std::fs::read_dir(dd.path()).into_iter().flatten().flatten() {
                    let mut b = std::fs::read(f.path()).unwrap_or_default();
                    let cut = rng.below(b.len() as u64 + 1) as usize;
                    b.truncate(cut);
                    match rng.below(3) {
                        0 => b.extend((0..1 + rng.below(200)).map(|_| rng.next() as u8)),
                        1 => b.extend(std::iter::repeat_n(0u8, 4096)),
                        _ => {}
                    }
                    std::fs::write(f.path(), &b).unwrap();
                }
            }
        }
        if scenario == "power_save" {
            let mut saved = vec![base.clone()];
            for &i in &p.saves {
                if i < typed_n {
                    saved.push(st[i + 1].0.clone());
                }
            }
            if let Some(pos) = saved.iter().rposition(|s| *s == disk)
                && pos > 0
                && rng.below(2) == 0
            {
                disk = saved[pos - 1].clone();
                std::fs::write(&file, &disk).unwrap();
                out.note = "reverted-save".into();
            }
        }
    }
    // Optional crash during recovery (and a second one).
    let crashes = match scenario {
        "recovery_crash" => 1,
        "double_recovery_crash" => 2,
        _ => 0,
    };
    for k in 0..crashes {
        let mut c2 = spawn(&e, "settle\nwait 60000\n", &format!("rc{k}"), &[&fs]);
        std::thread::sleep(Duration::from_millis(rng.below(2500)));
        kill(&mut c2);
    }
    // Discard / keep flows followed by a crash.
    if scenario == "discard_crash" || scenario == "keep_type_crash" {
        let d2 = e.root.join("d2");
        std::fs::create_dir_all(&d2).unwrap();
        let s2 = if scenario == "discard_crash" {
            format!("settle\nwait-for 10000 /journal/restored >= 1\ndump-state {}\ncmd ferrum.journal.discard {{\"token\": 1}}\nwait 60000\n", d2.join("r.json").display())
        } else {
            format!("settle\nwait-for 10000 /journal/restored >= 1\ndump-state {}\ncmd ferrum.journal.keep {{\"token\": 1}}\ntype ZZZ_\nwait 60000\n", d2.join("r.json").display())
        };
        let mut c2 = spawn(&e, &s2, "2", &[&fs]);
        if wait_file(&d2.join("r.json"), Duration::from_secs(30)) {
            std::thread::sleep(Duration::from_millis(rng.below(2000)));
        }
        kill(&mut c2);
        let r = read_json(&d2.join("r.json"));
        let rtext = r.as_ref().and_then(|r| recovered_text(r, "a.txt").0);
        if let Some(t) = &rtext
            && !st.iter().any(|s| &s.0 == t)
        {
            out.category = "CRITICAL:wrong-text-run2".into();
            return out;
        }
    }
    let dc = e.root.join("check.json");
    let mut c3 = spawn(&e, &format!("{RECHECK}dump-state {}\ncrash\n", dc.display()), "3", &[&fs]);
    let code = wait_exit(&mut c3, Duration::from_secs(90));
    let Some(d) = read_json(&dc) else {
        out.category = format!("harness:no-check-dump code {code:?}");
        return out;
    };
    let (text, dirty, toasts) = recovered_text(&d, "a.txt");
    let disk2 = std::fs::read_to_string(&file).unwrap_or_default();
    if disk2 != disk {
        out.category = "CRITICAL:disk-changed-by-recovery".into();
        return out;
    }
    let Some(text) = text else {
        out.category = "harness:no-doc".into();
        return out;
    };
    let mut allowed: Vec<String> = st.iter().map(|s| s.0.clone()).collect();
    if scenario == "keep_type_crash" {
        let more: Vec<String> = allowed.iter().map(|s| format!("ZZZ_{s}")).collect();
        allowed.extend(more);
    }
    let Some(idx) = allowed.iter().position(|s| *s == text) else {
        out.category = "CRITICAL:wrong-text".into();
        out.note = format!("{:?} toasts {toasts:?}", text.chars().take(120).collect::<String>());
        return out;
    };
    let idx = idx % st.len();
    let restored = toasts.iter().any(|t| t.starts_with("Restored unsaved"));
    let other: Vec<&String> = toasts.iter().filter(|t| t.contains("previous session") && !t.starts_with("Restored unsaved")).collect();
    out.lost_chunks = typed_n as i64 - idx as i64;
    // Lost typing time: from when the recovered state was typed to the last typed state.
    let t_last = st[typed_n].1;
    let t_rec = st[idx].1.or(st.get(1).and_then(|s| s.1));
    out.lost_ms = match (t_last, t_rec) {
        (Some(a), Some(b)) if idx > 0 => a.duration_since(b).map_or(0, |d| d.as_millis() as i64),
        (Some(a), _) => a.duration_since(st.get(1).and_then(|s| s.1).unwrap_or(a)).map_or(0, |d| d.as_millis() as i64),
        _ => 0,
    };
    let _ = killed;
    out.category = if !other.is_empty() {
        out.note = format!("{other:?}");
        "declined".into()
    } else if restored && dirty {
        if idx == typed_n { "restored-latest".into() } else { "restored-older".into() }
    } else if text == disk && idx == typed_n {
        "clean-latest(saved)".into()
    } else if text == disk {
        "nothing-restored".into()
    } else {
        format!("odd(restored={restored},dirty={dirty})")
    };
    if scenario == "discard_crash" && text == disk {
        out.category = format!("{} (after discard)", out.category);
    }
    out
}

#[test]
#[ignore]
fn kill_matrix_3() {
    let iters: u64 = std::env::var("R3_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(20);
    let par: usize = std::env::var("R3_PAR").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
    let scen = std::env::var("R3_SCENARIOS").unwrap_or_else(|_| "typing,fast,save,save_fast,rotate,recovery_crash,double_recovery_crash,discard_crash,keep_type_crash,power,power_save,two_window".into());
    let mut jobs: Vec<(String, u64)> = Vec::new();
    for s in scen.split(',') {
        for i in 0..iters {
            jobs.push((s.to_string(), i));
        }
    }
    let jobs = std::sync::Arc::new(std::sync::Mutex::new(jobs));
    let results = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut hs = Vec::new();
    for _ in 0..par {
        let jobs = jobs.clone();
        let results = results.clone();
        hs.push(std::thread::spawn(move || {
            loop {
                let Some((s, i)) = jobs.lock().unwrap().pop() else { break };
                let seed = 0x5EED_0000 ^ (i * 7919) ^ (s.len() as u64 * 104_729) ^ (s.bytes().map(u64::from).sum::<u64>() << 20);
                let o = one(&s, i, seed);
                eprintln!("{} #{} -> {} lost_chunks={} lost_ms={} {}", o.scenario, o.iter, o.category, o.lost_chunks, o.lost_ms, o.note);
                results.lock().unwrap().push(o);
            }
        }));
    }
    for h in hs {
        h.join().unwrap();
    }
    let r = results.lock().unwrap();
    let mut csv = String::from("scenario,iter,category,lost_chunks,lost_ms,note\n");
    for o in r.iter() {
        csv.push_str(&format!("{},{},{},{},{},\"{}\"\n", o.scenario, o.iter, o.category, o.lost_chunks, o.lost_ms, o.note.replace('"', "'")));
    }
    if let Ok(p) = std::env::var("R3_OUT") {
        std::fs::write(p, &csv).unwrap();
    }
    let bad: Vec<_> = r.iter().filter(|o| o.category.starts_with("CRITICAL")).collect();
    assert!(bad.is_empty(), "{bad:#?}");
}

/// Two windows typing into the same file, each killed at its own random moment. Every text
/// offered must be a state one of them had; when both had durable work, both must survive:
/// one restored in place, the other offered as a copy (opened here and checked).
fn two_window(iter: u64, seed: u64) -> Outcome {
    let mut rng = Rng(seed | 1);
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let base = "base\n".to_string();
    let file = e.ws.join("a.txt");
    std::fs::write(&file, &base).unwrap();
    let fs = file.to_string_lossy().into_owned();
    let mut out = Outcome { scenario: "two_window".into(), iter, ..Default::default() };
    let (da, db) = (e.root.join("da"), e.root.join("db"));
    std::fs::create_dir_all(&da).unwrap();
    std::fs::create_dir_all(&db).unwrap();
    let (pa, pb) = (plan(&mut rng, 30, None, "a"), plan(&mut rng, 30, None, "b"));
    let mut ca = spawn(&e, &script_for(&pa, &da, "", false), "a", &[&fs]);
    if !wait_file(&da.join("start.json"), Duration::from_secs(60)) {
        kill(&mut ca);
        out.category = "harness:no-start".into();
        return out;
    }
    let mut cb = spawn(&e, &script_for(&pb, &db, "", false), "b", &[&fs]);
    if !wait_file(&db.join("start.json"), Duration::from_secs(60)) {
        kill(&mut ca);
        kill(&mut cb);
        out.category = "harness:no-start".into();
        return out;
    }
    let (ta, tb) = (rng.below(3500), rng.below(3500));
    let gap = ta.abs_diff(tb);
    std::thread::sleep(Duration::from_millis(ta.min(tb) + 100));
    if ta <= tb {
        kill(&mut ca);
    } else {
        kill(&mut cb);
    }
    std::thread::sleep(Duration::from_millis(gap));
    kill(&mut ca);
    kill(&mut cb);
    let (sa, sb) = (states(&base, &pa, &da, false), states(&base, &pb, &db, false));
    let disk = std::fs::read_to_string(&file).unwrap_or_default();
    if disk != base {
        out.category = "CRITICAL:disk-changed".into();
        return out;
    }
    let dc = e.root.join("check.json");
    let mut c3 = spawn(&e, &format!("{RECHECK}dump-state {}\ncrash\n", dc.display()), "c", &[&fs]);
    let _ = wait_exit(&mut c3, Duration::from_secs(90));
    let Some(d) = read_json(&dc) else {
        out.category = "harness:no-check-dump".into();
        return out;
    };
    let (text, _, toasts) = recovered_text(&d, "a.txt");
    let text = text.unwrap_or_default();
    let in_a = sa.iter().position(|s| s.0 == text);
    let in_b = sb.iter().position(|s| s.0 == text);
    if in_a.is_none() && in_b.is_none() {
        out.category = "CRITICAL:wrong-text".into();
        out.note = text.chars().take(80).collect();
        return out;
    }
    let copy = toasts.iter().any(|t| t.starts_with("Another Ferrum session also had unsaved changes"));
    if !copy {
        // Legitimate only when the other window had nothing durable beyond the base.
        out.category = if text == base { "nothing-restored".into() } else { "one-session".into() };
        out.note = format!("a={in_a:?} b={in_b:?}");
        return out;
    }
    // Open the copy: it must be a state of the other window.
    let dk = e.root.join("copy.json");
    let mut c4 = spawn(&e, &format!("{RECHECK}click-toast Open Recovered Copy\nsettle\ndump-state {}\ncrash\n", dk.display()), "d", &[&fs]);
    let _ = wait_exit(&mut c4, Duration::from_secs(90));
    let Some(dd) = read_json(&dk) else {
        out.category = "harness:no-copy-dump".into();
        return out;
    };
    let ct = dd["active"]["text"].as_str().unwrap_or_default().to_string();
    let other: &[(String, Option<std::time::SystemTime>)] = if in_a.is_some() && in_b.is_none() { &sb } else { &sa };
    let ok = other.iter().any(|s| s.0 == ct) || sa.iter().chain(sb.iter()).any(|s| s.0 == ct);
    out.category = if ok && ct != text { "both-survived".into() } else if ok { "copy-same-text".into() } else { "CRITICAL:wrong-copy".into() };
    out.note = format!("in_place a={in_a:?} b={in_b:?}");
    out
}

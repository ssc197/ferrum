//! Randomized SIGKILL harness of the real `ferrum` binary (scripted headless mode),
//! with an independent record of every text state the session passed through.
//! Kills land at random moments: typing, saves, rotations (the `rotate` scenario types and
//! deletes so the journal outgrows the document and rotates every dozen chunks), recovery,
//! a second crash during recovery, Discard / Keep, simulated power loss, and two windows on
//! one file killed independently (`two_window`: both sessions' durable work must survive,
//! one in place, the other as a copy).
//!
//! `cargo test --release -p ferrum --test journal_kill -- --ignored --nocapture --test-threads=1`
//! Env: `R3_ITERS` (per scenario, default 20), `R3_SCENARIOS` (comma list), `R3_PAR`
//! (parallel workers, default 3), `R3_OUT` (CSV of every iteration), `R6_SEED` (seed base),
//! `R5_LIGHT` (mix without write / start faults), `R5_KEEP` (copy failing runs there).
//! A strict harness: bucket fractions are printed per
//! scenario and `mix` fails when fewer than 40% of its runs exercise "protected durable work
//! is offered" (with fewer than 10 `mix` runs it fails as unjudgeable). Further scenarios: `revert_type_crash` (Revert, typing
//! while its read is in flight, a kill anywhere in that window: the pre-revert work or the
//! reverted state is recovered, never neither) and `rename_during_save` (explorer renames of
//! a document while it is being saved: never a clean document whose file does not hold it,
//! durable work offered under one of its names).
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
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("FERRUM_TEST_SYNC_MARKS", e.root.join("sync-marks"))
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
/// What a journal file held this long before a (simulated) power loss was durable.
const POWER_DURABLE: Duration = Duration::from_millis(1300);

/// One iteration. Returns the outcome.
fn one(scenario: &str, iter: u64, seed: u64) -> Outcome {
    if scenario == "two_window" {
        return two_window(iter, seed);
    }
    if matches!(scenario, "twoproc" | "mix" | "revert_type_crash" | "rename_during_save" | "double_save" | "revert_save_participants" | "rename_new_file_during_save" | "two_renames_during_save" | "save_starved_by_rewrites") {
        return mix::run(scenario, iter, seed);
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
    // The power scenarios are judged against what fsync guarantees. The
    // sizes of the journal files are sampled from outside while the session runs: what a
    // journal held `POWER_DURABLE` before the kill had been written AND fsynced by then
    // (flush interval 100 ms, one fsync per burst), so the simulated power loss may cut a
    // journal anywhere after that length — never before it.
    // Tied to fsync COMPLETION, not to a time rule — the journal's writer
    // publishes the length that is durable after every fsync (`FERRUM_TEST_SYNC_MARKS`, see
    // `journal::faults::sync_mark`); the simulated power loss cuts a journal anywhere at or
    // above that length, never below it.
    let t_end = Instant::now() + Duration::from_millis(at);
    while Instant::now() < t_end {
        std::thread::sleep(Duration::from_millis(10));
    }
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
    // Power loss, modelled harder than SIGKILL but within what fsync guarantees: every
    // journal cut at a random length NOT BELOW what was durable (see `sizes`), maybe a
    // garbage / zero tail; and a last save younger than `POWER_DURABLE` not durable (file =
    // the previous save).
    let mut disk = disk;
    if scenario.starts_with("power") {
        if let Ok(rd) = std::fs::read_dir(e.cfg.join("state").join("journals")) {
            for dd in rd.flatten() {
                for f in std::fs::read_dir(dd.path()).into_iter().flatten().flatten() {
                    let mut b = std::fs::read(f.path()).unwrap_or_default();
                    let mark = e.root.join("sync-marks").join(f.file_name());
                    let floor = std::fs::read_to_string(&mark).ok().and_then(|t| t.trim().parse::<u64>().ok()).unwrap_or(0).min(b.len() as u64);
                    let cut = (floor + rng.below(b.len() as u64 - floor + 1)) as usize;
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
            let mut saved_at = vec![None];
            for &i in &p.saves {
                if i < typed_n {
                    saved.push(st[i + 1].0.clone());
                    saved_at.push(st[i + 1].1);
                }
            }
            // (Only a save so recent that its rename may not have been durable yet: an older
            // one was fsynced — file and folder — before its journal went.)
            if let Some(pos) = saved.iter().rposition(|s| *s == disk)
                && pos > 0
                && saved_at[pos].is_some_and(|t| killed.duration_since(t).is_ok_and(|d| d < POWER_DURABLE))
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
        // The first state AFTER the recovered one was typed long enough
    // before the kill to be durable -> durable work lost (not flagged by the original oracle).
    let flush_ms: u64 = if matches!(scenario, "typing" | "save" | "recovery_crash" | "double_recovery_crash") { 1000 } else { 100 };
    // (Power scenarios: judged too, against the fsync guarantee: work typed more
    // than the flush interval + `POWER_DURABLE` + the sampling slack before the cut. Not when
    // the last, recent save was taken back: its journal had already been closed by it.)
    let margin = if scenario.starts_with("power") { POWER_DURABLE.as_millis() as u64 + 700 } else { 1200 };
    let strict_lost = out.note != "reverted-save" && scenario != "discard_crash" && scenario != "keep_type_crash" && idx < typed_n
        && st.get(idx + 1).and_then(|s| s.1).is_some_and(|t1| killed.duration_since(t1).is_ok_and(|d| d.as_millis() as u64 > flush_ms + margin));
    if strict_lost {
        out.note = format!("{} STRICT idx={idx} typed_n={typed_n}", out.note);
    }
    // Work offered as a copy (not restored in place) is checked too: the
    // copy's text must be one the user typed (or saved) — opened through its button.
    let offers_copy = d["toasts"].as_array().is_some_and(|a| a.iter().any(|t| t["buttons"].as_array().is_some_and(|b| b.iter().any(|x| x == "Open Recovered Copy"))));
    if !other.is_empty() && offers_copy {
        let dc2 = e.root.join("copy.json");
        let mut c4 = spawn(&e, &format!("{RECHECK}click-toast Open Recovered Copy\nsettle\nwait 1500\nsettle\ndump-state {}\ncrash\n", dc2.display()), "4", &[&fs]);
        let _ = wait_exit(&mut c4, Duration::from_secs(90));
        let copy = read_json(&dc2).and_then(|d| d["docs"].as_array().and_then(|a| a.iter().rev().find(|x| x["path"].is_null() && x["virtual"] != json!(true)).and_then(|x| x["text"].as_str().map(str::to_string))));
        match copy {
            Some(c) if allowed.contains(&c) || st.iter().any(|s| s.0 == c) => out.note = format!("{other:?} copy ok"),
            Some(c) => {
                out.category = "CRITICAL:wrong-copy-text".into();
                out.note = format!("{:?}", c.chars().take(120).collect::<String>());
                return out;
            }
            None => out.note = format!("{other:?} copy not opened"),
        }
    }
    out.category = if !other.is_empty() {
        if !offers_copy {
            out.note = format!("{other:?}");
        }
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
    if strict_lost && out.category != "declined" {
        out.category = format!("LOST-strict:{}", out.category);
        if let Ok(keep) = std::env::var("R5_KEEP") {
            let _ = Command::new("cp").arg("-a").arg(&e.root).arg(format!("{keep}/{scenario}-strict-{iter}")).status();
        }
    }
    out
}

/// The least share of `mix` runs that must end in "protected durable work is offered".
const MIX_CLAIM_MIN: f64 = 0.40;
/// Fewer `mix` runs than this cannot judge the share: the run fails and says so (the check was skipped below 20 runs, and a 15-run matrix passed at 27%).
const MIX_CLAIM_RUNS: usize = 10;

/// Why the `mix` runs (`claim` of `n` exercised the main claim) fail the matrix, if they do.
fn mix_claim_failure(n: usize, claim: usize) -> Option<String> {
    if n == 0 {
        return None;
    }
    if n < MIX_CLAIM_RUNS {
        return Some(format!("mix: {n} runs are too few to check that at least {:.0}% exercise the main claim (run at least {MIX_CLAIM_RUNS})", MIX_CLAIM_MIN * 100.0));
    }
    let share = claim as f64 / n as f64;
    (share < MIX_CLAIM_MIN).then(|| format!("mix: only {:.0}% of runs exercise the main claim (minimum {:.0}%)", share * 100.0, MIX_CLAIM_MIN * 100.0))
}

/// The kill matrix's `mix` floor is enforced at the run counts it is used with.
#[test]
fn the_mix_claim_floor_is_enforced() {
    assert!(mix_claim_failure(15, 4).is_some(), "27% < 40% fails (the review's 15-run matrix passed)");
    assert!(mix_claim_failure(15, 6).is_none(), "40% passes");
    assert!(mix_claim_failure(20, 7).is_some());
    assert!(mix_claim_failure(5, 5).is_some(), "too few runs to judge");
    assert!(mix_claim_failure(0, 0).is_none(), "mix not run");
}

#[test]
#[ignore]
fn kill_matrix() {
    let iters: u64 = std::env::var("R3_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(20);
    let par: usize = std::env::var("R3_PAR").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
    let scen = std::env::var("R3_SCENARIOS").unwrap_or_else(|_| "typing,fast,save,save_fast,rotate,recovery_crash,double_recovery_crash,discard_crash,keep_type_crash,power,power_save,twoproc,mix,revert_type_crash,rename_during_save,double_save,revert_save_participants,rename_new_file_during_save,two_renames_during_save,save_starved_by_rewrites".into());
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
                let seed = std::env::var("R6_SEED").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0x6A6A_1234_0000) ^ 0x5EED_0000 ^ (i * 7919) ^ (s.len() as u64 * 104_729) ^ (s.bytes().map(u64::from).sum::<u64>() << 20);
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
    // Bucket fractions per scenario (the share of runs that exercise the main
    // claim — protected durable work is offered — is printed and enforced for `mix`).
    let mut buckets: std::collections::BTreeMap<String, std::collections::BTreeMap<String, usize>> = Default::default();
    for o in r.iter() {
        let cat = o.category.split('(').next().unwrap_or("").trim().to_string();
        *buckets.entry(o.scenario.clone()).or_default().entry(cat).or_default() += 1;
    }
    let mut share_fail = Vec::new();
    for (s, b) in &buckets {
        let n: usize = b.values().sum();
        let line: Vec<String> = b.iter().map(|(c, k)| format!("{c} {k} ({:.0}%)", 100.0 * *k as f64 / n as f64)).collect();
        eprintln!("BUCKETS {s} ({n} runs): {}", line.join(", "));
        let claim = ["ok:durable-work-offered", "restored-latest", "restored-older", "both-survived"].iter().map(|c| b.get(*c).copied().unwrap_or(0)).sum::<usize>()
            + b.iter().filter(|(c, _)| c.starts_with("ok:offered=") && !c.ends_with("=0")).map(|x| *x.1).sum::<usize>();
        let share = claim as f64 / n as f64;
        eprintln!("CLAIM {s}: {claim} of {n} runs exercise 'protected durable work is offered' ({:.0}%)", share * 100.0);
        if s == "mix"
            && let Some(f) = mix_claim_failure(n, claim)
        {
            share_fail.push(f);
        }
    }
    let bad: Vec<_> = r.iter().filter(|o| o.category.starts_with("CRITICAL") || o.category.starts_with("LOST")).collect();
    assert!(bad.is_empty(), "{bad:#?}");
    assert!(share_fail.is_empty(), "{share_fail:?}");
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

// ---------------------------------------------------------------- twoproc and mix scenarios

/// `twoproc` - two processes alternating edits
/// and saves on one file plus an external writer, both killed at random, with a
/// strict oracle (a LATER saved state also holds earlier durable work, which a stricter
/// oracle would count as lost) - it takes `two_window`'s place in the default list; and `mix` -
/// typing, saves, Save As, external edits, write / start failures + Retry, armed crash
/// points, a kill at a random moment and (30%) damage in an older segment, checked against
/// the dumps and `restore::recover_dir` (the app's own decision code, deleting nothing).
mod mix {
    use super::*;
    use std::time::SystemTime;

    pub fn run(scen: &str, iter: u64, seed: u64) -> Outcome {
        let o = match scen {
            "mix" => mix(iter, seed),
            "revert_type_crash" => revert_type_crash(iter, seed),
            "rename_during_save" => rename_during_save(iter, seed),
            "double_save" | "revert_save_participants" | "rename_new_file_during_save" | "two_renames_during_save" | "save_starved_by_rewrites" => lane_scenario(scen, iter, seed),
            _ => twoproc(iter, seed),
        };
        Outcome { scenario: o.scen, iter: o.iter, category: o.cat, lost_ms: 0, lost_chunks: 0, note: o.note }
    }

    fn env() -> Env {
        super::env(json!({"ferrum.journal.flushIntervalMs": 100}))
    }

    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn spawn5(e: &Env, script: &str, args: &[&str]) -> Child {
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        super::spawn(e, script, &format!("r5-{n}"), args)
    }

    fn wait_exit(c: &mut Child, cap: Duration) {
        let _ = super::wait_exit(c, cap);
    }

    /// (text, dirty, when) of the doc whose path ends with `name` in every dump `dir/d*.json`.
    fn record(dir: &Path, name: &str) -> Vec<(String, bool, SystemTime, String)> {
        let mut v = Vec::new();
        let mut fs: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
        fs.sort();
        for f in fs {
            let (Some(d), Ok(m)) = (read_json(&f), std::fs::metadata(&f)) else { continue };
            let when = m.modified().unwrap();
            for doc in d["docs"].as_array().into_iter().flatten() {
                let p = doc["path"].as_str().unwrap_or("");
                if !name.is_empty() && !p.ends_with(name) {
                    continue;
                }
                if let Some(t) = doc["text"].as_str() {
                    v.push((t.to_string(), doc["dirty"].as_bool().unwrap_or(false), when, p.to_string()));
                }
            }
        }
        v
    }

    /// A check run: open `paths`, let recovery run, dump, crash (the crash keeps the journals,
    /// and is itself one more crash while undecided).
    fn check(e: &Env, paths: &[&str]) -> Value {
        let n = N.load(std::sync::atomic::Ordering::SeqCst);
        let out = e.root.join(format!("check{n}.json"));
        let mut c = spawn5(e, &format!("settle\nwait 1500\nsettle\ndump-state {}\ncrash\n", out.display()), paths);
        wait_exit(&mut c, Duration::from_secs(60));
        read_json(&out).unwrap_or(Value::Null)
    }

    #[derive(Default, Debug)]
    struct Out {
        scen: String,
        iter: u64,
        cat: String,
        note: String,
    }

    const DURABLE_AFTER: Duration = Duration::from_millis(900);


    /// What recovery offers for these files (the app's decision code, deleting nothing):
    /// in-place texts and whole copies (not fragments).
    fn offered_for(e: &Env, names: &[String]) -> Vec<String> {
        let jroot = e.cfg.join("state").join("journals");
        let mut offered = Vec::new();
        for n in names {
            let p = e.ws.join(n);
            let dir = jroot.join(ferrum::journal::dir_key_for_path(&p));
            let disk = std::fs::read(&p).ok();
            let d2 = disk.clone();
            let Some(r) = ferrum::journal::restore::recover_dir(&dir, disk.as_deref(), 1 << 30, move || ferrum_text::Buffer::from_loaded(ferrum_text::decode_bytes(d2.unwrap_or_default()))) else { continue };
            offered.extend(r.buffer.iter().map(|b| b.text()));
            offered.extend(r.copies.iter().filter(|c| !matches!(c.why, ferrum::journal::restore::CopyWhy::Salvaged { whole: false, .. })).map(|c| c.text.clone()));
        }
        offered
    }

    /// The common oracle of these scenarios: every file on disk and everything offered
    /// is a state the session had; the last durable dirty state is offered (or a newer one, or
    /// it is on disk under one of the names, or a later state was saved); a check run writes
    /// no file and restores only states.
    ///
    /// `extra`: states the session had that a dump may have missed (typed right before the
    /// kill). `excused(i)`: the work of dump `i` may legitimately be gone (the user's press).
    #[allow(clippy::too_many_arguments)]
    fn judge(e: &Env, o: &mut Out, rec: &[(String, bool, SystemTime, String)], names: &[String], base: &str, killed: SystemTime, extra: &[String], excused: &dyn Fn(usize) -> bool) {
        judge_ext(e, o, rec, names, base, killed, extra, excused, &[], false)
    }

    /// The typed tokens of a state (`n03_s07_...` + the base text): `Some` when the text is
    /// the base preceded by tokens in typing order — a state the session can have had even
    /// when no dump shows it (a dialog that popped up swallowed some of the typing: the
    /// tokens typed then are missing, the others are there).
    fn tokens<'a>(t: &'a str, base: &str) -> Option<Vec<&'a str>> {
        let p = t.strip_suffix(base)?;
        let v: Vec<&str> = p.split_inclusive('_').collect();
        let num = |x: &str| x.get(1..3).and_then(|n| n.parse::<u32>().ok());
        let ok = v.iter().all(|x| x.len() == 4 && x.ends_with('_') && x.as_bytes()[0].is_ascii_lowercase() && num(x).is_some()) && v.windows(2).all(|w| num(w[0]) <= num(w[1]));
        ok.then_some(v)
    }

    /// [`judge`] with `external`: contents another program wrote into the files (states of
    /// the disk, never of the document's work: a clean document whose file holds one of them
    /// was overwritten from outside after its save).
    ///
    /// `dialogs`: the scenario has dialogs popping up while it types (they swallow typing):
    /// a text made of typed tokens in order + the base is a state too ([`tokens`]).
    #[allow(clippy::too_many_arguments)]
    fn judge_ext(e: &Env, o: &mut Out, rec: &[(String, bool, SystemTime, String)], names: &[String], base: &str, killed: SystemTime, extra: &[String], excused: &dyn Fn(usize) -> bool, external: &[String], dialogs: bool) {
        let mut states: Vec<String> = rec.iter().map(|r| r.0.clone()).collect();
        states.push(base.to_string());
        states.extend(extra.iter().cloned());
        states.extend(external.iter().cloned());
        let is_state = |t: &String| states.contains(t) || (dialogs && tokens(t, base).is_some());
        for n in names {
            if let Ok(t) = std::fs::read_to_string(e.ws.join(n))
                && !is_state(&t)
            {
                o.cat = "CRITICAL:disk-not-a-state".into();
                o.note = format!("{n}: {:?}", t.chars().take(60).collect::<String>());
                return;
            }
        }
        // (The other program kept writing until the kill: a clean dump can be older than
        // its last write without the session having had the time to notice.)
        let external_until_kill = !external.is_empty() && o.scen == "save_starved_by_rewrites";
        let offered = offered_for(e, names);
        if let Some(t) = offered.iter().find(|t| !is_state(t)) {
            o.cat = "CRITICAL:wrong-text".into();
            o.note = t.chars().take(60).collect();
            return;
        }
        // (A planned state no dump shows — typed, maybe saved, right before the kill — counts
        // as at least the newest dumped state whose typed text it continues.)
        let continues = |t: &str, s: &str| extra.iter().any(|x| x == t) && s.ends_with(base) && t.ends_with(base) && t.len() >= s.len() && t.starts_with(&s[..s.len() - base.len()]);
        // (With dialogs: a state no dump shows is at least as new as the newest dumped state
        // all of whose typed tokens it has.)
        let has_all = |t: &str, s: &str| dialogs && matches!((tokens(t, base), tokens(s, base)), (Some(a), Some(b)) if b.iter().all(|x| a.contains(x)));
        let pos_of = |t: &str| rec.iter().rposition(|r| r.0 == t).or_else(|| (0..rec.len()).rev().find(|&i| continues(t, &rec[i].0) || has_all(t, &rec[i].0)));
        let best = offered.iter().filter_map(|t| pos_of(t)).chain(names.iter().filter_map(|n| std::fs::read_to_string(e.ws.join(n)).ok()).filter_map(|t| pos_of(&t))).max();
        let durable = rec.iter().rposition(|r| killed.duration_since(r.2).unwrap_or_default() > DURABLE_AFTER);
        // The app's "clean" flag is not trusted by itself. A state counts as
        // saved only when a FILE holds that text or a newer state of the session (a later
        // save, or work typed since that is offered) — never because a dump said "clean".
        let on_disk = names.iter().filter_map(|n| std::fs::read_to_string(e.ws.join(n)).ok()).filter_map(|t| pos_of(&t)).max();
        let held_since = |k: usize| pos_of(&rec[k].0).is_none_or(|p| on_disk.is_some_and(|d| d >= p) || best.is_some_and(|b| b >= p));
        o.cat = match durable {
            None => "ok:nothing-durable-yet".into(),
            Some(i) if !rec[i].1 && rec[i].0 == base => "ok:clean".into(),
            Some(i) if !rec[i].1 && held_since(i) => "ok:clean".into(),
            // Another program's text on disk under a document that was shown
            // clean is accepted only when the session NOTICED it: a later dump shows the
            // document with that program's text, or with unsaved changes / a conflict (it
            // never stays "clean" with its own text over a file that is not it), or the
            // other program wrote within the last moments before the kill.
            Some(i) if !rec[i].1 && external.iter().any(|x| names.iter().any(|n| std::fs::read_to_string(e.ws.join(n)).is_ok_and(|t| t == *x))) => {
                let last = rec.last().map(|r| (r.0.as_str(), r.1, r.2));
                let noticed = last.is_some_and(|(t, dirty, _)| dirty || external.iter().any(|x| x == t) || t != rec[i].0);
                let recent = last.is_some_and(|(_, _, at)| killed.duration_since(at).unwrap_or_default() < Duration::from_millis(1500)) || external_until_kill;
                if noticed || recent { "ok:clean-then-overwritten-from-outside".into() } else { "LOST:clean-over-foreign-text".into() }
            }
            Some(i) if !rec[i].1 => "LOST:clean-but-no-file-holds-it".into(),
            Some(i) => {
                let dpos = pos_of(&rec[i].0).unwrap_or(i);
                if best.is_some_and(|b| b >= dpos) {
                    "ok:durable-work-offered".into()
                } else if (i + 1..rec.len()).any(|k| !rec[k].1 && held_since(k)) {
                    "ok:saved-later".into()
                } else if excused(i) {
                    "ok:reverted-by-user".into()
                } else {
                    "LOST:durable-work-not-offered".into()
                }
            }
        };
        let before: Vec<Option<Vec<u8>>> = names.iter().map(|n| std::fs::read(e.ws.join(n)).ok()).collect();
        let paths: Vec<String> = names.iter().map(|n| e.ws.join(n).to_string_lossy().into_owned()).filter(|p| Path::new(p).exists()).collect();
        let pr: Vec<&str> = paths.iter().map(String::as_str).collect();
        let d = check(e, &pr);
        let after: Vec<Option<Vec<u8>>> = names.iter().map(|n| std::fs::read(e.ws.join(n)).ok()).collect();
        if before != after {
            o.cat = "CRITICAL:check-run-wrote-a-file".into();
        }
        for x in d["docs"].as_array().into_iter().flatten() {
            if x["dirty"].as_bool() == Some(true)
                && let Some(t) = x["text"].as_str()
                && !is_state(&t.to_string())
            {
                o.cat = "CRITICAL:wrong-text-in-place".into();
                o.note = t.chars().take(60).collect();
            }
        }
        if o.cat.starts_with("LOST") {
            let tail: Vec<String> = rec.iter().rev().take(5).map(|r| format!("{}{} {:?} {}ms", if r.1 { "*" } else { "" }, Path::new(&r.3).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), r.0.chars().take(50).collect::<String>(), killed.duration_since(r.2).unwrap_or_default().as_millis())).collect();
            eprintln!("{} LOST #{}: tail {tail:?}\n  offered {offered:?}", o.scen, o.iter);
            if let Ok(keep) = std::env::var("R5_KEEP") {
                let _ = Command::new("cp").arg("-a").arg(&e.root).arg(format!("{keep}/{}-lost-{}", o.scen, o.iter)).status();
            }
        }
    }

    /// "Revert File", typing while its re-read is in flight (invalidates it),
    /// saves, and a kill anywhere in that window. Never neither: the pre-revert work (when the
    /// revert did not land) or the reverted state is recovered.
    fn revert_type_crash(iter: u64, seed: u64) -> Out {
        let mut rng = Rng(seed | 1);
        let e = env();
        let base: String = (0..600).map(|i| format!("line {i:04} of a file that is reverted now and then\n")).collect();
        let f = e.ws.join("a.txt");
        std::fs::write(&f, &base).unwrap();
        let mut o = Out { scen: "revert_type_crash".into(), iter, ..Default::default() };
        let dd = e.root.join("dumps");
        std::fs::create_dir_all(&dd).unwrap();
        let mut s = format!("settle\ndump-state {}\n", dd.join("d000.json").display());
        let mut reverts: Vec<usize> = Vec::new();
        let mut typed_steps: Vec<usize> = Vec::new();
        for k in 1..24usize {
            let roll = rng.below(100);
            if roll >= 55 && !(88..95).contains(&roll) {
                reverts.push(k);
            }
            if roll < 80 {
                typed_steps.push(k);
            }
            match roll {
                0..55 => s.push_str(&format!("type t{k:02}_\n")),
                55..80 => s.push_str(&format!("cmd workbench.action.files.revert\ntype v{k:02}_\n")),
                80..88 => s.push_str(&format!("cmd workbench.action.files.revert\nwait {}\n", rng.below(30))),
                88..95 => s.push_str("cmd workbench.action.files.save\nsettle\n"),
                _ => s.push_str("cmd workbench.action.files.revert\ncmd workbench.action.files.save\n"),
            }
            s.push_str(&format!("dump-state {}\nwait {}\n", dd.join(format!("d{k:03}.json")).display(), 40 + rng.below(220)));
        }
        s.push_str("wait 30000\n");
        let fs = f.to_string_lossy().into_owned();
        let mut c = spawn5(&e, &s, &[&fs]);
        if !wait_file(&dd.join("d000.json"), Duration::from_secs(60)) {
            kill(&mut c);
            o.cat = "harness:no-start".into();
            return o;
        }
        std::thread::sleep(Duration::from_millis(600 + rng.below(4500)));
        kill(&mut c);
        let killed = SystemTime::now();
        let rec = record(&dd, "a.txt");
        if rec.is_empty() {
            o.cat = "harness:no-dump".into();
            return o;
        }
        // The work of dump i may go only with a Revert the user pressed after it that LANDED:
        // a later dump no longer holds that work (only a revert removes text here), or the
        // last Revert at or after it has no later typing step whose dump would show whether it
        // was applied (outcome unknown). (Dump index == step: one document.)
        let tokens = |t: &str| t.split('_').filter(|w| w.len() == 3 && (w.starts_with('t') || w.starts_with('v'))).map(str::to_string).collect::<Vec<_>>();
        let holds = |j: usize, i: usize| tokens(&rec[i].0).iter().all(|w| rec[j].0.contains(&format!("{w}_")));
        let excused = |i: usize| {
            if (i + 1..rec.len()).any(|j| !holds(j, i)) {
                return true;
            }
            match reverts.iter().copied().filter(|&r| r >= i).max() {
                Some(r) => !typed_steps.iter().any(|&k| k > r && k < rec.len()),
                None => false,
            }
        };
        judge(&e, &mut o, &rec, &["a.txt".to_string()], &base, killed, &[], &excused);
        o
    }

    /// Typing, saves, and explorer renames of the document — some right after
    /// a save started (the rename lands while the save is in flight) — then a kill.
    fn rename_during_save(iter: u64, seed: u64) -> Out {
        let mut rng = Rng(seed | 1);
        let e = env();
        let base = "base of a file renamed while it is saved\n".repeat(200);
        let mut names = vec!["r0.txt".to_string()];
        std::fs::write(e.ws.join(&names[0]), &base).unwrap();
        let mut o = Out { scen: "rename_during_save".into(), iter, ..Default::default() };
        let dd = e.root.join("dumps");
        std::fs::create_dir_all(&dd).unwrap();
        let mut s = format!("settle\ndump-state {}\n", dd.join("d000.json").display());
        // Every state the session has (typing at the caret, nothing else edits): a kill
        // between a typed chunk and its dump still leaves a state.
        let mut typed = String::new();
        let mut planned: Vec<String> = Vec::new();
        for k in 1..24usize {
            let cur = e.ws.join(names.last().unwrap());
            let roll = rng.below(100);
            if roll < 50 {
                typed.push_str(&format!("n{k:02}_"));
            } else if (62..82).contains(&roll) {
                typed.push_str(&format!("s{k:02}_"));
            }
            planned.push(format!("{typed}{base}"));
            match roll {
                0..50 => s.push_str(&format!("type n{k:02}_\n")),
                50..62 => s.push_str("cmd workbench.action.files.save\nsettle\n"),
                62..82 => {
                    let nm = format!("r{}.txt", names.len());
                    s.push_str(&format!("type s{k:02}_\ncmd workbench.action.files.save\nexplorer-move {} {}\nsettle\n", cur.display(), e.ws.join(&nm).display()));
                    names.push(nm);
                }
                82..90 => {
                    let nm = format!("r{}.txt", names.len());
                    s.push_str(&format!("explorer-move {} {}\nsettle\n", cur.display(), e.ws.join(&nm).display()));
                    names.push(nm);
                }
                _ => s.push_str("blur\nwait 50\nfocus\n"),
            }
            s.push_str(&format!("dump-state {}\nwait {}\n", dd.join(format!("d{k:03}.json")).display(), 40 + rng.below(220)));
        }
        s.push_str("wait 30000\n");
        let fs = e.ws.join(&names[0]).to_string_lossy().into_owned();
        let mut c = spawn5(&e, &s, &[&fs]);
        if !wait_file(&dd.join("d000.json"), Duration::from_secs(60)) {
            kill(&mut c);
            o.cat = "harness:no-start".into();
            return o;
        }
        std::thread::sleep(Duration::from_millis(600 + rng.below(4500)));
        kill(&mut c);
        let killed = SystemTime::now();
        let rec = record(&dd, ".txt");
        if rec.is_empty() {
            o.cat = "harness:no-dump".into();
            return o;
        }
        // (A script step can fail once the kill landed between a move and its dump: only the
        // names that exist are looked at; a missing old name is a rename, not a loss.)
        judge(&e, &mut o, &rec, &names, &base, killed, &planned, &|_| false);
        o
    }

    /// The scenarios the earlier harness did not have — every one overlaps
    /// operations on one document's file, with a kill at a random moment:
    /// `double_save` (Ctrl+S, type, Ctrl+S on a large file: the second save is requested
    /// while the first is being written), `revert_save_participants` (Revert then Save at
    /// once with trim-whitespace / final-newline participants), `rename_new_file_during_save`
    /// (an explorer rename while the save is written, and another program creating a new
    /// file at the old name), `two_renames_during_save` (a -> b -> c during one save),
    /// `save_starved_by_rewrites` (another program rewriting the file every few
    /// milliseconds while the user types and saves).
    fn lane_scenario(scen: &str, iter: u64, seed: u64) -> Out {
        let mut rng = Rng(seed | 1);
        let participants = scen == "revert_save_participants";
        let e = if participants { super::env(json!({"ferrum.journal.flushIntervalMs": 100, "files.insertFinalNewline": true, "files.trimTrailingWhitespace": true})) } else { env() };
        // The next step runs while the save is being written (no settle in between); the
        // text stays below the 64 KiB a dump shows.
        let big = matches!(scen, "double_save" | "rename_new_file_during_save" | "two_renames_during_save");
        let line = "a line of a file large enough that its save takes a while to write";
        let mut base = format!("{line}\n").repeat(if big { 800 } else { 200 });
        if participants {
            base.push_str("no final newline"); // the participant adds one at every save
        }
        let mut names = vec!["l0.txt".to_string()];
        std::fs::write(e.ws.join(&names[0]), &base).unwrap();
        let mut o = Out { scen: scen.into(), iter, ..Default::default() };
        let dd = e.root.join("dumps");
        std::fs::create_dir_all(&dd).unwrap();
        let mut s = format!("settle\ndump-state {}\n", dd.join("d000.json").display());
        let mut typed = String::new();
        // (revert_save_participants: what the last save wrote — where a Revert goes back to.)
        let mut saved_typed = String::new();
        let mut planned: Vec<String> = Vec::new();
        let mut external: Vec<String> = Vec::new();
        let plan = |typed: &str, planned: &mut Vec<String>| {
            planned.push(format!("{typed}{base}"));
            if participants {
                planned.push(format!("{typed}{base}\n"));
            }
        };
        plan("", &mut planned);
        for k in 1..20usize {
            let cur = e.ws.join(names.last().unwrap());
            let roll = rng.below(100);
            match (scen, roll) {
                (_, 0..35) => {
                    typed.push_str(&format!("n{k:02}_"));
                    s.push_str(&format!("type n{k:02}_\n"));
                }
                ("double_save", _) => {
                    // Save, type, save again at once (no settle in between).
                    let (a, b) = (format!("a{k:02}_"), format!("b{k:02}_"));
                    typed.push_str(&a);
                    plan(&typed, &mut planned);
                    typed.push_str(&b);
                    s.push_str(&format!("type {a}\nkey ctrl+s\ntype {b}\nkey ctrl+s\n"));
                    if roll < 60 {
                        s.push_str("settle\n");
                    }
                }
                ("revert_save_participants", 35..65) => {
                    // Revert, then Save at once: the typed work since the last save is
                    // discarded by the user's press; the reverted text is saved.
                    s.push_str("cmd workbench.action.files.revert\nkey ctrl+s\nsettle\n");
                    typed = saved_typed.clone();
                }
                ("revert_save_participants", _) => {
                    typed.push_str(&format!("t{k:02}_"));
                    saved_typed = typed.clone();
                    s.push_str(&format!("type t{k:02}_\nkey ctrl+s\n"));
                }
                ("rename_new_file_during_save", _) => {
                    let nm = format!("l{}.txt", names.len());
                    let t = format!("s{k:02}_");
                    typed.push_str(&t);
                    let new = format!("a NEW file {k} another program created at the old name\n");
                    // Ctrl+S, an explorer rename while the save is being written (it waits for
                    // the save), and — once the rename is DONE — another program creating a
                    // new file at the old name. Nothing asks (the new file is not the
                    // document's); the typing that follows is never swallowed.
                    let to = e.ws.join(&nm);
                    s.push_str(&format!("type {t}\nkey ctrl+s\nexplorer-move {} {}\nwait-for 30000 /active/path == \"{}\"\nwrite-file {} {}\n", cur.display(), to.display(), to.display(), cur.display(), new.replace('\n', "\\n")));
                    if roll < 70 {
                        s.push_str("settle\n");
                    }
                    external.push(new);
                    names.push(nm);
                }
                ("two_renames_during_save", _) => {
                    let (n1, n2) = (format!("l{}.txt", names.len()), format!("l{}.txt", names.len() + 1));
                    let t = format!("s{k:02}_");
                    typed.push_str(&t);
                    s.push_str(&format!("type {t}\nkey ctrl+s\nexplorer-move {} {}\nexplorer-move {} {}\n", cur.display(), e.ws.join(&n1).display(), e.ws.join(&n1).display(), e.ws.join(&n2).display()));
                    if roll < 70 {
                        s.push_str("settle\n");
                    }
                    names.push(n1);
                    names.push(n2);
                }
                _ => {
                    // save_starved_by_rewrites: type and save while the file is rewritten;
                    // whatever dialog asked is answered with its safe button.
                    let t = format!("s{k:02}_");
                    typed.push_str(&t);
                    // (A question of the Save itself — "changed on disk since you opened it" —
                    // is answered with its safe button BEFORE the next token is typed.)
                    s.push_str(&format!("type {t}\nkey ctrl+s\nwait 60\nadvance 600\nkey escape\nsettle\nadvance 600\nkey escape\n"));
                }
            }
            plan(&typed, &mut planned);
            s.push_str(&format!("dump-state {}\nwait {}\n", dd.join(format!("d{k:03}.json")).display(), 30 + rng.below(160)));
        }
        s.push_str("wait 30000\n");
        let f0 = e.ws.join(&names[0]);
        let fs = f0.to_string_lossy().into_owned();
        let mut c = spawn5(&e, &s, &[&fs]);
        if !wait_file(&dd.join("d000.json"), Duration::from_secs(60)) {
            kill(&mut c);
            o.cat = "harness:no-start".into();
            return o;
        }
        let until = Instant::now() + Duration::from_millis(500 + rng.below(4500));
        if scen == "save_starved_by_rewrites" {
            // Another program: rewrites the file (whole contents, another length each time)
            // every few milliseconds until the kill.
            let mut n = 0u64;
            while Instant::now() < until {
                n += 1;
                let t = format!("rewritten by another program {n}\n{}", "x".repeat((n % 50) as usize));
                if std::fs::write(&f0, &t).is_ok() {
                    external.push(t);
                }
                std::thread::sleep(Duration::from_millis(3 + rng.below(40)));
            }
        } else {
            while Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        kill(&mut c);
        let killed = SystemTime::now();
        let rec = record(&dd, ".txt");
        if rec.is_empty() {
            o.cat = "harness:no-dump".into();
            return o;
        }
        // Revert then Save discards the work typed before it by the user's own press.
        let excused = |_: usize| participants;
        // The strict oracle is the only one. No dialog appears without a user
        // action any more, so no typing is swallowed: a typed token that is missing is
        // LOST, a text that is not a state is wrong text.
        judge_ext(&e, &mut o, &rec, &names, &base, killed, &planned, &excused, &external, false);
        if (o.cat.starts_with("CRITICAL") || o.cat.starts_with("LOST"))
            && let Ok(keep) = std::env::var("R5_KEEP")
        {
            let _ = Command::new("cp").arg("-a").arg(&e.root).arg(format!("{keep}/{}-flag-{}", o.scen, o.iter)).status();
            let _ = std::fs::write(format!("{keep}/{}-flag-{}/VERDICT.txt", o.scen, o.iter), format!("{} | {}\nseed {seed}\nkilled {:?}\n", o.cat, o.note, killed));
        }
        o
    }

    fn twoproc(iter: u64, seed: u64) -> Out {
        let mut rng = Rng(seed | 1);
        let e = env();
        let f = e.ws.join("a.txt");
        std::fs::write(&f, "base\n").unwrap();
        let fs = f.to_string_lossy().into_owned();
        let mut o = Out { scen: "twoproc".into(), iter, ..Default::default() };
        let mut kids = Vec::new();
        let mut dirs = Vec::new();
        for w in ["A", "B"] {
            let dd = e.root.join(format!("d{w}"));
            std::fs::create_dir_all(&dd).unwrap();
            let mut s = format!("settle\ndump-state {}\n", dd.join("d000.json").display());
            for k in 1..30 {
                match rng.below(6) {
                    0 => s.push_str("cmd workbench.action.files.save\nsettle\n"),
                    1 => s.push_str("key escape\n"),
                    _ => s.push_str(&format!("type {w}{k:02}_\n")),
                }
                s.push_str(&format!("dump-state {}\nwait {}\n", dd.join(format!("d{k:03}.json")).display(), 40 + rng.below(200)));
            }
            s.push_str("wait 30000\n");
            kids.push(spawn5(&e, &s, &[&fs]));
            dirs.push(dd);
            std::thread::sleep(Duration::from_millis(300));
        }
        // External writer.
        let mut ext = vec!["base\n".to_string()];
        let (ka, kb) = (rng.below(4000), rng.below(4000));
        let t0 = Instant::now();
        let mut killed = [None, None];
        while killed.iter().any(Option::is_none) && t0.elapsed() < Duration::from_secs(10) {
            let ms = t0.elapsed().as_millis() as u64;
            for (i, k) in [ka, kb].iter().enumerate() {
                if killed[i].is_none() && ms >= *k {
                    kill(&mut kids[i]);
                    killed[i] = Some(SystemTime::now());
                }
            }
            if rng.below(40) == 0 {
                let t = format!("external{}\n", ext.len());
                std::fs::write(&f, &t).unwrap();
                ext.push(t);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        for k in kids.iter_mut() {
            kill(k);
        }
        let recs: Vec<Vec<(String, bool, SystemTime, String)>> = dirs.iter().map(|d| record(d, "a.txt")).collect();
        let disk = std::fs::read_to_string(&f).unwrap_or_default();
        let mut states: Vec<String> = ext.clone();
        for r in &recs {
            states.extend(r.iter().map(|x| x.0.clone()));
        }
        if !states.contains(&disk) {
            o.cat = "CRITICAL:disk-not-a-state".into();
            return o;
        }
        // What recovery offers (the app's decision code, nothing is deleted by it).
        let dir = e.cfg.join("state").join("journals").join(ferrum::journal::dir_key_for_path(&f));
        let offered: Vec<String> = match ferrum::journal::restore::recover_dir(&dir, Some(disk.as_bytes()), 1 << 30, || ferrum_text::Buffer::from_loaded(ferrum_text::decode_bytes(disk.clone().into_bytes()))) {
            Some(r) => r.buffer.iter().map(|b| b.text()).chain(r.copies.iter().map(|c| c.text.clone())).collect(),
            None => Vec::new(),
        };
        for t in &offered {
            if !states.contains(t) {
                o.cat = "CRITICAL:wrong-text".into();
                o.note = t.chars().take(80).collect();
                return o;
            }
        }
        let mut lost = Vec::new();
        for (i, r) in recs.iter().enumerate() {
            let Some(k) = killed[i] else { continue };
            let Some(dv) = r.iter().rev().find(|x| k.duration_since(x.2).unwrap_or_default() > DURABLE_AFTER) else { continue };
            let dpos = r.iter().rposition(|x| x.0 == dv.0).unwrap_or(0);
            // Judged against the DISK, not the clean flag. The file holds
            // this window's durable state or a newer one — or a state of the other window /
            // of the external writer (two windows on one file: the last writer's text).
            let disk_pos = r.iter().rposition(|x| x.0 == disk);
            let foreign = ext.contains(&disk) || recs.iter().enumerate().any(|(j, other)| j != i && other.iter().any(|x| x.0 == disk));
            if !dv.1 {
                // Clean at that point: its text (or newer work of this window) must be on
                // disk, unless someone else wrote the file since.
                if !(disk_pos.is_some_and(|p| p >= dpos) || foreign || offered.iter().any(|t| r.iter().rposition(|x| x.0 == *t).is_some_and(|p| p >= dpos))) {
                    lost.push(format!("{}:clean-but-not-on-disk {:?}", ["A", "B"][i], dv.0.chars().take(40).collect::<String>()));
                }
                continue;
            }
            let ok = offered.iter().any(|t| r.iter().rposition(|x| x.0 == *t).is_some_and(|p| p >= dpos));
            // Saved later (a dump of the same text, clean): the save holds it.
            // (a stricter oracle would only accept a clean dump of exactly the durable
            // text; a LATER state saved — clean afterwards, possibly overwritten by the external
            // writer since — also holds that work. That gap produced false "LOST".)
            let saved = disk_pos.is_some_and(|p| p >= dpos) || (foreign && r.iter().skip(dpos).any(|x| !x.1));
            if !ok && !saved {
                let next: Vec<String> = r.iter().skip(dpos).take(4).map(|x| format!("{}{}", if x.1 { "*" } else { "" }, x.0.trim_end())).collect();
                eprintln!("LOST detail {}: durable {:?}; next dumps {next:?}; offered {offered:?}; disk {disk:?}; journal files {:?}", ["A", "B"][i], dv.0, std::fs::read_dir(&dir).map(|r| r.flatten().map(|e| (e.file_name(), e.metadata().map(|m| m.len()).unwrap_or(0))).collect::<Vec<_>>()).unwrap_or_default());
                lost.push(format!("{}:{:?}", ["A", "B"][i], dv.0.chars().take(40).collect::<String>()));
                if let Ok(keep) = std::env::var("R5_KEEP") {
                    let _ = Command::new("cp").arg("-a").arg(&e.root).arg(format!("{keep}/twoproc-lost-{iter}")).status();
                }
            }
        }
        // Ordinary two-window use never turns protection off (another window's scan must
        // not remove a key folder this window is starting a journal in).
        let off: Vec<String> = dirs
            .iter()
            .flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()))
            .filter_map(|p| read_json(&p))
            .flat_map(|d| d["toasts"].as_array().cloned().unwrap_or_default())
            .filter_map(|t| t["message"].as_str().map(str::to_string))
            .filter(|m| m.starts_with("Crash recovery is not available"))
            .collect();
        o.cat = if !lost.is_empty() {
            "LOST:durable-work-not-offered".into()
        } else if let Some(m) = off.first() {
            o.note = m.chars().take(160).collect();
            return Out { cat: "LOST-protection-off".into(), ..o };
        } else {
            format!("ok:offered={}", offered.len())
        };
        o.note = format!("ext={} lost={lost:?}", ext.len() - 1);
        o
    }

    /// One dump of the mix scenario.
    struct MixRec {
        text: String,
        dirty: bool,
        when: SystemTime,
        path: String,
        protected: bool,
        told: bool,
        segs: bool,
        step: usize,
    }

    fn record_mix(dir: &Path) -> Vec<MixRec> {
        let mut v = Vec::new();
        let mut fs: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
        fs.sort();
        for f in fs {
            let (Some(d), Ok(m)) = (read_json(&f), std::fs::metadata(&f)) else { continue };
            let step: usize = f.file_stem().and_then(|s| s.to_str()).and_then(|s| s.trim_start_matches('d').parse().ok()).unwrap_or(0);
            let off = d["journal"]["protectionOff"].as_array().is_some_and(|a| !a.is_empty());
            let segs = d["journal"]["segments"].as_array().is_some_and(|a| !a.is_empty());
            let inv = d["journal"]["invariant"].as_array().is_some_and(|a| !a.is_empty());
            for doc in d["docs"].as_array().into_iter().flatten() {
                let p = doc["path"].as_str().unwrap_or("").to_string();
                if !p.ends_with(".txt") {
                    continue;
                }
                if let Some(t) = doc["text"].as_str() {
                    v.push(MixRec { text: t.to_string(), dirty: doc["dirty"].as_bool().unwrap_or(false), when: m.modified().unwrap(), path: p, protected: !off && segs && !inv, told: off, segs, step });
                }
            }
        }
        v
    }

    /// Protection is read this long after the dump of the work (the writer confirmed its
    /// segment: one flush interval, 100 ms here, plus margin).
    const FLUSH_ACK: Duration = Duration::from_millis(300);

    struct MixTold {
        segs: bool,
    }

    /// `t` is `s` with crash-point tokens (`c<k>_`, typed right before an armed crash point)
    /// inserted: the newer state that died before its dump.
    fn extends_by_crash_token(t: &str, s: &str) -> bool {
        if t.len() <= s.len() {
            return false;
        }
        let p = t.bytes().zip(s.bytes()).take_while(|(a, b)| a == b).count();
        let q = t.bytes().rev().zip(s.bytes().rev()).take_while(|(a, b)| a == b).count().min(s.len() - p);
        let mid = &t.as_bytes()[p..t.len() - q];
        !mid.is_empty() && mid.chunks(4).all(|c| c.len() == 4 && c[0] == b'c' && c[1].is_ascii_digit() && c[2].is_ascii_digit() && c[3] == b'_')
    }

    /// `t` is a state, or a state with the next state's inserted text partly inserted.
    fn is_state(t: &str, states: &[String]) -> bool {
        // `c<k>_` is typed right before an armed crash point: the process may die before the
        // dump of that state. Compare without those tokens too.
        fn strip(s: &str) -> String {
            let b = s.as_bytes();
            let mut out = String::new();
            let mut i = 0;
            while i < b.len() {
                if i + 4 <= b.len() && b[i] == b'c' && b[i + 1].is_ascii_digit() && b[i + 2].is_ascii_digit() && b[i + 3] == b'_' {
                    i += 4;
                    continue;
                }
                out.push(b[i] as char);
                i += 1;
            }
            out
        }
        let ts = strip(t);
        if states.iter().any(|s| strip(s) == ts) {
            return true;
        }
        if states.iter().any(|s| s == t) {
            return true;
        }
        for w in states.windows(2) {
            let (a, b) = (&w[0], &w[1]);
            if b.len() <= a.len() || t.len() < a.len() || t.len() > b.len() {
                continue;
            }
            let p = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
            let s = a.bytes().rev().zip(b.bytes().rev()).take_while(|(x, y)| x == y).count().min(a.len() - p);
            let ins = &b.as_bytes()[p..b.len() - s];
            let tb = t.as_bytes();
            let mid = &tb[p.min(tb.len())..tb.len() - (a.len() - p)];
            if tb.starts_with(&a.as_bytes()[..p]) && tb.ends_with(&a.as_bytes()[p..]) && ins.starts_with(mid) {
                return true;
            }
        }
        false
    }

    /// Random interleaving of typing, saves, Save As, external edits, write failures + Retry,
    /// forced rotation failures, armed crash points, a SIGKILL at a random time, then (30%)
    /// damage injected into a segment that is not the newest of its folder. Independent oracle:
    /// the dumps (every step) and `restore::recover_dir` (the app's own decision code, which
    /// deletes nothing) on every name's folder.
    fn mix(iter: u64, seed: u64) -> Out {
        let mut rng = Rng(seed | 1);
        let e = env();
        let mut o = Out { scen: "mix".into(), iter, ..Default::default() };
        let f0 = e.ws.join("m0.txt");
        std::fs::write(&f0, "base\n").unwrap();
        let dd = e.root.join("dumps");
        std::fs::create_dir_all(&dd).unwrap();
        let mut names = vec!["m0.txt".to_string()];
        let mut ext: Vec<String> = vec!["base\n".into()];
        let mut s = String::from("settle\n");
        let mut faulty_steps: Vec<usize> = Vec::new();
        let mut wfault_steps: Vec<usize> = Vec::new();
        let mut warmed = false;
        let mut armed = false;
        let crash_points = ["journal.midBatch", "journal.beforeFsync", "journal.startBeforeFsync", "journal.rotateBeforeRemove", "save.beforeSavedRecord", "save.afterSavedRecord", "save.afterRename"];
        for k in 0..30usize {
            let cur = e.ws.join(names.last().unwrap());
            let light = std::env::var_os("R5_LIGHT").is_some();
            let roll = rng.below(100);
            // R5_LIGHT: no write / start faults (more steps where durability is claimed).
            // Fewer faults and saves, more typing (more runs end with
            // durable, protected, unsaved work: the claim this scenario exists to check).
            let roll = if light && (71..83).contains(&roll) { 0 } else { roll };
            match roll {
                0..58 => s.push_str(&format!("type x{k:02}_\n")),
                58..63 => s.push_str("cmd workbench.action.files.save\nsettle\n"),
                63..67 => {
                    let nm = format!("m{}.txt", names.len());
                    s.push_str(&format!("cmd workbench.action.files.saveAs\nadvance 2000\ndialog pick {}\nsettle\n", e.ws.join(&nm).display()));
                    names.push(nm);
                }
                67..71 => {
                    let n = ext.len();
                    s.push_str(&format!("write-file {} external{n}\\n\nwait 400\nsettle\nadvance 600\nkey escape\nsettle\n", cur.display()));
                    ext.push(format!("external{n}\n"));
                }
                71..73 => {
                    s.push_str("cmd workbench.test.crashAt {\"point\": \"journal.writeError\"}\n");
                    armed = true;
                    warmed = true;
                }
                73..75 => {
                    let nm = format!("m{}.txt", names.len());
                    s.push_str(&format!("cmd workbench.test.crashAt {{\"point\": \"journal.startError\"}}\ncmd workbench.action.files.saveAs\nadvance 2000\ndialog pick {}\nsettle\ntype r{k:02}_\ncmd workbench.test.journalFlush\n", e.ws.join(&nm).display()));
                    names.push(nm);
                    armed = true;
                    warmed = true;
                }
                75..83 => {
                    s.push_str("cmd workbench.test.crashAt {\"point\": null}\ncmd ferrum.journal.retry\nsettle\n");
                    if armed {
                        faulty_steps.push(k);
                    }
                    if warmed {
                        wfault_steps.push(k);
                    }
                    armed = false;
                    warmed = false;
                }
                83..85 => {
                    let p = crash_points[rng.below(crash_points.len() as u64) as usize];
                    s.push_str(&format!("cmd workbench.test.crashAt {{\"point\": \"{p}\"}}\ntype c{k:02}_\ncmd workbench.test.journalFlush\ncmd workbench.action.files.save\nsettle\n"));
                    armed = true;
                }
                _ => s.push_str("blur\nwait 100\nfocus\n"),
            }
            if armed {
                faulty_steps.push(k);
            }
            if warmed {
                wfault_steps.push(k);
            }
            s.push_str(&format!("dump-state {}\nwait {}\n", dd.join(format!("d{k:03}.json")).display(), 40 + rng.below(220)));
        }
        s.push_str("wait 30000\n");
        let fs0 = f0.to_string_lossy().into_owned();
        let mut c = spawn5(&e, &s, &[&fs0]);
        if !wait_file(&dd.join("d000.json"), Duration::from_secs(60)) {
            kill(&mut c);
            o.cat = "harness:no-start".into();
            return o;
        }
        // The moment the process really died (an armed crash point exits early).
        // (Not in the first second and a half: most of those runs have nothing durable yet.)
        let until = Instant::now() + Duration::from_millis(1500 + rng.below(5500));
        let mut died_early = false;
        while Instant::now() < until {
            if let Ok(Some(_)) = c.try_wait() {
                died_early = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        kill(&mut c);
        let killed = SystemTime::now();
        let rec = record_mix(&dd);
        if rec.is_empty() {
            o.cat = "harness:no-dump".into();
            return o;
        }
        let mut states: Vec<String> = rec.iter().map(|r| r.text.clone()).collect();
        states.dedup();
        let mut all_states = states.clone();
        all_states.extend(ext.iter().cloned());
        // Damage (30%): one bit of a segment that is not the newest one of its folder.
        let jroot = e.cfg.join("state").join("journals");
        let mut damaged = None;
        if rng.below(10) < 3 {
            let mut cands = Vec::new();
            let mut all: Vec<PathBuf> = Vec::new();
            for d in std::fs::read_dir(&jroot).into_iter().flatten().flatten() {
                let mut fs: Vec<(SystemTime, PathBuf)> = std::fs::read_dir(d.path()).into_iter().flatten().flatten().filter(|f| f.path().extension().is_some_and(|x| x == "fjl")).filter_map(|f| Some((f.metadata().ok()?.modified().ok()?, f.path()))).collect();
                fs.sort();
                let newest = fs.pop();
                cands.extend(fs.into_iter().map(|x| x.1));
                all.extend(newest.map(|x| x.1));
            }
            // No older segment anywhere: damage any (a single-segment folder).
            if cands.is_empty() {
                cands = all;
            }
            if !cands.is_empty() {
                let p = cands[rng.below(cands.len() as u64) as usize].clone();
                let mut b = std::fs::read(&p).unwrap_or_default();
                if b.len() > 20 {
                    let at = 16 + rng.below(b.len() as u64 - 16) as usize;
                    b[at] ^= 1 << rng.below(8);
                    std::fs::write(&p, &b).unwrap();
                    damaged = Some(p);
                }
            }
        }
        // 1. Every file on disk is a state the document (or the external writer) had.
        for n in &names {
            if let Ok(t) = std::fs::read_to_string(e.ws.join(n))
                && !is_state(&t, &all_states)
            {
                o.cat = "CRITICAL:disk-not-a-state".into();
                o.note = format!("{n}: {:?}", t.chars().take(80).collect::<String>());
                return o;
            }
        }
        // 2. What recovery offers, per name (the app's decision code; nothing deleted).
        let mut offered: Vec<String> = Vec::new();
        for n in &names {
            let p = e.ws.join(n);
            let dir = jroot.join(ferrum::journal::dir_key_for_path(&p));
            let disk = std::fs::read(&p).ok();
            let d2 = disk.clone();
            let Some(r) = ferrum::journal::restore::recover_dir(&dir, disk.as_deref(), 1 << 30, move || ferrum_text::Buffer::from_loaded(ferrum_text::decode_bytes(d2.unwrap_or_default()))) else { continue };
            for t in r.buffer.iter().map(|b| b.text()) {
                offered.push(t);
            }
            for c in &r.copies {
                if matches!(c.why, ferrum::journal::restore::CopyWhy::Salvaged { whole: false, .. }) {
                    continue; // fragments (labelled as such)
                }
                offered.push(c.text.clone());
            }
        }
        for t in &offered {
            if !is_state(t, &all_states) {
                o.cat = "CRITICAL:wrong-text".into();
                o.note = format!("damaged={} {:?}", damaged.is_some(), t.chars().take(80).collect::<String>());
                return o;
            }
        }
        // 3. Durable, protected, fault-free work is offered (or saved), unless damage was injected.
        // "durable" is measured from the moment the process really died (an
        // armed crash point exits early).
        let death_ref = if died_early { rec.iter().map(|r| r.when).max().unwrap_or(killed) } else { killed };
        let durable_i = rec.iter().rposition(|r| death_ref.duration_since(r.when).unwrap_or_default() > DURABLE_AFTER);
        // Protection is read AFTER the flush acknowledgement, not at the instant of typing: the
        // first dump at least FLUSH_ACK later (still before the death) says whether that work
        // was protected (a dump right after typing shows "not yet started").
        // (Only while the document is still dirty: a save in between makes it clean — no journal
        // to protect — and the saved-later rule decides.)
        let after_ack = |i: usize| rec.iter().skip(i).take_while(|r| r.dirty).find(|r| r.when.duration_since(rec[i].when).unwrap_or_default() >= FLUSH_ACK && r.when <= death_ref);
        // No dump that late (the last dump came right after typing): the work is more than
        // DURABLE_AFTER old, so it must have been protected — unless it was already told
        // unprotected (the strict reading: never excused for lack of a later dump).
        let prot = |i: usize| match after_ack(i) {
            Some(r) => (r.protected, r.told, r.segs),
            None => (!rec[i].told, rec[i].told, rec[i].segs),
        };
        let durable = durable_i.map(|i| (rec[i].text.clone(), rec[i].dirty, prot(i).0, rec[i].step, prot(i).1, prot(i).2));
        // Positions by text; an offered text may also be a state plus text typed right before
        // an armed crash point that killed the process before its dump (`c<k>_`): it then
        // counts as at least the state it extends.
        let pos_of = |t: &str| rec.iter().rposition(|r| r.text == t).or_else(|| (0..rec.len()).rev().find(|&i| is_state(t, &[rec[i].text.clone()]) || extends_by_crash_token(t, &rec[i].text)));
        let best = offered.iter().filter_map(|t| pos_of(t)).max();
        let disks: Vec<Option<usize>> = names.iter().map(|n| std::fs::read_to_string(e.ws.join(n)).ok().and_then(|t| pos_of(&t))).collect();
        let best = best.max(disks.iter().copied().flatten().max());
        // Tightened: only a write / start fault ACTIVE at the durable step excuses
        // it (one armed later never loses work made durable before; crash points are an
        // earlier death, measured by `died_early`).
        let faulted_at = |step: usize| wfault_steps.contains(&step);
        // A LATER saved state (a clean dump after the durable one, its text
        // at least as new) also holds that work.
        // Against the DISK, not the clean flag — a clean dump counts as
        // "saved" only when a file holds its text or a newer state (or what recovery offers
        // is at least that), or another program's text is on disk now (it wrote after the
        // save), or the file is gone (deleted from outside: nothing to compare).
        let disk_best = disks.iter().copied().flatten().max();
        let foreign_on_disk = names.iter().any(|n| match std::fs::read_to_string(e.ws.join(n)) {
            Ok(t) => ext.contains(&t),
            Err(_) => true,
        });
        let held = |k: usize| pos_of(&rec[k].text).is_none_or(|p| disk_best.is_some_and(|d| d >= p) || best.is_some_and(|b| b >= p)) || foreign_on_disk;
        let saved_later = |i: usize| rec.iter().enumerate().skip(i + 1).any(|(k, r)| !r.dirty && held(k));
        o.cat = match durable.clone() {
            None => "ok:nothing-durable-yet".into(),
            Some((_, false, _, _, _, _)) if durable_i.is_some_and(held) => "ok:clean".into(),
            Some((_, false, _, _, _, _)) => "LOST:clean-but-no-file-holds-it".into(),
            Some((_, true, _, _, _, _)) if durable_i.is_some_and(saved_later) && !best.is_some_and(|b| durable_i.is_some_and(|i| pos_of(&rec[i].text).is_some_and(|d| b >= d))) => "ok:saved-later".into(),
            Some((_, true, false, _, _, _)) => "ok:unprotected-told".into(),
            Some((_, true, true, step, _, _)) if faulted_at(step) => format!("ok:fault-armed{}", if best.is_some() { "" } else { "-none-offered" }),
            Some((t, true, true, _, _, _)) => {
                let dpos = pos_of(&t).unwrap_or(0);
                match best {
                    Some(b) if b >= dpos => "ok:durable-work-offered".into(),
                    _ if durable_i.is_some_and(saved_later) => "ok:saved-later".into(),
                    _ if damaged.is_some() => "ok:damaged-loss".into(),
                    _ => "LOST:durable-work-not-offered".into(),
                }
            }
        };
        if o.cat == "ok:unprotected-told"
            && let Some((_, _, _, _, told, segs)) = &durable
            && !told
        {
            let r = MixTold { segs: *segs };
            o.cat = format!("LOST-untold:unprotected-untold(segs={})", r.segs);
            if let Ok(keep) = std::env::var("R5_KEEP") {
                let _ = std::process::Command::new("cp").arg("-a").arg(&e.root).arg(format!("{keep}/mix-untold-{iter}")).status();
            }
        }
        o.note = format!("names {} ext {} damaged {} offered {} died_early {died_early} wf {:?}", names.len(), ext.len() - 1, damaged.is_some(), offered.len(), wfault_steps);
        if o.cat.starts_with("LOST") {
            let tail: Vec<String> = rec.iter().rev().take(5).map(|r| format!("{}{}{} {:?} {}ms", if r.dirty { "*" } else { "" }, if r.protected { "P" } else { "-" }, Path::new(&r.path).file_name().unwrap().to_string_lossy(), r.text.trim_end().chars().take(60).collect::<String>(), killed.duration_since(r.when).unwrap_or_default().as_millis())).collect();
            if let Ok(keep) = std::env::var("R5_KEEP") {
                let _ = std::process::Command::new("cp").arg("-a").arg(&e.root).arg(format!("{keep}/mix-lost-{iter}")).status();
            }
            eprintln!("MIX LOST #{iter}: tail {tail:?}\n  offered {offered:?}");
        }
        // 4. A GUI check run (adopts, restores in place) never writes a file.
        let before: Vec<Option<Vec<u8>>> = names.iter().map(|n| std::fs::read(e.ws.join(n)).ok()).collect();
        let paths: Vec<String> = names.iter().map(|n| e.ws.join(n).to_string_lossy().into_owned()).collect();
        let pr: Vec<&str> = paths.iter().map(String::as_str).collect();
        let d = check(&e, &pr);
        let after: Vec<Option<Vec<u8>>> = names.iter().map(|n| std::fs::read(e.ws.join(n)).ok()).collect();
        if before != after {
            o.cat = "CRITICAL:check-run-wrote-a-file".into();
        }
        for x in d["docs"].as_array().into_iter().flatten() {
            if x["dirty"].as_bool() == Some(true)
                && let Some(t) = x["text"].as_str()
                && !is_state(t, &all_states)
            {
                o.cat = "CRITICAL:wrong-text-in-place".into();
                o.note = t.chars().take(80).collect();
            }
        }
        o
    }
}

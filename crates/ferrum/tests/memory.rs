//! Memory of the app process in typical sessions (the memory investigation): RSS and its
//! breakdown from dump-state `/process`, one fresh process per scenario. Ignored by default
//! (it needs a large fixture folder): `FERRUM_MEMFIX=<dir>` names a directory with `small/`
//! and `large/` folders, each with `agentsrc/f00.rs`..`f39.rs`.
//!
//! `cargo test --release -p ferrum --test memory -- --ignored --nocapture`

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn fix() -> Option<PathBuf> {
    std::env::var_os("FERRUM_MEMFIX").map(PathBuf::from)
}

fn open_files(dir: &Path, n: usize) -> String {
    open_files_in(dir, "agentsrc", "rs", n)
}

fn open_files_in(dir: &Path, sub: &str, ext: &str, n: usize) -> String {
    (0..n)
        .map(|i| {
            let f = dir.join(sub).join(format!("f{i:02}.{ext}"));
            format!("cmd workbench.test.open {{\"path\": \"{}\"}}\nwait-for 15000 /active/loaded == true\n", f.display())
        })
        .collect()
}

fn measure(name: &str, folder: &Path, turns: Value, script: &str) -> Value {
    let e = env(true, "claude", turns);
    record_trust(&e, folder, true);
    let s = format!("settle\n{script}settle\nwait 1500\n{}", dump(&e, "m.json"));
    let (code, out) = run_local(&e, &s, &[&p(folder)]);
    assert_eq!(code, 0, "{name}: {out}");
    let st = state(&e, "m.json");
    let pr = st["process"].clone();
    let g = |k: &str| pr[k].as_u64().unwrap_or(0) as f64 / 1024.0;
    eprintln!(
        "MEM {name:<22} rss {:7.1} MB  peak {:7.1}  anon {:7.1}  file {:7.1}  shmem {:5.1}  threads {:3}  snapshots {}",
        g("rssKb"),
        g("hwmKb"),
        g("rssAnonKb"),
        g("rssFileKb"),
        g("rssShmemKb"),
        pr["threads"],
        st["agent"]["snapshots"]
    );
    let mut names = std::collections::BTreeMap::<String, usize>::new();
    for n in pr["threadNames"].as_array().into_iter().flatten() {
        *names.entry(n.as_str().unwrap_or("").to_string()).or_default() += 1;
    }
    eprintln!("MEM   threads {names:?}");
    pr
}

#[test]
#[ignore]
fn memory_of_typical_sessions() {
    let Some(fx) = fix() else {
        eprintln!("FERRUM_MEMFIX not set: skipped");
        return;
    };
    let (small, large) = (fx.join("small"), fx.join("large"));
    measure("idle small folder", &small, json!([]), "");
    measure("idle large folder", &large, json!([]), "wait 2000\n");
    measure("large + 40 files open", &large, json!([]), &open_files(&large, 40));
    if large.join("agenttxt").is_dir() {
        // the same text without a grammar: what the syntax layer costs
        measure("large + 40 .txt open", &large, json!([]), &open_files_in(&large, "agenttxt", "txt", 40));
    }
    let w = large.join("agentsrc").join("agent_new.rs");
    let turn = json!([[
        {"text": "working"},
        {"chunks": {"count": 500, "text": "token "}},
        {"write_disk": {"path": w.to_string_lossy(), "content": "fn x() {}\n"}},
        {"text": "done"}
    ]]);
    let chat = format!(
        "{OPEN}cmd workbench.action.chat.submit {{\"text\": \"go\"}}\n{}wait-for 60000 /agent/conns/0/turns/0/scanned == true\n",
        turn_done(0)
    );
    measure("small + agent turn", &small, turn.clone(), &chat);
    measure("large + agent turn", &large, turn, &chat);
}

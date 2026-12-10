//! The budgets as tests , on the real binary with
//! `--script` and `/process`. Each test runs the IDE and Agent Mode on the same
//! project in one interleaved series and compares them, so machine load moves both sides;
//! the absolute bounds (threads, processes, wakes) do not depend on load, and the few
//! absolute byte and millisecond bounds carry a margin over what was measured.
//!
//! Covered elsewhere and not repeated here: an idle window with the chat shown and with
//! an idle connected agent (`agent_mode_energy.rs`), a restored past chat idles
//! (`agent_mode_nav.rs`), the nav search budget (`agent_mode_nav.rs`), no language server
//! or `git` during a five-file turn and after Open in Editor and back (`agent_mode.rs`).
#![cfg(target_os = "linux")]

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};
use std::path::Path;

const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"go\"}\n";
const FAKE_LSP: &str = env!("CARGO_BIN_EXE_ferrum-fake-lsp");

/// Thread name prefixes of the IDE's services.
const IDE_THREADS: &[&str] = &["ferrum-finder", "ferrum-git", "ferrum-tree-loader", "ferrum-syntax", "lsp-", "ferrum-term", "ferrum-folding", "ferrum-gutter", "ferrum-grammar"];

fn n(v: &Value, ptr: &str) -> u64 {
    v.pointer(ptr).and_then(Value::as_u64).unwrap_or_else(|| panic!("{ptr} missing in {}", v["process"]))
}

fn names(st: &Value, key: &str) -> Vec<String> {
    st["process"][key].as_array().unwrap_or_else(|| panic!("no /process/{key}: {}", st["process"])).iter().filter_map(Value::as_str).map(String::from).collect()
}

fn ide_threads(st: &Value) -> Vec<String> {
    names(st, "threadNames").into_iter().filter(|t| IDE_THREADS.iter().any(|p| t.starts_with(p))).collect()
}

fn median(v: &mut [u64]) -> u64 {
    v.sort_unstable();
    v[v.len() / 2]
}

/// A project like the "medium repo" of 8.1, smaller: this crate's sources (a few hundred
/// files) in a git repository, a fake `git` on the PATH that logs every start before it
/// runs the real one, and the fake language server configured for Rust.
fn project(turns: Value) -> Env {
    let e = env_with(true, "claude", turns, json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE_LSP, "args": [] } } }));
    copy_tree(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &e.ws.join("src"));
    let real_git = ["/usr/bin/git", "/bin/git"].into_iter().find(|p| Path::new(p).exists()).expect("git installed");
    for args in [&["init", "-q"][..], &["add", "-A"][..]] {
        let st = std::process::Command::new(real_git).args(args).current_dir(&e.ws).status().unwrap();
        assert!(st.success(), "git {args:?}");
    }
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let fake = bin.join("git");
    std::fs::write(&fake, format!("#!/bin/sh\necho \"$@\" >> '{}'\nexec {real_git} \"$@\"\n", e.root.join("git.log").display())).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(e.root.join("lsp.json"), json!({ "log": e.root.join("lsp.log").to_string_lossy() }).to_string()).unwrap();
    e
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let p = entry.path();
        if p.is_dir() {
            copy_tree(&p, &to.join(entry.file_name()));
        } else {
            std::fs::copy(&p, to.join(entry.file_name())).unwrap();
        }
    }
}

fn run_project(e: &Env, script: &str, args: &[&str]) -> (i32, String) {
    let cfg = e.root.join("lsp.json");
    let mut env = vec![("FERRUM_FAKE_LSP".to_string(), cfg.to_string_lossy().into_owned())];
    env.extend(grammars_env(&e.root));
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    run_local_env(e, script, args, &env)
}

fn git_runs(e: &Env) -> usize {
    std::fs::read_to_string(e.root.join("git.log")).unwrap_or_default().lines().count()
}

fn lsp_messages(e: &Env) -> usize {
    std::fs::read_to_string(e.root.join("lsp.log")).unwrap_or_default().lines().count()
}

struct Idle {
    rss_kb: u64,
    private_kb: u64,
    threads: usize,
    cpu_ms: u64,
}

/// One idle window on the project, the chat shown (empty): the dump after start-up, then
/// 3 s of idle.
fn idle(mode: &str) -> Idle {
    let e = project(json!([]));
    let s = format!("settle\n{OPEN}settle\nwait 1500\nsettle\nblur\nwait 300\nsettle\n{}wait 3000\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run_project(&e, &s, &[mode, &p(&e.ws)]);
    assert_eq!(code, 0, "{mode}: {out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    let harness = n(&b, "/process/harnessCpuMs") - n(&a, "/process/harnessCpuMs");
    let cpu_ms = (n(&b, "/process/cpuMs") - n(&a, "/process/cpuMs")).saturating_sub(harness);
    let threads = n(&b, "/process/threads") as usize;
    eprintln!(
        "{mode} idle on the project: RSS {:.1} MB (anon {:.1} MB, file {:.1} MB, shmem {:.1} MB, peak {:.1} MB), {threads} threads {:?}, idle 3 s: wakes {} redraws {} CPU {cpu_ms} ms, git runs {}",
        n(&b, "/process/rssKb") as f64 / 1024.0,
        n(&b, "/process/rssAnonKb") as f64 / 1024.0,
        n(&b, "/process/rssFileKb") as f64 / 1024.0,
        n(&b, "/process/rssShmemKb") as f64 / 1024.0,
        n(&b, "/process/hwmKb") as f64 / 1024.0,
        b["process"]["threadNames"],
        n(&b, "/wakes") - n(&a, "/wakes"),
        n(&b, "/redraws") - n(&a, "/redraws"),
        git_runs(&e)
    );
    if mode == "--agent" {
        assert_eq!(b["mode"], "agent");
        assert_eq!(a["wakes"], b["wakes"], "an idle Agent Mode window woke");
        assert_eq!(a["redraws"], b["redraws"], "an idle Agent Mode window redrew");
        assert_eq!(b["timers"], json!([]), "no timer armed while idle: {}", b["timers"]);
        // the target is 0 ms; the clock ticks are 10 ms, and a tick of the script driver's
        // own work can land in the window (seen once in a parallel run: 8 ms)
        assert!(cpu_ms <= 20, "idle Agent Mode window used {cpu_ms} ms of CPU in 3 s");
        assert_eq!(ide_threads(&b), Vec::<String>::new(), "no IDE thread");
        assert_eq!(names(&b, "children"), Vec::<String>::new(), "no child process at idle");
        assert_eq!(git_runs(&e), 0, "no git process");
        assert_eq!(lsp_messages(&e), 0, "no language server");
    } else {
        assert_eq!(b["mode"], "ide");
        assert!(git_runs(&e) > 0, "the IDE ran git on the repository (the comparison is meaningful)");
    }
    Idle { rss_kb: n(&b, "/process/rssKb"), private_kb: n(&b, "/process/rssAnonKb") + n(&b, "/process/rssShmemKb"), threads, cpu_ms }
}

/// 8.2 "RSS at idle", "Threads at idle", "Idle: wakes, redraws, timers, process CPU",
/// "Language-server, git and shell processes: 0".
#[test]
fn idle_agent_mode_is_smaller_than_the_ide_with_fewer_threads_and_no_wakes() {
    let (mut ide, mut agent) = (Vec::new(), Vec::new());
    for _ in 0..2 {
        ide.push(idle("--ide"));
        agent.push(idle("--agent"));
    }
    let ide_rss = median(&mut ide.iter().map(|r| r.rss_kb).collect::<Vec<_>>());
    let agent_rss = median(&mut agent.iter().map(|r| r.rss_kb).collect::<Vec<_>>());
    let agent_threads = agent.iter().map(|r| r.threads).max().unwrap();
    let ide_threads = ide.iter().map(|r| r.threads).min().unwrap();
    eprintln!(
        "idle private (anon + shmem): Agent Mode {:?} kB, IDE {:?} kB",
        agent.iter().map(|r| r.private_kb).collect::<Vec<_>>(),
        ide.iter().map(|r| r.private_kb).collect::<Vec<_>>()
    );
    eprintln!(
        "idle: Agent Mode RSS {:.1} MB, IDE {:.1} MB ({:.1} MB less); threads Agent Mode {agent_threads}, IDE {ide_threads}; idle CPU Agent Mode {:?} ms, IDE {:?} ms",
        agent_rss as f64 / 1024.0,
        ide_rss as f64 / 1024.0,
        (ide_rss as f64 - agent_rss as f64) / 1024.0,
        agent.iter().map(|r| r.cpu_ms).collect::<Vec<_>>(),
        ide.iter().map(|r| r.cpu_ms).collect::<Vec<_>>()
    );
    // 8.2: at most 6 threads before the first keystroke (the no-folder window has 5)
    assert!(agent_threads <= 6, "Agent Mode idles with {agent_threads} threads (target 6)");
    assert!(agent_threads < ide_threads, "Agent Mode {agent_threads} threads, IDE {ide_threads}");
    // the IDE holds the tree, the finder's paths and git's status on top: Agent Mode is
    // smaller in the same series
    assert!(agent_rss < ide_rss, "idle RSS: Agent Mode {agent_rss} kB, IDE {ide_rss} kB");
    // the idle budget is on private memory (anon + shmem); total RSS is a loose backstop
    // The budget is on private memory, which Ferrum controls: measured over 10 runs with
    // address randomisation on, Agent Mode 3.6 MB (3624 - 3664 kB), IDE 4.8 - 4.9 MB (4912 -
    // 5056 kB), shmem 0; the bounds are 1.5 x the maximum rounded up to a whole MB. The file-backed
    // pages of the binary (28 MB of the total) vary by about 1 MB with the load address and grow
    // with code size, so total RSS only guards against gross growth.
    let agent_private = agent.iter().map(|r| r.private_kb).max().unwrap(); // the idle budget is on private memory (anon + shmem); total RSS is a loose backstop
    let ide_private = ide.iter().map(|r| r.private_kb).max().unwrap(); // the idle budget is on private memory (anon + shmem); total RSS is a loose backstop
    assert!(agent_private <= 6 * 1024, "idle Agent Mode private memory (anon + shmem) {agent_private} kB over 6 MB"); // the idle budget is on private memory (anon + shmem); total RSS is a loose backstop
    assert!(ide_private <= 8 * 1024, "idle IDE private memory (anon + shmem) {ide_private} kB over 8 MB"); // the idle budget is on private memory (anon + shmem); total RSS is a loose backstop
    assert!(agent_rss <= 40 * 1024, "idle Agent Mode total RSS {agent_rss} kB over 40 MB (backstop)"); // the idle budget is on private memory (anon + shmem); total RSS is a loose backstop
    assert!(ide_rss <= 48 * 1024, "idle IDE total RSS {ide_rss} kB over 48 MB (backstop)"); // the idle budget is on private memory (anon + shmem); total RSS is a loose backstop
}

/// "First frame painted N after process start" of `FERRUM_LOG_STARTUP`, in ms.
fn first_frame_ms(out: &str) -> u64 {
    let l = out.lines().find(|l| l.contains("first frame painted")).unwrap_or_else(|| panic!("no first frame line: {out}"));
    let d = l.split("first frame painted ").nth(1).unwrap().split(" after").next().unwrap();
    let (num, unit) = d.split_at(d.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap());
    let v: f64 = num.parse().unwrap();
    match unit {
        "ms" => v as u64,
        "s" => (v * 1000.0) as u64,
        "µs" | "us" => 0,
        "ns" => 0,
        _ => panic!("unit {unit} in {l}"),
    }
}

/// 8.2 "First frame after process start": a headless window that renders (the software
/// renderer), the series interleaved: the IDE without a folder, the IDE on the project,
/// Agent Mode on the project. Wall clock, so the bound is loose (the real
/// window's series is measured separately; the numbers are printed).
#[test]
fn the_first_frame_of_agent_mode_comes_no_later_than_the_ide() {
    let e = project(json!([]));
    let s = "settle\n";
    let (mut none, mut ide, mut agent) = (Vec::new(), Vec::new(), Vec::new());
    for _ in 0..5 {
        for (args, out) in [(vec!["--ide"], &mut none), (vec!["--ide", &p(&e.ws)], &mut ide), (vec!["--agent", &p(&e.ws)], &mut agent)] {
            let script = e.root.join("ff.txt");
            std::fs::write(&script, s).unwrap();
            let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"));
            cmd.arg("--script").arg(&script).arg("--size").arg("1440x900").args(&args).env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", e.root.join("state")).env("FERRUM_LOG", "warn").env("FERRUM_LOG_STARTUP", "1").env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()));
            let o = common::output(&mut cmd);
            let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            assert!(o.status.success(), "{args:?}: {text}");
            out.push(first_frame_ms(&text));
        }
    }
    eprintln!("first frame (headless, software renderer): no folder {none:?}, IDE on the project {ide:?}, Agent Mode {agent:?}");
    let (none, ide, agent) = (median(&mut none), median(&mut ide), median(&mut agent));
    eprintln!("first frame medians: no folder {none} ms, IDE on the project {ide} ms, Agent Mode {agent} ms");
    // target: <= the no-folder window's median + 10 ms; asserted with room for a loaded
    // machine: + 25 % + 30 ms, and never later than the IDE on the same project + 30 ms
    assert!(agent * 4 <= none * 5 + 120, "Agent Mode first frame {agent} ms, no-folder IDE {none} ms");
    assert!(agent <= ide + 30, "Agent Mode first frame {agent} ms, IDE on the project {ide} ms");
}

/// The reference turn of 8.1 on 40 Rust files of this crate (as `agent_mode_energy.rs`).
fn reference_turns(e: &Env) -> Value {
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    let mut dirs = vec![e.ws.join("src")];
    while let Some(d) = dirs.pop() {
        let mut entries: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.path()).collect();
        entries.sort();
        for p in entries {
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x == "rs") {
                files.push(p);
            }
        }
    }
    files.sort_by_key(|p| std::cmp::Reverse(std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)));
    let pick: Vec<_> = files.into_iter().skip(20).take(40).collect();
    assert_eq!(pick.len(), 40);
    let mut steps = vec![json!({"text": "streaming "}), json!({"chunks": {"count": 2000, "text": "token "}})];
    for f in &pick {
        let text = std::fs::read_to_string(f).unwrap();
        steps.push(json!({"write_disk": {"path": f.to_string_lossy(), "content": format!("// edited by the agent\n{text}")}}));
    }
    steps.push(json!({"update_flood": {"count": 3000, "id": "f", "path_prefix": "$ROOT/f", "pause_every": 20}}));
    steps.push(json!({"text": "done"}));
    json!([steps])
}

struct Turn {
    cpu_ms: u64,
    children_cpu_ms: u64,
    rss_kb: u64,
}

fn reference_turn(mode: &str) -> Turn {
    let e = project(json!([]));
    let script = json!({ "profile": "claude", "turns": reference_turns(&e) }).to_string().replace("$ROOT", &e.ws.to_string_lossy());
    std::fs::write(e.root.join("fake.json"), script).unwrap();
    let s = format!(
        "settle\n{OPEN}settle\nwait 1500\nsettle\n{}{SUBMIT}{}wait-for 60000 /agent/conns/0/turns/0/scanned == true\nsettle\n{}",
        dump(&e, "before.json"),
        turn_done(0),
        dump(&e, "after.json")
    );
    let (code, out) = run_project(&e, &s, &[mode, &p(&e.ws)]);
    assert_eq!(code, 0, "{mode}: {out}");
    let (a, b) = (state(&e, "before.json"), state(&e, "after.json"));
    assert!(n(&b, "/agent/conns/0/stats/in") > 5000, "{mode}: the flood happened");
    let harness = n(&b, "/process/harnessCpuMs") - n(&a, "/process/harnessCpuMs");
    let cpu_ms = (n(&b, "/process/cpuMs") - n(&a, "/process/cpuMs")).saturating_sub(harness);
    let children_cpu_ms = n(&b, "/process/childrenCpuMs") - n(&a, "/process/childrenCpuMs");
    let rss_kb = n(&b, "/process/rssKb");
    eprintln!(
        "{mode}: reference turn: UI process CPU {cpu_ms} ms, reaped children {children_cpu_ms} ms, RSS after {:.1} MB, threads after {}, children {:?}, git runs {}, language server messages {}",
        rss_kb as f64 / 1024.0,
        n(&b, "/process/threads"),
        b["process"]["children"],
        git_runs(&e),
        lsp_messages(&e)
    );
    if mode == "--agent" {
        assert_eq!(b["mode"], "agent");
        assert_eq!(ide_threads(&b), Vec::<String>::new(), "no IDE thread after the turn");
        let kids = names(&b, "children");
        assert!(!kids.iter().any(|c| c == "git" || c.starts_with("ferrum-fake-lsp") || c.ends_with("sh")), "no git, language server or shell: {kids:?}");
        assert_eq!(git_runs(&e), 0, "no git process during the turn");
        assert_eq!(lsp_messages(&e), 0, "no language server for the 40 edited Rust files");
        assert_eq!(b["agentMode"]["services"]["syntaxThreads"], 0);
    } else {
        assert!(git_runs(&e) > 0 && lsp_messages(&e) > 0, "the IDE ran git and the language server (the comparison is meaningful)");
        assert_ide_highlighted(&b);
    }
    Turn { cpu_ms, children_cpu_ms, rss_kb }
}

/// 8.2 "UI-process CPU during the reference turn: <= 80 % of the IDE's" (asserted 0.85, as
/// 8.3 says), "CPU of reaped children <= 0.10 s", "RSS after the reference turn", and no
/// language-server or git process during the turn.
#[test]
fn the_reference_turn_costs_less_cpu_and_starts_no_ide_process_in_agent_mode() {
    let (mut ide, mut agent) = (Vec::new(), Vec::new());
    // alternating the order inside each pair: first-run costs do not always fall on the IDE
    for i in 0..5 {
        if i % 2 == 0 {
            ide.push(reference_turn("--ide"));
            agent.push(reference_turn("--agent"));
        } else {
            agent.push(reference_turn("--agent"));
            ide.push(reference_turn("--ide"));
        }
    }
    let med = |v: &[Turn], f: fn(&Turn) -> u64| median(&mut v.iter().map(f).collect::<Vec<_>>());
    let (ide_cpu, agent_cpu) = (med(&ide, |t| t.cpu_ms), med(&agent, |t| t.cpu_ms));
    let (ide_rss, agent_rss) = (med(&ide, |t| t.rss_kb), med(&agent, |t| t.rss_kb));
    let agent_children = agent.iter().map(|t| t.children_cpu_ms).max().unwrap();
    eprintln!(
        "reference turn: UI CPU Agent Mode {agent_cpu} ms / IDE {ide_cpu} ms = {:.2}; reaped children Agent Mode {:?} ms, IDE {:?} ms; RSS after Agent Mode {:.1} MB, IDE {:.1} MB",
        agent_cpu as f64 / ide_cpu.max(1) as f64,
        agent.iter().map(|t| t.children_cpu_ms).collect::<Vec<_>>(),
        ide.iter().map(|t| t.children_cpu_ms).collect::<Vec<_>>(),
        agent_rss as f64 / 1024.0,
        ide_rss as f64 / 1024.0
    );
    assert!(agent_cpu * 100 <= ide_cpu * 85, "turn CPU: Agent Mode {agent_cpu} ms, IDE {ide_cpu} ms (target 0.80, asserted 0.85)");
    assert!(agent_children <= 100, "reaped children during the turn in Agent Mode: {agent_children} ms (target 100 ms)");
    assert!(agent_rss < ide_rss, "RSS after the turn: Agent Mode {agent_rss} kB, IDE {ide_rss} kB");
    // 8.2: at most 60 MB after the reference turn (measured 45 MB in a test build)
    assert!(agent_rss <= 60 * 1024, "RSS after the turn in Agent Mode: {agent_rss} kB (target 60 MB)");
}

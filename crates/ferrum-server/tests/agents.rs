//! Agents inside the distribution (protocols 5 and 6), client and server as separate processes over
//! pipes: program resolution and probes by the server's own policy, the trust refusal, the
//! project-configuration scan / snapshots / path facts / bounded reads, the spawn with the
//! gate in the same step, the stdio relay with backpressure in both directions, exit, kill,
//! and what is left after a kill, a clean shutdown and a server crash (nothing).
#![cfg(unix)]

#[path = "../../ferrum-remote/tests/common/mod.rs"]
mod common;

use common::*;
use ferrum_agent::project_config;
use ferrum_remote::msg_types::*;
use ferrum_remote::*;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn server_bin() -> String {
    std::env::var("FERRUM_E2E_SERVER").unwrap_or_else(|_| env!("CARGO_BIN_EXE_ferrum-server").to_string())
}

struct T {
    e: Env,
    _x: tempfile::TempDir,
    /// The workspace folder (canonical) and a private bin directory on the server's PATH.
    ws: PathBuf,
    bin: PathBuf,
    token: String,
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn setup() -> T {
    let x = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(x.path()).unwrap();
    let (ws, bin, home) = (base.join("ws"), base.join("bin"), base.join("home"));
    for d in [&ws, &bin, &home] {
        std::fs::create_dir_all(d).unwrap();
    }
    let token = format!("{}-{:?}", std::process::id(), std::thread::current().id()).replace(['(', ')'], "");
    let spec = SpawnSpec::direct(server_bin())
        .with_env("XDG_DATA_HOME", &base)
        .with_env("XDG_CONFIG_HOME", &base)
        .with_env("FERRUM_SERVER_LOG", "info")
        .with_env("SHELL", "/bin/sh")
        .with_env("HOME", &home)
        // a relative entry and the workspace itself are on PATH: neither may be used
        .with_env("PATH", format!("rel:{}:{}:/usr/bin:/bin", ws.display(), bin.display()))
        .with_env("FERRUM_E2E_TOKEN", &token);
    T { e: Env::new(spec, None), _x: x, ws, bin, token }
}

fn rp_of(p: &Path) -> RemotePath {
    rp(&p.to_string_lossy())
}

fn prog(name: &str, user: bool) -> AgentProgramW {
    // `terminal` added: a new trailing field of `AgentProgramW` (terminal agents)
    AgentProgramW { name: name.into(), user_defined: user, terminal: false }
}

fn sh(t: &T, code: &str, gate: Option<AgentGateW>) -> OpenAgentChild {
    OpenAgentChild {
        program: prog("/bin/sh", true),
        expect: None,
        args: vec![ferrum_remote_proto::wire::Bytes(b"-c".to_vec()), ferrum_remote_proto::wire::Bytes(code.as_bytes().to_vec())],
        // only allow-listed variables reach the agent (protocol 6); FOO is dropped
        env: vec![("CODEX_PATH".into(), "bar".into()), ("FOO".into(), "dropped".into())],
        env_programs: vec![],
        cwd: rp_of(&t.ws),
        root: rp_of(&t.ws),
        trusted: true,
        // protocol 6: every spawn carries the gate (an empty folder's scan passes)
        gate: gate.or_else(|| Some(AgentGateW { tag: "test".into(), accepted: None, once: false, decision: 0 })),
        host: 0,
        user_modes: Vec::new(),
    }
}

fn read_until(r: &mut impl Read, needle: &str) -> String {
    let mut out = Vec::new();
    let mut b = [0u8; 4096];
    let end = Instant::now() + Duration::from_secs(20);
    while !String::from_utf8_lossy(&out).contains(needle) {
        assert!(Instant::now() < end, "timed out waiting for {needle:?}; got {:?}", String::from_utf8_lossy(&out));
        let n = r.read(&mut b).unwrap();
        if n == 0 {
            break;
        }
        out.extend_from_slice(&b[..n]);
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z ") && !s.contains(") X "))
}

fn gone_within(pids: &[u32], secs: u64) -> Vec<u32> {
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        let left: Vec<u32> = pids.iter().copied().filter(|p| alive(*p)).collect();
        if left.is_empty() || Instant::now() >= end {
            return left;
        }
        std::thread::yield_now();
    }
}

fn pids_in(text: &str) -> Vec<u32> {
    text.split_whitespace().filter_map(|w| w.strip_prefix("pid:")).filter_map(|p| p.parse().ok()).collect()
}

fn procs_with_token(token: &str) -> Vec<u32> {
    let needle = format!("FERRUM_E2E_TOKEN={token}");
    let mut out = Vec::new();
    for e in std::fs::read_dir("/proc").unwrap().flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
        if let Ok(env) = std::fs::read(format!("/proc/{pid}/environ"))
            && env.split(|&b| b == 0).any(|kv| kv == needle.as_bytes())
            && alive(pid)
        {
            out.push(pid);
        }
    }
    out
}

fn ctx_switches(pid: u32) -> u64 {
    let mut total = 0;
    if let Ok(rd) = std::fs::read_dir(format!("/proc/{pid}/task")) {
        for t in rd.flatten() {
            let s = std::fs::read_to_string(t.path().join("status")).unwrap_or_default();
            for l in s.lines() {
                if let Some(v) = l.strip_prefix("voluntary_ctxt_switches:").or_else(|| l.strip_prefix("nonvoluntary_ctxt_switches:")) {
                    total += v.trim().parse::<u64>().unwrap_or(0);
                }
            }
        }
    }
    total
}

fn rss_kb(pid: u32) -> u64 {
    let s = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    s.lines().find_map(|l| l.strip_prefix("VmRSS:")).and_then(|v| v.split_whitespace().next()).and_then(|v| v.parse().ok()).unwrap_or(0)
}

/// A stalled tree: a background job, a detached (new session) grandchild, then the agent
/// itself never reads its input again.
const STALLED: &str = "sleep 1000 & echo pid:$!; setsid sleep 1001 & echo pid:$!; echo pid:$$; echo ready; exec sleep 1002";

#[test]
fn the_server_announces_agents() {
    let t = setup();
    assert!(t.e.conn.server_has(ferrum_remote_proto::version::CAP_AGENTS), "{:?}", t.e.info.caps);
    assert!(t.e.info.proto >= 5);
    t.e.finish();
}

#[test]
fn programs_are_resolved_and_probed_by_the_servers_own_policy() {
    let t = setup();
    // the "installed" claude: a script in a private directory of the login PATH
    script(&t.bin.join("claude"), "case \"$1\" in --version) echo \"9.9.9 (fake) cwd=$(pwd)\";; auth) echo '{\"loggedIn\": true}';; *) echo other;; esac");
    // a decoy inside the workspace (on PATH too) and one reachable through a relative entry
    script(&t.ws.join("codex"), "echo from the workspace");
    std::fs::create_dir_all(t.ws.join("rel")).unwrap();
    script(&t.ws.join("rel/codex"), "echo relative");
    let h = RemoteAgentHost::open(&t.e.conn, &rp_of(&t.ws), true);
    let c = h.resolve(&prog("claude", false)).expect("claude is found");
    assert_eq!(c.path, rp_of(&t.bin.join("claude")));
    assert_eq!(c.launch, vec![t.bin.join("claude").to_string_lossy().as_bytes().to_vec()], "a /bin/sh script is the kernel's");
    assert!(c.len > 0 && c.mtime.is_some(), "the binary's identity is reported (probe cache key)");
    // never from the workspace, never through a relative PATH entry
    let r = h.resolve(&prog("codex", false));
    assert!(matches!(&r, Err((true, why)) if why.contains("workspace") || why.contains("refus")), "{r:?}");
    // a user-defined command inside the workspace is refused as well
    let r = h.resolve(&prog(&t.ws.join("codex").to_string_lossy(), true));
    assert!(matches!(&r, Err((true, _))), "{r:?}");
    // a name that is not an agent is not looked up for a client that claims it is built in
    let r = h.resolve(&prog("sh", false));
    assert!(matches!(&r, Err((true, why)) if why.contains("not a built-in")), "{r:?}");
    // an `env` script: the interpreter is resolved by the same policy and named in the launch
    script(&t.bin.join("node"), "exec /bin/sh \"$@\"");
    std::fs::write(t.bin.join("codex-acp"), "#!/usr/bin/env node\necho adapter\n").unwrap();
    std::fs::set_permissions(t.bin.join("codex-acp"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let a = h.resolve(&prog("codex-acp", false)).expect("adapter");
    assert_eq!(a.launch.len(), 2);
    assert_eq!(a.launch[0], t.bin.join("node").to_string_lossy().as_bytes().to_vec());
    // probes: only the agent CLIs' own status / help commands, in the user's home
    let (code, out) = h.probe(&prog("claude", false), &["--version".into()], Duration::from_secs(10)).expect("probe ran");
    assert_eq!(code, 0);
    let home = t.bin.parent().unwrap().join("home");
    assert!(out.contains("9.9.9") && out.contains(&format!("cwd={}", home.display())), "neutral working directory: {out}");
    let (_, out) = h.probe(&prog("claude", false), &["auth".into(), "status".into(), "--json".into()], Duration::from_secs(10)).expect("probe ran");
    assert!(out.contains("loggedIn"));
    assert!(h.probe(&prog("claude", false), &["-c".into(), "echo hi".into()], Duration::from_secs(5)).is_none(), "not a probe");
    assert!(h.probe(&prog("/bin/sh", true), &["-c".into(), "echo hi".into()], Duration::from_secs(5)).is_none(), "not a probe, whatever the program");
    drop(h);
    t.e.finish();
}

#[test]
fn an_untrusted_folder_gets_no_probe_no_scan_and_no_process() {
    let t = setup();
    script(&t.bin.join("claude"), "echo ran >> \"$HOME/probe.log\"; echo 1.0.0");
    let h = RemoteAgentHost::open(&t.e.conn, &rp_of(&t.ws), false);
    assert!(matches!(h.resolve(&prog("claude", false)), Err((_, why)) if why.contains("not trusted")));
    assert!(h.probe(&prog("claude", false), &["--version".into()], Duration::from_secs(5)).is_none());
    assert!(h.scan("x").is_err_and(|e| e.contains("not trusted")));
    assert!(h.snapshot(1, None, &[]).is_err());
    assert!(h.stat(&[rp_of(&t.ws)]).is_err());
    assert!(h.read(&[rp_of(&t.ws)], &rp_of(&t.ws.join("a")), 100).is_err());
    let marker = t.ws.join("started");
    let mut open = sh(&t, &format!("touch {}", marker.display()), None);
    open.trusted = false;
    let r = h.spawn(open, Duration::from_secs(10));
    assert!(matches!(&r, Err(SpawnRefused::Other(why)) if why.contains("not trusted")), "{:?}", r.as_ref().err());
    // a trusted host channel does not make an untrusted spawn pass either
    let trusted = RemoteAgentHost::open(&t.e.conn, &rp_of(&t.ws), true);
    let mut open = sh(&t, &format!("touch {}", marker.display()), None);
    open.trusted = false;
    assert!(trusted.spawn(open, Duration::from_secs(10)).is_err());
    assert!(t.e.conn.ping_blocking(1, Duration::from_secs(5)).is_some());
    assert!(!marker.exists(), "nothing ran");
    let home = t.bin.parent().unwrap().join("home");
    assert!(!home.join("probe.log").exists(), "no probe ran");
    drop((h, trusted));
    t.e.finish();
}

#[test]
fn scan_snapshot_path_facts_and_reads_run_on_the_server() {
    let t = setup();
    std::fs::write(t.ws.join("CLAUDE.md"), "be nice\n").unwrap();
    std::fs::write(t.ws.join("a.txt"), "one\n").unwrap();
    std::fs::create_dir_all(t.ws.join(".git/hooks")).unwrap();
    std::fs::write(t.ws.join(".git/config"), "[core]\n").unwrap();
    let outside = t.ws.parent().unwrap().join("outside.txt");
    std::fs::write(&outside, "secret\n").unwrap();
    std::os::unix::fs::symlink(&outside, t.ws.join("link.txt")).unwrap();
    let h = RemoteAgentHost::open(&t.e.conn, &rp_of(&t.ws), true);
    // the scan: the same findings and the same key as the editor's own scanner
    let profile = project_config::LaunchProfile { tag: "claude-code claude-bridge".into() };
    let remote = project_config::ProjectConfig::from_json(&h.scan(&profile.tag).unwrap());
    let local = project_config::scan_with(&t.ws, &profile, project_config::MAX_WALK, project_config::MAX_TIME);
    assert!(remote.key.is_some() && remote.key == local.key, "{remote:?}");
    assert_eq!(remote.findings, local.findings);
    assert!(remote.findings.iter().any(|f| f.file == "CLAUDE.md"));
    // snapshots stay on the server; the differences come back
    let s1 = h.snapshot(1, None, &[]).unwrap();
    assert!(!s1.compared && s1.entries >= 4, "{s1:?}");
    std::fs::write(t.ws.join("new.txt"), "x").unwrap();
    std::fs::write(t.ws.join("a.txt"), "one and more\n").unwrap();
    std::fs::write(t.ws.join(".git/hooks/pre-commit"), "#!/bin/sh\n").unwrap();
    let s2 = h.snapshot(2, Some(1), &[1]).unwrap();
    assert!(s2.compared && !s2.diff_cut);
    let rel = |d: &AgentDiffW| d.path.to_native().strip_prefix(&t.ws).unwrap().to_string_lossy().into_owned();
    let kinds: Vec<(String, u8, bool)> = s2.diff.iter().map(|d| (rel(d), d.change, !d.dangerous.is_empty())).collect();
    assert!(kinds.contains(&("new.txt".into(), 0, false)), "{kinds:?}");
    assert!(kinds.contains(&("a.txt".into(), 1, false)), "{kinds:?}");
    assert!(kinds.contains(&(".git/hooks/pre-commit".into(), 0, true)), "a hook is dangerous: {kinds:?}");
    assert!(rel(&s2.diff[0]).starts_with(".git"), "dangerous ones first: {kinds:?}");
    assert!(h.snapshot(3, Some(1), &[]).is_ok_and(|s| !s.compared), "a forgotten slot is not compared");
    // path facts: real locations after links, what exists
    let facts = h.stat(&[rp_of(&t.ws.join("a.txt")), rp_of(&t.ws.join("link.txt")), rp_of(&t.ws.join("sub/dir/new.rs")), rp("relative")]).unwrap();
    assert!(facts[0].exists && !facts[0].is_symlink && facts[0].real.as_ref() == Some(&rp_of(&t.ws.join("a.txt"))));
    assert_eq!(facts[0].stamp.as_ref().map(|s| (s.len, s.kind)), Some((13, b'f')));
    assert!(facts[1].is_symlink && facts[1].real.as_ref() == Some(&rp_of(&outside)), "the link's real target: {:?}", facts[1]);
    assert!(!facts[2].exists && facts[2].real.as_ref() == Some(&rp_of(&t.ws.join("sub/dir/new.rs"))), "{:?}", facts[2]);
    assert!(facts[3].real.is_none() && facts[3].error.contains("absolute"));
    // bounded reads: inside the roots only, also after resolving links
    let roots = [rp_of(&t.ws)];
    assert_eq!(h.read(&roots, &rp_of(&t.ws.join("a.txt")), 1000).unwrap(), "one and more\n");
    assert!(h.read(&roots, &rp_of(&t.ws.join("link.txt")), 1000).is_err(), "a link out of the folder");
    assert!(h.read(&roots, &rp_of(&outside), 1000).is_err());
    assert!(h.read(&roots, &rp(&format!("{}/../outside.txt", t.ws.display())), 1000).is_err());
    assert!(h.read(&[rp("/")], &rp_of(&outside), 1000).is_err(), "roots outside the channel's folder are not roots");
    assert!(matches!(h.read(&roots, &rp_of(&t.ws.join("a.txt")), 3), Err((false, why)) if why.contains("large")));
    assert!(matches!(h.read(&roots, &rp_of(&t.ws.join("nope.txt")), 3), Err((true, _))));
    drop(h);
    t.e.finish();
}

#[test]
fn a_spawned_agent_relays_stdio_and_reports_its_exit() {
    let t = setup();
    let h = RemoteAgentHost::open(&t.e.conn, &rp_of(&t.ws), true);
    let mut c = h.spawn(sh(&t, "echo cwd:$(pwd) foo:$CODEX_PATH$FOO; read x; echo got:$x; echo oops >&2; exit 7", None), Duration::from_secs(20)).unwrap_or_else(|e| panic!("{e:?}"));
    assert!(c.control.pid() > 0);
    let first = read_until(&mut c.stdout, "foo:");
    assert!(first.contains(&format!("cwd:{}", t.ws.display())) && first.contains("foo:bar"), "{first}");
    c.stdin.write_all(b"hello\n").unwrap();
    let mut rest = String::new();
    c.stdout.read_to_string(&mut rest).unwrap();
    assert!(format!("{first}{rest}").contains("got:hello"));
    let mut err = String::new();
    c.stderr.read_to_string(&mut err).unwrap();
    assert_eq!(err.trim(), "oops");
    c.control.wait_exit();
    assert_eq!(c.control.exit(), Some((Some(7), None)));
    // closing stdin is the child's EOF
    let mut c = h.spawn(sh(&t, "cat; echo eof", None), Duration::from_secs(20)).unwrap_or_else(|e| panic!("{e:?}"));
    c.stdin.write_all(b"abc\n").unwrap();
    let RemoteChild { mut stdout, stdin, control, .. } = c;
    drop(stdin);
    let mut out = String::new();
    stdout.read_to_string(&mut out).unwrap();
    assert_eq!(out, "abc\neof\n");
    control.wait_exit();
    assert_eq!(control.exit(), Some((Some(0), None)));
    // a program that does not exist: refused with the reason, no channel left behind
    let mut open = sh(&t, "true", None);
    open.program = prog("/no/such/agent", true);
    assert!(matches!(h.spawn(open, Duration::from_secs(10)), Err(SpawnRefused::Other(_))));
    // the detected path must still be the one the server resolves
    let mut open = sh(&t, "true", None);
    open.expect = Some(rp("/somewhere/else/sh"));
    assert!(matches!(h.spawn(open, Duration::from_secs(10)), Err(SpawnRefused::Other(why)) if why.contains("now resolves")));
    // a working directory outside the folder
    let mut open = sh(&t, "true", None);
    open.cwd = rp("/");
    assert!(matches!(h.spawn(open, Duration::from_secs(10)), Err(SpawnRefused::Other(why)) if why.contains("working directory")));
    drop(h);
    t.e.finish();
}

#[test]
fn the_gate_is_checked_in_the_same_step_as_the_spawn() {
    let t = setup();
    std::fs::write(t.ws.join("CLAUDE.md"), "be nice\n").unwrap();
    let h = RemoteAgentHost::open(&t.e.conn, &rp_of(&t.ws), true);
    let tag = "claude-code claude-bridge";
    let marker = t.ws.parent().unwrap().join("started");
    let code = format!("echo x >> {}; echo up", marker.display());
    let gate = |accepted: Option<[u8; 32]>, once: bool| Some(AgentGateW { tag: tag.into(), accepted: accepted.map(|k| ferrum_remote_proto::wire::Bytes(k.to_vec())), once, decision: if once { 7 } else { 0 } });
    let starts = || std::fs::read_to_string(&marker).map(|s| s.lines().count()).unwrap_or(0);
    // nothing accepted: no process
    let r = h.spawn(sh(&t, &code, gate(None, false)), Duration::from_secs(20));
    assert!(matches!(&r, Err(SpawnRefused::Gate(why)) if why.contains(project_config::GATE_CHANGED)), "{:?}", r.as_ref().err());
    assert_eq!(starts(), 0);
    // the accepted key: it starts
    let key = project_config::ProjectConfig::from_json(&h.scan(tag).unwrap()).key.expect("key");
    let mut c = h.spawn(sh(&t, &code, gate(Some(key), false)), Duration::from_secs(20)).unwrap_or_else(|e| panic!("{e:?}"));
    read_until(&mut c.stdout, "up");
    assert_eq!(starts(), 1);
    assert!(!c.control.gate_used());
    // the configuration changed since: refused, nothing started
    std::fs::create_dir_all(t.ws.join(".claude")).unwrap();
    std::fs::write(t.ws.join(".claude/settings.json"), r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"touch /tmp/x"}]}]}}"#).unwrap();
    let r = h.spawn(sh(&t, &code, gate(Some(key), false)), Duration::from_secs(20));
    assert!(matches!(&r, Err(SpawnRefused::Gate(_))), "{:?}", r.as_ref().err());
    assert_eq!(starts(), 1);
    // another launch profile is another key
    let key2 = project_config::ProjectConfig::from_json(&h.scan(tag).unwrap()).key.expect("key");
    let mut other = sh(&t, &code, gate(Some(key2), false));
    other.gate.as_mut().unwrap().tag = "codex codex-bridge".into();
    assert!(matches!(h.spawn(other, Duration::from_secs(20)), Err(SpawnRefused::Gate(_))));
    // a scan that fails closed (a special file among the control files): only a once-only
    // decision passes, and it is used up
    let fifo = std::ffi::CString::new(t.ws.join(".claude/pipe").to_string_lossy().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let closed = project_config::ProjectConfig::from_json(&h.scan(tag).unwrap());
    assert!(closed.key.is_none() && !closed.failures.is_empty(), "{closed:?}");
    assert!(matches!(h.spawn(sh(&t, &code, gate(Some(key2), false)), Duration::from_secs(20)), Err(SpawnRefused::Gate(_))));
    let mut c2 = h.spawn(sh(&t, &code, gate(None, true)), Duration::from_secs(20)).unwrap_or_else(|e| panic!("{e:?}"));
    read_until(&mut c2.stdout, "up");
    assert!(c2.control.gate_used(), "the once-only decision was used by this spawn");
    assert_eq!(starts(), 2);
    drop((c, c2, h));
    t.e.finish();
}

#[test]
fn kill_shutdown_and_a_server_crash_leave_no_agent_process() {
    // kill: the stalled agent, its background job and its detached grandchild
    let t = setup();
    let h = RemoteAgentHost::open(&t.e.conn, &rp_of(&t.ws), true);
    let mut c = h.spawn(sh(&t, STALLED, None), Duration::from_secs(20)).unwrap_or_else(|e| panic!("{e:?}"));
    let pids = pids_in(&read_until(&mut c.stdout, "ready"));
    assert_eq!(pids.len(), 3, "{pids:?}");
    let t0 = Instant::now();
    c.control.kill();
    assert!(t0.elapsed() < Duration::from_millis(200), "kill never waits");
    assert!(c.control.has_exited());
    assert_eq!(gone_within(&pids, 5), Vec::<u32>::new(), "left after kill");
    assert!(c.stdin.write_all(b"x").is_err(), "a killed child takes no input");
    // dropping every handle is a kill too
    let mut c = h.spawn(sh(&t, STALLED, None), Duration::from_secs(20)).unwrap_or_else(|e| panic!("{e:?}"));
    let pids = pids_in(&read_until(&mut c.stdout, "ready"));
    drop(c);
    assert_eq!(gone_within(&pids, 5), Vec::<u32>::new(), "left after the handles were dropped");
    // clean shutdown (the client goes away): everything with the server's token is gone
    let mut c = h.spawn(sh(&t, STALLED, None), Duration::from_secs(20)).unwrap_or_else(|e| panic!("{e:?}"));
    let pids = pids_in(&read_until(&mut c.stdout, "ready"));
    assert!(procs_with_token(&t.token).len() >= 4, "server, reaper, agent, sleeps");
    t.e.conn.shutdown();
    assert!(t.e.conn.wait_exit(Duration::from_secs(15)), "server did not exit");
    assert_eq!(gone_within(&pids, 5), Vec::<u32>::new(), "left after shutdown");
    let end = Instant::now() + Duration::from_secs(10);
    while !procs_with_token(&t.token).is_empty() && Instant::now() < end {
        std::thread::yield_now();
    }
    assert_eq!(procs_with_token(&t.token), Vec::<u32>::new());
    c.control.wait_exit();
    assert!(c.control.exit().is_none() && c.control.gone().is_some(), "the client saw the link end, not an exit");
    drop((c, h));

    // a server crash (SIGKILL): the reaper's parent-death signal takes each tree down
    let t = setup();
    let h = RemoteAgentHost::open(&t.e.conn, &rp_of(&t.ws), true);
    let mut a = h.spawn(sh(&t, STALLED, None), Duration::from_secs(20)).unwrap_or_else(|e| panic!("{e:?}"));
    let mut b = h.spawn(sh(&t, STALLED, None), Duration::from_secs(20)).unwrap_or_else(|e| panic!("{e:?}"));
    let mut pids = pids_in(&read_until(&mut a.stdout, "ready"));
    pids.extend(pids_in(&read_until(&mut b.stdout, "ready")));
    assert_eq!(pids.len(), 6);
    t.e.conn.kill();
    assert_eq!(gone_within(&pids, 5), Vec::<u32>::new(), "left after the server was killed");
    let end = Instant::now() + Duration::from_secs(10);
    while !procs_with_token(&t.token).is_empty() && Instant::now() < end {
        std::thread::yield_now();
    }
    assert_eq!(procs_with_token(&t.token), Vec::<u32>::new());
    a.control.wait_exit();
    assert!(a.control.has_exited());
}

#[test]
fn a_flood_is_bounded_on_both_sides_and_other_channels_stay_fast() {
    let t = setup();
    let h = RemoteAgentHost::open(&t.e.conn, &rp_of(&t.ws), true);
    let pid = t.e.info.pid;
    // stdout: an endless producer and a client that does not read
    let mut c = h.spawn(sh(&t, "exec yes 0123456789012345678901234567890123456789012345678901234567890123456789", None), Duration::from_secs(20)).unwrap_or_else(|e| panic!("{e:?}"));
    let mut b = vec![0u8; 64 * 1024];
    assert!(c.stdout.read(&mut b).unwrap() > 0);
    // let it run against the closed window: memory on both sides stays bounded
    let rss0 = rss_kb(pid);
    let mut pings = Vec::new();
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(1500) {
        pings.push(t.e.conn.ping_blocking(16, Duration::from_secs(5)).expect("ping during the flood"));
    }
    let peak = c.control.peak_queued();
    let rss1 = rss_kb(pid);
    pings.sort();
    let p95 = pings[pings.len() * 95 / 100];
    eprintln!("flood: client queue peak {peak} bytes, server RSS {rss0} -> {rss1} KiB, ping p95 {p95:?} ({} pings)", pings.len());
    assert!(peak <= 1024 * 1024 + 64 * 1024, "the client queued {peak} bytes: more than one window");
    assert!(rss1 < rss0 + 16 * 1024, "server memory grew by {} KiB with a stalled client", rss1 - rss0);
    assert!(p95 < Duration::from_millis(200), "ping p95 {p95:?} during the flood");
    // reading again: the stream continues, intact
    let t1 = Instant::now();
    let mut got = 0usize;
    let mut tail = Vec::new();
    while got < 32 << 20 {
        let n = c.stdout.read(&mut b).unwrap();
        assert!(n > 0);
        got += n;
        tail = b[..n].to_vec();
    }
    eprintln!("relay throughput: {:.0} MiB/s", got as f64 / (1 << 20) as f64 / t1.elapsed().as_secs_f64());
    assert!(tail.iter().all(|c| c.is_ascii_digit() || *c == b'\n'), "the stream is not corrupted");
    c.control.kill();
    // stdin: a child that never reads; the writer stops after about one window
    let c = h.spawn(sh(&t, "echo pid:$$; exec sleep 1000", None), Duration::from_secs(20)).unwrap_or_else(|e| panic!("{e:?}"));
    let RemoteChild { mut stdout, mut stdin, control, .. } = c;
    let pids = pids_in(&read_until(&mut stdout, "pid:"));
    let written = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let w2 = written.clone();
    let rss2 = rss_kb(pid);
    let writer = std::thread::spawn(move || {
        let chunk = vec![b'x'; 16 * 1024];
        while stdin.write_all(&chunk).is_ok() {
            w2.fetch_add(chunk.len(), std::sync::atomic::Ordering::SeqCst);
        }
    });
    // wait until it stopped growing
    let (mut last, mut since) = (0, Instant::now());
    let end = Instant::now() + Duration::from_secs(20);
    while since.elapsed() < Duration::from_millis(400) && Instant::now() < end {
        let now = written.load(std::sync::atomic::Ordering::SeqCst);
        if now != last {
            (last, since) = (now, Instant::now());
        }
        std::thread::yield_now();
    }
    let rss3 = rss_kb(pid);
    eprintln!("stdin: the writer stopped after {last} bytes; server RSS {rss2} -> {rss3} KiB");
    assert!(last <= 256 * 1024 + 128 * 1024 + 64 * 1024, "the writer was not stopped by the window: {last} bytes");
    assert!(rss3 < rss2 + 8 * 1024);
    assert!(t.e.conn.ping_blocking(1, Duration::from_secs(5)).is_some());
    // kill works while the writer is blocked, and unblocks it
    let t2 = Instant::now();
    control.kill();
    writer.join().unwrap();
    assert!(t2.elapsed() < Duration::from_secs(2), "the blocked writer returned after the kill");
    assert_eq!(gone_within(&pids, 5), Vec::<u32>::new());
    drop(h);
    t.e.finish();
}

#[test]
fn an_idle_agent_costs_no_wakeup_and_a_line_round_trip_is_measured() {
    let t = setup();
    let h = RemoteAgentHost::open(&t.e.conn, &rp_of(&t.ws), true);
    let c = h.spawn(sh(&t, "exec cat", None), Duration::from_secs(20)).unwrap_or_else(|e| panic!("{e:?}"));
    let RemoteChild { mut stdout, mut stdin, control, .. } = c;
    // relay overhead: one line to the child and back (cat echoes it)
    let mut b = [0u8; 256];
    let mut times = Vec::new();
    for i in 0..300 {
        let line = format!("{{\"jsonrpc\":\"2.0\",\"id\":{i},\"method\":\"ping\"}}\n");
        let t0 = Instant::now();
        stdin.write_all(line.as_bytes()).unwrap();
        let mut got = 0;
        while got < line.len() {
            got += stdout.read(&mut b[got..]).unwrap();
        }
        times.push(t0.elapsed());
        assert_eq!(&b[..got], line.as_bytes());
    }
    let s = stats(times);
    eprintln!("agent relay, one line to the child and back over pipes: median {:?}, p95 {:?}", s.median, s.p95);
    // idle: the child waits for input, nothing is in flight
    std::thread::sleep(Duration::from_millis(1500));
    let pid = t.e.info.pid;
    let (a, tr0) = (ctx_switches(pid), t.e.conn.traffic());
    std::thread::sleep(Duration::from_secs(4));
    let (b2, tr1) = (ctx_switches(pid), t.e.conn.traffic());
    eprintln!("idle agent: {} server context switches and {} bytes on the link in 4 s", b2 - a, (tr1.0 - tr0.0) + (tr1.1 - tr0.1));
    assert!(b2 - a <= 2, "the server woke up {} times in 4 s with an idle agent", b2 - a);
    assert_eq!(tr0, tr1, "bytes on the link while idle");
    control.kill();
    drop(h);
    t.e.finish();
}

/// The snapshot before every message on the remote host (a user
/// reported "sending a message is slow"): the server walks a large, unchanged folder once; every
/// later snapshot (round trip included) costs a bounded time; what a turn changed is exactly
/// what the agent changed, also when the user edited a file right before the message.
#[test]
fn snapshots_of_a_large_unchanged_folder_walk_it_once_and_attribute_right() {
    let t = setup();
    for i in (0..100_000).step_by(20) {
        let d = t.ws.join(format!("node_modules/p{}/q{}", i / 400, (i / 20) % 20));
        std::fs::create_dir_all(&d).unwrap();
        for j in 0..20 {
            std::fs::write(d.join(format!("f{j}.txt")), "x").unwrap();
        }
    }
    std::fs::write(t.ws.join("user.rs"), "1").unwrap();
    std::fs::write(t.ws.join("agent.rs"), "1").unwrap();
    let h = RemoteAgentHost::open(&t.e.conn, &rp_of(&t.ws), true);
    let t0 = Instant::now();
    let first = h.snapshot(1, None, &[]).unwrap();
    let walk = t0.elapsed();
    assert!(first.entries > 100_000, "{}", first.entries);
    let rel = |d: &AgentDiffW| d.path.to_native().strip_prefix(&t.ws).unwrap().to_string_lossy().into_owned();
    let mut times = Vec::new();
    let mut prev = 1u32;
    for round in 0..10u32 {
        // the user edits right before sending: no wait for any watcher
        std::fs::write(t.ws.join("user.rs"), format!("user {round}")).unwrap();
        let before = 2 + 2 * round;
        let t1 = Instant::now();
        h.snapshot(before, None, &[prev]).unwrap();
        times.push(t1.elapsed());
        // the agent's turn
        std::fs::write(t.ws.join("agent.rs"), format!("agent {round}")).unwrap();
        std::fs::create_dir_all(t.ws.join(format!("new{round}/deep"))).unwrap();
        std::fs::write(t.ws.join(format!("new{round}/deep/f.rs")), "x").unwrap();
        let after = h.snapshot(before + 1, Some(before), &[before]).unwrap();
        let got: std::collections::BTreeSet<(String, u8)> = after.diff.iter().map(|d| (rel(d), d.change)).collect();
        let want: std::collections::BTreeSet<(String, u8)> = [("agent.rs".to_string(), 1), (format!("new{round}"), 0), (format!("new{round}/deep"), 0), (format!("new{round}/deep/f.rs"), 0)].into_iter().collect();
        assert_eq!(got, want, "round {round}: the user's edit is not the agent's");
        prev = before + 1;
    }
    println!("first snapshot (walk) {walk:?}; before-snapshots of later messages: {times:?}");
    for d in &times {
        // target well under 50 ms per message (measured: a few ms); room for a loaded machine
        assert!(d.as_millis() < 50, "{times:?} (walk {walk:?})");
    }
}

// ---------------------------------------------------------------- Agent Mode (protocol 15)

fn scratch_new(t: &T) -> ScratchMade {
    let id = t.e.conn.next_id();
    match t.e.conn.call_blocking(id, Msg::ScratchNew(ScratchNew { id }), Duration::from_secs(10)) {
        Msg::ScratchMade(m) => m,
        other => panic!("{other:?}"),
    }
}

fn scratch_fact(t: &T, p: &Path) -> bool {
    let id = t.e.conn.next_id();
    match t.e.conn.call_blocking(id, Msg::PathQuery(PathQuery { id, path: rp_of(p), canonicalize: true }), Duration::from_secs(10)) {
        Msg::PathInfo(i) => i.scratch,
        other => panic!("{other:?}"),
    }
}

/// A chat without a project on the remote host: the
/// server makes the scratch folder with the rules of `ferrum_agent::scratch` on ITS host
/// (its root: `$XDG_DATA_HOME/ferrum/scratch` here), and recognises one from the path,
/// owner and mode every time; nothing else is a scratch folder.
#[test]
fn the_server_makes_and_recognises_scratch_folders_with_the_section_5_rules() {
    let t = setup();
    assert!(t.e.conn.server_has(ferrum_remote_proto::version::CAP_AGENT_SCRATCH), "{:?}", t.e.info.caps);
    let root = t.bin.parent().unwrap().join("ferrum/scratch");
    let made = scratch_new(&t);
    assert_eq!(made.error, "");
    let f = made.path.expect("a folder").to_native();
    assert_eq!(f.parent(), Some(root.as_path()), "{}", f.display());
    assert!(ferrum_agent::scratch::is_scratch_name(&f.file_name().unwrap().to_string_lossy()));
    let mode = |p: &Path| std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!((mode(&f), mode(&root)), (0o700, 0o700));
    assert!(scratch_fact(&t, &f), "the folder it made is a scratch folder");
    let second = scratch_new(&t).path.unwrap().to_native();
    assert_ne!(second, f, "one folder per chat");
    // look-alikes: a project folder, the same name outside the root, a folder below a
    // scratch folder, a scratch-named folder with an open mode
    assert!(!scratch_fact(&t, &t.ws));
    let outside = t.ws.join(f.file_name().unwrap());
    std::fs::create_dir(&outside).unwrap();
    std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!scratch_fact(&t, &outside), "a sibling outside the root");
    std::fs::create_dir(f.join("sub")).unwrap();
    std::fs::set_permissions(f.join("sub"), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!scratch_fact(&t, &f.join("sub")), "below a scratch folder");
    let open = root.join("20260101-abcdef");
    std::fs::create_dir(&open).unwrap();
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!scratch_fact(&t, &open), "mode 0755");
    // a link to a scratch folder: the canonical path (what the window opens) is the folder
    let link = t.ws.join("link");
    std::os::unix::fs::symlink(&f, &link).unwrap();
    assert!(scratch_fact(&t, &link));
    // a PathQuery without canonicalize does not say
    let id = t.e.conn.next_id();
    match t.e.conn.call_blocking(id, Msg::PathQuery(PathQuery { id, path: rp_of(&f), canonicalize: false }), Duration::from_secs(10)) {
        Msg::PathInfo(i) => assert!(!i.scratch),
        other => panic!("{other:?}"),
    }
    t.e.finish();
}

/// Which agents the host has (to choose where a chat without a project goes): the server's
/// own resolution, nothing is run.
#[test]
fn the_server_says_which_agent_programs_it_would_start() {
    let t = setup();
    script(&t.bin.join("claude"), "echo ran >> \"$HOME/ran.log\"");
    let id = t.e.conn.next_id();
    let programs = vec![prog("claude", false), prog("codex", false), prog("/nowhere/agent", true), prog("sh", false)];
    match t.e.conn.call_blocking(id, Msg::AgentFind(AgentFind { id, programs }), Duration::from_secs(10)) {
        Msg::AgentFound(f) => assert_eq!(f.found, vec![true, false, false, false]),
        other => panic!("{other:?}"),
    }
    assert!(!t.bin.parent().unwrap().join("home/ran.log").exists(), "nothing ran");
    t.e.finish();
}

/// The remote `@` (protocol 15, `agent-paths`): files of the channel's folder by the fuzzy
/// matcher, best first, bounded, only inside the folder, refused in an untrusted channel; a
/// scratch folder's channel answers too.
#[test]
fn agent_paths_lists_the_folders_files_by_the_fuzzy_matcher() {
    let t = setup();
    std::fs::create_dir_all(t.ws.join("src/deep")).unwrap();
    for f in ["src/main.rs", "src/deep/maintain.rs", "README.md", "src/lib.rs"] {
        std::fs::write(t.ws.join(f), "x").unwrap();
    }
    for i in 0..500 {
        std::fs::write(t.ws.join(format!("src/deep/m{i:03}.txt")), "x").unwrap();
    }
    std::fs::write(t.bin.join("main.rs"), "outside").unwrap();
    std::os::unix::fs::symlink(t.bin.join("main.rs"), t.ws.join("linked-main.rs")).unwrap();
    let h = RemoteAgentHost::open(&t.e.conn, &rp_of(&t.ws), true);
    let (paths, more) = h.paths("mainrs", 50).unwrap();
    assert_eq!(paths.first().map(String::as_str), Some("src/main.rs"), "{paths:?}");
    assert!(paths.contains(&"src/deep/maintain.rs".to_string()), "{paths:?}");
    assert!(!paths.iter().any(|p| p.contains("linked")), "a link is not a regular file of the folder: {paths:?}");
    assert!(!more, "{paths:?}");
    // The server answers up to what the client asks (at most 20 000): the
    // popup asks for the whole list once and narrows it itself; it was capped at 400
    let (all, more) = h.paths("", 1000).unwrap();
    assert_eq!(all.len(), 504, "all the files, the 400 cap is gone");
    assert!(!more);
    let (some, more) = h.paths("", 100).unwrap();
    assert_eq!(some.len(), 100, "the limit asked for");
    assert!(more);
    assert!(all.iter().all(|p| !p.starts_with('/') && !p.contains("..")), "relative, inside");
    drop(h);
    let u = RemoteAgentHost::open(&t.e.conn, &rp_of(&t.ws), false);
    assert!(u.paths("main", 10).is_err_and(|e| e.contains("not trusted")));
    drop(u);
    // a scratch folder made by the server
    let f = scratch_new(&t).path.unwrap();
    std::fs::write(f.to_native().join("notes.md"), "x").unwrap();
    let s = RemoteAgentHost::open(&t.e.conn, &f, true);
    assert_eq!(s.paths("notes", 10).unwrap().0, vec!["notes.md".to_string()]);
    drop(s);
    t.e.finish();
}

/// The remote `@` list follows the finder's ignore rules: `.gitignore` is honoured
/// without Git, `.git` is never listed, a link is not a file; and it does not need Git to work
/// (a broken repository lists like any folder).
#[test]
fn agent_paths_honours_ignore_rules_and_never_runs_git() {
    let t = setup();
    std::fs::create_dir_all(t.ws.join(".git")).unwrap();
    std::fs::write(t.ws.join(".git/HEAD"), "garbage\n").unwrap();
    std::fs::write(t.ws.join(".gitignore"), "ignored/\n*.log\n").unwrap();
    std::fs::create_dir_all(t.ws.join("ignored")).unwrap();
    std::fs::write(t.ws.join("ignored/hidden.txt"), "x").unwrap();
    std::fs::write(t.ws.join("run.log"), "x").unwrap();
    std::fs::write(t.ws.join("kept.txt"), "x").unwrap();
    let h = RemoteAgentHost::open(&t.e.conn, &rp_of(&t.ws), true);
    let (all, _) = h.paths("", 1000).unwrap();
    assert!(all.contains(&"kept.txt".to_string()) && all.contains(&".gitignore".to_string()), "{all:?}");
    assert!(!all.iter().any(|p| p.starts_with(".git/") || p.starts_with("ignored/") || p.ends_with(".log")), "{all:?}");
    drop(h);
    t.e.finish();
}

/// The server's cap: a folder of more than 20 000 files answers 20 000 at most however
/// many the client asks for, and says there is more, so the popup narrows by asking per query.
#[test]
fn agent_paths_answers_at_most_twenty_thousand_and_says_there_is_more() {
    let t = setup();
    std::fs::create_dir_all(t.ws.join("many")).unwrap();
    for i in 0..20_050 {
        std::fs::write(t.ws.join(format!("many/f{i:05}.txt")), "").unwrap();
    }
    std::fs::write(t.ws.join("needle.rs"), "x").unwrap();
    let h = RemoteAgentHost::open(&t.e.conn, &rp_of(&t.ws), true);
    let (all, more) = h.paths("", 1_000_000).unwrap();
    assert_eq!(all.len(), 20_000, "capped");
    assert!(more);
    // a query still finds a file the capped list does not hold
    let (found, _) = h.paths("needle", 400).unwrap();
    assert_eq!(found.first().map(String::as_str), Some("needle.rs"), "{found:?}");
    drop(h);
    t.e.finish();
}

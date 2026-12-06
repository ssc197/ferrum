//! Manual end-to-end tests against the REAL agents (ignored by default: they need the
//! adapters installed, the user signed in, and they spend a little quota).
//!
//! ```sh
//! FERRUM_REAL_CLAUDE_ACP=/path/to/claude-agent-acp/dist/index.js \
//! FERRUM_REAL_CODEX_ACP=/path/to/codex-acp/dist/index.js \
//!   cargo test -p ferrum-agent --test real_agents -- --ignored --nocapture --test-threads 1
//! ```
//! A `.js` entry is run with `node` (resolved on PATH, outside the workspace); otherwise
//! the registry's detection is used (the adapter on PATH). The agent's own CLI is passed
//! the way the registry does (`CLAUDE_CODE_EXECUTABLE`, `CODEX_PATH`): the existing login
//! is used, Ferrum never sees a credential.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::{Harness, Opts};
use ferrum_agent::activity::Kind;
use ferrum_agent::registry::{self, AgentEntry};
use ferrum_agent::runtime::{Choice, Purpose, RuntimeEvent};
use ferrum_agent::transport::SpawnSpec;
use ferrum_text::oplog::{AgentId, Author, EditContext};
use serde_json::json;

/// The ACP entries (Codex through its Node adapter: the built-in bridge has its own tests,
/// `codex_bridge.rs` / `codex_live.rs`).
fn entry(id: &str) -> AgentEntry {
    registry::with_codex_transport(registry::builtin(), Some("acp-adapter")).into_iter().find(|e| e.id == id).unwrap()
}

fn spec_for(id: &str, env: &str, root: &Path) -> Option<SpawnSpec> {
    let e = entry(id);
    let roots = vec![root.to_path_buf()];
    let resolve = |c: &str, r: &[PathBuf]| registry::resolve_program(c, r);
    let mut spec = match std::env::var(env) {
        Ok(p) if p.ends_with(".js") => {
            let node = std::env::var("FERRUM_REAL_NODE").map(PathBuf::from).or_else(|_| resolve("node", &roots)).ok()?;
            let mut s = registry::spawn_spec(&e, node, root, &roots, &resolve).ok()?;
            s.args = vec![p.into()];
            s
        }
        Ok(p) => registry::spawn_spec(&e, PathBuf::from(p), root, &roots, &resolve).ok()?,
        Err(_) => match registry::detect(&e, &roots, &resolve, &registry::StdRunner).installed {
            registry::Installed::Yes { program } => registry::spawn_spec(&e, program, root, &roots, &resolve).ok()?,
            _ => return None,
        },
    };
    spec.cwd = root.to_path_buf();
    Some(spec)
}

fn start(id: &str, env: &str, files: Vec<(&'static str, String)>) -> Option<Harness> {
    let e = entry(id);
    let found = std::cell::Cell::new(true);
    let h = Harness::start_with(
        json!({}),
        Opts {
            files,
            runtime: Some(Box::new(move |r| {
                r.preferred_mode = std::env::var("FERRUM_REAL_MODE").ok().or_else(|| e.quirks.preferred_mode.clone());
                r.uses_client_fs = e.quirks.uses_client_fs;
                r.agent_name = e.display_name.clone();
            })),
            ..Default::default()
        },
        |root, _| match spec_for(id, env, root) {
            Some(s) => s,
            None => {
                found.set(false);
                SpawnSpec { program: "/bin/false".into(), args: vec![], env: Default::default(), cwd: root.to_path_buf(), target: ferrum_agent::transport::SpawnTarget::Local, reaper: None, chosen_modes: Vec::new() }
            }
        },
    );
    if !found.get() {
        eprintln!("{id}: adapter not found (set {env}); skipping");
        return None;
    }
    Some(h)
}

/// Ask for a one-line change, approve the agent's edit permission, attribute the disk
/// change the way the app will, and check what happened.
fn one_line_change(id: &str, env: &str) {
    let Some(mut h) = start(id, env, vec![("a.txt", "hello world\n".into())]) else { return };
    let t0 = Instant::now();
    let sid = h.session();
    eprintln!("{id}: ready + session in {:?}, mode {:?}", t0.elapsed(), h.rt.session(&sid).unwrap().mode);
    let want = std::env::var("FERRUM_REAL_MODE").ok().or_else(|| entry(id).quirks.preferred_mode.clone());
    assert_eq!(h.rt.session(&sid).unwrap().mode, want, "the session is in the mode Ferrum selected");
    let a = h.path("a.txt");
    h.host.open(&a);
    let t = h.rt
        .prompt(&sid, "In the file a.txt in the current directory, replace the word `world` with `Ferrum`. Change nothing else and keep your answer to one short sentence.")
        .unwrap();
    let started = Instant::now();
    let group = h.rt.turn(t).unwrap().group;
    let mut prompts_seen = 0;
    let mut disk_at_prompt = None;
    let mut attributed = false;
    let end = Instant::now() + Duration::from_secs(240);
    loop {
        assert!(Instant::now() < end, "timed out; events: {:#?}", h.events);
        let evs = h.rt.poll_blocking(&mut h.host, Duration::from_millis(200));
        for ev in evs {
            match ev {
                RuntimeEvent::PermissionNeeded(p) => {
                    prompts_seen += 1;
                    eprintln!("{id}: permission after {:?}: {}\n  facts: {:?}\n  claims: {:?}\n  options: {:?}", started.elapsed(), p.title, p.facts, p.claims, p.options.iter().map(|o| &o.label).collect::<Vec<_>>());
                    disk_at_prompt.get_or_insert_with(|| std::fs::read_to_string(&a).unwrap());
                    let allow = p.options.iter().position(|o| matches!(&o.choice, Choice::Agent { kind: ferrum_agent::protocol::PermissionKind::AllowOnce, .. }) || o.choice == Choice::AllowOnce);
                    let execute = p.title.contains("run a command");
                    let pick = if execute { p.default_option } else { allow.unwrap_or(p.default_option) };
                    h.rt.answer(p.id, &p.options[pick].choice.clone(), None, &mut h.host);
                }
                other => h.events.push(other),
            }
        }
        if !attributed && std::fs::read_to_string(&a).unwrap() != "hello world\n" {
            // the app's watcher saw the agent's own write: attribute and reload
            let ctx = h.rt.attribute_disk_change(&a);
            eprintln!("{id}: disk changed after {:?}; attributed to {ctx:?}", started.elapsed());
            let ctx = match ctx {
                Some((agent, g, _)) => EditContext::new(Author::Agent(agent), g),
                None => EditContext::default(),
            };
            h.host.reload_from_disk(&a, ctx);
            attributed = true;
        }
        if let Some(i) = h.events.iter().position(|e| matches!(e, RuntimeEvent::TurnEnded { .. })) {
            let e = h.events.remove(i);
            eprintln!("{id}: turn ended after {:?}: {e:?}", started.elapsed());
            break;
        }
    }
    let text = h.agent_text(&sid);
    eprintln!("{id}: agent said: {text}");
    let disk = std::fs::read_to_string(&a).unwrap();
    eprintln!("{id}: disk now {disk:?}; prompts {prompts_seen}; disk when first asked {disk_at_prompt:?}");
    let claimed: Vec<_> = h.rt.activity().turn_entries(t).filter_map(|e| match &e.kind {
        Kind::Tool { tool_kind, title, .. } => Some(format!("{:?} {title} [{:?}]", tool_kind, e.status)),
        _ => None,
    }).collect();
    eprintln!("{id}: tool calls: {claimed:?}");
    let observed = h.rt.activity().turn_entries(t).filter(|e| e.provenance != ferrum_agent::activity::Provenance::Claimed).count();
    eprintln!("{id}: observed (editor-mediated) entries: {observed}");
    assert_eq!(disk, "hello Ferrum\n");
    let mode = h.rt.session(&sid).unwrap().mode.clone().unwrap_or_default();
    if entry(id).quirks.unattended_modes.contains(&mode) {
        eprintln!("{id}: mode {mode} edits without asking: no prompt expected ({prompts_seen} seen)");
    } else {
        assert!(prompts_seen >= 1, "in mode {mode} the edit is asked for first");
        assert_eq!(disk_at_prompt.as_deref(), Some("hello world\n"), "nothing changed on disk before the user allowed it");
    }
    let b = h.host.buf(&a);
    let r = b.ranges_of_group(group);
    assert!(!r.is_empty(), "the reloaded change is attributed to the agent's turn group");
    assert_eq!(b.attribution_at(b.text().find("Ferrum").unwrap()).and_then(|x| x.author()), Some(Author::Agent(AgentId(7))));
}

#[test]
#[ignore]
fn claude_code_one_line_change() {
    one_line_change("claude-code", "FERRUM_REAL_CLAUDE_ACP");
}

#[test]
#[ignore]
fn codex_one_line_change() {
    one_line_change("codex", "FERRUM_REAL_CODEX_ACP");
}

/// Inline edit through an agent session: time to first token and total, a few tiny prompts.
fn inline_latency(id: &str, env: &str, config: &[(&str, &str)]) {
    let code = "fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n";
    let Some(mut h) = start(id, env, vec![("lib.rs", code.into())]) else { return };
    h.ready();
    let root = h.root.clone();
    let t0 = Instant::now();
    h.rt.new_session(&root, Purpose::InlineEdit).unwrap();
    let sid = match h.until("session", Duration::from_secs(60), |e| matches!(e, RuntimeEvent::SessionReady { .. } | RuntimeEvent::SessionFailed { .. })) {
        RuntimeEvent::SessionReady { session, .. } => session, // (the session's events name their extras)
        other => panic!("{other:?}"),
    };
    eprintln!("{id}: inline session in {:?}", t0.elapsed());
    for (k, v) in config {
        h.rt.set_config_option(&sid, k, v);
    }
    let _ = h.rt.poll_blocking(&mut h.host, Duration::from_millis(500));
    let instructions = ["rename the parameters to x and y", "make it return a + b + 1", "add a doc comment"];
    for instr in instructions {
        let prompt = ferrum_agent::inline_edit::build_prompt(&ferrum_agent::inline_edit::InlineRequest {
            path: "lib.rs",
            language: "rust",
            text: code,
            selection: 0..code.len(),
            instruction: instr,
        })
        .unwrap();
        let start = Instant::now();
        let t = h.rt.prompt(&sid, &prompt).unwrap();
        let mut first = None;
        loop {
            let evs = h.rt.poll_blocking(&mut h.host, Duration::from_millis(20));
            if first.is_none() && h.rt.activity().turn_entries(t).any(|e| matches!(e.kind, Kind::Message { thought: false, chars } if chars > 0)) {
                first = Some(start.elapsed());
            }
            let mut done = false;
            for e in evs {
                match e {
                    RuntimeEvent::TurnEnded { .. } => done = true,
                    RuntimeEvent::PermissionNeeded(p) => panic!("inline sessions answer tool requests themselves: {p:?}"),
                    _ => {}
                }
            }
            if done {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(120), "inline edit took too long");
        }
        let total = start.elapsed();
        let reply = h.rt.session(&sid).unwrap().transcript.iter().rev().find_map(|x| match x {
            ferrum_agent::runtime::TranscriptItem::Agent { text, .. } => Some(text.clone()),
            _ => None,
        }).unwrap_or_default();
        let rep = ferrum_agent::inline_edit::extract_replacement(&reply);
        eprintln!("LATENCY {id} [{instr}]: first token {first:?}, total {total:?}, replacement parsed: {}", rep.is_some());
        if let Some(r) = rep {
            eprintln!("  -> {}", r.replace('\n', "\\n"));
        }
    }
}

#[test]
#[ignore]
fn claude_code_inline_edit_latency() {
    inline_latency("claude-code", "FERRUM_REAL_CLAUDE_ACP", &[("model", "haiku")]);
}

#[test]
#[ignore]
fn codex_inline_edit_latency() {
    inline_latency("codex", "FERRUM_REAL_CODEX_ACP", &[("model", "gpt-5.6-luna"), ("reasoning_effort", "low")]);
}

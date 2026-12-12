//! One unattended run of a routine: a headless agent session in the routine's folder, in
//! the routine's mode, through the same machinery as a chat (registry spawn spec, the
//! built-in bridge, the ACP client and runtime, the policy), with these rules:
//!
//! 1. **Trust**: never in a folder that is not trusted (checked by the caller from the
//!    trust store and passed in; the run refuses `trusted == false`).
//! 2. **Mode**: only a mode of [`super::unattended_modes`] (never Ask, never a bypass mode);
//!    the prompt is sent only after the agent REPORTS that mode for the session.
//! 3. **The gate**: a fresh project-configuration scan before the spawn; it passes only when
//!    there is nothing to show or the scan's key is the one the user accepted for this
//!    folder (the same decision file the chat's dialog writes). Otherwise the run does not
//!    start: [`RunStatus::NeedsApproval`]. The Claude bridge checks the gate again before
//!    every `claude` it starts.
//! 4. **Permissions**: every permission request is answered DENY (the runtime's Deny, never
//!    an allow option) and recorded ("needed permission for ..."); a question
//!    (AskUserQuestion) is declined and recorded. Nothing is allowed beyond the mode.
//! 5. **Bounded**: a deadline (default 2 hours), then the turn is cancelled and the agent
//!    stopped.
//!
//! What it changed is found by comparing bounded folder snapshots before and after
//! (`manifest`), with the text before (a bounded cache of the folder's small text files
//! taken before the run) and after, for Review.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ferrum_text::oplog::AgentId;

use super::store::{FileContent, FileSummary, RunStatus};
use super::{AgentKind, Routine, Where};
use crate::bridge::{BridgeKind, BridgeOptions};
use crate::connection::{AgentConnection, ConnectionConfig};
use crate::host::{ApprovedCommand, Host, HostError, HostRead, HostTerminal, HostWrite, HostWriteOutcome, ReadSource, TermExit, TermOutput};
use crate::policy::{Policy, PolicyConfig, StdFs};
use crate::project_config::{self, LaunchProfile, SpawnGate};
use crate::runtime::{AgentRuntime, Choice, Purpose, RuntimeConfig, RuntimeEvent, TranscriptItem};
use crate::transport::SpawnSpec;

/// The words of the not-started state.
pub const NEEDS_APPROVAL: &str = "Waiting for your approval of this folder's agent configuration";

pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(2 * 3600);
/// Text files cached before a run (for the text before in Review).
const CACHE_FILE_MAX: u64 = 1 << 20;
const CACHE_TOTAL_MAX: u64 = 32 << 20;

/// Everything one run needs (the caller resolved the program and read the user's state).
pub struct RunSpec {
    pub routine: Routine,
    /// The folder (canonical, on this host).
    pub root: PathBuf,
    pub trusted: bool,
    /// The agent process as the registry would start it (program resolved by Ferrum's
    /// program policy; Linux: through the reaper).
    pub spawn: SpawnSpec,
    pub bridge: BridgeKind,
    /// Claude bridge options (limits, MCP and settings documents); the mode is set here.
    pub options: BridgeOptions,
    /// The gate's launch profile (identical to the chat's for this agent and folder).
    pub profile: LaunchProfile,
    /// The decision the user accepted for this folder (hex SHA-256 key), if any.
    pub accepted: Option<String>,
    pub policy: PolicyConfig,
    pub deadline: Duration,
}

/// The result, written into the run record by the caller.
#[derive(Clone, Debug, Default)]
pub struct RunOutcome {
    pub status: Option<RunStatus>,
    pub reason: Option<String>,
    pub transcript: String,
    pub denied: Vec<String>,
    pub files: Vec<FileSummary>,
    pub contents: Vec<FileContent>,
    pub usage: Option<(u64, u64)>,
    pub cloud_task: Option<String>,
}

impl RunOutcome {
    fn fail(reason: impl Into<String>) -> RunOutcome {
        let reason = reason.into();
        RunOutcome { status: Some(RunStatus::Failed), transcript: format!("Not run: {reason}\n"), reason: Some(reason), ..Default::default() }
    }
}

/// Check the gate: `Ok(key)` passes (the key to accept for the bridge's own spawns).
pub fn gate(root: &Path, profile: &LaunchProfile, accepted: Option<&str>) -> Result<Option<[u8; 32]>, String> {
    let cfg = project_config::scan_with(root, profile, project_config::MAX_WALK, project_config::MAX_TIME);
    if cfg.is_empty() {
        return Ok(cfg.key);
    }
    match (cfg.key_hex(), accepted) {
        (Some(k), Some(a)) if k == a => Ok(cfg.key),
        _ => Err(NEEDS_APPROVAL.to_string()),
    }
}

/// The host of an unattended run: reads from disk; nothing is written or run through it
/// (every editor-side write or command asks, and every ask is denied).
struct DiskHost;

impl Host for DiskHost {
    fn read_text(&mut self, path: &Path) -> Result<HostRead, HostError> {
        let bytes = std::fs::read(path).map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { HostError::NotFound(path.display().to_string()) } else { HostError::Io(e.to_string()) })?;
        let text = String::from_utf8(bytes).map_err(|_| HostError::NotText(path.display().to_string()))?;
        Ok(HostRead { text, source: ReadSource::Disk, version: None })
    }
    fn write_text(&mut self, w: HostWrite) -> Result<HostWriteOutcome, HostError> {
        Err(HostError::ReadOnly(format!("{}: an unattended run does not write through the editor", w.path.display())))
    }
    fn doc_version(&self, _path: &Path) -> Option<u64> {
        None
    }
    fn unsaved_agent_documents(&self, _agent: AgentId) -> Vec<PathBuf> {
        Vec::new()
    }
    fn terminal_create(&mut self, _cmd: &ApprovedCommand) -> Result<HostTerminal, HostError> {
        Err(HostError::ReadOnly("an unattended run runs no commands for the agent".into()))
    }
    fn terminal_output(&mut self, _t: HostTerminal) -> Result<TermOutput, HostError> {
        Err(HostError::NotFound("terminal".into()))
    }
    fn terminal_exit(&mut self, _t: HostTerminal) -> Option<TermExit> {
        None
    }
    fn terminal_kill(&mut self, _t: HostTerminal) -> Result<(), HostError> {
        Ok(())
    }
    fn terminal_release(&mut self, _t: HostTerminal) -> Result<(), HostError> {
        Ok(())
    }
}

/// Text of the folder's small files before the run (bounded).
fn cache_texts(root: &Path, m: &crate::manifest::Manifest) -> HashMap<PathBuf, String> {
    let mut out = HashMap::new();
    let mut total = 0u64;
    let mut paths: Vec<(&PathBuf, &crate::manifest::Stamp)> = m.entries.iter().filter(|(_, s)| s.kind == 'f' && s.len <= CACHE_FILE_MAX).collect();
    paths.sort_by_key(|(p, _)| p.components().count());
    for (p, s) in paths {
        let rel = p.strip_prefix(root).unwrap_or(p);
        if rel.components().any(|c| c.as_os_str() == ".git" || c.as_os_str() == "node_modules" || c.as_os_str() == "target") {
            continue;
        }
        if total + s.len > CACHE_TOTAL_MAX {
            break;
        }
        if let Ok(t) = std::fs::read(p)
            && let Ok(t) = String::from_utf8(t)
        {
            total += t.len() as u64;
            out.insert(p.clone(), t);
        }
    }
    out
}

fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/")
}

/// The changes between two snapshots, with their text (bounded by `store::CHANGES_MAX_BYTES`).
fn changes(root: &Path, before: &crate::manifest::Manifest, after: &crate::manifest::Manifest, cache: &HashMap<PathBuf, String>) -> (Vec<FileSummary>, Vec<FileContent>) {
    let mut sums = Vec::new();
    let mut contents = Vec::new();
    let mut budget = super::store::CHANGES_MAX_BYTES;
    for d in crate::manifest::diff(root, before, after) {
        let kind_dir = d.after.as_ref().is_some_and(|s| s.kind == 'd') || before.entries.get(&d.path).is_some_and(|s| s.kind == 'd');
        if kind_dir {
            continue;
        }
        let r = rel(root, &d.path);
        if r.starts_with(".git/") {
            // Git's own bookkeeping (index, objects) is not a change to review
            if d.dangerous.is_none() {
                continue;
            }
        }
        sums.push(FileSummary { path: r.clone(), kind: d.change.as_str().into() });
        let before_text = cache.get(&d.path).cloned();
        let after_text = if d.change == crate::manifest::Change::Deleted {
            None
        } else {
            std::fs::metadata(&d.path).ok().filter(|m| m.is_file() && m.len() <= CACHE_FILE_MAX).and_then(|_| std::fs::read(&d.path).ok()).and_then(|b| String::from_utf8(b).ok())
        };
        let size = before_text.as_ref().map_or(0, String::len) + after_text.as_ref().map_or(0, String::len);
        let omitted = if d.change != crate::manifest::Change::Deleted && after_text.is_none() {
            Some("not text, or larger than 1 MiB".to_string())
        } else if d.change != crate::manifest::Change::Created && before_text.is_none() {
            Some("the text before the run was not kept (large or not text)".to_string())
        } else if size > budget {
            Some("the run changed more text than Ferrum keeps for Review".to_string())
        } else {
            None
        };
        if omitted.is_none() {
            budget -= size;
            contents.push(FileContent { path: r, before: before_text, after: after_text, omitted: None });
        } else {
            contents.push(FileContent { path: r, before: None, after: None, omitted });
        }
    }
    (sums, contents)
}

/// The transcript of a session as Markdown (what the run's editor tab shows).
pub fn transcript_md(r: &Routine, rt: &AgentRuntime, sid: &str, denied: &[String]) -> String {
    let mut s = String::new();
    let Some(sess) = rt.session(sid) else { return s };
    for it in &sess.transcript {
        match it {
            TranscriptItem::User(t) => s.push_str(&format!("## Prompt\n\n{t}\n\n## {}\n\n", r.agent.name())),
            TranscriptItem::Agent { text, .. } => {
                s.push_str(text);
                s.push_str("\n\n");
            }
            TranscriptItem::Thought { text, .. } => s.push_str(&format!("> {}\n\n", text.replace('\n', "\n> "))),
            TranscriptItem::Tool(id) => {
                let t = sess.tool_calls.get(id);
                let title = t.and_then(|t| t.title.clone()).or_else(|| t.and_then(|t| t.name.clone())).unwrap_or_else(|| id.clone());
                let status = t.and_then(|t| t.status.clone()).map(|st| format!(" ({st:?})").to_lowercase()).unwrap_or_default();
                s.push_str(&format!("- Tool: {}{status}\n\n", crate::policy::reveal(&title)));
            }
        }
    }
    if !denied.is_empty() {
        s.push_str("## Denied during the run\n\n");
        for d in denied {
            s.push_str(&format!("- {d}\n"));
        }
    }
    s
}

/// Run `spec` now (blocking: a background thread or the `--run-routine` process).
pub fn run(mut spec: RunSpec, cancel: &AtomicBool) -> RunOutcome {
    let r = spec.routine.clone();
    if !spec.trusted {
        return RunOutcome::fail("The folder is not trusted. Routines never run in Restricted Mode: trust the folder first.");
    }
    if let Some(p) = r.problem() {
        return RunOutcome::fail(p);
    }
    if !spec.root.is_dir() {
        return RunOutcome::fail(format!("The folder {} does not exist.", spec.root.display()));
    }
    if let Some(f) = crate::launchguard::forbidden_in(&spec.spawn.args.iter().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>()) {
        return RunOutcome::fail(format!("refused: {f}"));
    }
    // 3. the gate, before anything starts
    let key = match gate(&spec.root, &spec.profile, spec.accepted.as_deref()) {
        Ok(k) => k,
        Err(e) => return RunOutcome { status: Some(RunStatus::NeedsApproval), reason: Some(e.clone()), transcript: format!("Not started: {e}.\n"), ..Default::default() },
    };
    if let Where::CodexCloud { env, branch, attempts } = &r.place {
        return cloud_exec(&spec, env, branch.as_deref(), *attempts, cancel);
    }
    let g = Arc::new(SpawnGate::new(spec.root.clone(), spec.profile.clone()));
    g.accept(key, true);
    spec.options.gate = Some(g);
    spec.options.claude.mode = Some(r.mode.clone());
    let before = crate::manifest::snapshot(&spec.root, crate::manifest::MAX_ENTRIES);
    let cache = cache_texts(&spec.root, &before);
    let transport = match crate::bridge::spawn_native(spec.bridge, &spec.spawn, &spec.options, ConnectionConfig::default().max_message_bytes) {
        Ok(t) => t,
        Err(e) => return RunOutcome::fail(format!("{} could not be started: {e:#}", r.agent.name())),
    };
    let conn = match AgentConnection::start(transport, ConnectionConfig::default(), Arc::new(|| {})) {
        Ok(c) => c,
        Err(e) => return RunOutcome::fail(format!("{e:#}")),
    };
    let mut rc = RuntimeConfig::new(AgentId(90), r.agent.name());
    rc.preferred_mode = Some(r.mode.clone());
    rc.restrictive_modes = vec![r.mode.clone()];
    rc.uses_client_fs = false;
    let mut rt = AgentRuntime::new(conn, Policy::new(spec.policy.clone()), Box::new(StdFs), rc);
    let mut host = DiskHost;
    let mut out = RunOutcome::default();
    let mut sid: Option<String> = None;
    let mut prompted = false;
    let mut ended = false;
    let start = Instant::now();
    let mode_deadline = Duration::from_secs(60);
    while !ended {
        if cancel.load(Ordering::SeqCst) {
            out.status = Some(RunStatus::Failed);
            out.reason = Some("Stopped.".into());
            if let Some(s) = &sid {
                rt.cancel(s);
            }
            break;
        }
        if start.elapsed() > spec.deadline {
            out.status = Some(RunStatus::Failed);
            out.reason = Some(format!("Stopped after {} minutes (the run's time limit).", spec.deadline.as_secs() / 60));
            if let Some(s) = &sid {
                rt.cancel(s);
            }
            break;
        }
        for ev in rt.poll_blocking(&mut host, Duration::from_millis(200)) {
            match ev {
                RuntimeEvent::Ready(_) => {
                    if let Err(e) = rt.new_session(&spec.root, Purpose::Chat) {
                        out = RunOutcome::fail(e);
                        ended = true;
                    }
                }
                RuntimeEvent::SessionReady { session, .. } => sid = Some(session),
                RuntimeEvent::SessionFailed { error, .. } | RuntimeEvent::Failed(error) => {
                    out = if error.contains(project_config::GATE_CHANGED) { RunOutcome { status: Some(RunStatus::NeedsApproval), reason: Some(NEEDS_APPROVAL.into()), ..Default::default() } } else { RunOutcome::fail(error) };
                    ended = true;
                }
                RuntimeEvent::ModeRefused { error, .. } | RuntimeEvent::UserModeFailed { error, .. } => {
                    out = RunOutcome::fail(format!("{} did not switch to {} ({error}): nothing was sent.", r.agent.name(), super::mode_label(r.agent, &r.mode)));
                    ended = true;
                }
                RuntimeEvent::PermissionNeeded(p) => {
                    let what = if p.questions.is_empty() { format!("needed permission for {} (denied)", crate::policy::reveal(&p.title)) } else { format!("asked a question (declined): {}", crate::policy::reveal(&p.title)) };
                    log::info!("routine {}: {what}", r.id);
                    out.denied.push(what);
                    rt.answer(p.id, &Choice::Deny, Some(p.sig), &mut host);
                }
                RuntimeEvent::TurnEnded { stop, error, .. } => {
                    ended = true;
                    match error {
                        Some(e) => {
                            out.status = Some(RunStatus::Failed);
                            out.reason = Some(e);
                        }
                        None => {
                            out.status = Some(RunStatus::Completed);
                            if let Some(s) = stop
                                && !matches!(s, crate::protocol::StopReason::EndTurn)
                            {
                                out.reason = Some(format!("The turn ended: {s:?}"));
                            }
                        }
                    }
                }
                RuntimeEvent::AgentExited { info, .. } if !ended => {
                    out.status = Some(RunStatus::Failed);
                    out.reason = Some(format!("{} exited before the run ended ({info:?}).", r.agent.name()));
                    ended = true;
                }
                _ => {}
            }
        }
        // 2. the prompt goes only in the routine's mode, as the agent reports it
        if !prompted && !ended && let Some(s) = sid.clone() {
            let mode = rt.session(&s).and_then(|x| x.mode.clone());
            if mode.as_deref() == Some(r.mode.as_str()) {
                if let Err(e) = rt.prompt(&s, &r.prompt) {
                    out = RunOutcome::fail(e);
                    ended = true;
                }
                prompted = true;
            } else if start.elapsed() > mode_deadline {
                out = RunOutcome::fail(format!("{} did not report the mode {} (it reports {}): nothing was sent.", r.agent.name(), super::mode_label(r.agent, &r.mode), mode.unwrap_or_else(|| "none".into())));
                ended = true;
            }
        }
    }
    if let Some(s) = &sid {
        out.transcript = transcript_md(&r, &rt, s, &out.denied);
        out.usage = rt.session(s).and_then(|x| x.usage);
    }
    if out.transcript.is_empty() {
        out.transcript = format!("Not run: {}\n", out.reason.clone().unwrap_or_default());
    }
    drop(rt); // closes stdin; the process tree is killed within a second
    // the agent's last writes reach the disk before it exits
    std::thread::sleep(Duration::from_millis(300));
    let after = crate::manifest::snapshot(&spec.root, crate::manifest::MAX_ENTRIES);
    let (files, contents) = changes(&spec.root, &before, &after, &cache);
    out.files = files;
    out.contents = contents;
    if out.status.is_none() {
        out.status = Some(RunStatus::Failed);
        out.reason.get_or_insert_with(|| "The run ended without a result.".into());
    }
    out
}

/// The `codex cloud ...` command of a routine (`ferrum_platform::cli`): the program as the
/// registry resolved it (an npm `codex` is `<node> [..] <codex.js>`: `spawn.args` holds the
/// script and the entry's fixed args) + the cloud arguments after them, never in the
/// script's place; in the folder (`codex cloud exec` reads the repository there); the run's
/// environment with a PATH without relative, empty or in-folder entries.
pub fn cloud_command(spawn: &SpawnSpec, root: &Path, args: &[String]) -> std::process::Command {
    use ferrum_platform::cli;
    let path = spawn.env.set.iter().rev().find(|(k, _)| k == "PATH").map(|(_, v)| v.clone()).or_else(|| if spawn.env.inherit { std::env::var_os("PATH") } else { None });
    let inv = cli::invocation(&cli::Program { exec: spawn.program.clone(), pre: spawn.args.clone() }, args, cli::Cwd::Folder(root.to_path_buf()), &[root.to_path_buf()], Some(path.as_deref().unwrap_or_default()));
    inv.command_env(!spawn.env.inherit, spawn.env.set.iter().filter(|(k, _)| k != "PATH").cloned())
}

/// `codex cloud exec` in the folder (the task runs in Codex Cloud; nothing changes here).
fn cloud_exec(spec: &RunSpec, env: &str, branch: Option<&str>, attempts: u32, cancel: &AtomicBool) -> RunOutcome {
    let r = &spec.routine;
    if r.agent != AgentKind::Codex {
        return RunOutcome::fail("Only Codex routines can be submitted to Codex Cloud.");
    }
    let args = super::cloud::exec_args(env, branch, attempts, &r.prompt);
    if cancel.load(Ordering::SeqCst) {
        return RunOutcome::fail("Stopped.");
    }
    let mut c = cloud_command(&spec.spawn, &spec.root, &args);
    c.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    // its own process group: the deadline and Stop end the whole tree
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut c, 0);
    let (mut child, tree) = match ferrum_platform::process::spawn_contained(&mut c) {
        Ok(ch) => ch,
        Err(e) => return RunOutcome::fail(format!("codex could not be started: {e}")),
    };
    let readers: Vec<std::thread::JoinHandle<String>> = [child.stdout.take().map(|x| Box::new(x) as Box<dyn std::io::Read + Send>), child.stderr.take().map(|x| Box::new(x) as Box<dyn std::io::Read + Send>)]
        .into_iter()
        .flatten()
        .map(|s| {
            std::thread::spawn(move || {
                use std::io::Read;
                let mut v = Vec::new();
                let _ = s.take(8 << 20).read_to_end(&mut v);
                String::from_utf8_lossy(&v).into_owned()
            })
        })
        .collect();
    // waits with the run's deadline and its stop flag (the waiting thread is the run's own:
    // it wakes every 200 ms while a run is in progress, never while idle)
    let start = Instant::now();
    let stopped = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) if cancel.load(Ordering::SeqCst) => break Err("Stopped.".to_string()),
            Ok(None) if start.elapsed() > spec.deadline => break Err(format!("Stopped after {} minutes (the run's time limit).", spec.deadline.as_secs() / 60)),
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(e) => break Err(format!("codex: {e}")),
        }
    };
    if stopped.is_err() {
        #[cfg(unix)]
        // SAFETY: kill(2) on the process group the child leads (process_group(0) above).
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
        tree.kill();
        let _ = child.kill();
        let _ = child.wait();
    }
    let mut outs = readers.into_iter().map(|h| h.join().unwrap_or_default());
    let (stdout, stderr) = (outs.next().unwrap_or_default(), outs.next().unwrap_or_default());
    let mut t = format!("## Prompt\n\n{}\n\n## codex {}\n\n```\n{}{}```\n", r.prompt, args[..args.len() - 1].join(" "), stdout, stderr);
    let status = match stopped {
        Ok(s) => s,
        Err(why) => {
            t.push_str(&format!("\n{why}\n"));
            return RunOutcome { status: Some(RunStatus::Failed), reason: Some(why), transcript: t, ..Default::default() };
        }
    };
    let code = status.code().unwrap_or(-1);
    if code != 0 {
        let why = super::cloud::failure_reason(code, &stdout, &stderr);
        t.push_str(&format!("\n{why}\n"));
        return RunOutcome { status: Some(RunStatus::Failed), reason: Some(why), transcript: t, ..Default::default() };
    }
    let task = super::cloud::parse_exec(&stdout);
    RunOutcome { status: Some(RunStatus::Completed), reason: task.as_ref().map(|id| format!("Submitted to Codex Cloud as {id}")), transcript: t, cloud_task: task, ..Default::default() }
}

/// The outcome as JSON (the Ferrum server answers a WSL window's run with it).
pub fn outcome_to_json(o: &RunOutcome) -> serde_json::Value {
    serde_json::json!({
        "status": o.status.map(RunStatus::id), "reason": o.reason, "transcript": o.transcript, "denied": o.denied,
        "files": o.files.iter().map(|f| serde_json::json!({"path": f.path, "kind": f.kind})).collect::<Vec<_>>(),
        "contents": o.contents.iter().map(FileContent::to_json).collect::<Vec<_>>(),
        "usage": o.usage.map(|(i, u)| serde_json::json!([i, u])), "cloudTask": o.cloud_task,
    })
}

/// [`outcome_to_json`] read back (anything missing: a failed run saying so).
pub fn outcome_from_json(v: &serde_json::Value) -> RunOutcome {
    use serde_json::Value;
    let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    RunOutcome {
        status: Some(s("status").map(|x| RunStatus::from_id(&x)).unwrap_or(RunStatus::Failed)),
        reason: s("reason").or_else(|| v.get("status").is_none().then(|| "The Ferrum server did not answer with a run.".to_string())),
        transcript: s("transcript").unwrap_or_default(),
        denied: v.get("denied").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        files: v.get("files").and_then(Value::as_array).map(|a| a.iter().filter_map(|f| Some(FileSummary { path: f.get("path")?.as_str()?.into(), kind: f.get("kind")?.as_str()?.into() })).collect()).unwrap_or_default(),
        contents: v.get("contents").and_then(Value::as_array).map(|a| a.iter().filter_map(FileContent::from_json).collect()).unwrap_or_default(),
        usage: v.get("usage").and_then(Value::as_array).and_then(|a| Some((a.first()?.as_u64()?, a.get(1)?.as_u64()?))),
        cloud_task: s("cloudTask"),
    }
}

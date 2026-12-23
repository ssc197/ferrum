//! Shared test harness: an in-memory [`Host`] over real `ferrum_text::Buffer`s (agent
//! edits go through `with_context(Agent, group)` as minimal edits; nothing is written to
//! disk), real terminal processes, and helpers to start the fake agent.
#![allow(dead_code)]

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ferrum_agent::connection::{AgentConnection, ConnectionConfig, Waker};
use ferrum_agent::host::*;
use ferrum_agent::policy::{Policy, PolicyConfig, StdFs};
use ferrum_agent::runtime::{AgentRuntime, Purpose, RuntimeConfig, RuntimeEvent};
use ferrum_agent::transport::{EnvSpec, SpawnSpec, SpawnTarget, spawn_local};
use ferrum_text::Buffer;
use ferrum_text::oplog::{AgentId, Author, EditContext};

pub struct MemDoc {
    pub buf: Buffer,
}

#[derive(Default)]
pub struct MemHost {
    pub docs: HashMap<PathBuf, MemDoc>,
    pub terminals: HashMap<u64, Term>,
    next_term: u64,
    pub writes_to_disk: u64,
}

pub struct Term {
    child: Child,
    out: Arc<Mutex<Vec<u8>>>,
    limit: u64,
    truncated: Arc<Mutex<bool>>,
    exit: Option<TermExit>,
}

impl MemHost {
    /// Open a document from disk (as the user would).
    pub fn open(&mut self, path: &Path) -> &mut Buffer {
        if !self.docs.contains_key(path) {
            let b = Buffer::from_file(path).unwrap();
            self.docs.insert(path.to_path_buf(), MemDoc { buf: b });
        }
        &mut self.docs.get_mut(path).unwrap().buf
    }

    pub fn buf(&self, path: &Path) -> &Buffer {
        &self.docs[path].buf
    }

    pub fn buf_mut(&mut self, path: &Path) -> &mut Buffer {
        &mut self.docs.get_mut(path).unwrap().buf
    }

    /// What the app does when its watcher sees `path` change on disk: reload the open
    /// document through minimal edits attributed to `ctx` (the agent's group when the
    /// runtime attributes the change, a reload tool otherwise).
    pub fn reload_from_disk(&mut self, path: &Path, ctx: EditContext) {
        let new = std::fs::read_to_string(path).unwrap();
        let b = self.open(path);
        let edits = ferrum_agent::diff::minimal_edits(&b.text(), &new);
        b.with_context(ctx, |b| b.try_edit(&edits).unwrap());
        b.flush_ops();
        b.mark_saved(b.state_ids().0);
    }

    /// The user types `text` at byte `at`.
    pub fn user_type(&mut self, path: &Path, at: usize, text: &str) {
        let b = self.open(path);
        b.with_context(EditContext::default(), |b| {
            b.edit(&[(at..at, text)]);
        });
        b.flush_ops();
    }
}

fn piece_lines(text: &str, r: &std::ops::Range<usize>) -> std::ops::Range<u32> {
    let a = ferrum_agent::util::line_of(text, r.start) as u32;
    let b = if r.end > r.start { ferrum_agent::util::line_of(text, r.end - 1) as u32 + 1 } else { a };
    a..b
}

impl Host for MemHost {
    fn read_text(&mut self, path: &Path) -> Result<HostRead, HostError> {
        if let Some(d) = self.docs.get(path) {
            return Ok(HostRead { text: d.buf.text(), source: ReadSource::Buffer { dirty: d.buf.is_dirty() }, version: Some(d.buf.version()) });
        }
        let bytes = std::fs::read(path).map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { HostError::NotFound(path.display().to_string()) } else { HostError::Io(e.to_string()) })?;
        let text = String::from_utf8(bytes).map_err(|_| HostError::NotText(path.display().to_string()))?;
        Ok(HostRead { text, source: ReadSource::Disk, version: None })
    }

    fn write_text(&mut self, w: HostWrite) -> Result<HostWriteOutcome, HostError> {
        let mut opened = false;
        let mut created = false;
        if !self.docs.contains_key(&w.path) {
            opened = true;
            let b = if w.path.exists() {
                Buffer::from_file(&w.path).map_err(|e| HostError::Io(e.to_string()))?
            } else {
                created = true;
                let mut b = Buffer::new();
                b.set_path(Some(w.path.clone()));
                b
            };
            self.docs.insert(w.path.clone(), MemDoc { buf: b });
        }
        let b = &mut self.docs.get_mut(&w.path).unwrap().buf;
        if let Some(v) = w.expected_version
            && v != b.version()
        {
            return Err(HostError::Stale { expected: v, actual: b.version() });
        }
        b.flush_ops();
        let frontier_before = b.committed_frontier();
        let version_before = b.version();
        let old = b.text();
        let new = w.content.replace("\r\n", "\n");
        let edits = ferrum_agent::diff::minimal_edits(&old, &new);
        let mut pieces = Vec::new();
        let mut delta: isize = 0;
        let (mut added, mut removed) = (0u32, 0u32);
        for (r, t) in &edits {
            let start_after = (r.start as isize + delta) as usize;
            let after = start_after..start_after + t.len();
            let lb = piece_lines(&old, r);
            let la = piece_lines(&new, &after);
            removed += lb.end - lb.start;
            added += la.end - la.start;
            pieces.push(EditPiece { before: r.clone(), after, lines_before: lb, lines_after: la });
            delta += t.len() as isize - r.len() as isize;
        }
        b.with_context(EditContext::new(Author::Agent(w.agent), w.group), |b| b.try_edit(&edits)).map_err(|e| HostError::Io(format!("{e:?}")))?;
        b.flush_ops();
        assert_eq!(b.text(), new, "minimal edits must reproduce the content");
        Ok(HostWriteOutcome {
            version_before,
            version_after: b.version(),
            pieces,
            lines_added: added,
            lines_removed: removed,
            created,
            opened,
            minimal: true,
            frontier_before,
            frontier_after: b.committed_frontier(),
            total_lines: ferrum_agent::util::line_count(&new) as u32,
        })
    }

    fn doc_version(&self, path: &Path) -> Option<u64> {
        self.docs.get(path).map(|d| d.buf.version())
    }

    fn unsaved_agent_documents(&self, agent: AgentId) -> Vec<PathBuf> {
        self.docs.iter().filter(|(_, d)| d.buf.is_dirty() && !d.buf.ranges_of_author(Author::Agent(agent)).is_empty()).map(|(p, _)| p.clone()).collect()
    }

    fn terminal_create(&mut self, cmd: &ApprovedCommand) -> Result<HostTerminal, HostError> {
        let mut c = Command::new(&cmd.argv[0]);
        c.args(&cmd.argv[1..]).current_dir(&cmd.cwd).envs(cmd.env.iter().cloned()).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = c.spawn().map_err(|e| HostError::Io(e.to_string()))?;
        let out = Arc::new(Mutex::new(Vec::new()));
        let truncated = Arc::new(Mutex::new(false));
        for mut s in [Box::new(child.stdout.take().unwrap()) as Box<dyn Read + Send>, Box::new(child.stderr.take().unwrap())] {
            let (o, t, limit) = (out.clone(), truncated.clone(), cmd.output_byte_limit as usize);
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = s.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let mut g = o.lock().unwrap();
                    g.extend_from_slice(&buf[..n]);
                    if g.len() > limit {
                        let cut = g.len() - limit;
                        g.drain(..cut);
                        *t.lock().unwrap() = true;
                    }
                }
            });
        }
        self.next_term += 1;
        self.terminals.insert(self.next_term, Term { child, out, limit: cmd.output_byte_limit, truncated, exit: None });
        Ok(HostTerminal(self.next_term))
    }

    fn terminal_output(&mut self, t: HostTerminal) -> Result<TermOutput, HostError> {
        let exit = self.terminal_exit(t);
        let term = self.terminals.get(&t.0).ok_or(HostError::NotFound("terminal".into()))?;
        if exit.is_some() {
            std::thread::sleep(Duration::from_millis(20)); // let the pipe readers finish
        }
        let o = term.out.lock().unwrap();
        Ok(TermOutput { output: String::from_utf8_lossy(&o).into_owned(), truncated: *term.truncated.lock().unwrap(), exit })
    }

    fn terminal_exit(&mut self, t: HostTerminal) -> Option<TermExit> {
        let term = self.terminals.get_mut(&t.0)?;
        if term.exit.is_none()
            && let Ok(Some(s)) = term.child.try_wait()
        {
            #[cfg(unix)]
            let signal = std::os::unix::process::ExitStatusExt::signal(&s);
            #[cfg(not(unix))]
            let signal = None;
            term.exit = Some(TermExit { code: s.code(), signal });
        }
        term.exit
    }

    fn terminal_kill(&mut self, t: HostTerminal) -> Result<(), HostError> {
        if let Some(term) = self.terminals.get_mut(&t.0) {
            let _ = term.child.kill();
        }
        Ok(())
    }

    fn terminal_release(&mut self, t: HostTerminal) -> Result<(), HostError> {
        if let Some(mut term) = self.terminals.remove(&t.0) {
            let _ = term.child.kill();
            let _ = term.child.wait();
        }
        Ok(())
    }
}

pub struct Harness {
    pub dir: tempfile::TempDir,
    pub root: PathBuf,
    pub rt: AgentRuntime,
    pub host: MemHost,
    pub wakes: Arc<AtomicU64>,
    pub events: Vec<RuntimeEvent>,
    pub script: PathBuf,
}

pub fn fake_agent() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fake-acp-agent"))
}

pub type PolicyHook = Box<dyn FnOnce(&mut PolicyConfig)>;
pub type RuntimeHook = Box<dyn FnOnce(&mut RuntimeConfig)>;

pub struct Opts {
    pub trusted: bool,
    pub conn: ConnectionConfig,
    pub configure: Option<PolicyHook>,
    pub runtime: Option<RuntimeHook>,
    pub files: Vec<(&'static str, String)>,
}

impl Default for Opts {
    fn default() -> Self {
        Opts { trusted: true, conn: ConnectionConfig::default(), configure: None, runtime: None, files: vec![] }
    }
}

impl Harness {
    pub fn start(script: serde_json::Value, opts: Opts) -> Harness {
        Harness::start_with(script, opts, |root, script_path| SpawnSpec {
            program: fake_agent(),
            args: vec![script_path.into()],
            env: EnvSpec { inherit: true, set: vec![], remove: vec![] },
            cwd: root.to_path_buf(),
            target: SpawnTarget::Local,
            reaper: None,
            chosen_modes: Vec::new(),
        })
    }

    /// Start with a custom spawn spec (real agents).
    pub fn start_with(script: serde_json::Value, opts: Opts, spec: impl FnOnce(&Path, &Path) -> SpawnSpec) -> Harness {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        for (name, content) in &opts.files {
            let p = root.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, content).unwrap();
        }
        // substitute $ROOT in the script
        let s = script.to_string().replace("$ROOT", &root.to_string_lossy());
        let script_path = root.parent().unwrap().join("script.json");
        std::fs::write(&script_path, s).unwrap();
        let spec = spec(&root, &script_path);
        let transport = spawn_local(&spec).unwrap();
        let wakes = Arc::new(AtomicU64::new(0));
        let w = wakes.clone();
        let waker: Waker = Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        });
        let conn = AgentConnection::start(transport, opts.conn, waker).unwrap();
        let mut cfg = PolicyConfig {
            trusted: opts.trusted,
            roots: vec![root.clone()],
            editor_dirs: vec![root.parent().unwrap().join("state")],
            home: Some(root.parent().unwrap().join("home")),
            ..Default::default()
        };
        if let Some(f) = opts.configure {
            f(&mut cfg);
        }
        let mut rc = RuntimeConfig::new(AgentId(7), "Fake Agent");
        if let Some(f) = opts.runtime {
            f(&mut rc);
        }
        let rt = AgentRuntime::new(conn, Policy::new(cfg), Box::new(StdFs), rc);
        Harness { dir, root, rt, host: MemHost::default(), wakes, events: vec![], script: script_path }
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// Poll (blocking) until `pred` matches an event or the deadline passes.
    pub fn until(&mut self, what: &str, d: Duration, pred: impl Fn(&RuntimeEvent) -> bool) -> RuntimeEvent {
        let end = Instant::now() + d;
        loop {
            if let Some(i) = self.events.iter().position(&pred) {
                return self.events.remove(i);
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                panic!("timed out waiting for {what}; events: {:#?}", self.events);
            }
            let evs = self.rt.poll_blocking(&mut self.host, left.min(Duration::from_millis(200)));
            self.events.extend(evs);
        }
    }

    pub fn ready(&mut self) {
        self.until("ready", Duration::from_secs(60), |e| matches!(e, RuntimeEvent::Ready(_)));
    }

    /// Ready + a chat session; returns its id.
    pub fn session(&mut self) -> String {
        self.ready();
        let root = self.root.clone();
        self.rt.new_session(&root, Purpose::Chat).unwrap();
        match self.until("session", Duration::from_secs(60), |e| matches!(e, RuntimeEvent::SessionReady { .. } | RuntimeEvent::SessionFailed { .. })) {
            RuntimeEvent::SessionReady { session, .. } => session, // (the session's events name their extras)
            other => panic!("{other:?}"),
        }
    }

    pub fn turn_end(&mut self) -> RuntimeEvent {
        self.until("turn end", Duration::from_secs(120), |e| matches!(e, RuntimeEvent::TurnEnded { .. }))
    }

    /// The agent's transcript text of a session.
    pub fn agent_text(&self, sid: &str) -> String {
        self.rt
            .session(sid)
            .unwrap()
            .transcript
            .iter()
            .filter_map(|t| match t {
                ferrum_agent::runtime::TranscriptItem::Agent { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

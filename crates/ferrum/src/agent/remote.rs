//! Agents in a window on a remote host (a WSL distribution): everything that touches the
//! agent's file system or processes is done by `ferrum-server` inside the distribution.
//! This module is the editor's side of that: the seams of
//! `ferrum_agent::hostops` implemented over `ferrum_remote::RemoteAgentHost`.
//!
//! | Seam | Here | On the server |
//! |---|---|---|
//! | `Spawner` | [`RemoteSpawner`]: one `OpenAgentChild` with the accepted gate key | resolve the program, scan, compare, spawn, supervise, relay stdio |
//! | `ProgramHost` / `ProbeRunner` | [`RemoteAgents`] | program policy in the login `PATH`, probes in the user's home |
//! | `FsProbe` | [`RemoteFs`]: answers from [`Facts`] | `AgentStat` |
//! | `FileView` | [`RemoteView`]: the policy, then `AgentRead` | bounded read inside the roots |
//! | scan / snapshots | [`RemoteAgents::scanner`], [`RemoteAgents::snapshot`] | `AgentScan`, `AgentSnapshot` |
//!
//! **The UI thread never waits on the link.** Blocking requests run on background threads
//! only (detection, the gate's scan, snapshots, the bridges' threads, the connection's
//! reader). What the UI thread needs about a path (the policy's facts for a permission
//! card, whether a file exists) it takes from [`Facts`], a cache filled
//! * by the connection's reader thread for every path a message of the agent names, BEFORE
//!   that message reaches the UI ([`RemoteAgents::inspector`]), and
//! * by this window's fetch thread for paths the UI asks about ([`RemoteAgents::want`]).
//!
//! A path the cache does not have is "not known yet" on the UI thread: the policy refuses
//! it (fail closed) and a fetch is queued; nothing blocks.
//!
//! Paths: an agent path of a remote window is carried in a `PathBuf` holding the host's
//! (Posix) spelling and is judged with `PathRules::Posix` only. It is never handed to
//! `std::fs` here: the only code of the agent layer that touches a file system is
//! `agent/hostfs.rs` (a source test holds that).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use ferrum_agent::bridge::paths::{FileView, NotRead};
use ferrum_agent::hostops::{ProgramHost, ProgramRef, Resolved, SpawnError, Spawner};
use ferrum_agent::manifest::{Change, Diff, Stamp};
use ferrum_agent::policy::{FsMeta, FsProbe, Located, PathRules, Policy, PolicyConfig, Verdict};
use ferrum_agent::project_config::{LaunchProfile, ProjectConfig, ScanFn, SpawnGate};
use ferrum_agent::registry::ProbeRunner;
use ferrum_agent::transport::{ExitInfo, SpawnSpec, Supervisor, Transport};
use ferrum_remote::msg_types::{AgentGateW, AgentPathW, AgentProgramW, AgentStampW, OpenAgentChild};
use ferrum_remote::{ChildControl, RemoteAgentHost, RemotePath, SpawnRefused};

use crate::workbench::Waker;

/// The Posix spelling of a remote path, as the agent layer carries it.
pub fn from_remote(p: &RemotePath) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(p.as_bytes()))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(p.as_bytes()).into_owned())
    }
}

/// An agent-layer path as the remote path it spells (`None`: not absolute by the host's
/// rules, or not representable).
pub fn to_remote(p: &Path) -> Option<RemotePath> {
    #[cfg(unix)]
    let bytes = {
        use std::os::unix::ffi::OsStrExt;
        p.as_os_str().as_bytes().to_vec()
    };
    #[cfg(not(unix))]
    let bytes = p.to_str()?.as_bytes().to_vec();
    if !bytes.starts_with(b"/") {
        return None;
    }
    RemotePath::from_bytes(bytes).ok()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn stamp_in(s: &AgentStampW) -> Stamp {
    Stamp { len: s.len, mtime_ns: s.mtime_ns, ctime_ns: s.ctime_ns, ino: s.ino, mode: s.mode, kind: s.kind as char }
}

fn program_w(p: &ProgramRef) -> AgentProgramW {
    AgentProgramW { name: p.name.clone(), user_defined: p.user_defined, terminal: false }
}

/// What the server said about one path.
#[derive(Clone, Debug)]
pub struct Fact {
    pub located: Result<Located, String>,
    pub stamp: Option<Stamp>,
    /// The file's text when it was asked for (`Err`: why it was not read).
    pub text: Option<Result<String, String>>,
    /// The path's device and creation time as the server reported them (`None`: an older
    /// server, or unknown) — a folder's identity next to its inode.
    pub ident: Option<(u64, i64)>,
    /// When it was fetched (ms) and its number in the order of fetches.
    pub at_ms: u64,
    pub seq: u64,
}

impl Fact {
    pub fn present(&self) -> bool {
        self.located.as_ref().is_ok_and(|l| l.meta.is_some())
    }
    pub fn dir(&self) -> bool {
        self.located.as_ref().is_ok_and(|l| l.meta.is_some_and(|m| m.is_dir))
    }
    /// A regular file (the path itself, not through a link).
    pub fn regular(&self) -> bool {
        self.stamp.is_some_and(|s| s.kind == 'f')
    }
    pub fn size(&self) -> u64 {
        self.located.as_ref().map_or(0, |l| l.meta.map_or(0, |m| m.len))
    }
}

/// Most paths remembered (the oldest half goes when full).
const FACTS_MAX: usize = 8192;
/// Paths of one message looked at by the inspector.
const INSPECT_MAX: usize = 2048;
/// Largest file text fetched for the attribution's content check.
pub const OBSERVE_TEXT_MAX: u64 = 2 << 20;

/// The path facts of one window (see the module docs).
#[derive(Default)]
pub struct Facts {
    map: Mutex<HashMap<PathBuf, Fact>>,
    seq: AtomicU64,
    /// Lookups on the UI thread that found nothing (tests: 0 in the flows that must work).
    pub misses: AtomicU64,
    /// `AgentStat` round trips, and the paths they carried.
    pub fetches: AtomicU64,
    pub fetched_paths: AtomicU64,
}

impl Facts {
    pub fn get(&self, p: &Path) -> Option<Fact> {
        lock(&self.map).get(p).cloned()
    }

    fn put(&self, p: PathBuf, located: Result<Located, String>, stamp: Option<Stamp>, text: Option<Result<String, String>>, ident: Option<(u64, i64)>) {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let mut m = lock(&self.map);
        if m.len() >= FACTS_MAX {
            let cut = seq.saturating_sub((FACTS_MAX / 2) as u64);
            m.retain(|_, f| f.seq > cut);
        }
        // a later fetch without text keeps the text of an earlier one only if nothing changed
        let text = text.or_else(|| m.get(&p).filter(|old| old.stamp == stamp).and_then(|old| old.text.clone()));
        m.insert(p, Fact { located, stamp, text, ident, at_ms: ferrum_agent::util::now_ms(), seq });
    }

    pub fn forget(&self, p: &Path) {
        lock(&self.map).remove(p);
    }

    pub fn count(&self) -> usize {
        lock(&self.map).len()
    }
}

/// (what was asked, the binary's length and modification time, the launch prefix).
type ProgramFacts = (ProgramRef, Option<(u64, SystemTime)>, Vec<String>);

enum Job {
    Stat(Vec<PathBuf>),
    /// Stat, and the text of small regular files (the attribution's content check).
    Observe(Vec<PathBuf>),
}

/// Agent hosts alive in this process (each holds its host channel and its fetch thread); the
/// dump's `liveAgentHosts` in test mode.
pub static LIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The ids of agent hosts ([`RemoteAgents::id`]); 0 is this machine (a snapshot with no slot).
static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The refusal of a comparison whose "before" snapshot is another agent host's (a
/// reconnect, or a channel opened again): its slot number means nothing on this host, or names
/// another snapshot. Nothing is sent.
pub const OTHER_HOST: &str = "the snapshot was taken on an earlier connection to the remote host";

/// The agent host of one remote window (one connection generation, one folder, trusted).
pub struct RemoteAgents {
    pub host: RemoteAgentHost,
    pub generation: u64,
    /// This agent host's own id: its snapshots' slots are numbered per host channel,
    /// from 1, so a slot is only this host's when the snapshot carries this id.
    pub id: u64,
    /// The folder, in the host's spelling.
    pub root: PathBuf,
    pub root_remote: RemotePath,
    /// `WSL: Ubuntu`.
    pub label: String,
    /// The distribution user's home.
    pub home: Option<PathBuf>,
    pub facts: Arc<Facts>,
    /// Programs the server resolved: path -> (what was asked, the binary's identity, the
    /// argv prefix the server starts it with).
    programs: Mutex<HashMap<PathBuf, ProgramFacts>>,
    jobs: crossbeam_channel::Sender<Job>,
    /// Paths asked for and not fetched yet (no duplicate jobs).
    wanted: Mutex<std::collections::HashSet<PathBuf>>,
    policy: Mutex<Option<PolicyConfig>>,
    /// The slot of the snapshot taken when the user started typing (only to start the
    /// server's first walk early): forgotten with the next snapshot.
    warm_slot: Mutex<Option<u32>>,
    /// Slots of this host to forget with the next snapshot message (a Review comparison's own
    /// snapshot, a terminal chat's "before" snapshot that was let go:).
    released: Mutex<Vec<u32>>,
    /// The port the server reported for its Vault relay listener (0: not listening), set by
    /// `vault::endpoint`: the one port [`spawn_env`] lets an agent's address name.
    relay_port: std::sync::atomic::AtomicU32,
}

impl Drop for RemoteAgents {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

impl RemoteAgents {
    pub fn new(host: RemoteAgentHost, generation: u64, label: String, home: Option<PathBuf>, waker: Waker) -> Arc<RemoteAgents> {
        let root_remote = host.root().clone();
        let (tx, rx) = crossbeam_channel::unbounded::<Job>();
        LIVE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let me = Arc::new(RemoteAgents {
            host,
            generation,
            id: NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            root: from_remote(&root_remote),
            root_remote,
            label,
            home,
            facts: Arc::new(Facts::default()),
            programs: Mutex::new(HashMap::new()),
            jobs: tx,
            wanted: Mutex::new(Default::default()),
            policy: Mutex::new(None),
            warm_slot: Mutex::new(None),
            released: Mutex::new(Vec::new()),
            relay_port: std::sync::atomic::AtomicU32::new(0),
        });
        // The fetch thread: blocks on its queue (no wakeup when idle), ends when the last
        // handle to this host is dropped.
        let weak = Arc::downgrade(&me);
        let _ = std::thread::Builder::new().name("ferrum-agent-remote".into()).spawn(move || {
            while let Ok(job) = rx.recv() {
                let Some(me) = weak.upgrade() else { return };
                match job {
                    Job::Stat(paths) => {
                        me.fetch(&paths);
                    }
                    Job::Observe(paths) => {
                        // text only where the policy lets Ferrum read it without asking
                        let (read, stat): (Vec<PathBuf>, Vec<PathBuf>) = {
                            me.fetch(&paths);
                            paths.into_iter().partition(|p| me.read_allowed(p))
                        };
                        let _ = stat;
                        me.observe(&read)
                    }
                }
                drop(me);
                waker();
            }
        });
        me.want(std::slice::from_ref(&me.root));
        me
    }

    /// Fetch the facts of `paths` from the server (one round trip). BLOCKING: background
    /// threads only. False when the server did not answer.
    pub fn fetch(&self, paths: &[PathBuf]) -> bool {
        let mut ok = true;
        for chunk in paths.chunks(1024) {
            ok &= self.fetch_chunk(chunk, false);
        }
        ok
    }

    fn fetch_chunk(&self, paths: &[PathBuf], want_text: bool) -> bool {
        let known: Vec<(PathBuf, RemotePath)> = paths.iter().filter_map(|p| Some((p.clone(), to_remote(p)?))).collect();
        for p in paths.iter().filter(|p| to_remote(p).is_none()) {
            self.facts.put(p.clone(), Err(format!("`{}` is not an absolute path", p.display())), None, None, None);
        }
        if known.is_empty() {
            return true;
        }
        self.facts.fetches.fetch_add(1, Ordering::Relaxed);
        self.facts.fetched_paths.fetch_add(known.len() as u64, Ordering::Relaxed);
        let rps: Vec<RemotePath> = known.iter().map(|k| k.1.clone()).collect();
        let answer = self.host.stat(&rps);
        let mut w = lock(&self.wanted);
        for (p, _) in &known {
            w.remove(p);
        }
        drop(w);
        match answer {
            Ok(facts) => {
                for ((p, rp), f) in known.into_iter().zip(facts) {
                    let stamp = f.stamp.as_ref().map(stamp_in);
                    let text = (want_text && stamp.is_some_and(|s| s.kind == 'f' && s.len <= OBSERVE_TEXT_MAX)).then(|| self.host.read(std::slice::from_ref(&self.root_remote), &rp, OBSERVE_TEXT_MAX).map_err(|e| e.1));
                    let ident = f.stamp.as_ref().filter(|s| s.dev != 0).map(|s| (s.dev, s.born_ns));
                    self.facts.put(p, located_of(&f), stamp, text, ident);
                }
                true
            }
            Err(e) => {
                for (p, _) in known {
                    self.facts.put(p, Err(format!("{} did not answer: {e}", self.label)), None, None, None);
                }
                false
            }
        }
    }

    fn observe(&self, paths: &[PathBuf]) {
        for chunk in paths.chunks(256) {
            self.fetch_chunk(chunk, true);
        }
    }

    /// Ask the fetch thread for the facts of `paths` (the UI is woken when they are there).
    /// Never blocks.
    pub fn want(&self, paths: &[PathBuf]) {
        let mut w = lock(&self.wanted);
        let new: Vec<PathBuf> = paths.iter().filter(|p| w.insert((*p).clone())).cloned().collect();
        drop(w);
        if !new.is_empty() {
            let _ = self.jobs.send(Job::Stat(new));
        }
    }

    /// Ask for fresh facts and the text of `paths` (a watcher event named them).
    pub fn want_observed(&self, paths: Vec<PathBuf>) {
        if !paths.is_empty() {
            let _ = self.jobs.send(Job::Observe(paths));
        }
    }

    /// The connection's inspector: fetches the facts of every path the agent's messages
    /// name (members called `path` and `cwd`, at any depth) before the messages reach the
    /// UI: one round trip for a whole batch of lines (a flood of tool reports costs a few
    /// round trips, not one per message). For the path of a diff the file's text comes
    /// along when Ferrum's policy lets it be read (the card's diff is recomputed against
    /// it).
    pub fn inspector(self: &Arc<Self>) -> ferrum_agent::connection::Inspect {
        let me = Arc::downgrade(self);
        ferrum_agent::connection::Inspect(Arc::new(move |lines: &[Vec<u8>]| {
            let Some(me) = me.upgrade() else { return };
            let (mut paths, mut texts): (Vec<PathBuf>, Vec<PathBuf>) = (Vec::new(), Vec::new());
            for line in lines {
                let (p, t) = paths_in_message_with_diffs(line);
                for x in p {
                    if !paths.contains(&x) && paths.len() < INSPECT_MAX {
                        paths.push(x);
                    }
                }
                for x in t {
                    if !texts.contains(&x) && texts.len() < 64 {
                        texts.push(x);
                    }
                }
            }
            if !paths.is_empty() {
                me.fetch(&paths);
            }
            let readable: Vec<PathBuf> = texts.into_iter().filter(|p| me.read_allowed(p)).collect();
            if !readable.is_empty() {
                me.observe(&readable);
            }
        }))
    }

    /// The policy of this window's agents (set when one starts): which files' text the
    /// inspector and the attribution may fetch.
    pub fn set_policy(&self, cfg: PolicyConfig) {
        *lock(&self.policy) = Some(cfg);
    }

    /// May the text of `path` be read without asking, by Ferrum's policy (inside the
    /// folder, not denied, not a sensitive path)? On the facts already fetched.
    fn read_allowed(self: &Arc<Self>, path: &Path) -> bool {
        let Some(cfg) = lock(&self.policy).clone() else { return false };
        let fs = RemoteFs { agents: self.clone(), blocking: true };
        let p = Policy::new(cfg);
        p.may_show(&fs, path) && matches!(p.check_read(&fs, path).0, Verdict::Allow)
    }

    /// The gate's scanner: the same scan, run by the server.
    pub fn scanner(self: &Arc<Self>) -> Arc<ScanFn> {
        let me = self.clone();
        Arc::new(move |_root: &Path, profile: &LaunchProfile| me.scan(profile))
    }

    /// The project-configuration scan of the folder. BLOCKING. A scan that could not be
    /// made is a scan that failed closed.
    pub fn scan(&self, profile: &LaunchProfile) -> ProjectConfig {
        match self.host.scan(&profile.tag) {
            Ok(json) => ProjectConfig::from_json(&json),
            Err(e) => ProjectConfig { failures: vec![format!("this folder's agent configuration ({} did not answer: {e})", self.label)], ..Default::default() },
        }
    }

    /// Snapshot the folder on the server; with `before`, also the differences from it.
    /// `keep_before` (a terminal chat's Review, compared again later): the "before" snapshot
    /// stays on the server and this comparison's own snapshot is released with the next
    /// message; otherwise (a turn) the "before" snapshot is forgotten. A `before` of another
    /// agent host ([`OTHER_HOST`]) sends nothing. BLOCKING. `Err`: the server did not
    /// answer.
    pub fn snapshot(&self, before: Option<&Snap>, keep_before: bool) -> SnapResult {
        if before.is_some_and(|b| b.slot.is_some() && b.host != self.id) {
            return Err(OTHER_HOST.into());
        }
        let slot = self.host.new_slot();
        let cmp = before.and_then(|b| b.slot);
        let mut forget: Vec<u32> = std::mem::take(&mut *lock(&self.released));
        forget.extend(lock(&self.warm_slot).take());
        if !keep_before {
            forget.extend(cmp);
        }
        let d = match self.host.snapshot(slot, cmp, &forget) {
            Ok(d) => d,
            Err(e) => {
                put_back(&self.released, forget, Some(slot));
                return Err(e);
            }
        };
        if keep_before && cmp.is_some() {
            // the comparison's own snapshot is not kept: released with the next message
            lock(&self.released).push(slot);
        }
        let diff = d.compared.then(|| {
            let v: Vec<Diff> = d
                .diff
                .iter()
                .map(|x| Diff {
                    path: from_remote(&x.path),
                    change: match x.change {
                        0 => Change::Created,
                        2 => Change::Deleted,
                        _ => Change::Modified,
                    },
                    dangerous: (!x.dangerous.is_empty()).then(|| intern(&x.dangerous)),
                    after: x.after.as_ref().map(stamp_in),
                })
                .collect();
            (v, d.truncated || d.diff_cut)
        });
        Ok((Snap { local: None, slot: Some(slot), host: self.id, truncated: d.truncated, missed: false, approx: false }, diff))
    }

    /// A snapshot the user's typing started, so the server's first walk of the folder does
    /// not delay the first message (the server's tracker keeps it). BLOCKING.
    pub fn warm(&self) {
        let slot = self.host.new_slot();
        let mut forget: Vec<u32> = std::mem::take(&mut *lock(&self.released));
        forget.extend(lock(&self.warm_slot).take());
        if self.host.snapshot(slot, None, &forget).is_ok() {
            *lock(&self.warm_slot) = Some(slot);
        } else {
            put_back(&self.released, forget, Some(slot));
        }
    }

    /// `s` is not needed any more: its slot is forgotten with the next snapshot message, when
    /// it is this host's (a slot of another host is never named here).
    pub fn release(&self, s: &Snap) {
        if let Some(slot) = s.slot.filter(|_| s.host == self.id) {
            lock(&self.released).push(slot);
        }
    }

    fn program_of(&self, path: &Path) -> Option<ProgramRef> {
        lock(&self.programs).get(path).map(|p| p.0.clone())
    }

    /// What the server starts for `program` (the interpreter of an `env` script, its
    /// arguments, the script; or just the program), as it reported at detection.
    pub fn launch_of(&self, program: &ProgramRef) -> Option<Vec<String>> {
        lock(&self.programs).values().find(|v| v.0 == *program).map(|v| v.2.clone()).filter(|l| !l.is_empty())
    }
}

/// A snapshot and, when it was compared with an earlier one, the differences (and whether
/// the folder was larger than the bound). `Err`: the remote host did not answer.
pub type SnapResult = Result<(Snap, Option<(Vec<Diff>, bool)>), String>;

/// A folder snapshot: this machine's manifest, or a slot on the server.
#[derive(Clone, Default)]
pub struct Snap {
    pub local: Option<Arc<ferrum_agent::manifest::Manifest>>,
    pub slot: Option<u32>,
    /// The agent host the slot is on ([`RemoteAgents::id`]; 0: this machine's snapshot).
    pub host: u64,
    pub truncated: bool,
    /// This machine's snapshot listed a nested instruction file or `.claude/` folder the
    /// configuration check's cached search had not found (its search was forgotten).
    pub missed: bool,
    /// The last complete snapshot of a folder whose changes the file system does not report
    /// (a WSL share or a network drive opened as a Windows folder), used so that the message
    /// does not wait for a walk: what changed between the turns may be listed too.
    pub approx: bool,
}

/// The reasons the server's snapshot gives are the literals of `ferrum_agent::manifest`
/// (the same code): kept as `&'static str` like the local ones. Bounded.
fn intern(s: &str) -> &'static str {
    static SEEN: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut v = lock(&SEEN);
    if let Some(x) = v.iter().find(|x| **x == s) {
        return x;
    }
    if v.len() >= 64 || s.len() > 200 {
        return "a file that controls how tools or agents run";
    }
    let leaked: &'static str = Box::leak(s.to_string().into_boxed_str());
    v.push(leaked);
    leaked
}

fn located_of(f: &AgentPathW) -> Result<Located, String> {
    match &f.real {
        Some(r) => Ok(Located { meta: f.exists.then_some(FsMeta { is_symlink: f.is_symlink, is_dir: f.is_dir, hard_links: f.hard_links, len: f.len }), real: from_remote(r) }),
        None => Err(if f.error.is_empty() { "the path could not be resolved".to_string() } else { f.error.clone() }),
    }
}

/// The absolute paths a JSON message names under members called `path` or `cwd` (what the
/// runtime hands to the policy), bounded.
pub fn paths_in_message(line: &[u8]) -> Vec<PathBuf> {
    paths_in_message_with_diffs(line).0
}

/// [`paths_in_message`], and those of them that are the path of a diff (`"type": "diff"`).
pub fn paths_in_message_with_diffs(line: &[u8]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    fn has(hay: &[u8], needle: &[u8]) -> bool {
        hay.windows(needle.len()).any(|w| w == needle)
    }
    if !has(line, b"\"path\"") && !has(line, b"\"cwd\"") {
        return (Vec::new(), Vec::new());
    }
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(line) else { return (Vec::new(), Vec::new()) };
    let (mut out, mut diffs): (Vec<PathBuf>, Vec<PathBuf>) = (Vec::new(), Vec::new());
    fn walk(v: &serde_json::Value, out: &mut Vec<PathBuf>, diffs: &mut Vec<PathBuf>, depth: usize) {
        if depth > 24 || out.len() >= INSPECT_MAX {
            return;
        }
        match v {
            serde_json::Value::Object(m) => {
                let is_diff = m.get("type").and_then(|t| t.as_str()) == Some("diff");
                for (k, x) in m {
                    if (k == "path" || k == "cwd")
                        && let Some(s) = x.as_str()
                        && s.starts_with('/')
                        && s.len() <= 4096
                    {
                        let p = PathBuf::from(s);
                        if is_diff && k == "path" && !diffs.contains(&p) {
                            diffs.push(p.clone());
                        }
                        if !out.contains(&p) {
                            out.push(p);
                        }
                    }
                    walk(x, out, diffs, depth + 1);
                }
            }
            serde_json::Value::Array(a) => a.iter().for_each(|x| walk(x, out, diffs, depth + 1)),
            _ => {}
        }
    }
    walk(&v, &mut out, &mut diffs, 0);
    (out, diffs)
}

// ---------------------------------------------------------------- programs and probes

impl ProbeRunner for RemoteAgents {
    fn run(&self, program: &Path, args: &[String], timeout: Duration) -> Option<(i32, String)> {
        let p = self.program_of(program)?;
        self.host.probe(&program_w(&p), args, timeout)
    }

    /// From what the server reported when it resolved the program: never a request.
    fn stamp(&self, program: &Path) -> Option<(u64, SystemTime)> {
        lock(&self.programs).get(program).and_then(|p| p.1)
    }

    fn host_key(&self) -> String {
        format!("{}#{}", self.label, self.generation)
    }
}

impl RemoteAgents {
    /// A terminal agent's `command` resolved by the server (`AgentResolve` of
    /// `AgentProgramW { terminal: true }`): its program policy in the host's login
    /// `PATH`, never inside the folder, the `env` interpreter by the same policy; nothing is run.
    /// `Err((refused, why))`. Blocking (at most 20 s): never on the UI thread.
    pub fn resolve_terminal(&self, command: &str) -> Result<ferrum_remote::RemoteProgram, (bool, String)> {
        self.host.resolve(&AgentProgramW { name: command.to_string(), user_defined: true, terminal: true })
    }
}

impl ProgramHost for RemoteAgents {
    fn resolve(&self, program: &ProgramRef, _workspace_roots: &[PathBuf]) -> Result<Resolved, String> {
        // the server keeps the program out of its channel's folder itself
        match self.host.resolve(&program_w(program)) {
            Ok(r) => {
                let path = from_remote(&r.path);
                let stamp = r.mtime.map(|(s, ns)| (r.len, SystemTime::UNIX_EPOCH + Duration::new(s.max(0) as u64, ns)));
                let launch = r.launch.iter().map(|a| String::from_utf8_lossy(a).into_owned()).collect();
                lock(&self.programs).insert(path.clone(), (program.clone(), stamp, launch));
                Ok(Resolved { path, stamp })
            }
            Err((true, why)) if why.contains("refus") || why.contains("workspace") => Err(why),
            Err((true, why)) => Err(format!("refused: {why}")),
            Err((false, why)) => Err(why),
        }
    }

    fn probe(&self, program: &ProgramRef, _resolved: &Path, _workspace_roots: &[PathBuf], args: &[String], timeout: Duration) -> Option<(i32, String)> {
        self.host.probe(&program_w(program), args, timeout)
    }

    fn exe_suffix(&self) -> bool {
        false
    }
}

// ---------------------------------------------------------------- spawning

impl RemoteAgents {
    /// The Vault relay's port on this host, as its server reported it (`None`: not listening).
    pub fn set_relay_port(&self, port: Option<u16>) {
        self.relay_port.store(port.map_or(0, u32::from), Ordering::SeqCst);
    }

    pub fn relay_port(&self) -> Option<u16> {
        u16::try_from(self.relay_port.load(Ordering::SeqCst)).ok().filter(|p| *p != 0)
    }
}

/// The variables of a remote spawn the editor sends (the server filters them again, with its
/// own relay's port:): the ones `launchguard` allows, and
/// `FERRUM_VAULT_URL` only in its exact name and shape, naming `relay_port` (the port the
/// server reported; `None`: never). Nothing here formats a value (they hold the chat's token).
pub fn spawn_env(set: &[(std::ffi::OsString, std::ffi::OsString)], relay_port: Option<u16>) -> Vec<(String, String)> {
    set.iter()
        .filter_map(|(k, v)| Some((k.to_str()?.to_string(), v.to_str()?.to_string())))
        .filter(|(k, v)| ferrum_agent::launchguard::env_allowed_value(k, v, relay_port))
        .collect()
}

/// Starts one agent's processes on the server. The server resolves `program` itself; the
/// client only names it.
pub struct RemoteSpawner {
    pub agents: Arc<RemoteAgents>,
    pub program: ProgramRef,
    /// The path shown at detection (the server refuses another resolution).
    pub expect: Option<PathBuf>,
    pub env_programs: Vec<(String, ProgramRef)>,
}

struct RemoteSupervisor {
    control: Arc<ChildControl>,
}

impl Supervisor for RemoteSupervisor {
    fn wait_exit(&self) {
        self.control.wait_exit();
    }

    fn reap(&self) -> ExitInfo {
        let i = self.control.exit().map(|(code, signal)| ExitInfo { code, signal }).unwrap_or_default();
        // what is left of the tree goes now (the channel closes)
        self.control.kill();
        i
    }

    fn kill(&self) {
        self.control.kill();
    }

    fn pid(&self) -> Option<u32> {
        Some(self.control.pid())
    }
}

impl Spawner for RemoteSpawner {
    /// The launch file is written by the server, in ITS user's private folder (the child
    /// runs there).
    fn write_private(&self, name: &str, text: &str) -> Result<PathBuf, String> {
        let req = ferrum_agent::customize::ops::Request::WritePrivate { name: name.to_string(), text: text.to_string() };
        let a = self.agents.host.customize(&req.to_json().to_string(), Duration::from_secs(30))?;
        let v: serde_json::Value = serde_json::from_str(&a).map_err(|e| e.to_string())?;
        match v.get("path").and_then(serde_json::Value::as_str) {
            Some(p) if v["ok"] == true => Ok(PathBuf::from(p)),
            _ => Err(v.get("error").and_then(serde_json::Value::as_str).unwrap_or("the server did not write it").to_string()),
        }
    }

    fn remove_private(&self, name: &str) {
        let req = ferrum_agent::customize::ops::Request::RemovePrivate { name: name.to_string() };
        let _ = self.agents.host.customize(&req.to_json().to_string(), Duration::from_secs(10));
    }

    fn spawn(&self, spec: &SpawnSpec, gate: Option<&SpawnGate>, _cancelled: &dyn Fn() -> bool) -> Result<Transport, SpawnError> {
        if gate.is_some_and(SpawnGate::take_forced_refusal) {
            return Err(SpawnError::Gate(SpawnGate::refusal()));
        }
        let a = &self.agents;
        let fail = |m: String| SpawnError::Failed(format!("{m} ({})", a.label));
        let cwd = to_remote(&spec.cwd).ok_or_else(|| fail(format!("the working directory {} is not a path of the remote host", spec.cwd.display())))?;
        let args = spec
            .args
            .iter()
            .map(|x| {
                #[cfg(unix)]
                let b = {
                    use std::os::unix::ffi::OsStrExt;
                    x.as_bytes().to_vec()
                };
                #[cfg(not(unix))]
                let b = x.to_string_lossy().into_owned().into_bytes();
                ferrum_remote::wire::Bytes(b)
            })
            .collect();
        // only what the server accepts (it drops everything else too): the variables the
        // ACP adapters need, never a loader / start-up variable; the Vault address only for
        // the port this host's server reported (never `Debug`-format `env` or the
        // `OpenAgentChild` below: they hold the chat's token)
        let env = spawn_env(&spec.env.set, a.relay_port());
        let argv: Vec<String> = spec.args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
        if let Some(bad) = ferrum_agent::launchguard::forbidden_in_with(&argv, &spec.chosen_modes) {
            return Err(fail(format!("refused: `{bad}` is never passed to an agent")));
        }
        // The decision goes WITH the spawn: the server scans, compares and spawns in one step.
        let ticket = gate.map(|g| {
            let (accepted, once, decision) = g.ticket();
            AgentGateW { tag: g.spawn_profile().tag, accepted: accepted.map(|k| ferrum_remote::wire::Bytes(k.to_vec())), once, decision }
        });
        let open = OpenAgentChild {
            program: program_w(&self.program),
            expect: self.expect.as_deref().and_then(to_remote),
            args,
            env,
            env_programs: self.env_programs.iter().map(|(v, p)| (v.clone(), program_w(p))).collect(),
            cwd,
            root: a.root_remote.clone(),
            trusted: a.host.trusted(),
            gate: ticket,
            // set by `RemoteAgentHost::spawn` (its own channel)
            host: 0,
            // the user's Auto (the server lets `--permission-mode auto` pass only then)
            user_modes: spec.chosen_modes.clone(),
        };
        match a.host.spawn(open, Duration::from_secs(60)) {
            Ok(child) => {
                if let Some(g) = gate {
                    g.settle(child.control.gate_used(), false);
                }
                let sup: Arc<dyn Supervisor> = Arc::new(RemoteSupervisor { control: child.control });
                Ok(Transport { reader: Box::new(child.stdout), writer: Box::new(child.stdin), stderr: Some(Box::new(child.stderr)), supervisor: Some(sup) })
            }
            Err(SpawnRefused::Gate(m)) => {
                if let Some(g) = gate {
                    g.settle(false, true);
                }
                Err(SpawnError::Gate(m))
            }
            Err(SpawnRefused::Other(m)) => Err(fail(m)),
        }
    }

    fn host_label(&self) -> Option<String> {
        Some(self.agents.label.clone())
    }
}

// ---------------------------------------------------------------- path facts for the policy

/// The policy's file-system probe for a remote folder. `blocking` (background threads
/// only): a path the cache does not have is fetched; otherwise (the UI thread) it is
/// "not known yet" and a fetch is queued.
pub struct RemoteFs {
    pub agents: Arc<RemoteAgents>,
    pub blocking: bool,
}

impl RemoteFs {
    fn fact(&self, p: &Path) -> Option<Fact> {
        if let Some(f) = self.agents.facts.get(p) {
            return Some(f);
        }
        if self.blocking {
            self.agents.fetch(std::slice::from_ref(&p.to_path_buf()));
            return self.agents.facts.get(p);
        }
        self.agents.facts.misses.fetch_add(1, Ordering::Relaxed);
        self.agents.want(std::slice::from_ref(&p.to_path_buf()));
        None
    }
}

impl FsProbe for RemoteFs {
    fn canonicalize(&self, p: &Path) -> std::io::Result<PathBuf> {
        match self.fact(p).map(|f| f.located) {
            Some(Ok(l)) if l.meta.is_some() => Ok(l.real),
            Some(Ok(_)) => Err(std::io::Error::new(std::io::ErrorKind::NotFound, "no such file or directory")),
            Some(Err(e)) => Err(std::io::Error::other(e)),
            None => Err(std::io::Error::other(format!("{} has not reported this path yet", self.agents.label))),
        }
    }

    fn meta(&self, p: &Path) -> Option<FsMeta> {
        self.fact(p)?.located.ok()?.meta
    }

    fn locate(&self, p: &Path, _rules: PathRules) -> Result<Located, String> {
        match self.fact(p) {
            Some(f) => f.located,
            None => Err(format!("`{}`: {} has not reported this path yet", p.display(), self.agents.label)),
        }
    }

    fn disk_stamp(&self, p: &Path) -> Option<(u64, Option<SystemTime>)> {
        let s = self.agents.facts.get(p)?.stamp?;
        let t = (s.mtime_ns >= 0).then(|| SystemTime::UNIX_EPOCH + Duration::from_nanos(s.mtime_ns as u64));
        Some((s.len, t))
    }
}

// ---------------------------------------------------------------- file text for card diffs

/// The bridges' file reads in a remote folder: Ferrum's policy on the server's facts,
/// then a bounded read by the server. Called on the bridges' threads (blocking is fine).
pub struct RemoteView {
    pub agents: Arc<RemoteAgents>,
    pub cfg: PolicyConfig,
}

impl FileView for RemoteView {
    fn read(&self, roots: &[PathBuf], path: &Path, max: u64) -> Result<String, NotRead> {
        let fs = RemoteFs { agents: self.agents.clone(), blocking: true };
        // fresh facts for this read (the cache may be from an earlier message)
        self.agents.fetch(std::slice::from_ref(&path.to_path_buf()));
        let p = Policy::new(self.cfg.clone());
        if !p.may_show(&fs, path) {
            return Err(NotRead::Refused("Ferrum's policy does not show this file".into()));
        }
        if !matches!(p.check_read(&fs, path).0, Verdict::Allow) {
            return Err(NotRead::Refused("Ferrum's policy asks before this file is read (sensitive)".into()));
        }
        let rroots: Vec<RemotePath> = roots.iter().filter_map(|r| to_remote(r)).collect();
        let Some(rp) = to_remote(path) else { return Err(NotRead::Outside) };
        match self.agents.host.read(&rroots, &rp, max) {
            Ok(t) => Ok(t),
            Err((true, _)) => Err(NotRead::Missing),
            Err((false, why)) => Err(NotRead::Refused(why)),
        }
    }

    fn real_dir(&self, path: &Path) -> Option<PathBuf> {
        self.agents.fetch(std::slice::from_ref(&path.to_path_buf()));
        let f = self.agents.facts.get(path)?;
        let l = f.located.ok()?;
        l.meta.filter(|m| m.is_dir || m.is_symlink)?;
        // a link: the real location must be a directory too
        if l.real != path {
            self.agents.fetch(std::slice::from_ref(&l.real));
            if !self.agents.facts.get(&l.real).is_some_and(|f| f.dir()) {
                return None;
            }
        }
        Some(l.real)
    }

    fn real_target(&self, path: &Path) -> Option<PathBuf> {
        self.agents.fetch(std::slice::from_ref(&path.to_path_buf()));
        let l = self.agents.facts.get(path)?.located.ok()?;
        // a final link must lead to something that exists (a dangling one: not known)
        if l.meta.is_some_and(|m| m.is_symlink) {
            self.agents.fetch(std::slice::from_ref(&l.real));
            if !self.agents.facts.get(&l.real).is_some_and(|f| f.located.as_ref().is_ok_and(|x| x.meta.is_some())) {
                return None;
            }
        }
        Some(l.real)
    }

    fn rules(&self) -> PathRules {
        PathRules::Posix
    }
}

/// A snapshot message that failed (not sent, or not answered in time on a live
/// connection): the slots it was to forget, and its own (the server may have taken it after
/// all), go with the next message on this host (`released` is this host's own list).
fn put_back(released: &Mutex<Vec<u32>>, forget: Vec<u32>, slot: Option<u32>) {
    lock(released).extend(forget.into_iter().chain(slot));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// what a failed message was to release is released with the next one.
    #[test]
    fn slots_a_failed_message_was_to_release_are_kept_for_the_next() {
        let r = Mutex::new(vec![9]);
        put_back(&r, vec![2, 3], Some(4));
        assert_eq!(*lock(&r), vec![9, 2, 3, 4]);
    }

    #[test]
    fn the_inspector_finds_the_paths_the_policy_will_check() {
        let line = br#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"tool_call","toolCallId":"t","locations":[{"path":"/w/a.rs","line":3},{"path":"/w/b.rs"}],"content":[{"type":"diff","path":"/w/c.rs","oldText":"/not/a/path","newText":"x"}],"rawInput":{"command":"cat /etc/passwd","path":"relative"}}}}"#;
        let mut found = paths_in_message(line);
        found.sort();
        assert_eq!(found, vec![PathBuf::from("/w/a.rs"), PathBuf::from("/w/b.rs"), PathBuf::from("/w/c.rs")]);
        assert_eq!(paths_in_message_with_diffs(line).1, vec![PathBuf::from("/w/c.rs")], "the diff's path: its text is fetched too");
        let cwd = br#"{"id":1,"method":"terminal/create","params":{"command":"ls","cwd":"/w/sub"}}"#;
        assert_eq!(paths_in_message(cwd), vec![PathBuf::from("/w/sub")]);
        // text deltas cost nothing
        assert!(paths_in_message(br#"{"method":"session/update","params":{"update":{"content":{"text":"/home/x is a path in prose"}}}}"#).is_empty());
        assert!(paths_in_message(b"not json \"path\"").is_empty());
    }

    #[test]
    fn remote_paths_keep_their_spelling() {
        let r = RemotePath::parse("/home/me/proj/a b.rs").unwrap();
        let p = from_remote(&r);
        assert_eq!(p, PathBuf::from("/home/me/proj/a b.rs"));
        assert_eq!(to_remote(&p), Some(r));
        assert_eq!(to_remote(Path::new("relative/x")), None);
        assert_eq!(to_remote(Path::new("C:\\Users\\me")), None, "a Windows path is not a path of the remote host");
    }

    #[test]
    fn reasons_are_interned_and_bounded() {
        let a = intern("Git hooks run commands");
        assert_eq!(a, "Git hooks run commands");
        assert!(std::ptr::eq(a, intern("Git hooks run commands")));
    }
}

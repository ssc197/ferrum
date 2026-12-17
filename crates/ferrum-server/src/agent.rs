//! Agents inside the distribution (protocol 5, capability `agents`).
//!
//! The editor on Windows keeps the ACP client, the bridges and the UI; THIS side owns
//! everything that touches the agent's file system or processes:
//!
//! * [`AgentHost`] (`OpenAgentHost`, one per window): program resolution in the distro's
//!   login `PATH` with the program policy (absolute entries only, Windows interop entries
//!   dropped, never inside the workspace), status / feature probes in a neutral directory,
//!   the project-configuration scan, folder snapshots and their differences, path facts for
//!   the editor's policy, and bounded file reads inside the workspace roots. Every request
//!   runs on a short-lived thread (a scan can take seconds); the channel worker never blocks.
//! * [`AgentChild`] (`OpenAgentChild`, one channel per agent process): the open message is
//!   the spawn request. The server resolves the program ITSELF (a built-in agent by its
//!   fixed name; a user-defined one only as an absolute path outside the folder), runs
//!   the project-configuration scan and compares it with the key the client accepted, and
//!   spawns — one step on one thread, so nothing can change between the check and the
//!   spawn. Then it relays stdin / stdout / stderr as opaque bytes and reports the exit.
//!   Protocol 6 (`agent-guard`): the
//!   gate is required, a once-only decision passes once per id, the child gets the folder
//!   and trust of the agent host channel it names, the forbidden permission flags are
//!   refused and only allow-listed environment variables pass.
//!
//! Containment: every agent runs under the agent reaper (this binary in
//! `--ferrum-agent-reaper` mode: a child subreaper with a parent-death signal), in its own
//! process group, with the cgroup / sampled-tree containment of `ferrum_agent::contain`.
//! The channel closing (the client's `Close`, a server shutdown, the client's pipe ending)
//! kills the whole tree; the server is itself a child subreaper and kills every remaining
//! descendant when it shuts down; when the server is killed, the reaper's parent-death
//! signal takes the tree down.
//!
//! Energy: nothing here polls. Relay threads block in `read` / on a queue; an idle agent
//! costs no wakeup on either side.

use crate::conv::{np, rp};
use crate::host::{Cx, Service};
use ferrum_agent::bridge::paths::{FileView, NotRead, RootsFileView};
use ferrum_agent::manifest::{self, Manifest};
use ferrum_agent::policy::{FsProbe, PathRules, StdFs};
use ferrum_agent::project_config::{self, LaunchProfile};
use ferrum_agent::transport::{EnvSpec, SpawnSpec, SpawnTarget, Supervisor};
use ferrum_remote_proto::msg::{self, AgentDiffW, AgentPathW, AgentProgramW, AgentStampW, Msg, code};
use ferrum_remote_proto::wire::Bytes;
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Bytes of stdin the client may have unacknowledged (see `AgentStdinAck`).
pub const STDIN_WINDOW: usize = 256 * 1024;
/// Largest stdout / stderr chunk in one message.
const CHUNK: usize = 32 * 1024;
/// Requests of one agent host channel running at once.
const MAX_REQUESTS: usize = 8;
/// Snapshots one channel keeps.
const MAX_SLOTS: usize = 16;
/// Differences sent for one snapshot comparison (more: `diff_cut`, the Review says so).
const MAX_DIFF: usize = 20_000;
/// Paths of one `AgentStat`.
const MAX_STAT: usize = 4096;
/// The probes a client may ask for (the agent CLIs' own help / version / status commands).
const PROBES: &[&[&str]] = &[&["--help"], &["--version"], &["auth", "--help"], &["auth", "status", "--json"], &["login", "status"]];

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn home() -> PathBuf {
    let h = crate::loginenv::vars().iter().find(|(k, _)| k == "HOME").map(|(_, v)| PathBuf::from(v)).or_else(|| std::env::var_os("HOME").map(PathBuf::from));
    h.filter(|h| h.is_absolute() && h.is_dir()).unwrap_or_else(std::env::temp_dir)
}

// ---------------------------------------------------------------- Agent Mode (protocol 15)

/// This host's scratch root for Agent Mode's chats without a project
/// (`ferrum_agent::scratch::host_root` of the server's environment; never inside the
/// server's own `~/.ferrum-server`).
pub fn scratch_root() -> Result<PathBuf, String> {
    ferrum_agent::scratch::host_root(&|k| std::env::var_os(k), &[home().join(".ferrum-server")])
}

/// Is `p` (canonical) a scratch folder of this host? From the path, owner and mode, now.
pub fn is_scratch(p: &Path) -> bool {
    scratch_root().is_ok_and(|r| ferrum_agent::scratch::is_scratch_in(&r, p))
}

/// `ScratchNew`: a new scratch folder on this host.
pub fn scratch_new(id: u64) -> msg::ScratchMade {
    let made = scratch_root().and_then(|r| ferrum_agent::scratch::create_in(&r, &ferrum_agent::scratch::today()));
    match made {
        Ok(p) => {
            log::info!("agent mode: scratch folder {} made", p.display());
            msg::ScratchMade { id, path: Some(rp(&p)), error: String::new() }
        }
        Err(e) => msg::ScratchMade { id, path: None, error: e },
    }
}

/// `AgentFind`: which programs this server would start (resolution only, nothing runs).
pub fn agent_find(q: &msg::AgentFind) -> msg::AgentFound {
    msg::AgentFound { id: q.id, found: q.programs.iter().take(64).map(|p| resolve_program(p, &[]).is_ok()).collect() }
}

/// Most paths one `AgentPaths` answers (the client asks for 400 per query, or for the whole
/// list (up to this many) once, to narrow it itself).
const MAX_PATHS: usize = 20_000;

type Listed = Arc<(Vec<String>, bool)>;

/// Seconds a listing is shared: while it is younger the folder is not walked again; an older one
/// is replaced by the next question (an age check on demand, no timer).
const LISTING_FRESH: Duration = Duration::from_secs(5);

/// The listings `AgentPaths` answers from, one walk at a time per folder: a question that finds
/// a fresh listing takes it; one that finds an older listing takes it AT ONCE and a walk on its
/// own thread replaces it for the next question (nobody waits for a walk who has a list); only the
/// first question ever for a folder waits for the walk (bounded by the walk's own limit). So a
/// popup asking at every keystroke, or several windows, never run walks side by side, never freeze
/// on one, and never fill the channel's request slots waiting.
struct Listings {
    folders: Arc<Mutex<HashMap<PathBuf, Listing>>>,
    done: Arc<Condvar>,
}

#[derive(Default)]
struct Listing {
    at: Option<std::time::Instant>,
    last: Option<Listed>,
    walking: bool,
}

/// Folders whose last listing is kept (the oldest idle ones go).
const LISTING_FOLDERS: usize = 4;

type Walk = Arc<dyn Fn() -> Listed + Send + Sync>;

impl Listings {
    fn new() -> Listings {
        Listings { folders: Arc::new(Mutex::new(HashMap::new())), done: Arc::new(Condvar::new()) }
    }

    /// The walk is over (or died): the folder is not "walking" any more, `made` is its listing.
    fn finish(folders: &Mutex<HashMap<PathBuf, Listing>>, done: &Condvar, root: &Path, made: Option<Listed>) {
        let mut g = lock(folders);
        if let Some(e) = g.get_mut(root) {
            e.walking = false;
            if let Some(l) = made {
                e.last = Some(l);
                e.at = Some(std::time::Instant::now());
            }
        }
        while g.len() > LISTING_FOLDERS {
            let Some(old) = g.iter().filter(|(_, e)| !e.walking).min_by_key(|(_, e)| e.at).map(|(k, _)| k.clone()) else { break };
            g.remove(&old);
        }
        done.notify_all();
    }

    /// The listing of `root`; `walk` makes a new one (at most one runs at a time per folder).
    fn get(&self, root: &Path, fresh: Duration, walk: Walk) -> Listed {
        let mut g = lock(&self.folders);
        let old = loop {
            let e = g.entry(root.to_path_buf()).or_default();
            if let (Some(l), Some(at)) = (&e.last, e.at)
                && at.elapsed() < fresh
            {
                return l.clone();
            }
            if e.walking {
                if let Some(l) = &e.last {
                    return l.clone();
                }
                g = self.done.wait(g).unwrap_or_else(|e| e.into_inner());
                continue;
            }
            e.walking = true;
            break e.last.clone();
        };
        drop(g);
        // a walk that panics must not leave the folder "walking" for ever
        struct Done(Arc<Mutex<HashMap<PathBuf, Listing>>>, Arc<Condvar>, PathBuf, Option<Listed>);
        impl Drop for Done {
            fn drop(&mut self) {
                Listings::finish(&self.0, &self.1, &self.2, self.3.take());
            }
        }
        let mut done = Done(self.folders.clone(), self.done.clone(), root.to_path_buf(), None);
        match old {
            // an older list exists: it answers now, the walk replaces it for the next question
            Some(old) => {
                // (a failed spawn drops the closure and its guard: "walking" is cleared, the old list stays)
                let _ = std::thread::Builder::new().name("ferrum-agent-listing".into()).spawn(move || {
                    let v = walk();
                    done.3 = Some(v);
                    drop(done);
                });
                old
            }
            // the first question ever: it waits for the walk
            None => {
                let v = walk();
                done.3 = Some(v.clone());
                v
            }
        }
    }
}

/// The relative files of `root` for `AgentPaths` (and whether the walk was cut short), from the
/// shared [`Listings`].
fn listed_files(root: &Path) -> Listed {
    use std::sync::LazyLock;
    use std::time::Instant;
    static LISTINGS: LazyLock<Listings> = LazyLock::new(Listings::new);
    const WALK: Duration = Duration::from_secs(10);
    const ENTRIES: usize = 200_000;
    let r = root.to_path_buf();
    LISTINGS.get(
        root,
        LISTING_FRESH,
        Arc::new(move || {
            let tree = ferrum_workspace::finder::list_tree(&r, ENTRIES, Instant::now() + WALK, &|| false);
            let rels: Vec<String> = tree.files.iter().filter_map(|p| p.strip_prefix(&r).ok()).map(|p| p.to_string_lossy().replace('\\', "/")).filter(|p| !p.is_empty()).collect();
            Arc::new((rels, tree.truncated))
        }),
    )
}

/// A program of the distro found by the program policy.
pub struct Found {
    pub path: PathBuf,
    /// What is executed: the interpreter of an `env` script and its arguments, then the
    /// script; or just the program.
    pub launch: Vec<OsString>,
    pub len: u64,
    pub mtime: Option<(i64, u32)>,
}

/// Resolve a command among the distro's Linux programs: the login `PATH` without relative
/// entries and without the Windows entries WSL interop appends, never inside `roots` (also
/// after resolving links). `Err((refused, why))`.
fn resolve_command(command: &str, roots: &[PathBuf]) -> Result<PathBuf, (bool, String)> {
    use ferrum_platform::program::ResolveError;
    use std::os::unix::fs::PermissionsExt;
    let path = crate::loginenv::linux_only_path(&crate::loginenv::path(), &crate::env::automount_root());
    let mut forbidden: Vec<String> = roots.iter().map(|r| r.to_string_lossy().into_owned()).collect();
    forbidden.extend(roots.iter().filter_map(|r| std::fs::canonicalize(r).ok()).map(|r| r.to_string_lossy().into_owned()));
    // a relative PATH entry would resolve against the agent's working directory (a root)
    let cwds = forbidden.clone();
    let is_exec = |p: &str| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    let found = ferrum_platform::program::resolve_unix(command, Some(&path), &cwds, &forbidden, &is_exec).map_err(|e| (matches!(e, ResolveError::Refused(_)), e.to_string()))?;
    let real = std::fs::canonicalize(&found).map_err(|e| (false, format!("`{found}`: {e}")))?;
    let real_s = real.to_string_lossy();
    if let Some(r) = forbidden.iter().map(|r| r.trim_end_matches('/')).find(|r| !r.is_empty() && (real_s == *r || real_s.strip_prefix(r).is_some_and(|x| x.starts_with('/')))) {
        return Err((true, format!("`{found}` resolves into the workspace folder `{r}`; refusing to run it")));
    }
    Ok(PathBuf::from(found))
}

/// Resolve an agent program (see [`resolve_command`]); a built-in name must be one the
/// server knows. An `env` script's interpreter is resolved by the same policy.
pub fn resolve_program(p: &AgentProgramW, roots: &[PathBuf]) -> Result<Found, (bool, String)> {
    let name = p.name.trim();
    if name.is_empty() || name.contains('\0') {
        return Err((true, "refused: empty program name".into()));
    }
    // a terminal agent's command is resolved by `AgentResolve` (and its own start) only:
    // never probed, found or spawned as an agent child (a bare name would get round the
    // absolute-path rule of user-defined agents below)
    if p.terminal {
        return Err((true, "refused: a terminal agent's program is not run here".into()));
    }
    if !p.user_defined && !ferrum_agent::registry::BUILTIN_PROGRAMS.contains(&name) {
        return Err((true, format!("refused: `{name}` is not a built-in agent program")));
    }
    // a user-defined agent (the client took its command from the USER settings layer): only
    // as an absolute path, never a name looked up on PATH (any program there would do), and
    // never inside the folder (below)
    if p.user_defined && !name.starts_with('/') {
        return Err((true, format!("refused: a user-defined agent on this host must name its program by an absolute path in your user settings (`{name}` is not one)")));
    }
    let path = resolve_command(name, roots)?;
    let resolve = |n: &str, r: &[PathBuf]| resolve_command(n, r).map_err(|e| e.1);
    // the shared program rule (`ferrum_platform::cli`): an `env` script's interpreter by the
    // same policy
    let launch = ferrum_platform::cli::Program::of_path(path.clone(), roots, &resolve).map_err(|e| (e.contains("refus") || e.contains("workspace"), e))?.launch();
    Ok(found(path, launch))
}

fn found(path: PathBuf, launch: Vec<OsString>) -> Found {
    let md = std::fs::metadata(&path).ok();
    let mtime = md.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| (d.as_secs() as i64, d.subsec_nanos()));
    Found { len: md.map_or(0, |m| m.len()), mtime, path, launch }
}

/// A terminal agent's `command` (`AgentResolve` of `AgentProgramW { terminal: true }`, and
/// the start of an `OpenTerminal` with `agent_host`): a bare name or an absolute path, by the
/// program policy of [`resolve_command`] (the login `PATH`'s absolute Linux entries, never
/// through a relative or empty entry, never inside the folder, also after resolving links),
/// then its `env` interpreter by the same policy (`registry::launch_of`). Nothing is run.
pub fn resolve_terminal(command: &str, roots: &[PathBuf]) -> Result<Found, (bool, String)> {
    let name = command.trim();
    if name.is_empty() || name.contains('\0') {
        return Err((true, "refused: empty program name".into()));
    }
    let path = resolve_command(name, roots)?;
    let resolve = |n: &str, r: &[PathBuf]| resolve_command(n, r).map_err(|e| e.1);
    let launch = ferrum_agent::registry::launch_of(path.clone(), roots, &resolve).map_err(|e| (e.contains("refus") || e.contains("workspace"), e))?.launch();
    Ok(found(path, launch))
}

/// The environment of agent processes and probes: the server's own with the captured login
/// environment on top (the user's `PATH`, version managers, `SSH_AUTH_SOCK`), then `extra`.
/// The Vault address is never taken from the login environment (any spelling of its name):
/// an agent has it only when its spawn request set it for this server's own relay port
/// (the server's own environment's is removed by the spawn itself).
fn agent_env(extra: &[(String, String)]) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = crate::loginenv::vars()
        .iter()
        .filter(|(k, _)| !ferrum_agent::launchguard::is_vault_url_var(k.as_ref()) && !extra.iter().any(|(e, _)| e == k))
        .cloned()
        .collect();
    env.extend(extra.iter().cloned());
    env
}

fn stamp_w(s: &manifest::Stamp) -> AgentStampW {
    AgentStampW { len: s.len, mtime_ns: s.mtime_ns, ctime_ns: s.ctime_ns, ino: s.ino, mode: s.mode, kind: s.kind as u8, dev: 0, born_ns: 0 }
}

/// [`stamp_w`] of `p` with its device and creation time (a folder's identity
/// for the client's per-folder settings; a reused inode number is another folder).
fn stamp_w_at(s: &manifest::Stamp, p: &Path) -> AgentStampW {
    let mut w = stamp_w(s);
    if let Ok(m) = std::fs::symlink_metadata(p) {
        use std::os::unix::fs::MetadataExt;
        w.dev = m.dev();
        w.born_ns = m.created().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos().min(i64::MAX as u128) as i64);
    }
    w
}

// ---------------------------------------------------------------- the agent host channel

/// One agent host channel: its folder (canonical) and trust, as opened; what it answers;
/// the once-only decisions an agent spawn of this connection already used.
pub struct HostShared {
    root: PathBuf,
    /// The folder as the client named it, when its links make that another path than
    /// `root` (a chat started in a terminal there may have recorded either).
    opened: Option<PathBuf>,
    trusted: bool,
    /// The folder is a scratch folder of this host (Agent Mode, protocol 15): routines never
    /// run in one.
    scratch: bool,
    once_used: Mutex<std::collections::HashSet<u64>>,
    slots: Mutex<HashMap<u32, Arc<Manifest>>>,
    running: AtomicUsize,
    /// Requests answered (tests, diagnostics).
    done: AtomicU64,
    /// The stop flags of the routine runs in progress, by request id: set by the client's
    /// `Cancel` of that request and by the channel's close (a run never outlives its window).
    cancels: Mutex<HashMap<u64, Arc<AtomicBool>>>,
    /// The search for nested instruction files of the folder, done once and reused by every
    /// configuration check of this channel (`project_config::WalkCache`): a check before a
    /// message reads the known files only. A snapshot that lists a nested instruction file
    /// the search did not find makes the next check search again first.
    walks: Arc<project_config::WalkCache>,
    /// The folder's snapshots: one walk, then each snapshot updated with the changes the file
    /// system reported (`manifest::Tracker`).
    tracker: Mutex<manifest::Tracker>,
}

/// The open agent host channels of one connection (channel -> its folder, trust and the
/// once-only decisions used): an agent child or a terminal agent names one.
pub type AgentHosts = Mutex<HashMap<u32, Arc<HostShared>>>;

pub struct AgentHost {
    sh: Arc<HostShared>,
}

impl AgentHost {
    /// Registered with the connection (`Host::agent_hosts`) until the channel closes: agent
    /// child channels name it and get its folder and trust.
    pub fn open(cx: &Cx, o: msg::OpenAgentHost) -> Result<AgentHost, (u16, String)> {
        let root = np(&o.root);
        if !root.is_absolute() || !root.is_dir() {
            return Err((code::NOT_FOUND, format!("{} is not a folder", root.display())));
        }
        let opened = root.clone();
        let root = std::fs::canonicalize(&root).map_err(|e| (code::NOT_FOUND, format!("{}: {e}", root.display())))?;
        let opened = (opened != root).then_some(opened);
        let tracker = manifest::Tracker::new(&root, manifest::MAX_ENTRIES);
        let scratch = is_scratch(&root);
        let sh = Arc::new(HostShared {
            root,
            opened,
            trusted: o.trusted,
            scratch,
            once_used: Mutex::new(std::collections::HashSet::new()),
            slots: Mutex::new(HashMap::new()),
            running: AtomicUsize::new(0),
            done: AtomicU64::new(0),
            cancels: Mutex::new(HashMap::new()),
            walks: project_config::WalkCache::new(),
            tracker: Mutex::new(tracker),
        });
        lock(&cx.host.agent_hosts).insert(cx.chan, sh.clone());
        Ok(AgentHost { sh })
    }
}

fn answer(sh: &HostShared, m: Msg) -> Msg {
    let roots = std::slice::from_ref(&sh.root);
    match m {
        Msg::AgentResolve(q) => match if q.program.terminal { resolve_terminal(&q.program.name, roots) } else { resolve_program(&q.program, roots) } {
            Ok(f) => msg::AgentResolved { id: q.id, path: Some(rp(&f.path)), refused: false, error: String::new(), launch: f.launch.iter().map(|a| Bytes(a.as_bytes().to_vec())).collect(), len: f.len, mtime: f.mtime }.into(),
            Err((refused, error)) => msg::AgentResolved { id: q.id, path: None, refused, error, launch: Vec::new(), len: 0, mtime: None }.into(),
        },
        Msg::AgentProbe(q) => {
            let allowed = PROBES.iter().any(|p| p.len() == q.args.len() && p.iter().zip(&q.args).all(|(a, b)| a == b));
            if !allowed {
                return msg::Error { id: q.id, code: code::REFUSED, message: format!("refused: `{}` is not a probe Ferrum runs", q.args.join(" ")) }.into();
            }
            let ran = resolve_program(&q.program, roots).ok().and_then(|f| {
                let (prog, pre) = f.launch.split_first()?;
                let mut args: Vec<String> = pre.iter().map(|a| a.to_string_lossy().into_owned()).collect();
                args.extend(q.args.iter().cloned());
                let timeout = Duration::from_millis((q.timeout_ms as u64).clamp(1000, 30_000));
                // in the user's home, never the workspace: agent CLIs read configuration from their cwd
                ferrum_agent::registry::run_probe(Path::new(prog), &args, timeout, &agent_env(&[]), &home())
            });
            match ran {
                Some((c, output)) => msg::AgentProbeDone { id: q.id, ran: true, code: c, output }.into(),
                None => msg::AgentProbeDone { id: q.id, ran: false, code: -1, output: String::new() }.into(),
            }
        }
        Msg::AgentPaths(q) => {
            // the regular files of the folder, with the file finder's ignore rules (`.gitignore`
            // files are read by the walker, Git is never run; `.git` is skipped, links are not
            // followed), from one recent walk
            let (rels, truncated) = &*listed_files(&sh.root);
            let limit = (q.limit as usize).min(MAX_PATHS);
            let (paths, more) = ferrum_agent::fuzzy::rank(rels.iter().map(String::as_str), &q.query, limit);
            msg::AgentPathsDone { id: q.id, paths, more: more || *truncated }.into()
        }
        Msg::AgentScan(q) => {
            let c = sh.walks.scan(&sh.root, &LaunchProfile { tag: q.tag });
            msg::AgentScanDone { id: q.id, json: c.to_json() }.into()
        }
        Msg::AgentSnapshot(q) => {
            let mut tracker = lock(&sh.tracker);
            let taken = tracker.snapshot();
            let m = taken.manifest;
            // a nested instruction file the configuration check's search did not find: it
            // searches again (only what the snapshot recorded anew can be new)
            let missed = match &taken.fresh {
                Some(fresh) => sh.walks.misses(&sh.root, fresh.iter().filter_map(|p| m.entries.get(p).map(|s| (p.as_path(), s.kind == 'd')))),
                None => sh.walks.misses(&sh.root, m.entries.iter().map(|(p, s)| (p.as_path(), s.kind == 'd'))),
            };
            if missed {
                sh.walks.forget(&sh.root);
            }
            let before = q.compare.and_then(|s| lock(&sh.slots).get(&s).cloned());
            let (mut diff, mut cut) = (Vec::new(), false);
            if let Some(b) = &before {
                let d = tracker.diff(b, &m);
                cut = d.len() > MAX_DIFF;
                diff = d
                    .into_iter()
                    .take(MAX_DIFF)
                    .map(|d| AgentDiffW {
                        path: rp(&d.path),
                        change: match d.change {
                            manifest::Change::Created => 0,
                            manifest::Change::Modified => 1,
                            manifest::Change::Deleted => 2,
                        },
                        dangerous: d.dangerous.unwrap_or("").to_string(),
                        after: d.after.as_ref().map(stamp_w),
                    })
                    .collect();
            }
            let truncated = m.truncated || before.as_ref().is_some_and(|b| b.truncated);
            let entries = m.entries.len() as u64;
            let mut slots = lock(&sh.slots);
            for f in &q.forget {
                slots.remove(f);
            }
            if slots.len() >= MAX_SLOTS && !slots.contains_key(&q.slot) {
                // the client forgot to drop one: the oldest slot number goes
                if let Some(k) = slots.keys().min().copied() {
                    slots.remove(&k);
                }
            }
            slots.insert(q.slot, m);
            msg::AgentSnapshotDone { id: q.id, entries, truncated, compared: before.is_some(), diff, diff_cut: cut }.into()
        }
        Msg::AgentStat(q) => {
            if q.paths.len() > MAX_STAT {
                return msg::Error { id: q.id, code: code::TOO_LARGE, message: format!("more than {MAX_STAT} paths") }.into();
            }
            let facts = q
                .paths
                .iter()
                .map(|p| {
                    let p = np(p);
                    let stamp = manifest::stamp_of(&p).map(|s| stamp_w_at(&s, &p));
                    if !p.is_absolute() {
                        return AgentPathW { real: None, error: format!("`{}` is not an absolute path", p.display()), exists: false, is_symlink: false, is_dir: false, hard_links: 0, len: 0, stamp: None };
                    }
                    match StdFs.locate(&p, PathRules::Host) {
                        Ok(l) => AgentPathW {
                            real: Some(rp(&l.real)),
                            error: String::new(),
                            exists: l.meta.is_some(),
                            is_symlink: l.meta.is_some_and(|m| m.is_symlink),
                            is_dir: l.meta.is_some_and(|m| m.is_dir),
                            hard_links: l.meta.map_or(0, |m| m.hard_links),
                            len: l.meta.map_or(0, |m| m.len),
                            stamp,
                        },
                        Err(error) => AgentPathW { real: None, error, exists: false, is_symlink: false, is_dir: false, hard_links: 0, len: 0, stamp },
                    }
                })
                .collect();
            msg::AgentStatDone { id: q.id, facts }.into()
        }
        Msg::AgentCustomize(q) => {
            let answer = match serde_json::from_str::<serde_json::Value>(&q.json).ok().as_ref().and_then(ferrum_agent::customize::ops::Request::from_json) {
                Some(req) => customize(sh, &req),
                None => serde_json::json!({"ok": false, "error": "refused: not a request this server knows"}),
            };
            msg::AgentCustomizeDone { id: q.id, json: answer.to_string() }.into()
        }
        Msg::AgentRoutine(q) => {
            let stop = Arc::new(AtomicBool::new(false));
            lock(&sh.cancels).insert(q.id, stop.clone());
            let json = routine(sh, &q.json, &stop).to_string();
            lock(&sh.cancels).remove(&q.id);
            msg::AgentRoutineDone { id: q.id, json }.into()
        }
        Msg::AgentHistory(q) => msg::AgentHistoryDone { id: q.id, json: history(sh, &q.json).to_string() }.into(),
        Msg::AgentRead(q) => {
            // only inside this channel's folder, whatever roots the client names: every root
            // by its REAL path (a link inside the folder pointing out is not a root), and the
            // read is judged against those real paths
            let roots: Vec<PathBuf> = q.roots.iter().map(np).filter(|r| r.is_absolute()).filter_map(|r| std::fs::canonicalize(r).ok()).filter(|c| c.starts_with(&sh.root)).collect();
            let path = np(&q.path);
            let lexical = path.is_absolute() && !path.components().any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::CurDir));
            // the client's spelling must be inside a root it named (as before), the real
            // path inside a root's real path (the file view checks both again)
            let named = lexical && q.roots.iter().map(np).any(|r| path.starts_with(&r));
            let read = if !named {
                Err(NotRead::Outside)
            } else {
                match std::fs::canonicalize(&path) {
                    Ok(real) => RootsFileView.read(&roots, &real, q.max.min(8 << 20)),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(NotRead::Missing),
                    Err(e) => Err(NotRead::Refused(e.to_string())),
                }
            };
            match read {
                Ok(text) => msg::AgentReadDone { id: q.id, kind: 0, text, why: String::new() }.into(),
                Err(NotRead::Missing) => msg::AgentReadDone { id: q.id, kind: 2, text: String::new(), why: NotRead::Missing.why() }.into(),
                Err(e) => msg::AgentReadDone { id: q.id, kind: 1, text: String::new(), why: e.why() }.into(),
            }
        }
        other => match other.request_id() {
            Some(id) => msg::Error { id, code: code::UNSUPPORTED, message: format!("{} is not an agent host request", other.name()) }.into(),
            None => msg::Error { id: 0, code: code::INVALID, message: "not a request".into() }.into(),
        },
    }
}

/// A chat-history request of a WSL window (protocol 12): Claude Code's store of THIS
/// channel's folder only (whatever the request says), read bounded and without following
/// links; trash only in a trusted channel, to this host's trash.
fn history(sh: &HostShared, json: &str) -> serde_json::Value {
    let Ok(req) = serde_json::from_str::<serde_json::Value>(json) else {
        return serde_json::json!({"ok": false, "error": "refused: not a request this server knows"});
    };
    let trash = |p: &Path| -> Result<(), String> {
        let base = p.parent().map(Path::to_path_buf).unwrap_or_default();
        ferrum_workspace::fsops::apply(&ferrum_workspace::fsops::ResourceOp::Delete { path: p.to_path_buf(), recursive: false, ignore_if_not_exists: false }, &[base]).map(|_| ())
    };
    let env = ferrum_agent::history::ops::Env {
        folder: sh.root.to_string_lossy().into_owned(),
        aliases: sh.opened.iter().map(|p| p.to_string_lossy().into_owned()).collect(),
        claude_dir: history_claude_dir(&agent_env(&[]), &|k| std::env::var(k).ok()),
        also: None,
        trusted: sh.trusted,
        trash: &trash,
    };
    ferrum_agent::history::ops::serve(&env, &req)
}

/// Claude Code's directory in this distribution (`$CLAUDE_CONFIG_DIR`, else `$HOME/.claude`):
/// from the login environment, or this server's own when that was not captured (a shell it
/// cannot ask, a timeout), the user's home either way.
fn history_claude_dir(login: &[(String, String)], own: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let lookup = |k: &str| {
        let found = login.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        if login.is_empty() || (found.is_none() && k == "HOME") { own(k) } else { found }
    };
    ferrum_agent::customize::Homes::from_vars(&lookup).map(|h| h.claude_dir)
}

/// A routine run of a WSL window (protocol 11): in THIS channel's folder only, with this
/// server's trust flag, program policy, environment rules and gate check; the run itself
/// is `ferrum_agent::routines::run` (every permission request denied, the routine's
/// unattended mode only). The limits and the gate profile are this server's own
/// ([`routine_profile_for`]); `stop` is set by the client's cancel and by the channel's close.
fn routine(sh: &HostShared, json: &str, stop: &AtomicBool) -> serde_json::Value {
    use ferrum_agent::routines::run;
    let fail = |why: String| run::outcome_to_json(&run::RunOutcome { status: Some(ferrum_agent::routines::store::RunStatus::Failed), transcript: format!("Not run: {why}\n"), reason: Some(why), ..Default::default() });
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else { return fail("refused: not a routine request".into()) };
    let r = match ferrum_agent::routines::Routine::from_json(&v["routine"]) {
        Ok(r) => r,
        Err(e) => return fail(format!("refused: {e}")),
    };
    // the channel's folder, never another
    match std::fs::canonicalize(&r.folder) {
        Ok(c) if c == sh.root => {}
        _ => return fail(format!("refused: {} is not this window's folder", r.folder)),
    }
    let name = match r.agent {
        ferrum_agent::routines::AgentKind::Claude => "claude",
        ferrum_agent::routines::AgentKind::Codex => "codex",
    };
    let found = match resolve_program(&AgentProgramW { name: name.to_string(), user_defined: false, terminal: false }, std::slice::from_ref(&sh.root)) {
        Ok(f) => f,
        Err((_, e)) => return fail(e),
    };
    let (program, pre) = found.launch.split_first().expect("launch is never empty");
    let spawn = SpawnSpec {
        program: PathBuf::from(program),
        args: pre.to_vec(),
        env: EnvSpec { inherit: true, set: agent_env(&[]).into_iter().map(|(k, v)| (k.into(), v.into())).collect(), remove: vec![] },
        cwd: sh.root.clone(),
        target: SpawnTarget::Local,
        reaper: std::env::current_exe().ok(),
        chosen_modes: Vec::new(),
    };
    // the server's own limits, whatever the request says (`limits` in it is ignored)
    let mut options = ferrum_agent::bridge::BridgeOptions { client_version: env!("CARGO_PKG_VERSION").into(), ..Default::default() };
    options.claude.limits.user_settings_only = true;
    options.claude.limits.no_hooks = true;
    let profile = routine_profile_for(r.agent, v.get("profile").and_then(serde_json::Value::as_str).unwrap_or(""), sh.trusted);
    let spec = run::RunSpec {
        bridge: match r.agent {
            ferrum_agent::routines::AgentKind::Claude => ferrum_agent::bridge::BridgeKind::Claude,
            ferrum_agent::routines::AgentKind::Codex => ferrum_agent::bridge::BridgeKind::Codex,
        },
        root: sh.root.clone(),
        trusted: sh.trusted,
        spawn,
        options,
        profile,
        accepted: v.get("accepted").and_then(serde_json::Value::as_str).map(str::to_string),
        policy: ferrum_agent::policy::PolicyConfig { trusted: sh.trusted, roots: vec![sh.root.clone()], editor_dirs: vec![home().join(".ferrum-server")], home: Some(home()), ..Default::default() },
        deadline: run::DEFAULT_DEADLINE,
        routine: r,
    };
    run::outcome_to_json(&run::run(spec, stop))
}

/// The Agent Customizations view's requests, with this server's program policy and the
/// user's login environment (`ferrum_agent::customize::ops` holds the rules).
fn customize(sh: &HostShared, req: &ferrum_agent::customize::ops::Request) -> serde_json::Value {
    let resolve = |name: &str, roots: &[PathBuf]| -> Result<Vec<OsString>, (bool, String)> {
        let builtin = ferrum_agent::registry::BUILTIN_PROGRAMS.contains(&name);
        let p = AgentProgramW { name: name.to_string(), user_defined: false, terminal: false };
        if builtin {
            return resolve_program(&p, roots).map(|f| f.launch);
        }
        // an MCP server's program by name: the same policy (login PATH, never the folder)
        let path = resolve_command(name, roots)?;
        let r = |n: &str, r: &[PathBuf]| resolve_command(n, r).map_err(|e| e.1);
        ferrum_platform::cli::Program::of_path(path, roots, &r).map(|p| p.launch()).map_err(|e| (true, e))
    };
    let trash = |p: &Path| -> Result<(), String> {
        let base = p.parent().map(Path::to_path_buf).unwrap_or_default();
        ferrum_workspace::fsops::apply(&ferrum_workspace::fsops::ResourceOp::Delete { path: p.to_path_buf(), recursive: true, ignore_if_not_exists: true }, &[base]).map(|_| ())
    };
    let env_vars = agent_env(&[]);
    let lookup = |k: &str| env_vars.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let env = ferrum_agent::customize::ops::Env {
        root: Some(sh.root.clone()),
        trusted: sh.trusted,
        homes: ferrum_agent::customize::Homes::from_vars(&lookup),
        resolve: &resolve,
        base_env: env_vars.clone(),
        private_dir: ferrum_agent::customize::ops::default_private_dir(),
        trash: &trash,
    };
    ferrum_agent::customize::ops::serve(&env, req)
}

impl Service for AgentHost {
    fn on_msg(&mut self, cx: &Cx, m: Msg) {
        if let Msg::Cancel(c) = &m {
            // a routine run of this channel stops (the others ignore a cancel)
            if let Some(f) = lock(&self.sh.cancels).get(&c.id) {
                f.store(true, Ordering::SeqCst);
            }
            return;
        }
        let Some(id) = m.request_id() else { return };
        // No probe, scan, snapshot or read for a folder the client has not marked trusted
        // (the customizations scan is a bounded read of configuration files and is answered
        // there too: `customize::ops::serve` refuses everything else of an untrusted one).
        if !self.sh.trusted && !matches!(m, Msg::AgentCustomize(_)) {
            cx.error(id, code::REFUSED, format!("refused: the folder {} is not trusted", self.sh.root.display()));
            return;
        }
        if self.sh.scratch && matches!(m, Msg::AgentRoutine(_)) {
            cx.error(id, code::REFUSED, "refused: a routine never runs in a scratch folder".to_string());
            return;
        }
        if self.sh.running.load(Ordering::SeqCst) >= MAX_REQUESTS {
            cx.error(id, code::BUSY, "too many agent requests at once");
            return;
        }
        self.sh.running.fetch_add(1, Ordering::SeqCst);
        let (sh, link, chan) = (self.sh.clone(), cx.link.clone(), cx.chan);
        let spawned = std::thread::Builder::new().name("ferrum-agent-req".into()).spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| answer(&sh, m)));
            let out = r.unwrap_or_else(|p| msg::Error { id, code: code::PANIC, message: format!("the request panicked: {}", crate::host::panic_text(&*p)) }.into());
            sh.running.fetch_sub(1, Ordering::SeqCst);
            sh.done.fetch_add(1, Ordering::Relaxed);
            link.send(chan, &out);
        });
        if spawned.is_err() {
            self.sh.running.fetch_sub(1, Ordering::SeqCst);
            cx.error(id, code::BUSY, "cannot start a thread");
        }
    }

    fn on_wake(&mut self, _cx: &Cx) {}

    /// The window's channel closes: every routine run of it stops.
    fn shutdown(&mut self, _cx: &Cx) {
        for f in lock(&self.sh.cancels).values() {
            f.store(true, Ordering::SeqCst);
        }
    }
}

impl Drop for AgentHost {
    fn drop(&mut self) {
        for f in lock(&self.sh.cancels).values() {
            f.store(true, Ordering::SeqCst);
        }
    }
}

/// The gate profile of a routine run on this server: the limits are the server's own
/// (Claude Code: user settings only, no hooks, always — never what the client's JSON says);
/// of the client's profile only the tokens that make the key MORE specific are kept (the
/// project MCP servers / switches / instructions / project-skills choices of the window,
/// which the run itself does not load). A client profile with other limits gives another
/// key: the run then waits for approval.
///
/// In a folder this server's channel trusts (`trusted`) or not: the instruction / project-settings tokens (`instr=on`, `ps=on`) are kept only where such a
/// choice exists — in a trusted folder; an untrusted one loads neither, whatever the client
/// says.
pub fn routine_profile_for(agent: ferrum_agent::routines::AgentKind, client_tag: &str, trusted: bool) -> LaunchProfile {
    match agent {
        ferrum_agent::routines::AgentKind::Codex => LaunchProfile { tag: "codex codex-bridge".into() },
        ferrum_agent::routines::AgentKind::Claude => {
            let mut tag = "claude-code claude-bridge user_settings_only=true no_hooks=true".to_string();
            for t in client_tag.split_whitespace().skip(4) {
                let keep = (t.starts_with("mcp=") || t.starts_with("sw=")) && t.len() <= 24 && t[t.find('=').unwrap_or(0) + 1..].chars().all(|c| c.is_ascii_hexdigit());
                if keep || (trusted && (t == "instr=on" || t == "ps=on")) {
                    tag.push(' ');
                    tag.push_str(t);
                }
            }
            if !client_tag.starts_with("claude-code claude-bridge user_settings_only=true no_hooks=true") {
                tag.push_str(" limits=server");
            }
            LaunchProfile { tag }
        }
    }
}

/// The project-configuration gate of one start on host channel `sh`: a fresh scan of its
/// folder compared with what the user accepted (`g`). A once-only decision passes ONE start
/// per decision id on this host channel (a replay, or `once` without an id: refused).
/// `Ok(true)`: a once-only decision was used; `Err`: the gate's refusal text.
fn pass_gate(sh: &HostShared, g: &msg::AgentGateW) -> Result<bool, String> {
    let accepted = match &g.accepted {
        Some(Bytes(b)) => match <[u8; 32]>::try_from(b.as_slice()) {
            Ok(k) => Some(k),
            Err(_) => return Err(format!("{}: the accepted key is malformed", project_config::GATE_CHANGED)),
        },
        None => None,
    };
    let mut once_used = lock(&sh.once_used);
    let once = g.once && g.decision != 0 && !once_used.contains(&g.decision);
    let scan = sh.walks.scan(&sh.root, &LaunchProfile { tag: g.tag.clone() });
    let (ok, used_once) = project_config::decide(&scan, accepted, once);
    if !ok {
        return Err(project_config::SpawnGate::refusal());
    }
    if used_once {
        once_used.insert(g.decision);
    }
    Ok(used_once)
}

// ---------------------------------------------------------------- a terminal agent (protocol 19)

/// The refusal of a terminal agent whose program, as the server resolves it now, is not
/// exactly what the user was shown (`OpenTerminal.expect` / `expect_launch`). Fixed: no
/// path of the server's and no value of the client's.
pub const PROGRAM_CHANGED: &str = "The program changed since it was shown.";

/// What a terminal agent starts with, as [`check_terminal_agent`] decided it.
pub struct TerminalStart {
    /// The real program: `exec`, and `pre` before the client's arguments (valid UTF-8).
    pub program: ferrum_platform::cli::Program,
    /// The agent host channel's folder (canonical): the working directory.
    pub cwd: PathBuf,
    /// What the child never inherits from this server's own environment
    /// (`terminal_agent::INHERITED_ENV_REMOVED`: every `FERRUM_` name in any case, the Vault
    /// address among them), for `TerminalConfig::env_remove`.
    pub env_remove: Vec<String>,
    /// The child's `PATH`: the login `PATH` without empty, relative and in-folder entries
    /// (`cli::sanitize_path`, the rule of every program Ferrum starts); never empty.
    pub path: String,
}

/// The agent rules of a terminal agent (`OpenTerminal` with `agent_host`),
/// checked by the server itself, in this order, each
/// refusal a fixed sentence (only an environment NAME is ever quoted, never a value):
///
/// 1. `agent_host` names an open agent host channel of this connection;
/// 2. that channel is trusted;
/// 3. `cwd` is exactly its folder, by the real path;
/// 4. the start carries a gate, for a terminal agent's launch profile
///    (`project_config::is_terminal_profile`: the scan lists `TERMINAL_FILES`);
/// 5. it names a program (`shell`);
/// 6. no argument holds a NUL;
///    6b. the program's name (`COMMAND_MAX`), the arguments and the environment are within a
///    definition's own limits, in bytes ([`terminal_too_large`]), refused with [`TOO_LARGE`] before anything is
///    resolved;
///    then every environment name is valid, none loads code or chooses the program
///    (`policy::loader_env`, any case), no locale value holds a path, no two names differ only
///    by case, no value holds a NUL;
/// 7. it carries what the user was shown: `expect` and a non-empty `expect_launch`;
/// 8. the program resolves by the server's own policy ([`resolve_terminal`]);
/// 9. that resolution is `expect` and, item by item and byte for byte, `expect_launch`;
/// 10. the program's paths are UTF-8 (the terminal takes text);
/// 11. the sanitized login `PATH` keeps an entry;
/// 12. last, right before the start: the gate (a fresh scan against the accepted key; a
///     once-only decision used here).
///
/// `args` and `env` are what the client sent (what the user approved): taken as they are,
/// nothing added, nothing reordered.
pub fn check_terminal_agent(hosts: &AgentHosts, o: &msg::OpenTerminal) -> Result<TerminalStart, (u16, String)> {
    let refuse = |m: &str| (code::REFUSED, m.to_string());
    let Some(sh) = (o.agent_host != 0).then(|| lock(hosts).get(&o.agent_host).cloned()).flatten() else {
        return Err(refuse("refused: the terminal agent names no open agent host channel of this connection"));
    };
    if !sh.trusted {
        return Err(refuse("refused: the folder is not trusted"));
    }
    let cwd_ok = o.cwd.as_ref().map(np).is_some_and(|c| c.is_absolute() && std::fs::canonicalize(&c).is_ok_and(|r| r == sh.root));
    if !cwd_ok {
        return Err(refuse("refused: the working directory is not the folder of this agent host channel"));
    }
    let Some(g) = &o.gate else {
        return Err(refuse(&format!("{}: the start carries no project-configuration check; nothing was started", project_config::GATE_CHANGED)));
    };
    // the check is a terminal agent's: another profile's scan leaves out
    // the files only a terminal agent's scan lists (`TERMINAL_FILES`) and would pass empty
    if !project_config::is_terminal_profile(&LaunchProfile { tag: g.tag.clone() }) {
        return Err(refuse(&format!("{}: the start's project-configuration check is not a terminal agent's; nothing was started", project_config::GATE_CHANGED)));
    }
    let Some(command) = o.shell.as_deref().filter(|c| !c.trim().is_empty()) else {
        return Err(refuse("refused: the terminal agent names no program"));
    };
    if o.args.iter().any(|a| a.contains('\0')) {
        return Err(refuse("refused: an argument holds a NUL character"));
    }
    if command.len() > ferrum_agent::terminal_agent::COMMAND_MAX || terminal_too_large(&o.args, &o.env) {
        return Err(refuse(TOO_LARGE));
    }
    terminal_env_refusal(&o.env).map_err(|m| (code::REFUSED, m))?;
    let Some(expect) = o.expect.as_ref().filter(|_| !o.expect_launch.0.is_empty()) else {
        return Err(refuse("refused: the start does not carry the program that was shown; nothing was started"));
    };
    let roots = std::slice::from_ref(&sh.root);
    let found = resolve_terminal(command, roots).map_err(|(_, why)| (code::REFUSED, why))?;
    let same = np(expect) == found.path && found.launch.len() == o.expect_launch.0.len() && found.launch.iter().zip(&o.expect_launch.0).all(|(a, b)| a.as_bytes() == b.0.as_slice());
    if !same {
        return Err(refuse(PROGRAM_CHANGED));
    }
    let program = ferrum_platform::cli::Program::from_launch(&found.launch).expect("launch is never empty");
    if program.exec.to_str().is_none() || program.pre.iter().any(|a| a.to_str().is_none()) {
        return Err(refuse("refused: the program's path is not valid UTF-8"));
    }
    let path = ferrum_platform::cli::sanitize_path(std::ffi::OsStr::new(&crate::loginenv::path()), roots).and_then(|p| p.into_string().ok()).filter(|p| !p.is_empty());
    let Some(path) = path else {
        return Err(refuse("refused: the login PATH has no absolute entry outside the folder"));
    };
    pass_gate(&sh, g).map_err(|m| (code::REFUSED, m))?;
    let env_remove = ferrum_agent::terminal_agent::INHERITED_ENV_REMOVED.iter().map(|n| n.to_string()).collect();
    Ok(TerminalStart { program, cwd: sh.root.clone(), env_remove, path })
}

/// The refusal of a terminal agent whose arguments or environment exceed a definition's limits
/// (rule 6b of [`check_terminal_agent`]). Fixed: no name, value or count of the client's.
pub const TOO_LARGE: &str = "refused: the terminal agent's arguments or environment are larger than a definition allows";

/// Do `args` and `env` exceed what a definition may hold (`terminal_agent`'s limits: at most
/// [`MAX_ARGS`](ferrum_agent::terminal_agent::MAX_ARGS) arguments of at most
/// [`ARG_MAX`](ferrum_agent::terminal_agent::ARG_MAX) bytes and
/// [`ARGS_TOTAL_MAX`](ferrum_agent::terminal_agent::ARGS_TOTAL_MAX) together; at most
/// [`MAX_ENV`](ferrum_agent::terminal_agent::MAX_ENV) variables, names of at most
/// [`ENV_NAME_MAX`](ferrum_agent::terminal_agent::ENV_NAME_MAX) bytes, values of at most
/// [`ENV_VALUE_MAX`](ferrum_agent::terminal_agent::ENV_VALUE_MAX) bytes)?
fn terminal_too_large(args: &[String], env: &[(String, String)]) -> bool {
    use ferrum_agent::terminal_agent::{ARG_MAX, ARGS_TOTAL_MAX, ENV_NAME_MAX, ENV_VALUE_MAX, MAX_ARGS, MAX_ENV};
    args.len() > MAX_ARGS
        || args.iter().any(|a| a.len() > ARG_MAX)
        || args.iter().map(String::len).sum::<usize>() > ARGS_TOTAL_MAX
        || env.len() > MAX_ENV
        || env.iter().any(|(k, v)| k.len() > ENV_NAME_MAX || v.len() > ENV_VALUE_MAX)
}

/// The refused environment of a terminal agent, as the
/// client's definition reader refuses it: the refusal names the variable, never its value.
fn terminal_env_refusal(env: &[(String, String)]) -> Result<(), String> {
    use ferrum_agent::policy;
    let mut seen = std::collections::HashSet::new();
    for (name, value) in env {
        if !ferrum_agent::terminal_agent::valid_env_name(name) {
            return Err("refused: an environment variable name is not valid (letters, digits and _, not starting with a digit)".into());
        }
        if value.contains('\0') {
            return Err(format!("refused: the value of {name} holds a NUL character"));
        }
        if policy::loader_env(name) {
            return Err(format!("refused: {name} cannot be set for a terminal agent: it loads code or chooses which program runs"));
        }
        if policy::locale_env(name) && value.contains(['/', '\\']) {
            return Err(format!("refused: {name} cannot hold a path for a terminal agent"));
        }
        if !seen.insert(name.to_ascii_uppercase()) {
            return Err(format!("refused: {name} is set twice (names that differ only by case are the same variable on Windows)"));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- one agent process

struct ExitState {
    info: Mutex<Option<(Option<i32>, Option<i32>)>>,
    cv: Condvar,
}

pub struct AgentChild {
    sup: Arc<dyn Supervisor>,
    /// To the stdin writer thread; `None` once closed.
    stdin: Option<crossbeam_channel::Sender<Vec<u8>>>,
    /// Bytes handed to the writer thread and not yet written (bounded by the protocol).
    pending_in: Arc<AtomicUsize>,
    killed: Arc<AtomicBool>,
    pid: u32,
}

impl AgentChild {
    /// Resolve, check the gate, spawn: one step, on the channel's worker thread (it lives as
    /// long as the channel, i.e. as the child: the reaper's parent-death signal is bound to
    /// the spawning thread).
    pub fn open(cx: &Cx, o: msg::OpenAgentChild) -> Result<AgentChild, (u16, String)> {
        let refuse = |cx: &Cx, gate: bool, message: String| -> (u16, String) {
            cx.send(msg::AgentRefused { gate, message: message.clone() });
            (code::REFUSED, message)
        };
        // The folder and its trust are the AGENT HOST CHANNEL's (this connection's), never
        // the request's word alone: the request must name an open one, and its own `root`
        // must be that folder.
        let Some(sh) = (o.host != 0).then(|| lock(&cx.host.agent_hosts).get(&o.host).cloned()).flatten() else {
            return Err(refuse(cx, false, "refused: the spawn names no open agent host channel of this connection".into()));
        };
        if !sh.trusted || !o.trusted {
            return Err(refuse(cx, false, "refused: the folder is not trusted".into()));
        }
        let root = sh.root.clone();
        if !std::fs::canonicalize(np(&o.root)).is_ok_and(|r| r == root) {
            return Err(refuse(cx, false, format!("refused: {} is not the folder of this agent host channel ({})", np(&o.root).display(), root.display())));
        }
        let cwd = np(&o.cwd);
        let cwd_ok = cwd.is_absolute() && std::fs::canonicalize(&cwd).is_ok_and(|c| c.is_dir() && c.starts_with(&root));
        if !cwd_ok {
            return Err(refuse(cx, false, format!("refused: the working directory {} is not a folder inside {}", cwd.display(), root.display())));
        }
        if o.args.iter().any(|a| a.0.contains(&0)) || o.env.iter().any(|(k, v)| k.is_empty() || k.contains(['=', '\0']) || v.contains('\0')) {
            return Err(refuse(cx, false, "refused: an argument or environment variable is malformed".into()));
        }
        // the permission flags no bridge ever passes (one list: `ferrum_agent::launchguard`);
        // `--permission-mode auto` only when the request says the user chose it (protocol 10)
        let argv: Vec<String> = o.args.iter().map(|a| String::from_utf8_lossy(&a.0).into_owned()).collect();
        if let Some(bad) = ferrum_agent::launchguard::forbidden_in_with(&argv, &o.user_modes) {
            return Err(refuse(cx, false, format!("refused: `{bad}` is never passed to an agent")));
        }
        // every agent process passes the project-configuration gate here (none without it)
        let Some(g) = &o.gate else {
            return Err(refuse(cx, true, format!("{}: the spawn request carries no project-configuration check; nothing was started", project_config::GATE_CHANGED)));
        };
        let roots = std::slice::from_ref(&root);
        // The server starts only what it resolves itself, now.
        let found = match resolve_program(&o.program, roots) {
            Ok(f) => f,
            Err((_, why)) => return Err(refuse(cx, false, why)),
        };
        if let Some(e) = &o.expect
            && np(e) != found.path
        {
            return Err(refuse(cx, false, format!("refused: `{}` now resolves to {}, not to {} as when it was detected; check the installed agents again", o.program.name, found.path.display(), np(e).display())));
        }
        // the environment: only the allow-listed variables (the paths of the CLIs the ACP
        // adapters wrap, resolved here) and the Vault address in its exact shape for THIS
        // server's relay port (`None` while it does not listen: dropped; protocol 17);
        // everything else the request names is dropped (by name in the log, never a value)
        let allowed = ferrum_agent::launchguard::env_allowed;
        let relay_port = cx.host.vault_relay.port();
        let passes = |k: &str, v: &str| ferrum_agent::launchguard::env_allowed_value(k, v, relay_port);
        let mut env_extra: Vec<(String, String)> = Vec::new();
        for (var, p) in &o.env_programs {
            if allowed(var)
                && let Ok(f) = resolve_program(p, roots)
            {
                env_extra.push((var.clone(), f.path.to_string_lossy().into_owned()));
            }
        }
        let dropped: Vec<&str> = o.env.iter().filter(|(k, v)| !passes(k, v)).map(|(k, _)| k.as_str()).chain(o.env_programs.iter().map(|(k, _)| k.as_str()).filter(|k| !allowed(k))).collect();
        if !dropped.is_empty() {
            log::info!("agent spawn: environment variables dropped (not allow-listed): {}", dropped.join(", "));
        }
        env_extra.extend(o.env.iter().filter(|(k, v)| passes(k, v)).cloned());
        // The project-configuration gate, right here, right before the spawn (same thread,
        // nothing in between).
        let used_once = match pass_gate(&sh, g) {
            Ok(u) => u,
            Err(m) => return Err(refuse(cx, true, m)),
        };
        let (program, pre) = found.launch.split_first().expect("launch is never empty");
        let mut args: Vec<OsString> = pre.to_vec();
        args.extend(o.args.iter().map(|a| OsString::from_vec(a.0.clone())));
        let spec = SpawnSpec {
            program: PathBuf::from(program),
            args,
            env: EnvSpec { inherit: true, set: agent_env(&env_extra).into_iter().map(|(k, v)| (k.into(), v.into())).collect(), remove: vec![] },
            cwd,
            target: SpawnTarget::Local,
            reaper: std::env::current_exe().ok(),
            chosen_modes: Vec::new(),
        };
        let t = match ferrum_agent::transport::spawn_local(&spec) {
            Ok(t) => t,
            Err(e) => return Err(refuse(cx, false, format!("{e:#}"))),
        };
        let ferrum_agent::transport::Transport { mut reader, mut writer, stderr, supervisor } = t;
        let sup = supervisor.expect("a local child has a supervisor");
        let pid = sup.pid().unwrap_or(0);
        // before `AgentStarted`: the client reads it when the start arrives
        if used_once {
            cx.send(msg::AgentGateUsed {});
        }
        cx.send(msg::AgentStarted { pid, cgroup: ferrum_agent::contain::cgroup_status().is_some(), program: rp(&found.path) });
        let exit = Arc::new(ExitState { info: Mutex::new(None), cv: Condvar::new() });
        let killed = Arc::new(AtomicBool::new(false));
        // exit: wait (never polling), then reap (which kills what is left of the tree)
        {
            let (sup, exit) = (sup.clone(), exit.clone());
            let _ = std::thread::Builder::new().name("agent-wait".into()).spawn(move || {
                sup.wait_exit();
                let i = sup.reap();
                *lock(&exit.info) = Some((i.code, i.signal));
                exit.cv.notify_all();
            });
        }
        // stderr: relayed, bounded like stdout
        let err_done = Arc::new((Mutex::new(false), Condvar::new()));
        if let Some(mut err) = stderr {
            let (link, chan, done) = (cx.link.clone(), cx.chan, err_done.clone());
            let _ = std::thread::Builder::new().name("agent-err".into()).spawn(move || {
                let mut buf = vec![0u8; CHUNK / 2];
                while let Ok(n) = err.read(&mut buf) {
                    if n == 0 || !link.send_blocking(chan, &msg::AgentStderr { data: Bytes(buf[..n].to_vec()) }.into()) {
                        break;
                    }
                }
                *lock(&done.0) = true;
                done.1.notify_all();
            });
        } else {
            *lock(&err_done.0) = true;
        }
        // stdout: raw chunks; a client that does not consume stops this thread (and then the
        // child, whose pipe fills) after one window
        {
            let (link, chan, exit) = (cx.link.clone(), cx.chan, exit.clone());
            let _ = std::thread::Builder::new().name("agent-out".into()).spawn(move || {
                let mut buf = vec![0u8; CHUNK];
                while let Ok(n) = reader.read(&mut buf) {
                    if n == 0 || !link.send_blocking(chan, &msg::AgentStdout { data: Bytes(buf[..n].to_vec()) }.into()) {
                        break;
                    }
                }
                // EOF: the exit status (the waiter reaps, which ends every other holder of
                // the pipes), then what stderr still had, then the exit
                let mut g = lock(&exit.info);
                while g.is_none() {
                    g = exit.cv.wait(g).unwrap_or_else(|e| e.into_inner());
                }
                let (c, s) = g.unwrap_or((None, None));
                drop(g);
                let d = lock(&err_done.0);
                let _ = err_done.1.wait_timeout_while(d, Duration::from_secs(1), |done| !*done);
                link.send(chan, &msg::AgentExit { code: c, signal: s }.into());
            });
        }
        // stdin: its own thread and queue; the client holds at most STDIN_WINDOW unacknowledged
        let (tx, rx) = crossbeam_channel::unbounded::<Vec<u8>>();
        let pending_in = Arc::new(AtomicUsize::new(0));
        {
            let (link, chan, pending) = (cx.link.clone(), cx.chan, pending_in.clone());
            let _ = std::thread::Builder::new().name("agent-in".into()).spawn(move || {
                while let Ok(b) = rx.recv() {
                    let ok = writer.write_all(&b).and_then(|_| writer.flush()).is_ok();
                    pending.fetch_sub(b.len(), Ordering::SeqCst);
                    if !ok {
                        break;
                    }
                    link.send(chan, &msg::AgentStdinAck { bytes: b.len() as u32 }.into());
                }
                // the queue closed (or the pipe broke): dropping `writer` is the child's EOF
            });
        }
        Ok(AgentChild { sup, stdin: Some(tx), pending_in, killed, pid })
    }


    fn kill(&mut self) {
        self.stdin = None;
        if !self.killed.swap(true, Ordering::SeqCst) {
            self.sup.kill();
        }
    }
}

impl Service for AgentChild {
    fn on_msg(&mut self, _cx: &Cx, m: Msg) {
        match m {
            Msg::AgentStdin(i) => {
                let n = i.data.0.len();
                // a client that ignores the window does not make the server buffer for it
                if self.pending_in.load(Ordering::SeqCst) + n > 4 * STDIN_WINDOW {
                    log::warn!("agent child {}: stdin beyond the window; stopping it", self.pid);
                    self.kill();
                    return;
                }
                if let Some(tx) = &self.stdin {
                    self.pending_in.fetch_add(n, Ordering::SeqCst);
                    if tx.send(i.data.0).is_err() {
                        self.pending_in.fetch_sub(n, Ordering::SeqCst);
                    }
                }
            }
            Msg::AgentStdinClose(_) => self.stdin = None,
            Msg::AgentKill(_) => self.kill(),
            _ => {}
        }
    }

    fn on_wake(&mut self, _cx: &Cx) {}

    /// The channel closes (the client's `Close`, a shutdown, the pipe ended): the whole
    /// tree dies now.
    fn shutdown(&mut self, _cx: &Cx) {
        self.kill();
    }
}

impl Drop for AgentChild {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(test)]
mod routine_tests {
    use super::*;
    use ferrum_agent::routines::AgentKind;

    /// The limits of a WSL routine run are the server's; the client's profile can
    /// only make the key more specific.
    #[test]
    fn routine_profiles_are_derived_by_the_server() {
        let strict = "claude-code claude-bridge user_settings_only=true no_hooks=true";
        assert_eq!(routine_profile_for(AgentKind::Claude, &format!("{strict} mcp=0123456789abcdef instr=on ps=on"), true).tag, format!("{strict} mcp=0123456789abcdef instr=on ps=on"));
        let loose = routine_profile_for(AgentKind::Claude, "claude-code claude-bridge user_settings_only=false no_hooks=false instr=on", true).tag;
        assert!(loose.starts_with(strict) && loose.ends_with(" limits=server"), "{loose}");
        assert_eq!(routine_profile_for(AgentKind::Claude, &format!("{strict} doc=abc evil=1 mcp=zz"), true).tag, strict);
        assert_eq!(routine_profile_for(AgentKind::Codex, "anything at all", true).tag, "codex codex-bridge");
    }

    /// `instr=on` / `ps=on` are the server's own decision — only in
    /// a folder the server's channel trusts (an untrusted folder loads neither), whatever
    /// the client's profile says.
    #[test]
    fn instructions_and_project_settings_tokens_are_derived_by_the_server() {
        let strict = "claude-code claude-bridge user_settings_only=true no_hooks=true";
        let t = format!("{strict} instr=on ps=on");
        assert_eq!(routine_profile_for(AgentKind::Claude, &t, true).tag, t);
        assert_eq!(routine_profile_for(AgentKind::Claude, &t, false).tag, strict);
    }
}

#[cfg(test)]
mod listing_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn walk_of(walks: &Arc<AtomicUsize>, release: Option<Arc<AtomicBool>>, nap: u64) -> Walk {
        let walks = walks.clone();
        Arc::new(move || {
            let k = walks.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(nap));
            // the second walk runs until the test lets it end (no clock)
            while let (1, Some(r)) = (k, &release) {
                if r.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::yield_now();
            }
            Arc::new((vec![format!("v{k}")], false))
        })
    }

    /// Many questions at once, and then more, make one walk: the others take the walk's answer.
    #[test]
    fn one_walk_serves_every_question_while_it_is_fresh() {
        let l = Listings::new();
        let walks = Arc::new(AtomicUsize::new(0));
        let walk = walk_of(&walks, None, 150);
        std::thread::scope(|s| {
            for _ in 0..16 {
                s.spawn(|| assert_eq!(l.get(Path::new("/r"), Duration::from_secs(60), walk.clone()).0, vec!["v0".to_string()]));
            }
        });
        assert_eq!(walks.load(Ordering::SeqCst), 1, "sixteen questions at once, one walk");
        l.get(Path::new("/r"), Duration::from_secs(60), walk);
        assert_eq!(walks.load(Ordering::SeqCst), 1, "fresh: no walk");
    }

    /// The question that finds an OLD listing does not walk and does not wait: it gets the old list
    /// at once, the walk runs on its own thread (the sort of folder that takes seconds), and the next
    /// question after it ends gets the new one. No clock: if a question waited for the held walk,
    /// this test would never end.
    #[test]
    fn a_question_that_finds_an_old_listing_answers_at_once_and_the_walk_runs_beside_it() {
        let l = Listings::new();
        let walks = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(AtomicBool::new(false));
        let walk = walk_of(&walks, Some(release.clone()), 0);
        assert_eq!(l.get(Path::new("/r"), Duration::ZERO, walk.clone()).0, vec!["v0".to_string()], "the first question waits for the first walk");
        // old (fresh = 0): the very question that finds it old does not wait for the new walk (held)
        assert_eq!(l.get(Path::new("/r"), Duration::ZERO, walk.clone()).0, vec!["v0".to_string()], "the old list, at once");
        while walks.load(Ordering::SeqCst) < 2 {
            std::thread::yield_now();
        }
        for _ in 0..8 {
            assert_eq!(l.get(Path::new("/r"), Duration::ZERO, walk.clone()).0, vec!["v0".to_string()], "still the old list, at once");
        }
        release.store(true, Ordering::SeqCst);
        // the walk ends: the next question gets the new list
        let got = loop {
            let g = l.get(Path::new("/r"), Duration::from_secs(60), walk.clone());
            if g.0 != vec!["v0".to_string()] {
                break g;
            }
            std::thread::yield_now();
        };
        assert_eq!(got.0, vec!["v1".to_string()]);
        assert_eq!(walks.load(Ordering::SeqCst), 2, "one extra walk");
    }

    /// Only the last few folders are kept.
    #[test]
    fn only_a_few_folders_are_kept() {
        let l = Listings::new();
        let walks = Arc::new(AtomicUsize::new(0));
        for i in 0..10 {
            l.get(Path::new(&format!("/r{i}")), Duration::from_secs(60), walk_of(&walks, None, 0));
        }
        assert!(lock(&l.folders).len() <= LISTING_FOLDERS);
    }
}

#[cfg(test)]
mod history_tests {
    use super::*;

    fn vars(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// The distribution user's store: `$CLAUDE_CONFIG_DIR` when set, else `$HOME/.claude`; from
    /// the login environment, or this server's own when the login shell could not be asked.
    #[test]
    fn the_store_is_the_distribution_users() {
        let own = |k: &str| match k {
            "HOME" => Some("/home/own".to_string()),
            _ => None,
        };
        assert_eq!(history_claude_dir(&vars(&[("HOME", "/home/u")]), &own), Some(PathBuf::from("/home/u/.claude")));
        assert_eq!(history_claude_dir(&vars(&[("HOME", "/home/u"), ("CLAUDE_CONFIG_DIR", "/home/u/cc")]), &own), Some(PathBuf::from("/home/u/cc")));
        // no login environment: the server's own
        assert_eq!(history_claude_dir(&[], &own), Some(PathBuf::from("/home/own/.claude")));
        let own_cfg = |k: &str| match k {
            "HOME" => Some("/home/own".to_string()),
            "CLAUDE_CONFIG_DIR" => Some("/srv/cc".to_string()),
            _ => None,
        };
        assert_eq!(history_claude_dir(&[], &own_cfg), Some(PathBuf::from("/srv/cc")));
        // a login environment without HOME still has the user's home
        assert_eq!(history_claude_dir(&vars(&[("PATH", "/usr/bin")]), &own), Some(PathBuf::from("/home/own/.claude")));
    }
}

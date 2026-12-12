//! Containment of an agent's process tree beyond the reaper (Linux).
//!
//! * **cgroup v2 scope** (when the user's session allows it without privileges): the
//!   reaper moves itself into a fresh cgroup below Ferrum's own (a delegated, user-owned
//!   subtree, e.g. under `user@<uid>.service`) before it starts the agent; every descendant
//!   is born in it, and stopping the agent writes `cgroup.kill` (kernel 5.14+; older: every
//!   pid of `cgroup.procs` is killed), which no descendant can escape by re-parenting.
//!   Detected, never required (no systemd at build time); [`cgroup_status`] says why not.
//! * **Sampled tree** (always): every time the agent writes to Ferrum (its stdout is read),
//!   one shared background thread samples the reaper's descendants (at most every
//!   [`SAMPLE_EVERY`]; the thread exists only while something is queued: none at idle). When
//!   the reaper dies — also by SIGKILL from a descendant — the exit waiter (`waitid`, no
//!   polling) wakes and Ferrum kills every sampled process that is still the same process
//!   (pid + start time, pidfd), and their descendants.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use ferrum_platform::process::ProcId;

use crate::util::lock;

/// Shortest interval between two samples of one tree.
pub const SAMPLE_EVERY: Duration = Duration::from_millis(200);

/// The sampled members of one tree.
#[derive(Debug, Default)]
pub struct Sampled {
    pub root: u32,
    pub members: Mutex<Vec<ProcId>>,
    pending: AtomicBool,
    last: Mutex<Option<Instant>>,
    /// Samples taken (tests, diagnostics).
    pub samples: std::sync::atomic::AtomicU64,
}

impl Sampled {
    pub fn new(root: u32) -> Arc<Sampled> {
        Arc::new(Sampled { root, ..Default::default() })
    }

    /// Sample now (blocking: reads /proc).
    pub fn sample_now(&self) {
        if let Some(s) = ferrum_platform::process::sample_tree(self.root) {
            let mut m = lock(&self.members);
            for p in s.members {
                if p.pid != self.root && !m.contains(&p) {
                    m.push(p);
                }
            }
            // bounded: the oldest identities that no longer exist go first
            if m.len() > 4096 {
                let n = m.len() - 4096;
                m.drain(..n);
            }
        }
        self.samples.fetch_add(1, Ordering::Relaxed);
        *lock(&self.last) = Some(Instant::now());
    }

    /// The agent wrote something: sample soon (on the shared sampler thread).
    pub fn note_activity(self: &Arc<Self>) {
        if self.pending.swap(true, Ordering::SeqCst) {
            return;
        }
        if !enqueue(Arc::downgrade(self)) {
            self.pending.store(false, Ordering::SeqCst);
        }
    }

    /// Kill every sampled process that is still the same process, and everything below
    /// those (orphans re-parented to init keep their own children).
    pub fn kill_all(&self) {
        let members = lock(&self.members).clone();
        let mut all = members.clone();
        for m in &members {
            if let Some(s) = ferrum_platform::process::sample_tree(m.pid) {
                for p in s.members {
                    if !all.contains(&p) {
                        all.push(p);
                    }
                }
            }
        }
        ferrum_platform::process::kill_members(&all);
    }
}

/// Trees waiting to be sampled, and whether the sampler thread exists. The thread is started when
/// the first tree is queued and ends when the queue is empty, so it exists only while agents write
/// (and not at all after the last agent is gone): nothing is left behind and nothing blocks forever.
struct Queue {
    waiting: std::collections::VecDeque<Weak<Sampled>>,
    running: bool,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue { waiting: std::collections::VecDeque::new(), running: false });

/// Queue `w` and make sure a sampler thread runs. False if no thread could be started.
fn enqueue(w: Weak<Sampled>) -> bool {
    let mut q = lock(&QUEUE);
    q.waiting.push_back(w);
    if q.running {
        return true;
    }
    q.running = true;
    let spawned = std::thread::Builder::new().name("ferrum-agent-sample".into()).spawn(sampler_loop);
    if spawned.is_err() {
        q.running = false;
        q.waiting.clear();
        return false;
    }
    true
}

fn sampler_loop() {
    loop {
        let next = {
            let mut q = lock(&QUEUE);
            match q.waiting.pop_front() {
                Some(w) => w,
                None => {
                    q.running = false;
                    return;
                }
            }
        };
        let Some(s) = next.upgrade() else { continue };
        let wait = lock(&s.last).map(|l| SAMPLE_EVERY.saturating_sub(l.elapsed())).unwrap_or_default();
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
        s.pending.store(false, Ordering::SeqCst);
        s.sample_now();
    }
}

/// A cgroup v2 directory for one agent tree.
#[derive(Debug)]
pub struct Cgroup {
    pub dir: PathBuf,
}

/// Why no cgroup is used (None: cgroups are used), detected once.
pub fn cgroup_status() -> Option<String> {
    static S: OnceLock<Option<String>> = OnceLock::new();
    S.get_or_init(|| cgroup_base().err()).clone()
}

fn cgroup_base() -> Result<PathBuf, String> {
    if !cfg!(target_os = "linux") {
        return Err("not Linux".into());
    }
    let text = std::fs::read_to_string("/proc/self/cgroup").map_err(|e| format!("/proc/self/cgroup: {e}"))?;
    let rel = text.lines().find_map(|l| l.strip_prefix("0::")).ok_or("no cgroup v2 hierarchy (no `0::` line in /proc/self/cgroup)")?;
    let base = PathBuf::from("/sys/fs/cgroup").join(rel.trim_start_matches('/'));
    if !base.join("cgroup.procs").exists() {
        return Err(format!("{} is not a cgroup v2 directory", base.display()));
    }
    // a probe: may this user create a cgroup below its own and move a process into it?
    let probe = base.join(format!("ferrum-probe-{}", std::process::id()));
    match std::fs::create_dir(&probe) {
        Ok(()) => {
            let writable = std::fs::OpenOptions::new().write(true).open(probe.join("cgroup.procs")).is_ok() && std::fs::OpenOptions::new().write(true).open(base.join("cgroup.procs")).is_ok();
            let _ = std::fs::remove_dir(&probe);
            if !writable {
                return Err(format!("{} is not delegated to this user (cgroup.procs not writable)", base.display()));
            }
            Ok(base)
        }
        Err(e) => Err(format!("cannot create a cgroup below {} ({e}): the session does not delegate it", base.display())),
    }
}

impl Cgroup {
    /// A fresh cgroup for one agent tree, if the session allows it.
    pub fn create() -> Option<Cgroup> {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        if cgroup_status().is_some() {
            return None;
        }
        let base = cgroup_base().ok()?;
        let dir = base.join(format!("ferrum-agent-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir(&dir).ok()?;
        Some(Cgroup { dir })
    }

    /// `cgroup.procs` opened for writing (the child writes "0" into it before it execs).
    pub fn procs_file(&self) -> Option<std::fs::File> {
        std::fs::OpenOptions::new().write(true).open(self.dir.join("cgroup.procs")).ok()
    }

    /// Kill every process of the cgroup (no escape by re-parenting), then remove it
    /// (bounded wait for the kernel to empty it).
    pub fn kill(&self) {
        if std::fs::write(self.dir.join("cgroup.kill"), "1").is_err()
            && let Ok(t) = std::fs::read_to_string(self.dir.join("cgroup.procs"))
        {
            for p in t.lines().filter_map(|l| l.trim().parse::<i32>().ok()) {
                // SAFETY: plain kill of a pid listed in our own cgroup right now.
                #[cfg(unix)]
                unsafe {
                    libc::kill(p, libc::SIGKILL);
                }
                #[cfg(not(unix))]
                let _ = p;
            }
        }
        let end = Instant::now() + Duration::from_millis(500);
        while std::fs::remove_dir(&self.dir).is_err() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Cgroup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether this machine's session delegates a cgroup (printed; both answers are valid).
    #[test]
    fn cgroup_detection_never_fails_and_says_why() {
        match cgroup_status() {
            None => {
                let c = Cgroup::create().expect("delegated: a cgroup can be created");
                assert!(c.dir.exists());
                c.kill();
                eprintln!("cgroup v2 scopes are used");
            }
            Some(why) => {
                assert!(Cgroup::create().is_none());
                eprintln!("no cgroup: {why}");
            }
        }
    }

    fn sampler_threads() -> usize {
        std::fs::read_dir("/proc/self/task").map(|d| d.flatten().filter(|e| std::fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim_end() == "ferrum-agent-sa")).count()).unwrap_or(0)
    }

    /// The sampler thread exists only while a tree is queued: it ends when the queue is empty and is
    /// started again on the next activity.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_sampler_thread_ends_when_nothing_is_queued_and_comes_back() {
        let s = Sampled::new(std::process::id());
        for round in 1..=2u64 {
            s.note_activity();
            let deadline = Instant::now() + Duration::from_secs(5);
            while (s.samples.load(Ordering::Relaxed) < round || sampler_threads() > 0) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert_eq!(s.samples.load(Ordering::Relaxed), round, "sampled once per activity");
            assert_eq!(sampler_threads(), 0, "the thread ended");
        }
    }

    /// A sampled tree is killed by identity even after its root is gone.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_sampled_descendant_is_killed_after_its_parent_died() {
        let script = "setsid /bin/sleep 1000 & echo \"$!\"; exec /bin/sleep 1000";
        let mut sh = std::process::Command::new("/bin/sh").arg("-c").arg(script).stdout(std::process::Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(sh.stdout.as_mut().unwrap()), &mut line).unwrap();
        let grandchild: u32 = line.trim().parse().unwrap();
        let s = Sampled::new(sh.id());
        s.sample_now();
        assert!(lock(&s.members).iter().any(|m| m.pid == grandchild), "sampled");
        let _ = sh.kill();
        let _ = sh.wait();
        s.kill_all();
        let gone = || std::fs::read_to_string(format!("/proc/{grandchild}/stat")).map_or(true, |t| t.contains(") Z "));
        let end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < end && !gone() {
            std::thread::yield_now();
        }
        assert!(gone(), "the orphan died");
    }
}

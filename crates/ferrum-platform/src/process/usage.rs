//! Resource measurement and tree kill for supervised child processes.
//!
//! * Linux: reads `/proc/<pid>/{stat,statm}` and walks descendants through
//!   `/proc/<pid>/task/*/children` (falling back to a `/proc/*/stat` ppid scan when the
//!   kernel lacks `CONFIG_PROC_CHILDREN`). No extra processes, no dependencies. On request
//!   ([`SampleOptions::pss_if_server_rss_at_least`]) it also reads the proportional set
//!   size from `/proc/<pid>/smaps_rollup`.
//! * Windows: asks the child's Job Object ([`ProcessTree`]) for the pids it holds, then
//!   `GetProcessMemoryInfo` per pid, plus job-wide CPU accounting (which keeps counting
//!   processes that already ended).
//! * Other platforms: [`sample_tree`] returns `None`.
//!
//! # What is measured
//!
//! RSS is summed per process, so pages shared between processes (forked workers, shared
//! libraries) are counted once per process: an upper bound that can be several times the
//! real use. PSS divides every shared page by the number of processes mapping it, so the
//! sum over a tree is the memory that is really attributable to it. `smaps_rollup` walks
//! the page tables, which costs far more than `statm` (see [`SampleOptions`]), so it is
//! read only on request. The numbers are split in two groups ([`TreeUsage::server_bytes`]
//! and [`TreeUsage::tools_bytes`]): the server and its long-lived helpers versus the
//! build tools it launches (see [`DEFAULT_TOOL_NAMES`]). Windows reports working sets
//! (a per-process figure that includes shared pages), always as [`MemMetric::Rss`].
//!
//! # Identity
//!
//! A pid alone does not name a process once it has been reaped. Everything here that
//! reads or signals a process other than a caller-pinned root goes through [`ProcId`]
//! (pid plus start time): [`sample_tree_with`] refuses a root whose start time differs from
//! the one registered at spawn, and signals are sent through a pidfd (Linux 5.3+) or after
//! re-reading the start time immediately before the `kill`.

use super::ProcessTree;

/// Which figure a memory number is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum MemMetric {
    /// Resident set size summed per process (pages shared between processes counted once
    /// per process: an upper bound).
    #[default]
    Rss,
    /// Proportional set size (`smaps_rollup`): shared pages divided between their mappers.
    Pss,
}

/// Executable names (lower case, without `.exe`, compared after the kernel's 15 character
/// truncation) of descendants that are build tools rather than part of the language
/// server: they are transient, their memory is the compile job's, and killing a server
/// because `rustc` is busy would be wrong. A descendant of a tool is a tool too.
/// Interpreters (`node`, `python`, `java`) are deliberately not listed: `tsserver` and
/// `pyright` helpers are node / python processes that ARE the server.
pub const DEFAULT_TOOL_NAMES: &[&str] = &[
    "cargo", "cargo-clippy", "clippy-driver", "rustc", "rustdoc", "rustfmt", "sccache", "cc", "c++", "gcc", "g++", "cc1", "cc1plus",
    "clang", "clang++", "clang-cl", "cl", "link", "ld", "ld.lld", "lld", "rust-lld", "mold", "collect2", "as", "ar", "ninja", "make",
    "gmake", "cmake", "msbuild", "javac", "gradle", "mvn", "tsc", "npm", "yarn", "pnpm", "git", "pip", "go", "compile",
];

/// Memory and CPU of a process and all its descendants.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TreeUsage {
    /// Resident set of the root process.
    pub rss_bytes: u64,
    /// Resident set of all descendants together (helpers and tools).
    pub children_rss_bytes: u64,
    /// Cumulative CPU time (user + system) of the whole tree in milliseconds, including
    /// children already reaped by a live member.
    pub cpu_time_ms: u64,
    /// Threads of the whole tree (0 where the platform does not report it).
    pub threads: u32,
    /// Processes in the tree, root included.
    pub processes: u32,
    /// RSS of the server group: the root plus the descendants that are not build tools.
    pub server_rss_bytes: u64,
    /// RSS of the build-tool descendants (see [`DEFAULT_TOOL_NAMES`]).
    pub tools_rss_bytes: u64,
    /// PSS of the server group, when it was measured ([`SampleOptions`]).
    pub server_pss_bytes: Option<u64>,
    /// Processes in the tool group.
    pub tool_processes: u32,
}

impl TreeUsage {
    /// The server group's best figure: PSS when measured, else RSS.
    pub fn server_bytes(&self) -> u64 {
        self.server_pss_bytes.unwrap_or(self.server_rss_bytes)
    }
    /// Which metric [`TreeUsage::server_bytes`] is.
    pub fn metric(&self) -> MemMetric {
        if self.server_pss_bytes.is_some() { MemMetric::Pss } else { MemMetric::Rss }
    }
}

/// A process identity that survives pid reuse: pid plus its start time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProcId {
    pub pid: u32,
    pub start: u64,
}

/// One measurement: the numbers and who was in the tree.
#[derive(Debug, Clone, Default)]
pub struct TreeSample {
    pub usage: TreeUsage,
    /// Members at sampling time (Windows: the job's processes).
    pub members: Vec<ProcId>,
}

/// How to measure.
#[derive(Debug, Clone, Copy)]
pub struct SampleOptions<'a> {
    /// The root's start time as registered at spawn ([`process_start_time`]). When the
    /// process now holding the pid started at another time the pid was recycled and the
    /// sample is `None` ("exited"), never a reading of an unrelated process.
    pub expect_start: Option<u64>,
    /// Read PSS of the server group too when its RSS is at least this many bytes (`Some(0)`
    /// always; `None` never). RSS bounds PSS from above, so a caller whose thresholds are
    /// above this value can decide on the RSS reading alone below it.
    pub pss_if_server_rss_at_least: Option<u64>,
    /// Build-tool executable names ([`DEFAULT_TOOL_NAMES`]).
    pub tool_names: &'a [&'a str],
}

impl Default for SampleOptions<'_> {
    fn default() -> Self {
        Self { expect_start: None, pss_if_server_rss_at_least: None, tool_names: DEFAULT_TOOL_NAMES }
    }
}

/// Start time of `pid` in the platform's unit (Linux: clock ticks since boot, the value in
/// `/proc/<pid>/stat`), to register at spawn and pass back as
/// [`SampleOptions::expect_start`]. `None` where unsupported or the process is gone.
pub fn process_start_time(pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        linux::start_time(pid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// Measure `root` and its descendants (RSS only, no identity check). `None` when the
/// process is gone or the platform has no implementation.
pub fn sample_tree(root: u32) -> Option<TreeSample> {
    sample_tree_with(root, &SampleOptions::default())
}

/// [`sample_tree`] with options (identity check, PSS on demand, tool names).
pub fn sample_tree_with(root: u32, opts: &SampleOptions<'_>) -> Option<TreeSample> {
    #[cfg(target_os = "linux")]
    {
        linux::sample_tree(root, opts)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (root, opts);
        None
    }
}

/// Send `sig` (a Unix signal number) to the process `id` only if it is still the same
/// process: through a pidfd where available (no window at all), else after re-reading its
/// start time right before the `kill`. Returns whether a signal was sent. Other platforms:
/// `false`.
pub fn signal_if_same(id: ProcId, sig: i32) -> bool {
    #[cfg(target_os = "linux")]
    {
        linux::signal_if_same(id, sig)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (id, sig);
        false
    }
}

/// Kill the process `root`, everything below it, and (Unix, `group`) its whole process
/// group. The root is stopped first so it cannot fork while the tree is walked.
///
/// `root` must NOT have been reaped yet: an unreaped child (running or zombie) keeps its
/// pid and process group id reserved, which is what makes signalling them safe. Callers
/// guarantee that; descendants are signalled with an identity check ([`signal_if_same`]).
pub fn kill_tree(root: u32, group: bool) {
    #[cfg(unix)]
    {
        unix::kill_tree(root, group)
    }
    #[cfg(not(unix))]
    {
        let _ = (root, group);
    }
}

/// SIGKILL the processes of an earlier [`TreeSample`] that are still the same process
/// (matching start time). Catches descendants that left the group and were re-parented.
pub fn kill_members(members: &[ProcId]) {
    #[cfg(target_os = "linux")]
    {
        linux::kill_members(members)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = members;
    }
}

/// Physical memory the machine (or its cgroup) offers, in bytes.
pub fn total_physical_memory() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        linux::total_memory()
    }
    #[cfg(windows)]
    {
        win::total_memory()
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        None
    }
}

impl ProcessTree {
    /// Windows: measure the processes of this Job Object; `root_pid` is the spawned child
    /// (its RSS is reported separately from its descendants'). Other platforms: `None`.
    pub fn sample(&self, root_pid: u32) -> Option<TreeSample> {
        self.sample_with(root_pid, &SampleOptions::default())
    }

    /// [`ProcessTree::sample`] with options. Windows: `tool_names` classifies by image name;
    /// the figure is always the working set ([`MemMetric::Rss`]) and `expect_start` is not
    /// needed (the job only holds processes that were assigned to it; the handle-based
    /// containment is not subject to pid reuse). Other platforms: `None`.
    pub fn sample_with(&self, root_pid: u32, opts: &SampleOptions<'_>) -> Option<TreeSample> {
        #[cfg(windows)]
        {
            self.job.as_ref().and_then(|j| win::sample_job(j, root_pid, opts))
        }
        #[cfg(not(windows))]
        {
            let _ = (root_pid, opts);
            None
        }
    }

    /// Windows: cap the job's committed memory at `bytes` (`JOB_OBJECT_LIMIT_JOB_MEMORY`),
    /// keeping the existing kill-on-close behaviour. The OS then fails allocations beyond
    /// it, whatever the editor is doing. Other platforms: `false`.
    pub fn set_memory_limit(&self, bytes: u64) -> bool {
        #[cfg(windows)]
        {
            self.job.as_ref().is_some_and(|j| win::set_memory_limit(j, bytes))
        }
        #[cfg(not(windows))]
        {
            let _ = bytes;
            false
        }
    }

    /// Windows: did the job hit its memory limit ([`ProcessTree::set_memory_limit`])?
    pub fn memory_limit_hit(&self) -> bool {
        #[cfg(windows)]
        {
            self.job.as_ref().is_some_and(win::memory_limit_hit)
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
}

#[cfg(unix)]
mod unix {
    pub fn kill_tree(root: u32, group: bool) {
        // SAFETY: plain signal syscalls; `root` is an unreaped child of the caller, so the
        // pid cannot belong to anything else (see the public docs).
        unsafe {
            libc::kill(root as libc::pid_t, libc::SIGSTOP);
        }
        #[cfg(target_os = "linux")]
        {
            let mut all: Vec<super::ProcId> = Vec::new();
            for _ in 0..8 {
                let new: Vec<super::ProcId> =
                    super::linux::descendants(root).into_iter().filter(|m| !all.contains(m)).collect();
                if new.is_empty() {
                    break;
                }
                for m in new {
                    super::linux::signal_if_same(m, libc::SIGSTOP);
                    all.push(m);
                }
            }
            for m in all {
                super::linux::signal_if_same(m, libc::SIGKILL);
            }
        }
        if group {
            // SAFETY: as above; the group id equals the (unreaped) leader's pid.
            unsafe {
                libc::kill(-(root as libc::pid_t), libc::SIGKILL);
            }
        }
        // SAFETY: as above.
        unsafe {
            libc::kill(root as libc::pid_t, libc::SIGKILL);
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{MemMetric, ProcId, SampleOptions, TreeSample, TreeUsage};
    use std::fs;
    use std::sync::atomic::{AtomicU8, Ordering};

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Stat {
        pub ppid: u32,
        /// utime + stime + cutime + cstime, clock ticks.
        pub ticks: u64,
        pub threads: u32,
        pub start: u64,
        /// Executable name as the kernel keeps it (at most 15 bytes).
        pub comm: String,
    }

    /// Parse `/proc/<pid>/stat` (the command name may contain spaces and parentheses).
    pub fn parse_stat(s: &str) -> Option<Stat> {
        let close = s.rfind(')')?;
        let comm = s[s.find('(')? + 1..close].to_string();
        let rest = &s[close + 1..];
        let f: Vec<&str> = rest.split_ascii_whitespace().collect();
        // rest[0] is field 3 (state): field n is rest[n - 3].
        let num = |n: usize| f.get(n - 3)?.parse::<u64>().ok();
        Some(Stat {
            ppid: num(4)? as u32,
            ticks: num(14)? + num(15)? + num(16).unwrap_or(0) + num(17).unwrap_or(0),
            threads: num(20)? as u32,
            start: num(22)?,
            comm,
        })
    }

    fn page_size() -> u64 {
        static P: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        // SAFETY: sysconf has no preconditions.
        *P.get_or_init(|| unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64)
    }

    fn clk_tck() -> u64 {
        static P: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        // SAFETY: sysconf has no preconditions.
        *P.get_or_init(|| unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64)
    }

    fn read_stat(pid: u32) -> Option<Stat> {
        parse_stat(&fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
    }

    pub fn start_time(pid: u32) -> Option<u64> {
        read_stat(pid).map(|s| s.start)
    }

    fn rss(pid: u32) -> Option<u64> {
        let s = fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
        Some(s.split_ascii_whitespace().nth(1)?.parse::<u64>().ok()? * page_size())
    }

    /// Proportional set size from `smaps_rollup` (Linux 4.14+); `None` when the file does
    /// not exist or cannot be read.
    pub fn pss(pid: u32) -> Option<u64> {
        parse_pss(&fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok()?)
    }

    pub fn parse_pss(text: &str) -> Option<u64> {
        let line = text.lines().find_map(|l| l.strip_prefix("Pss:"))?;
        Some(line.trim().trim_end_matches("kB").trim().parse::<u64>().ok()? * 1024)
    }

    /// 0 unknown, 1 `task/*/children` works, 2 it does not.
    static CHILDREN_FILES: AtomicU8 = AtomicU8::new(0);

    /// Direct children via `task/*/children`. `None` when the kernel has no such file.
    fn children_of(pid: u32, out: &mut Vec<u32>) -> Option<()> {
        let tasks = fs::read_dir(format!("/proc/{pid}/task")).ok()?;
        for t in tasks.flatten() {
            match fs::read_to_string(t.path().join("children")) {
                Ok(s) => out.extend(s.split_ascii_whitespace().filter_map(|x| x.parse::<u32>().ok())),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    // either the thread just ended or there is no `children` file
                    if !t.path().exists() {
                        continue;
                    }
                    return None;
                }
                Err(_) => {}
            }
        }
        Some(())
    }

    /// Every process's parent, from a full `/proc` scan (the fallback).
    pub(super) fn parent_map() -> Vec<(u32, u32)> {
        let mut v = Vec::new();
        if let Ok(d) = fs::read_dir("/proc") {
            for e in d.flatten() {
                if let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok())
                    && let Some(s) = read_stat(pid)
                {
                    v.push((pid, s.ppid));
                }
            }
        }
        v
    }

    /// `root` followed by all its descendants (breadth first), each with the pid it was
    /// found under.
    fn tree_pids(root: u32) -> Vec<(u32, u32)> {
        let mut pids = vec![(root, root)];
        let mut i = 0;
        let mut fallback: Option<Vec<(u32, u32)>> = None;
        if CHILDREN_FILES.load(Ordering::Relaxed) == 2 {
            fallback = Some(parent_map());
        }
        while i < pids.len() {
            let p = pids[i].0;
            i += 1;
            let mut kids = Vec::new();
            if fallback.is_none() {
                if children_of(p, &mut kids).is_some() {
                    CHILDREN_FILES.store(1, Ordering::Relaxed);
                } else if CHILDREN_FILES.load(Ordering::Relaxed) != 1 && std::path::Path::new(&format!("/proc/{p}")).exists() {
                    CHILDREN_FILES.store(2, Ordering::Relaxed);
                    fallback = Some(parent_map());
                }
            }
            if let Some(map) = &fallback {
                kids.extend(map.iter().filter(|(_, pp)| *pp == p).map(|(c, _)| *c));
            }
            for k in kids {
                if !pids.iter().any(|(q, _)| *q == k) {
                    pids.push((k, p));
                }
            }
        }
        pids
    }

    struct Node {
        pid: u32,
        stat: Stat,
        tool: bool,
    }

    fn is_tool_name(comm: &str, names: &[&str]) -> bool {
        let c = comm.to_ascii_lowercase();
        names.iter().any(|n| {
            let n: String = n.chars().take(15).collect(); // comm is truncated by the kernel
            n.eq_ignore_ascii_case(&c)
        })
    }

    /// The tree below `root` with identities read once. A descendant whose parent (as the
    /// kernel reports it now) is not the pid it was found under is a recycled pid and is
    /// dropped. `None` when the root is gone or is not the process registered
    /// (`expect_start`).
    fn walk(root: u32, expect_start: Option<u64>, tool_names: &[&str]) -> Option<Vec<Node>> {
        let root_stat = read_stat(root)?;
        if expect_start.is_some_and(|s| s != root_stat.start) {
            return None;
        }
        let mut nodes = vec![Node { pid: root, stat: root_stat, tool: false }];
        for (pid, parent) in tree_pids(root).into_iter().skip(1) {
            let Some(stat) = read_stat(pid) else { continue };
            if stat.ppid != parent {
                continue; // recycled or re-parented while we walked
            }
            let parent_is_tool = nodes.iter().find(|n| n.pid == parent).is_some_and(|n| n.tool);
            let tool = parent_is_tool || is_tool_name(&stat.comm, tool_names);
            nodes.push(Node { pid, stat, tool });
        }
        Some(nodes)
    }

    /// Identities of the descendants of `root` (the root excluded), for the kill path.
    pub fn descendants(root: u32) -> Vec<ProcId> {
        walk(root, None, &[]).map_or_else(Vec::new, |n| {
            n.into_iter().skip(1).map(|n| ProcId { pid: n.pid, start: n.stat.start }).collect()
        })
    }

    pub fn sample_tree(root: u32, opts: &SampleOptions<'_>) -> Option<TreeSample> {
        let nodes = walk(root, opts.expect_start, opts.tool_names)?;
        let mut usage = TreeUsage::default();
        let mut members = Vec::new();
        let mut ticks = 0u64;
        let mut live: Vec<(usize, u64)> = Vec::new(); // (index into nodes, rss) of measured processes
        for (i, n) in nodes.iter().enumerate() {
            let Some(r) = rss(n.pid) else { continue }; // ended while we walked
            if n.pid == root {
                usage.rss_bytes = r;
            } else {
                usage.children_rss_bytes += r;
            }
            if n.tool {
                usage.tools_rss_bytes += r;
                usage.tool_processes += 1;
            } else {
                usage.server_rss_bytes += r;
            }
            ticks += n.stat.ticks;
            usage.threads += n.stat.threads;
            usage.processes += 1;
            members.push(ProcId { pid: n.pid, start: n.stat.start });
            live.push((i, r));
        }
        if usage.processes == 0 {
            return None;
        }
        if opts.pss_if_server_rss_at_least.is_some_and(|min| usage.server_rss_bytes >= min) {
            // Server group only: the tools are informational. A helper whose file cannot be
            // read counts at its RSS (an upper bound); no PSS for the root at all means the
            // kernel does not offer it and the whole figure stays RSS.
            if pss(root).is_some() {
                let mut total = 0u64;
                for &(i, r) in &live {
                    if nodes[i].tool {
                        continue;
                    }
                    total += pss(nodes[i].pid).unwrap_or(r);
                }
                usage.server_pss_bytes = Some(total);
            }
        }
        debug_assert!(usage.metric() == MemMetric::Pss || usage.server_pss_bytes.is_none());
        usage.cpu_time_ms = ticks * 1000 / clk_tck();
        Some(TreeSample { usage, members })
    }

    // Linux syscall numbers shared by every architecture that uses the unified table.
    const SYS_PIDFD_SEND_SIGNAL: libc::c_long = 424;
    const SYS_PIDFD_OPEN: libc::c_long = 434;

    /// See [`super::signal_if_same`].
    pub fn signal_if_same(id: ProcId, sig: i32) -> bool {
        // SAFETY: pidfd_open takes plain integers and returns a new descriptor or -1.
        let fd = unsafe { libc::syscall(SYS_PIDFD_OPEN, id.pid as libc::c_long, 0 as libc::c_long) };
        // The descriptor pins the process that owned the pid when it was opened: if that is
        // the process we registered, the signal below can reach only it; if the pid had been
        // recycled, the start time differs and nothing is sent.
        let same = start_time(id.pid) == Some(id.start);
        let sent = if !same {
            false
        } else if fd >= 0 {
            // SAFETY: `fd` is a pidfd we own; a null siginfo is allowed.
            unsafe { libc::syscall(SYS_PIDFD_SEND_SIGNAL, fd, sig as libc::c_long, std::ptr::null::<libc::c_void>(), 0 as libc::c_long) == 0 }
        } else {
            // no pidfd (kernel < 5.3 or sandbox): identity re-checked just above; the
            // remaining window is the few instructions between the check and the syscall
            // SAFETY: signalling a pid verified to be the same process just now.
            unsafe { libc::kill(id.pid as libc::pid_t, sig) == 0 }
        };
        if fd >= 0 {
            // SAFETY: closing the descriptor opened above.
            unsafe {
                libc::close(fd as libc::c_int);
            }
        }
        sent
    }

    pub fn kill_members(members: &[ProcId]) {
        for m in members {
            signal_if_same(*m, libc::SIGKILL);
        }
    }

    pub fn total_memory() -> Option<u64> {
        let info = fs::read_to_string("/proc/meminfo").ok()?;
        let kb: u64 = info.lines().find_map(|l| l.strip_prefix("MemTotal:"))?.trim().trim_end_matches("kB").trim().parse().ok()?;
        let mut total = kb * 1024;
        // a cgroup v2 limit on our own group (containers, systemd scopes) is the real ceiling
        if let Ok(cg) = fs::read_to_string("/proc/self/cgroup")
            && let Some(path) = cg.lines().find_map(|l| l.strip_prefix("0::"))
            && let Ok(max) = fs::read_to_string(format!("/sys/fs/cgroup{}/memory.max", path.trim()))
            && let Ok(n) = max.trim().parse::<u64>()
        {
            total = total.min(n);
        }
        Some(total)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn parses_stat_with_awkward_comm() {
            let line = "42 (we ) ird (x)) S 7 42 42 0 -1 4194304 100 0 0 0 11 12 3 4 20 0 5 0 987654 1000 200 18446744073709551615";
            let s = parse_stat(line).unwrap();
            assert_eq!(s, Stat { ppid: 7, ticks: 11 + 12 + 3 + 4, threads: 5, start: 987654, comm: "we ) ird (x)".into() });
        }

        #[test]
        fn parses_pss() {
            let text = "00400000-7ffd 0 [rollup]\nRss:               1234 kB\nPss:               1000 kB\nPss_Anon: 5 kB\n";
            assert_eq!(parse_pss(text), Some(1000 * 1024));
            assert_eq!(parse_pss("Rss: 1 kB\n"), None);
        }

        #[test]
        fn tool_names_match_the_truncated_comm() {
            let names = super::super::DEFAULT_TOOL_NAMES;
            assert!(is_tool_name("rustc", names) && is_tool_name("RUSTC", names) && is_tool_name("clang++", names));
            assert!(!is_tool_name("rust-analyzer", names) && !is_tool_name("node", names) && !is_tool_name("rust-analyzer-p", names));
        }

        #[test]
        fn measures_self_and_a_child() {
            let me = std::process::id();
            let s = sample_tree(me, &SampleOptions::default()).unwrap();
            assert!(s.usage.rss_bytes > 100_000);
            assert!(s.usage.threads >= 1);
            assert_eq!(s.usage.server_pss_bytes, None, "PSS only on request");
            let mut c = std::process::Command::new("sleep").arg("30").spawn().unwrap();
            let s = sample_tree(me, &SampleOptions::default()).unwrap();
            assert!(s.members.iter().any(|m| m.pid == c.id()));
            assert!(s.usage.children_rss_bytes > 0);
            kill_members(&s.members.iter().copied().filter(|m| m.pid == c.id()).collect::<Vec<_>>());
            c.wait().unwrap();
        }

        #[test]
        fn fallback_scan_finds_the_same_children() {
            let me = std::process::id();
            let mut c = std::process::Command::new("sleep").arg("30").spawn().unwrap();
            let map = parent_map();
            assert!(map.contains(&(c.id(), me)));
            c.kill().unwrap();
            c.wait().unwrap();
        }
    }
}

#[cfg(windows)]
mod win {
    use super::{ProcId, SampleOptions, TreeSample, TreeUsage};
    use std::os::windows::io::{AsRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
    use windows_sys::Win32::System::JobObjects as jo;
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::{GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION};

    const MAX_PIDS: usize = 1024;

    fn job_pids(job: &OwnedHandle) -> Option<Vec<u32>> {
        // JOBOBJECT_BASIC_PROCESS_ID_LIST: two u32 counters then the id array (usize-sized
        // entries). Use a usize buffer for alignment.
        let words = 2 + MAX_PIDS;
        let mut buf = vec![0usize; words];
        // SAFETY: the job handle is open; the buffer is writable for `words * size_of::<usize>()` bytes.
        let ok = unsafe {
            jo::QueryInformationJobObject(
                job.as_raw_handle(),
                jo::JobObjectBasicProcessIdList,
                buf.as_mut_ptr().cast(),
                (words * std::mem::size_of::<usize>()) as u32,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return None;
        }
        // SAFETY: the buffer holds the structure the call just filled in.
        let list = unsafe { &*(buf.as_ptr() as *const jo::JOBOBJECT_BASIC_PROCESS_ID_LIST) };
        let n = (list.NumberOfProcessIdsInList as usize).min(MAX_PIDS);
        // SAFETY: `n` entries were written after the header (the array is declared with length 1).
        let ids = unsafe { std::slice::from_raw_parts(list.ProcessIdList.as_ptr(), n) };
        Some(ids.iter().map(|&p| p as u32).collect())
    }

    fn ft(f: FILETIME) -> u64 {
        (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime)
    }

    /// Is `path` the system's console host (`%SystemRoot%\System32\conhost.exe`)? A
    /// `CREATE_NO_WINDOW` child that is a console program gets one, hidden, and it lands in
    /// the child's Job Object. It is Windows plumbing, not part of the server: not counted
    /// as a process nor in its memory. Matched by full path so a workspace cannot hide a
    /// process by naming it `conhost.exe`.
    fn is_console_host(path: &str) -> bool {
        let Some(root) = std::env::var_os("SystemRoot") else { return false };
        let want = format!("{}\\system32\\conhost.exe", root.to_string_lossy().trim_end_matches('\\'));
        path.eq_ignore_ascii_case(&want)
    }

    /// (working set, creation time, lower-case image name without `.exe`, is the console host).
    fn proc_info(pid: u32) -> Option<(u64, u64, String, bool)> {
        // SAFETY: plain query-only open; the handle is closed below.
        let h: HANDLE = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            return None;
        }
        // SAFETY: all-zero is valid for these plain-data structs; `h` is open.
        let (rss, start) = unsafe {
            let mut c: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            let ok = GetProcessMemoryInfo(h, &mut c, c.cb);
            let (mut cr, mut ex, mut kr, mut us): (FILETIME, FILETIME, FILETIME, FILETIME) =
                (std::mem::zeroed(), std::mem::zeroed(), std::mem::zeroed(), std::mem::zeroed());
            GetProcessTimes(h, &mut cr, &mut ex, &mut kr, &mut us);
            (if ok != 0 { Some(c.WorkingSetSize as u64) } else { None }, ft(cr))
        };
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        // SAFETY: `h` is open and `buf` is writable for `len` UTF-16 units.
        let named = unsafe { QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) } != 0;
        let mut host = false;
        let name = if named {
            let path = String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]);
            host = is_console_host(&path);
            let base = path.rsplit(['\\', '/']).next().unwrap_or("").to_ascii_lowercase();
            base.strip_suffix(".exe").map(str::to_string).unwrap_or(base)
        } else {
            String::new()
        };
        // SAFETY: `h` was opened above and is not used afterwards.
        unsafe {
            CloseHandle(h);
        }
        Some((rss?, start, name, host))
    }

    pub fn sample_job(job: &OwnedHandle, root_pid: u32, opts: &SampleOptions<'_>) -> Option<TreeSample> {
        let pids = job_pids(job)?;
        let mut usage = TreeUsage::default();
        let mut members = Vec::new();
        for pid in pids {
            let Some((rss, start, name, host)) = proc_info(pid) else { continue };
            if host && pid != root_pid {
                // still a member: it dies with the job and with the group kill, it just is
                // not measured
                members.push(ProcId { pid, start });
                continue;
            }
            if pid == root_pid {
                usage.rss_bytes = rss;
            } else {
                usage.children_rss_bytes += rss;
            }
            if pid != root_pid && opts.tool_names.iter().any(|t| t.eq_ignore_ascii_case(&name)) {
                usage.tools_rss_bytes += rss;
                usage.tool_processes += 1;
            } else {
                usage.server_rss_bytes += rss;
            }
            usage.processes += 1;
            members.push(ProcId { pid, start });
        }
        // SAFETY: all-zero is valid; the buffer is one JOBOBJECT_BASIC_ACCOUNTING_INFORMATION.
        let mut acc: jo::JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the job handle is open and the size matches the buffer.
        let ok = unsafe {
            jo::QueryInformationJobObject(
                job.as_raw_handle(),
                jo::JobObjectBasicAccountingInformation,
                (&mut acc as *mut jo::JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                std::mem::size_of::<jo::JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                std::ptr::null_mut(),
            )
        };
        if ok != 0 {
            // 100 ns units; includes processes that already ended.
            usage.cpu_time_ms = (acc.TotalUserTime as u64 + acc.TotalKernelTime as u64) / 10_000;
        }
        if usage.processes == 0 {
            return None;
        }
        Some(TreeSample { usage, members })
    }

    pub fn set_memory_limit(job: &OwnedHandle, bytes: u64) -> bool {
        // SAFETY: plain-data structure, all-zero is valid.
        let mut info: jo::JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the job handle is open and the buffer is one extended-limit structure.
        let ok = unsafe {
            jo::QueryInformationJobObject(
                job.as_raw_handle(),
                jo::JobObjectExtendedLimitInformation,
                (&mut info as *mut jo::JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<jo::JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return false;
        }
        info.BasicLimitInformation.LimitFlags |= jo::JOB_OBJECT_LIMIT_JOB_MEMORY;
        info.JobMemoryLimit = bytes.min(usize::MAX as u64) as usize;
        // SAFETY: as above.
        unsafe {
            jo::SetInformationJobObject(
                job.as_raw_handle(),
                jo::JobObjectExtendedLimitInformation,
                (&info as *const jo::JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<jo::JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) != 0
        }
    }

    pub fn memory_limit_hit(job: &OwnedHandle) -> bool {
        // SAFETY: plain-data structure, all-zero is valid.
        let mut v: jo::JOBOBJECT_LIMIT_VIOLATION_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the job handle is open and the buffer matches the size passed.
        let ok = unsafe {
            jo::QueryInformationJobObject(
                job.as_raw_handle(),
                jo::JobObjectLimitViolationInformation,
                (&mut v as *mut jo::JOBOBJECT_LIMIT_VIOLATION_INFORMATION).cast(),
                std::mem::size_of::<jo::JOBOBJECT_LIMIT_VIOLATION_INFORMATION>() as u32,
                std::ptr::null_mut(),
            )
        };
        ok != 0 && v.LimitFlags & jo::JOB_OBJECT_LIMIT_JOB_MEMORY != 0
    }

    pub fn total_memory() -> Option<u64> {
        // SAFETY: all-zero is valid; dwLength is set as the API requires.
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: `m` is a valid MEMORYSTATUSEX.
        (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some(m.ullTotalPhys)
    }
}

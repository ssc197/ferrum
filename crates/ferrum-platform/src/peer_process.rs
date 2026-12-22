//! Whether the program on the other end of an accepted loopback connection belongs to one
//! terminal: to the shell Ferrum started there, or to anything that shell started.
//!
//! [`caller_of`] finds the client's socket, the processes that hold it, and where they come
//! from. A process belongs when it is the shell, when it is in the shell's session (Linux:
//! `setsid` makes a new session and nothing joins an existing one, so only the shell's
//! descendants are in it, their parents gone or not), or when its chain of parents reaches the
//! shell. A pid names a process only together with its start time ([`ProcId`]), and a parent
//! that started after its child is a reused pid.
//!
//! * **Linux**: the socket's inode from `/proc/net/tcp` (or `tcp6`), then `/proc/<pid>/fd` of
//!   every process this user can look into. **Every** process found holding the socket must
//!   belong, and at least one must be found. Whatever cannot be told is
//!   [`Caller::Unknown`], which the caller of this module refuses. A process that left the
//!   terminal altogether (a daemon that made its own session and lost its parent, a program
//!   started by a server that was running before) does not belong. A process this user cannot
//!   look into (another user's, or one that made itself non-dumpable) is passed over: when it
//!   shares the socket with a program of the terminal, it is not noticed. When it holds the
//!   socket alone, the answer is [`Caller::Unknown`]: sharing takes a program of the terminal
//!   that keeps the socket open too.
//! * **Windows**: the pid the TCP table names as the socket's owner, and its chain of parents
//!   from one snapshot of the processes, each checked by its creation time.
//! * **Elsewhere**: no check ([`Caller::Unknown`]).
//!
//! It reads what the system has at that moment, on the calling thread: no timer, no thread, no
//! cache. The work is bounded ([`MAX_PROCESSES`], [`MAX_LINKS`], [`MAX_DEPTH`]); past a bound
//! nothing is told.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::arithmetic_side_effects))]

use crate::process::ProcId;
use std::net::SocketAddr;

/// The most processes looked at for one connection.
pub const MAX_PROCESSES: usize = 32_768;
/// The most descriptors looked at for one connection, over all processes.
pub const MAX_LINKS: usize = 400_000;
/// The longest chain of parents followed.
pub const MAX_DEPTH: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caller {
    /// Every process that holds the client's socket belongs to the terminal.
    Belongs,
    /// One of them does not.
    Stranger,
    /// It could not be told.
    Unknown,
}

/// The process `pid` as it is now. To be asked while the pid cannot be reused (its parent holds
/// it: a child just spawned and not reaped). None where there is no check, or it is gone.
pub fn identify(pid: u32) -> Option<ProcId> {
    imp::start_of(pid).map(|start| ProcId { pid, start })
}

/// Whether the client `peer` connected to `listener` belongs to the terminal of `shell`.
pub fn caller_of(peer: SocketAddr, listener: SocketAddr, shell: ProcId) -> Caller {
    imp::caller_of(peer, listener, shell)
}

/// What is read of one process.
#[cfg(any(target_os = "linux", windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Proc {
    parent: u32,
    /// The pid its session was made by (0: not known on this system).
    session: u32,
    start: u64,
}

/// Whether `p` (process `pid`) belongs to `shell`, by its session or its parents, each read
/// with `look`.
#[cfg(any(target_os = "linux", windows, test))]
fn belongs(pid: u32, p: Proc, shell: ProcId, look: &dyn Fn(u32) -> Option<Proc>) -> Caller {
    let (mut pid, mut p) = (pid, p);
    for _ in 0..MAX_DEPTH {
        if pid == shell.pid {
            return if p.start == shell.start { Caller::Belongs } else { Caller::Stranger };
        }
        if p.session != 0 && p.session == shell.pid {
            return Caller::Belongs;
        }
        // older than the shell: neither it nor a parent of it came from the shell
        if p.parent == 0 || p.parent == pid || p.start < shell.start {
            return Caller::Stranger;
        }
        // a parent that is gone, or whose pid is another process's by now, says nothing
        let Some(up) = look(p.parent) else { return Caller::Stranger };
        if up.start > p.start {
            return Caller::Stranger;
        }
        (pid, p) = (p.parent, up);
    }
    Caller::Unknown
}

#[cfg(target_os = "linux")]
mod imp {
    use super::{Caller, MAX_LINKS, MAX_PROCESSES, Proc, belongs};
    use crate::process::ProcId;
    use std::net::SocketAddr;
    use std::os::unix::ffi::OsStrExt;

    /// Fields 4 (parent), 6 (session) and 22 (start) of `/proc/<pid>/stat`; the name in
    /// parentheses can hold anything.
    pub(super) fn parse(stat: &str) -> Option<Proc> {
        let (_, rest) = stat.rsplit_once(')')?;
        let mut f = rest.split_ascii_whitespace();
        // the first after the name is field 3
        let parent = f.nth(1)?.parse().ok()?;
        let session = f.nth(1)?.parse().ok()?;
        let start = f.nth(15)?.parse().ok()?;
        Some(Proc { parent, session, start })
    }

    fn look(pid: u32) -> Option<Proc> {
        parse(&String::from_utf8_lossy(&std::fs::read(format!("/proc/{pid}/stat")).ok()?))
    }

    pub(super) fn start_of(pid: u32) -> Option<u64> {
        look(pid).map(|p| p.start)
    }

    pub(super) fn caller_of(peer: SocketAddr, listener: SocketAddr, shell: ProcId) -> Caller {
        // The shell must be the process it was: its session's number is then its own.
        let same = || start_of(shell.pid) == Some(shell.start);
        if !same() {
            return Caller::Unknown;
        }
        // inode 0: a socket no process holds any more
        let Some(inode) = crate::loopback_peer::row_of(peer, listener).and_then(|r| r.inode).filter(|i| *i != 0) else { return Caller::Unknown };
        let want = format!("socket:[{inode}]");
        let Ok(all) = std::fs::read_dir("/proc") else { return Caller::Unknown };
        let (mut processes, mut links, mut found) = (0usize, 0usize, false);
        for e in all {
            // a listing that ends early could hide a holder
            let Ok(e) = e else { return Caller::Unknown };
            let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
            processes = processes.saturating_add(1);
            if processes > MAX_PROCESSES {
                return Caller::Unknown;
            }
            // Another user's process, or one that ended: not looked into. A client that
            // cannot be seen is found nowhere, and is not told.
            let Ok(fds) = std::fs::read_dir(e.path().join("fd")) else { continue };
            let mut before: Option<Proc> = None;
            let mut holds = false;
            for fd in fds.flatten() {
                links = links.saturating_add(1);
                if links > MAX_LINKS {
                    return Caller::Unknown;
                }
                if std::fs::read_link(fd.path()).is_ok_and(|l| l.as_os_str().as_bytes() == want.as_bytes()) {
                    holds = true;
                    before = look(pid);
                    break;
                }
            }
            if !holds {
                continue;
            }
            // Judge the process that holds the socket, not one that took its pid: it still
            // holds it after its facts were read.
            let Some(p) = before else { return Caller::Unknown };
            match belongs(pid, p, shell, &look) {
                Caller::Belongs => {}
                other => return other,
            }
            let holds_still = std::fs::read_dir(e.path().join("fd")).is_ok_and(|fds| fds.flatten().any(|fd| std::fs::read_link(fd.path()).is_ok_and(|l| l.as_os_str().as_bytes() == want.as_bytes())));
            if !holds_still || start_of(pid) != Some(p.start) {
                return Caller::Unknown;
            }
            found = true;
        }
        if found && same() { Caller::Belongs } else { Caller::Unknown }
    }
}

#[cfg(windows)]
mod imp {
    use super::{Caller, MAX_PROCESSES, Proc, belongs};
    use crate::process::ProcId;
    use std::collections::HashMap;
    use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS};
    use windows_sys::Win32::Networking::WinSock::AF_INET;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
    use windows_sys::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    /// The most of the TCP table that is read.
    const MAX_TABLE: u32 = 16 << 20;

    pub(super) fn start_of(pid: u32) -> Option<u64> {
        // SAFETY: a query-only open; the handle is closed below.
        let h: HANDLE = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            return None;
        }
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: `h` is open and the four are writable; `h` is not used after it is closed.
        let ok = unsafe {
            let ok = GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user);
            CloseHandle(h);
            ok
        };
        (ok != 0).then(|| (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }

    /// The pid the system names as the owner of the client's socket. A program that uses an IPv6
    /// socket for an IPv4 address is in another table and is not told.
    fn owner(peer: SocketAddrV4, listener: SocketAddrV4) -> Option<u32> {
        let mut size: u32 = 64 * 1024;
        for _ in 0..4 {
            // u32s: the table and its rows are arrays of 32-bit members
            let mut buf = vec![0u32; usize::try_from(size.div_ceil(4)).ok()?];
            // SAFETY: `buf` is writable for `size` bytes; the call writes at most that many.
            let r = unsafe { GetExtendedTcpTable(buf.as_mut_ptr().cast(), &mut size, 0, u32::from(AF_INET), TCP_TABLE_OWNER_PID_CONNECTIONS, 0) };
            if r != NO_ERROR {
                // too small: `size` says how much it takes now
                size = size.saturating_add(4096);
                if size > MAX_TABLE {
                    return None;
                }
                continue;
            }
            // `dwNumEntries`, then the rows
            let (count, rows) = buf.split_first()?;
            let words = std::mem::size_of::<MIB_TCPROW_OWNER_PID>() / 4;
            return rows.chunks_exact(words).take(usize::try_from(*count).ok()?).find_map(|r| {
                // dwState, dwLocalAddr, dwLocalPort, dwRemoteAddr, dwRemotePort, dwOwningPid;
                // addresses and ports in network byte order
                let [_, la, lp, ra, rp, pid] = *r else { return None };
                let addr = |a: u32, p: u32| {
                    let [hi, lo, ..] = p.to_ne_bytes();
                    SocketAddrV4::new(Ipv4Addr::from(a.to_ne_bytes()), u16::from_be_bytes([hi, lo]))
                };
                (addr(la, lp) == peer && addr(ra, rp) == listener).then_some(pid)
            });
        }
        None
    }

    /// Every process's parent, from one snapshot.
    fn parents() -> Option<HashMap<u32, u32>> {
        // SAFETY: no pointers; the handle is closed below.
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap == INVALID_HANDLE_VALUE {
            return None;
        }
        // SAFETY: all-zero is valid for this plain-data struct.
        let mut e: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        e.dwSize = u32::try_from(std::mem::size_of::<PROCESSENTRY32W>()).ok()?;
        let mut map = HashMap::new();
        // SAFETY: `snap` is open and `e` is writable with its size set.
        let mut more = unsafe { Process32FirstW(snap, &mut e) };
        while more != 0 && map.len() <= MAX_PROCESSES {
            map.insert(e.th32ProcessID, e.th32ParentProcessID);
            // SAFETY: as above.
            more = unsafe { Process32NextW(snap, &mut e) };
        }
        // SAFETY: `snap` is not used afterwards.
        unsafe { CloseHandle(snap) };
        (map.len() <= MAX_PROCESSES).then_some(map)
    }

    pub(super) fn caller_of(peer: SocketAddr, listener: SocketAddr, shell: ProcId) -> Caller {
        let (SocketAddr::V4(peer), SocketAddr::V4(listener)) = (peer, listener) else { return Caller::Unknown };
        if start_of(shell.pid) != Some(shell.start) {
            return Caller::Unknown;
        }
        let Some(pid) = owner(peer, listener) else { return Caller::Unknown };
        let Some(parents) = parents() else { return Caller::Unknown };
        let look = |pid: u32| Some(Proc { parent: *parents.get(&pid)?, session: 0, start: start_of(pid)? });
        let Some(p) = look(pid) else { return Caller::Unknown };
        belongs(pid, p, shell, &look)
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod imp {
    use super::Caller;
    use crate::process::ProcId;
    use std::net::SocketAddr;

    pub(super) fn start_of(_pid: u32) -> Option<u64> {
        None
    }

    pub(super) fn caller_of(_peer: SocketAddr, _listener: SocketAddr, _shell: ProcId) -> Caller {
        Caller::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const SHELL: ProcId = ProcId { pid: 100, start: 1000 };

    fn p(parent: u32, session: u32, start: u64) -> Proc {
        Proc { parent, session, start }
    }

    fn judge(pid: u32, all: &[(u32, Proc)]) -> Caller {
        let m: HashMap<u32, Proc> = all.iter().copied().collect();
        belongs(pid, m[&pid], SHELL, &|x| m.get(&x).copied())
    }

    const BASE: [(u32, Proc); 3] = [(1, Proc { parent: 0, session: 1, start: 1 }), (50, Proc { parent: 1, session: 50, start: 500 }), (100, Proc { parent: 50, session: 100, start: 1000 })];

    fn with(more: &[(u32, Proc)]) -> Vec<(u32, Proc)> {
        BASE.iter().chain(more).copied().collect()
    }

    #[test]
    fn the_shell_its_children_and_its_session_belong() {
        assert_eq!(judge(100, &BASE), Caller::Belongs);
        assert_eq!(judge(120, &with(&[(110, p(100, 100, 1100)), (120, p(110, 100, 1200))])), Caller::Belongs);
        // its own session, still a descendant
        assert_eq!(judge(120, &with(&[(110, p(100, 110, 1100)), (120, p(110, 110, 1200))])), Caller::Belongs);
        // its parent is gone, still in the session
        assert_eq!(judge(120, &with(&[(120, p(1, 100, 1200))])), Caller::Belongs);
    }

    #[test]
    fn every_other_process_is_a_stranger() {
        // the program that started the shell, a sibling of the shell, one that left it altogether
        assert_eq!(judge(50, &BASE), Caller::Stranger);
        assert_eq!(judge(120, &with(&[(120, p(50, 120, 1200))])), Caller::Stranger);
        assert_eq!(judge(120, &with(&[(120, p(1, 120, 1200))])), Caller::Stranger);
        assert_eq!(judge(120, &with(&[(120, p(999, 120, 1200))])), Caller::Stranger, "a parent that is gone");
    }

    #[test]
    fn a_reused_pid_is_not_the_shell_nor_a_parent() {
        // the shell's pid is another process's now
        let reused = [(1, p(0, 1, 1)), (100, p(1, 90, 5000))];
        assert_eq!(judge(100, &reused), Caller::Stranger);
        let mut child = reused.to_vec();
        child.push((120, p(100, 90, 6000)));
        assert_eq!(judge(120, &child), Caller::Stranger);
        // a parent started after its child is not that child's parent
        assert_eq!(judge(120, &with(&[(110, p(100, 110, 1300)), (120, p(110, 120, 1200))])), Caller::Stranger);
    }

    #[test]
    fn a_chain_past_the_bound_is_not_told() {
        let chain: Vec<(u32, Proc)> = (0..200u32).map(|i| (1000 + i, p(1001 + i, 7, 2000))).collect();
        assert_eq!(judge(1000, &chain), Caller::Unknown);
    }

    #[cfg(target_os = "linux")]
    mod linux {
        use super::super::*;
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};
        use std::os::unix::process::CommandExt;
        use std::process::{Child, Command, Stdio};

        #[test]
        fn the_stat_line_is_read_whatever_the_name_holds() {
            let line = "42 (a) b (x) S 7 42 9 34816 42 4194304 1 2 3 4 5 6 7 8 20 0 1 0 777 1 2 3\n";
            assert_eq!(imp::parse(line), Some(Proc { parent: 7, session: 9, start: 777 }));
            assert_eq!(imp::parse("42 (a"), None);
            assert_eq!(imp::parse("42 (a) S 7"), None);
            assert_eq!(identify(std::process::id()).map(|p| p.start), crate::process::process_start_time(std::process::id()));
        }

        /// Not a test of its own: the client the tests below start (this binary again).
        #[test]
        fn client() {
            let Ok(addr) = std::env::var("PEER_PROCESS_CONNECT") else { return };
            let mut s = TcpStream::connect(addr).unwrap();
            let _ = s.read(&mut [0u8; 1]);
        }

        struct Shell(Child);

        impl Drop for Shell {
            fn drop(&mut self) {
                // the whole session's group: the shell and its clients
                unsafe { libc::kill(-(self.0.id() as i32), libc::SIGKILL) };
                let _ = self.0.wait();
            }
        }

        /// A session leader, as a terminal's shell is, running `line` (`$C` is the client).
        fn shell(line: &str, addr: &str) -> (Shell, ProcId) {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", line]).env("PEER_PROCESS_CONNECT", addr).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            c.env("C", std::env::current_exe().unwrap());
            // SAFETY: `setsid` is async-signal-safe.
            unsafe {
                c.pre_exec(|| if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) })
            };
            let c = c.spawn().unwrap();
            let id = identify(c.id()).unwrap();
            (Shell(c), id)
        }

        const CLIENT: &str = "\"$C\" --exact peer_process::tests::linux::client --nocapture";

        fn judged(line: &str, of: impl Fn(ProcId) -> ProcId) -> Caller {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = l.local_addr().unwrap();
            let (_sh, id) = shell(line, &addr.to_string());
            let (mut s, peer) = l.accept().unwrap();
            let c = caller_of(peer, addr, of(id));
            let _ = s.write_all(b"x");
            c
        }

        #[test]
        fn a_real_program_of_the_shell_belongs() {
            assert_eq!(judged(&format!("{CLIENT}; true"), |s| s), Caller::Belongs, "a child");
            assert_eq!(judged(&format!("({CLIENT} & ); sleep 20"), |s| s), Caller::Belongs, "a background program whose parent is gone");
            assert_eq!(judged(&format!("setsid {CLIENT}; true"), |s| s), Caller::Belongs, "a session of its own under the shell");
        }

        #[test]
        fn a_program_that_left_the_shell_altogether_is_a_stranger() {
            assert_eq!(judged(&format!("(setsid {CLIENT} & ); sleep 20"), |s| s), Caller::Stranger);
        }

        #[test]
        fn this_program_is_a_stranger_to_the_shell_it_started() {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = l.local_addr().unwrap();
            let (_sh, id) = shell("sleep 20", "");
            let c = TcpStream::connect(addr).unwrap();
            let (_s, peer) = l.accept().unwrap();
            assert_eq!(caller_of(peer, addr, id), Caller::Stranger);
            drop(c);
            assert_ne!(caller_of(peer, addr, id), Caller::Belongs, "a closed socket");
        }

        #[test]
        fn a_shell_that_is_not_the_one_registered_is_not_told() {
            assert_eq!(judged(&format!("{CLIENT}; true"), |s| ProcId { start: s.start + 1, ..s }), Caller::Unknown);
        }

        #[test]
        fn a_socket_two_processes_hold_needs_both() {
            // this process connects, then hands its socket to a program of the shell too
            use std::os::fd::AsRawFd;
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = l.local_addr().unwrap();
            let c = TcpStream::connect(addr).unwrap();
            let (_s, peer) = l.accept().unwrap();
            let fd = c.as_raw_fd();
            let mut sh = Command::new("/bin/sleep");
            sh.arg("20");
            // SAFETY: `setsid` and `dup2` are async-signal-safe.
            unsafe {
                sh.pre_exec(move || if libc::setsid() < 0 || libc::dup2(fd, 0) < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) })
            };
            let sh = Shell(sh.spawn().unwrap());
            let id = identify(sh.0.id()).unwrap();
            assert_eq!(caller_of(peer, addr, id), Caller::Stranger, "this process holds it too");
            drop(c);
            assert_eq!(caller_of(peer, addr, id), Caller::Belongs, "the shell's alone now");
        }

        /// The cost on the machine at hand (printed with `--nocapture`), with a loose bound.
        #[test]
        fn one_check_is_quick() {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = l.local_addr().unwrap();
            let (_sh, id) = shell(&format!("{CLIENT}; true"), &addr.to_string());
            let (_s, peer) = l.accept().unwrap();
            let t = std::time::Instant::now();
            for _ in 0..20 {
                assert_eq!(caller_of(peer, addr, id), Caller::Belongs);
            }
            println!("one check: {:?} over {} processes", t.elapsed() / 20, std::fs::read_dir("/proc").unwrap().flatten().filter(|e| e.file_name().to_string_lossy().parse::<u32>().is_ok()).count());
            assert!(t.elapsed() < std::time::Duration::from_secs(20));
        }
    }
}

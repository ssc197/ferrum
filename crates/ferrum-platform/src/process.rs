//! Child-process hardening and containment.
//!
//! * [`harden`]: Windows sets `CREATE_NO_WINDOW` (a GUI app's console children would flash
//!   a console window each) on a `Command`. Unix: nothing.
//! * [`ProcessTree`]: Windows puts a spawned child in its own Job Object with
//!   `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`: [`ProcessTree::kill`] terminates the child AND
//!   every descendant (language servers spawn compilers, shells spawn anything), and
//!   dropping the last handle does the same, so nothing survives Ferrum even after a crash.
//!   `JOB_OBJECT_LIMIT_BREAKAWAY_OK` lets a descendant that explicitly asks for it
//!   (`CREATE_BREAKAWAY_FROM_JOB`, the Windows analogue of `setsid` + daemonize) leave.
//!   Assignment happens right after `CreateProcessW` returns, for [`spawn_contained`] and
//!   [`ProcessTree::attach`] alike: a grandchild started in those first microseconds would
//!   not be contained. (Starting the child suspended closes that window, but a Ferrum
//!   process that exits between create and resume leaves a suspended orphan; the first
//!   native test run produced exactly that, so it is not done.)
//!   Unix: a no-op value (process groups are handled where they were before).

use std::path::Path;
use std::process::{Child, Command};

mod usage;
pub use usage::*;

/// CPU time the calling thread has used, in nanoseconds (Unix: `CLOCK_THREAD_CPUTIME_ID`;
/// None elsewhere). For load-independent latency measurements.
pub fn thread_cpu_ns() -> Option<u64> {
    #[cfg(unix)]
    {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: clock_gettime only writes the timespec we pass.
        let r = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
        (r == 0).then(|| ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Return the free pages of every malloc arena to the OS (glibc; a no-op elsewhere).
/// glibc shrinks a thread's arena only from its top, so memory freed in bulk (a dropped
/// syntax tree, a folder snapshot) otherwise stays resident. Costs a few ms on a large heap:
/// call it off the UI thread, after a bulk free.
pub fn trim_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::os::raw::c_int;
        }
        // SAFETY: glibc's malloc_trim takes no pointers and may be called from any thread.
        unsafe {
            malloc_trim(0);
        }
    }
}

/// Some(true) running, Some(false) gone (Linux: a zombie counts as gone), None when the pid
/// cannot name a process (0, above i32::MAX).
pub fn pid_alive(pid: u32) -> Option<bool> {
    if pid == 0 || pid > i32::MAX as u32 {
        return None;
    }
    #[cfg(unix)]
    {
        // SAFETY: signal 0 only checks that the pid exists and may be signalled.
        let r = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if r != 0 {
            let errno = std::io::Error::last_os_error().raw_os_error();
            return Some(errno == Some(libc::EPERM));
        }
        #[cfg(target_os = "linux")]
        if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            // "pid (comm) S ...": comm may hold spaces and parentheses, so cut after the last ')'.
            if let Some(rest) = stat.rsplit_once(')').map(|(_, r)| r)
                && rest.trim_start().starts_with('Z')
            {
                return Some(false);
            }
        }
        Some(true)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        // SAFETY: plain value arguments; the returned handle is closed below.
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            let code = std::io::Error::last_os_error().raw_os_error().map(|c| c as u32);
            return match code {
                Some(ERROR_INVALID_PARAMETER) => Some(false),
                Some(ERROR_ACCESS_DENIED) => Some(true),
                _ => None,
            };
        }
        let mut exit: u32 = 0;
        // SAFETY: `h` is an open process handle; `exit` is a valid out pointer.
        let ok = unsafe { GetExitCodeProcess(h, &mut exit) };
        // SAFETY: `h` was opened above and is not used afterwards.
        unsafe {
            CloseHandle(h);
        }
        (ok != 0).then_some(exit == STILL_ACTIVE as u32)
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

/// Linux: pids whose `/proc/<pid>/cwd` is `dir` or below it (`dir` is canonicalised first;
/// unreadable entries skipped), examining at most `limit` pids. Other systems: empty.
pub fn pids_with_cwd_under(dir: &Path, limit: usize) -> Vec<u32> {
    #[cfg(target_os = "linux")]
    {
        let Ok(dir) = crate::paths::canonicalize(dir) else {
            return Vec::new();
        };
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        let pids = entries.flatten().filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok());
        pids.take(limit)
            .filter(|pid| std::fs::read_link(format!("/proc/{pid}/cwd")).is_ok_and(|cwd| cwd.starts_with(&dir)))
            .collect()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (dir, limit);
        Vec::new()
    }
}

/// Spawn-time hardening (see the module docs).
pub fn harden(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// Spawn a program that must outlive this process and is not supervised by it (File >
/// New Window): Unix: in a session of its own, so a hang-up of this process's terminal or
/// process group never reaches it. Windows: in its own process group and broken away from
/// any job this process runs in, so closing this window never takes it along.
pub fn spawn_detached(cmd: &mut Command) -> std::io::Result<Child> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP};
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB);
        match cmd.spawn() {
            // Not in a job, or one that refuses breakaway: start it in the same job instead
            // (still a separate window; it then ends with that job, as any other program).
            Err(e) if e.raw_os_error() == Some(5) => {
                cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
                cmd.spawn()
            }
            r => r,
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe and only affects the child.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        cmd.spawn()
    }
    #[cfg(not(any(windows, unix)))]
    {
        cmd.spawn()
    }
}

/// Spawn `cmd` hardened ([`harden`]) and contained ([`ProcessTree`]). Unix: `cmd.spawn()`
/// and an inert tree.
pub fn spawn_contained(cmd: &mut Command) -> std::io::Result<(Child, ProcessTree)> {
    #[cfg(windows)]
    {
        imp::spawn_contained(cmd)
    }
    #[cfg(not(windows))]
    {
        cmd.spawn().map(|c| (c, ProcessTree::none()))
    }
}

/// A child's process tree (see the module docs).
#[derive(Debug, Default)]
pub struct ProcessTree {
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
}

impl ProcessTree {
    /// No containment (Unix, or a failed Job Object setup).
    pub fn none() -> ProcessTree {
        ProcessTree::default()
    }

    /// Contain `child` and its future descendants.
    pub fn attach(child: &Child) -> ProcessTree {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            Self::attach_raw(child.as_raw_handle())
        }
        #[cfg(not(windows))]
        {
            let _ = child;
            ProcessTree::none()
        }
    }

    /// [`ProcessTree::attach`] for a raw process handle (ConPTY children). The handle is
    /// only used during the call.
    #[cfg(windows)]
    pub fn attach_raw(process: std::os::windows::io::RawHandle) -> ProcessTree {
        match imp::new_job(process) {
            Ok(job) => ProcessTree { job: Some(job) },
            Err(e) => {
                log::warn!("cannot contain child process in a job object: {e}");
                ProcessTree::none()
            }
        }
    }

    /// Is a Job Object in place (Windows only)?
    pub fn is_contained(&self) -> bool {
        #[cfg(windows)]
        {
            self.job.is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Terminate every process in the tree (Windows). Returns false when there is no job
    /// (the caller should then kill the child itself).
    pub fn kill(&self) -> bool {
        #[cfg(windows)]
        {
            self.job.as_ref().is_some_and(imp::terminate)
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
}

/// Block until the process behind `handle` has exited (Windows; no polling).
#[cfg(windows)]
pub fn wait_handle(handle: &std::os::windows::io::OwnedHandle) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};
    // SAFETY: the handle is owned and open for the duration of the call.
    unsafe {
        WaitForSingleObject(handle.as_raw_handle(), INFINITE);
    }
}

#[cfg(windows)]
mod imp {
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use windows_sys::Win32::System::JobObjects as jo;

    pub fn new_job(process: RawHandle) -> io::Result<OwnedHandle> {
        // SAFETY: null security attributes and name are allowed (an unnamed job, default ACL).
        let h = unsafe { jo::CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if h.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `h` is a fresh handle we own; OwnedHandle closes it.
        let job = unsafe { OwnedHandle::from_raw_handle(h) };
        // SAFETY: plain-data structure, all-zero is valid.
        let mut info: jo::JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = jo::JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | jo::JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        // SAFETY: the job handle is open; the buffer is one JOBOBJECT_EXTENDED_LIMIT_INFORMATION.
        let ok = unsafe {
            jo::SetInformationJobObject(
                job.as_raw_handle(),
                jo::JobObjectExtendedLimitInformation,
                (&info as *const jo::JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<jo::JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: both handles are open for the duration of the call.
        let ok = unsafe { jo::AssignProcessToJobObject(job.as_raw_handle(), process) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }

    pub fn spawn_contained(cmd: &mut std::process::Command) -> io::Result<(std::process::Child, super::ProcessTree)> {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        cmd.creation_flags(CREATE_NO_WINDOW);
        let child = cmd.spawn()?;
        let tree = match new_job(child.as_raw_handle()) {
            Ok(job) => super::ProcessTree { job: Some(job) },
            Err(e) => {
                log::warn!("cannot contain child process in a job object: {e}");
                super::ProcessTree::none()
            }
        };
        Ok((child, tree))
    }

    pub fn terminate(job: &OwnedHandle) -> bool {
        // SAFETY: the job handle is open; exit code 1 for every process in it.
        unsafe { jo::TerminateJobObject(job.as_raw_handle(), 1) != 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_tree_is_inert() {
        let t = ProcessTree::none();
        assert!(!t.is_contained());
        assert!(!t.kill());
        let mut c = Command::new("true");
        harden(&mut c);
    }
}

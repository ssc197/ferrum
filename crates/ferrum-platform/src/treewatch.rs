//! What changed in one folder tree since the last look: the paths the OS reported, for
//! the incremental folder snapshots of agent turns (`ferrum_agent::manifest::Tracker`).
//!
//! * Linux: one inotify instance with one watch per directory, added by the caller as it
//!   lists each directory ([`TreeWatch::add_dir`], before reading it, so a change after the
//!   listing is reported). A thread blocks in `poll` (no timeout) and drains the queue into
//!   the change set; [`TreeWatch::take`] drains the queue once more itself, so every change
//!   whose system call returned before the call is in the set (inotify queues an event in
//!   the system call that made the change).
//! * Windows: one `ReadDirectoryChangesW` over the whole tree (`bWatchSubtree`), overlapped,
//!   on a thread that waits without a timeout; `take` asks that thread to collect every
//!   completed or buffered notification first (a barrier) and waits for it.
//! * Elsewhere (and on file systems whose changes by other machines or the Windows side are
//!   not reported: 9p / drvfs, NFS, SMB, FUSE; network drives on Windows): no watch
//!   ([`TreeWatch::new`] is `None`); the caller walks the folder every time.
//!
//! Lost events (the kernel queue overflowed, the change set grew past [`MAX_CHANGES`], a
//! read failed, a watch could not be added) make `take` answer `None` once: the caller
//! walks the whole folder again. Nothing runs while nothing changes (no timer, no polling).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Paths reported changed since the last [`TreeWatch::take`]: `true` when the change was
/// structural (created, deleted, renamed: a directory there must be listed again).
pub type Changes = HashMap<PathBuf, bool>;

/// More changed paths than this between two looks: events are dropped and `take` answers
/// `None` (a walk of the folder costs about as much as re-reading that many paths).
pub const MAX_CHANGES: usize = 50_000;

pub struct TreeWatch {
    imp: imp::Watch,
}

impl TreeWatch {
    /// Watch the tree at `root` (an existing directory). `None`: this platform or this file
    /// system cannot report every change in it.
    pub fn new(root: &Path) -> Option<TreeWatch> {
        imp::Watch::new(root).map(|imp| TreeWatch { imp })
    }

    /// Whether every directory must be registered with [`TreeWatch::add_dir`] (Linux).
    pub fn per_directory(&self) -> bool {
        imp::PER_DIRECTORY
    }

    /// Watch the entries of `dir` (`md`: its `lstat`). Call it BEFORE listing the directory.
    /// `false`: changes in it cannot be reported (the watch limit, a file system that does
    /// not report every change); the caller must not rely on this watch any more.
    pub fn add_dir(&self, dir: &Path, md: &std::fs::Metadata) -> bool {
        self.imp.add_dir(dir, md)
    }

    /// The directories at and below `prefix` are gone or replaced: stop watching them (they
    /// are watched again when listed again).
    pub fn forget_under(&self, prefix: &Path) {
        self.imp.forget_under(prefix)
    }

    /// Every change reported since the last call, including every change made before this
    /// call (see the module docs). `None`: some changes were lost; walk the folder.
    pub fn take(&self) -> Option<Changes> {
        self.imp.take()
    }

    /// Directories watched (Linux; 1 on Windows: the root).
    pub fn watches(&self) -> usize {
        self.imp.watches()
    }

    /// Whether changes were lost since the last [`TreeWatch::take`] (it will answer `None`),
    /// as far as reported so far. Does not wait.
    pub fn lost(&self) -> bool {
        self.imp.lost()
    }
}

impl std::fmt::Debug for TreeWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TreeWatch").field("watches", &self.watches()).finish()
    }
}

fn note(changes: &mut Changes, lost: &mut bool, p: PathBuf, structural: bool) {
    if *lost {
        return;
    }
    *changes.entry(p).or_insert(false) |= structural;
    if changes.len() > MAX_CHANGES {
        *lost = true;
        changes.clear();
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::sync::{Arc, Mutex};

    pub const PER_DIRECTORY: bool = true;

    const MASK: u32 = libc::IN_CREATE | libc::IN_DELETE | libc::IN_MODIFY | libc::IN_ATTRIB | libc::IN_MOVED_FROM | libc::IN_MOVED_TO | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF;
    const STRUCTURAL: u32 = libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_FROM | libc::IN_MOVED_TO | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF;

    /// File systems whose every change goes through this kernel (inotify sees it).
    fn local_fs(path: &Path) -> bool {
        let Ok(c) = CString::new(path.as_os_str().as_bytes()) else { return false };
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
            return false;
        }
        #[allow(clippy::unnecessary_cast)]
        let t = (st.f_type as u64) & 0xffff_ffff;
        matches!(
            t,
            0xEF53 // ext2/3/4
                | 0x5846_5342 // xfs
                | 0x9123_683E // btrfs
                | 0x0102_1994 // tmpfs
                | 0x8584_58F6 // ramfs
                | 0xF2F5_2010 // f2fs
                | 0x2FC1_2FC1 // zfs
                | 0x794C_7630 // overlayfs
                | 0xCA45_1A4E // bcachefs
                | 0x3153_464A // jfs
                | 0x5265_4973 // reiserfs
                | 0x3434 // nilfs
        )
    }

    struct State {
        wds: HashMap<i32, PathBuf>,
        by_path: HashMap<PathBuf, i32>,
        changes: Changes,
        lost: bool,
        /// Devices checked by [`local_fs`] (a mount inside the folder).
        devs: HashMap<u64, bool>,
    }

    struct Shared {
        fd: i32,
        st: Mutex<State>,
    }

    pub struct Watch {
        sh: Arc<Shared>,
        stop_w: i32,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    fn lock(sh: &Shared) -> std::sync::MutexGuard<'_, State> {
        sh.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    impl Watch {
        pub fn new(root: &Path) -> Option<Watch> {
            let md = std::fs::metadata(root).ok()?;
            if !md.is_dir() || !local_fs(root) {
                return None;
            }
            let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
            if fd < 0 {
                return None;
            }
            let mut p = [0i32; 2];
            if unsafe { libc::pipe2(p.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
                unsafe { libc::close(fd) };
                return None;
            }
            let (stop_r, stop_w) = (p[0], p[1]);
            let mut devs = HashMap::new();
            devs.insert(md.dev(), true);
            let sh = Arc::new(Shared { fd, st: Mutex::new(State { wds: HashMap::new(), by_path: HashMap::new(), changes: Changes::new(), lost: false, devs }) });
            let sh2 = sh.clone();
            let thread = std::thread::Builder::new()
                .name("ferrum-treewatch".into())
                .spawn(move || {
                    let mut fds = [libc::pollfd { fd: sh2.fd, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: stop_r, events: libc::POLLIN, revents: 0 }];
                    loop {
                        // blocks until a change or the stop: no timeout
                        let r = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
                        if r < 0 {
                            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                                continue;
                            }
                            lock(&sh2).lost = true;
                            break;
                        }
                        if fds[1].revents != 0 {
                            break;
                        }
                        if fds[0].revents != 0 {
                            let mut st = lock(&sh2);
                            drain(sh2.fd, &mut st);
                        }
                    }
                    unsafe { libc::close(stop_r) };
                })
                .ok();
            if thread.is_none() {
                unsafe {
                    libc::close(stop_r);
                    libc::close(stop_w);
                    libc::close(fd);
                }
                return None;
            }
            Some(Watch { sh, stop_w, thread })
        }

        pub fn add_dir(&self, dir: &Path, md: &std::fs::Metadata) -> bool {
            {
                let mut st = lock(&self.sh);
                let dev = md.dev();
                let local = *st.devs.entry(dev).or_insert_with(|| local_fs(dir));
                if !local {
                    return false;
                }
            }
            let Ok(c) = CString::new(dir.as_os_str().as_bytes()) else { return false };
            let wd = unsafe { libc::inotify_add_watch(self.sh.fd, c.as_ptr(), MASK | libc::IN_ONLYDIR | libc::IN_DONT_FOLLOW | libc::IN_EXCL_UNLINK) };
            if wd < 0 {
                // gone or replaced by a file / link since it was listed (its parent reports
                // that), or not readable (not listed either): nothing is lost
                return matches!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR | libc::EACCES | libc::ELOOP));
            }
            let mut st = lock(&self.sh);
            if let Some(old) = st.wds.insert(wd, dir.to_path_buf())
                && old != dir
            {
                st.by_path.remove(&old);
            }
            st.by_path.insert(dir.to_path_buf(), wd);
            true
        }

        pub fn forget_under(&self, prefix: &Path) {
            let mut st = lock(&self.sh);
            let gone: Vec<(PathBuf, i32)> = st.by_path.iter().filter(|(p, _)| p.starts_with(prefix)).map(|(p, w)| (p.clone(), *w)).collect();
            for (p, wd) in gone {
                st.by_path.remove(&p);
                st.wds.remove(&wd);
                unsafe { libc::inotify_rm_watch(self.sh.fd, wd) };
            }
        }

        pub fn take(&self) -> Option<Changes> {
            let mut st = lock(&self.sh);
            drain(self.sh.fd, &mut st);
            if std::mem::take(&mut st.lost) {
                st.changes.clear();
                return None;
            }
            Some(std::mem::take(&mut st.changes))
        }

        pub fn watches(&self) -> usize {
            lock(&self.sh).wds.len()
        }

        pub fn lost(&self) -> bool {
            lock(&self.sh).lost
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            unsafe { libc::write(self.stop_w, [1u8].as_ptr().cast(), 1) };
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
            unsafe {
                libc::close(self.stop_w);
                libc::close(self.sh.fd);
            }
        }
    }

    /// Read every queued event (the descriptor is non-blocking).
    fn drain(fd: i32, st: &mut State) {
        // aligned for `inotify_event`
        let mut buf = vec![0u64; 8192];
        let bytes = buf.len() * 8;
        loop {
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), bytes) };
            if n < 0 {
                match std::io::Error::last_os_error().raw_os_error() {
                    Some(libc::EAGAIN) => return,
                    Some(libc::EINTR) => continue,
                    _ => {
                        st.lost = true;
                        return;
                    }
                }
            }
            if n == 0 {
                return;
            }
            let raw: &[u8] = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast(), n as usize) };
            let head = std::mem::size_of::<libc::inotify_event>();
            let mut off = 0usize;
            while off + head <= raw.len() {
                let ev: libc::inotify_event = unsafe { std::ptr::read_unaligned(raw[off..].as_ptr().cast()) };
                let name_end = (off + head + ev.len as usize).min(raw.len());
                let name = &raw[off + head..name_end];
                off = name_end;
                let name = &name[..name.iter().position(|b| *b == 0).unwrap_or(name.len())];
                if ev.mask & libc::IN_Q_OVERFLOW != 0 {
                    st.lost = true;
                    st.changes.clear();
                    continue;
                }
                let Some(dir) = st.wds.get(&ev.wd).cloned() else { continue };
                if ev.mask & libc::IN_IGNORED != 0 {
                    // the directory was deleted (its parent reports that) or unmounted
                    st.wds.remove(&ev.wd);
                    if st.by_path.get(&dir) == Some(&ev.wd) {
                        st.by_path.remove(&dir);
                    }
                    if ev.mask & libc::IN_UNMOUNT != 0 {
                        st.lost = true;
                    }
                    let lost = &mut st.lost;
                    note(&mut st.changes, lost, dir, true);
                    continue;
                }
                let p = if name.is_empty() { dir } else { dir.join(std::ffi::OsStr::from_bytes(name)) };
                let structural = ev.mask & STRUCTURAL != 0;
                let State { changes, lost, .. } = st;
                note(changes, lost, p, structural);
            }
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_IO_INCOMPLETE, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_REMOVED, FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_CREATION,
        FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SECURITY, FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW, GetLongPathNameW, GetVolumePathNameW, OPEN_EXISTING,
        ReadDirectoryChangesW,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject};

    pub const PER_DIRECTORY: bool = false;

    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_RAMDISK: u32 = 6;
    const BUF_BYTES: usize = 64 * 1024;

    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }

    /// A local disk (changes by other machines are not reported over the network).
    fn local_volume(root: &Path) -> bool {
        let w = wide(root);
        let mut vol = [0u16; 1024];
        if unsafe { GetVolumePathNameW(w.as_ptr(), vol.as_mut_ptr(), vol.len() as u32) } == 0 {
            return false;
        }
        matches!(unsafe { GetDriveTypeW(vol.as_ptr()) }, DRIVE_REMOVABLE | DRIVE_FIXED | DRIVE_RAMDISK)
    }

    #[derive(Default)]
    struct State {
        changes: Changes,
        lost: bool,
        /// The watch ended (the folder went away, a read failed): every `take` is `None`.
        dead: bool,
        stop: bool,
        asked: u64,
        answered: u64,
    }

    struct Shared {
        st: Mutex<State>,
        cv: Condvar,
        /// Wakes the thread: a barrier or the stop.
        wake: usize,
    }

    pub struct Watch {
        sh: Arc<Shared>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    fn lock(sh: &Shared) -> std::sync::MutexGuard<'_, State> {
        sh.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    const FILTER: u32 = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_ATTRIBUTES | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_CREATION | FILE_NOTIFY_CHANGE_SECURITY;

    struct Reader {
        root: PathBuf,
        dir: HANDLE,
        ev: HANDLE,
        ov: Box<OVERLAPPED>,
        buf: Vec<u32>,
        /// A read was started and the system has not finished with `ov` and `buf`.
        pending: bool,
    }

    // The handles are used by the watch thread only (after `Watch::new` hands them over).
    unsafe impl Send for Reader {}

    impl Reader {
        /// Start the next read. False: the watch cannot go on.
        fn issue(&mut self) -> bool {
            *self.ov = unsafe { std::mem::zeroed() };
            self.ov.hEvent = self.ev;
            unsafe { ResetEvent(self.ev) };
            let ok = unsafe { ReadDirectoryChangesW(self.dir, self.buf.as_mut_ptr().cast(), (self.buf.len() * 4) as u32, 1, FILTER, std::ptr::null_mut(), &mut *self.ov, None) };
            self.pending = ok != 0;
            self.pending
        }

        /// The read completed: collect what it reported and start the next one.
        fn complete(&mut self, st: &mut State) -> bool {
            let mut n = 0u32;
            let ok = unsafe { GetOverlappedResult(self.dir, &*self.ov, &mut n, 0) };
            if ok == 0 {
                if unsafe { GetLastError() } == ERROR_IO_INCOMPLETE {
                    return true;
                }
                // ERROR_NOTIFY_ENUM_DIR (too many changes) and anything else: lost
                st.lost = true;
            } else if n == 0 {
                // the system's buffer overflowed: the changes are not known
                st.lost = true;
                st.changes.clear();
            } else {
                self.parse(n as usize, st);
            }
            self.issue()
        }

        fn parse(&self, n: usize, st: &mut State) {
            let base = self.buf.as_ptr() as *const u8;
            let mut off = 0usize;
            loop {
                if off + std::mem::size_of::<FILE_NOTIFY_INFORMATION>() > n {
                    return;
                }
                let info: FILE_NOTIFY_INFORMATION = unsafe { std::ptr::read_unaligned(base.add(off).cast()) };
                let name_off = off + std::mem::offset_of!(FILE_NOTIFY_INFORMATION, FileName);
                let len = (info.FileNameLength as usize / 2).min(n.saturating_sub(name_off) / 2);
                let mut name = vec![0u16; len];
                unsafe { std::ptr::copy_nonoverlapping(base.add(name_off).cast::<u8>(), name.as_mut_ptr().cast::<u8>(), len * 2) };
                let p = self.root.join(OsString::from_wide(&name));
                let structural = match info.Action {
                    FILE_ACTION_ADDED | FILE_ACTION_REMOVED | FILE_ACTION_RENAMED_OLD_NAME | FILE_ACTION_RENAMED_NEW_NAME => Some(true),
                    FILE_ACTION_MODIFIED => Some(false),
                    _ => None,
                };
                if let Some(s) = structural {
                    match long_name(&p) {
                        Some(p) => {
                            let State { changes, lost, .. } = st;
                            note(changes, lost, p, s);
                        }
                        // a short (8.3) name of something that is gone: not known which
                        None => st.lost = true,
                    }
                }
                if info.NextEntryOffset == 0 {
                    return;
                }
                off += info.NextEntryOffset as usize;
            }
        }
    }

    /// `p` with its long names (the system may report an 8.3 short name).
    fn long_name(p: &Path) -> Option<PathBuf> {
        let short = p.components().any(|c| c.as_os_str().to_string_lossy().contains('~'));
        if !short {
            return Some(p.to_path_buf());
        }
        let w = wide(p);
        let mut out = vec![0u16; 32768];
        let n = unsafe { GetLongPathNameW(w.as_ptr(), out.as_mut_ptr(), out.len() as u32) } as usize;
        if n == 0 || n >= out.len() {
            // gone: which long name it had is not known
            return None;
        }
        Some(PathBuf::from(OsString::from_wide(&out[..n])))
    }

    impl Watch {
        pub fn new(root: &Path) -> Option<Watch> {
            if !std::fs::metadata(root).ok()?.is_dir() || !local_volume(root) {
                return None;
            }
            let w = wide(root);
            let dir = unsafe { CreateFileW(w.as_ptr(), FILE_LIST_DIRECTORY, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, std::ptr::null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED, std::ptr::null_mut()) };
            if dir == INVALID_HANDLE_VALUE || dir.is_null() {
                return None;
            }
            let ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            let wake = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
            if ev.is_null() || wake.is_null() {
                unsafe {
                    CloseHandle(dir);
                    if !ev.is_null() {
                        CloseHandle(ev);
                    }
                    if !wake.is_null() {
                        CloseHandle(wake);
                    }
                }
                return None;
            }
            let r = Reader { root: root.to_path_buf(), dir, ev, ov: Box::new(unsafe { std::mem::zeroed() }), buf: vec![0u32; BUF_BYTES / 4], pending: false };
            let sh = Arc::new(Shared { st: Mutex::new(State::default()), cv: Condvar::new(), wake: wake as usize });
            let sh2 = sh.clone();
            let (ready_tx, ready_rx) = std::sync::mpsc::channel();
            // The reads are issued by the watch thread (a thread's pending reads end with it).
            let thread = std::thread::Builder::new().name("ferrum-treewatch".into()).spawn(move || {
                let mut r = r;
                let ok = r.issue();
                let _ = ready_tx.send(ok);
                if ok {
                    run(&mut r, &sh2);
                } else {
                    unsafe {
                        CloseHandle(r.dir);
                        CloseHandle(r.ev);
                    }
                }
            });
            let Ok(thread) = thread else {
                unsafe { CloseHandle(wake) };
                return None;
            };
            // the first read is issued: every change from now on is reported
            if ready_rx.recv() != Ok(true) {
                let _ = thread.join();
                unsafe { CloseHandle(wake) };
                return None;
            }
            Some(Watch { sh, thread: Some(thread) })
        }

        pub fn add_dir(&self, _dir: &Path, _md: &std::fs::Metadata) -> bool {
            true
        }

        pub fn forget_under(&self, _prefix: &Path) {}

        pub fn take(&self) -> Option<Changes> {
            let mut st = lock(&self.sh);
            st.asked += 1;
            let want = st.asked;
            unsafe { SetEvent(self.sh.wake as HANDLE) };
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while st.answered < want && !st.dead {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    // the thread did not answer: not known what changed
                    st.changes.clear();
                    return None;
                }
                st = self.sh.cv.wait_timeout(st, left).unwrap_or_else(|e| e.into_inner()).0;
            }
            if st.dead || std::mem::take(&mut st.lost) {
                st.changes.clear();
                return None;
            }
            Some(std::mem::take(&mut st.changes))
        }

        pub fn watches(&self) -> usize {
            usize::from(!lock(&self.sh).dead)
        }

        pub fn lost(&self) -> bool {
            let st = lock(&self.sh);
            st.lost || st.dead
        }
    }

    /// The thread: wait (no timeout) for a completed read or a wake; on a wake, collect
    /// every completed read first (the barrier), then answer.
    fn run(r: &mut Reader, sh: &Shared) {
        let handles = [r.ev, sh.wake as HANDLE];
        loop {
            let w = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
            let mut st = lock(sh);
            if w == WAIT_OBJECT_0 {
                if !r.complete(&mut st) {
                    st.dead = true;
                    sh.cv.notify_all();
                    break;
                }
                continue;
            }
            if w != WAIT_OBJECT_0 + 1 {
                st.dead = true;
                sh.cv.notify_all();
                break;
            }
            if st.stop {
                break;
            }
            // every notification the system completed or buffered before this point: a
            // read issued while changes are buffered completes at once
            let mut ok = true;
            while ok && unsafe { WaitForSingleObject(r.ev, 0) } == WAIT_OBJECT_0 {
                ok = r.complete(&mut st);
            }
            if !ok {
                st.dead = true;
            }
            st.answered = st.asked;
            sh.cv.notify_all();
            if !ok {
                break;
            }
        }
        unsafe {
            // Only a read that was started is waited for: when starting one failed (the
            // folder was deleted) nothing would ever finish it.
            if r.pending {
                CancelIoEx(r.dir, &*r.ov);
                let mut n = 0u32;
                GetOverlappedResult(r.dir, &*r.ov, &mut n, 1);
            }
            CloseHandle(r.dir);
            CloseHandle(r.ev);
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            lock(&self.sh).stop = true;
            unsafe { SetEvent(self.sh.wake as HANDLE) };
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
            unsafe { CloseHandle(self.sh.wake as HANDLE) };
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod imp {
    use super::*;

    pub const PER_DIRECTORY: bool = false;

    pub struct Watch;

    impl Watch {
        pub fn new(_root: &Path) -> Option<Watch> {
            None
        }
        pub fn add_dir(&self, _dir: &Path, _md: &std::fs::Metadata) -> bool {
            false
        }
        pub fn forget_under(&self, _prefix: &Path) {}
        pub fn take(&self) -> Option<Changes> {
            None
        }
        pub fn watches(&self) -> usize {
            0
        }
        pub fn lost(&self) -> bool {
            true
        }
    }
}

#[cfg(all(test, any(target_os = "linux", windows)))]
mod tests {
    use super::*;

    fn watch_tree(w: &TreeWatch, root: &Path) {
        if !w.per_directory() {
            return;
        }
        let mut stack = vec![root.to_path_buf()];
        while let Some(d) = stack.pop() {
            let md = std::fs::symlink_metadata(&d).unwrap();
            assert!(w.add_dir(&d, &md));
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                if e.file_type().unwrap().is_dir() {
                    stack.push(e.path());
                }
            }
        }
    }

    #[test]
    fn every_change_made_before_take_is_in_it_and_nothing_else() {
        let td = tempfile::tempdir().unwrap();
        let root = crate::paths::canonicalize(td.path()).unwrap();
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::write(root.join("a/b/f.txt"), "1").unwrap();
        std::fs::write(root.join("g.txt"), "1").unwrap();
        let Some(w) = TreeWatch::new(&root) else {
            eprintln!("no tree watch on this file system");
            return;
        };
        watch_tree(&w, &root);
        assert_eq!(w.take().unwrap().len(), 0, "nothing changed");
        // no waiting: the change's system call returned, so `take` includes it
        std::fs::write(root.join("a/b/f.txt"), "22").unwrap();
        let c = w.take().unwrap();
        assert_eq!(c.get(&root.join("a/b/f.txt")), Some(&false), "{c:?}");
        std::fs::create_dir(root.join("a/new")).unwrap();
        std::fs::rename(root.join("g.txt"), root.join("a/h.txt")).unwrap();
        std::fs::remove_file(root.join("a/b/f.txt")).unwrap();
        let c = w.take().unwrap();
        for p in ["a/new", "g.txt", "a/h.txt", "a/b/f.txt"] {
            assert_eq!(c.get(&root.join(p)), Some(&true), "{p}: {c:?}");
        }
        assert_eq!(w.take().unwrap().len(), 0, "each change once");
    }

    #[test]
    fn closing_the_watch_of_a_deleted_folder_returns() {
        let td = tempfile::tempdir().unwrap();
        let root = crate::paths::canonicalize(td.path()).unwrap().join("gone");
        std::fs::create_dir_all(root.join("a")).unwrap();
        let Some(w) = TreeWatch::new(&root) else { return };
        watch_tree(&w, &root);
        std::fs::remove_dir_all(&root).unwrap();
        // let the reader see the folder go before it is told to stop
        std::thread::sleep(std::time::Duration::from_millis(300));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(w);
            let _ = tx.send(());
        });
        assert!(rx.recv_timeout(std::time::Duration::from_secs(10)).is_ok(), "the watch did not close");
    }

    #[test]
    fn too_many_changes_are_lost_once() {
        let td = tempfile::tempdir().unwrap();
        let root = crate::paths::canonicalize(td.path()).unwrap();
        let Some(w) = TreeWatch::new(&root) else { return };
        watch_tree(&w, &root);
        for i in 0..(MAX_CHANGES + 10) {
            std::fs::write(root.join(format!("f{i}")), "").unwrap();
            if i % 4096 == 0 {
                // the reader thread keeps up (the kernel queue holds 16 384 events)
                std::thread::yield_now();
            }
        }
        assert!(w.take().is_none(), "lost");
        std::fs::write(root.join("f0"), "x").unwrap();
        assert!(w.take().unwrap().contains_key(&root.join("f0")), "reports again after a loss");
    }
}

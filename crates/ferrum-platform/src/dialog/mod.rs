//! System file / folder dialogs, off the UI thread.
//!
//! [`DialogService`] runs ONE dialog at a time on its own short-lived thread (never the UI
//! thread: the UI keeps processing events and repainting while the dialog is up) and
//! hands the answer back through a channel plus the caller's [`Waker`]. The OS call is
//! behind [`DialogBackend`], so everything except that final call is testable headlessly
//! ([`FakeBackend`] answers from a test or a script).
//!
//! Backends ([`native_backend`]):
//! * **Windows**: the common item dialog (`IFileOpenDialog` / `IFileSaveDialog`) on a
//!   dedicated STA thread, owned by the app window, paths as `SIGDN_FILESYSPATH`
//!   (hand-written COM over `windows-sys`, see `windows.rs`).
//! * **Unix**: the XDG desktop portal (`org.freedesktop.portal.FileChooser`, through a tiny
//!   blocking D-Bus client of our own, `dbus.rs`), else `zenity`, else `kdialog` (helper
//!   programs resolved to absolute paths outside every workspace folder, fixed argv, no
//!   shell), else — under WSL, when enabled — the Windows picker through `powershell.exe`
//!   + `wslpath`; else [`DialogResult::Unavailable`] and the app uses its built-in dialog.
//!
//! A dialog never keeps the process alive: the thread is detached, [`DialogService::cancel`]
//! (also on drop) closes the dialog (kills the helper process / posts `WM_CLOSE` to the
//! dialog's windows / drops the portal connection), and nothing ever joins it.

pub mod parse;
pub mod simple;
pub mod wsl;

#[cfg(unix)]
mod dbus;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Wakes the UI thread from any thread.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// What to pick.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DialogKind {
    #[default]
    OpenFolder,
    OpenFile { multiple: bool },
    SaveFile { suggested_name: String },
}

/// The window that owns the dialog (Windows: the app's HWND; X11: the window id, used as
/// the portal's `parent_window` and kdialog's `--attach`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ParentWindow {
    #[default]
    None,
    Win32(isize),
    X11(u64),
}

/// One dialog request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DialogRequest {
    pub kind: DialogKind,
    pub title: String,
    pub start_dir: Option<PathBuf>,
    /// `(name, extensions without dot)`, e.g. `("Rust", ["rs"])`. "All files" is always offered.
    pub filters: Vec<(String, Vec<String>)>,
    pub parent: ParentWindow,
    /// Helper programs found inside these folders (the open workspace) are never run.
    pub forbidden_roots: Vec<PathBuf>,
    /// Under WSL with no Linux dialog program: use the Windows picker via `powershell.exe`
    /// (`ferrum.dialogs.wslWindowsPicker`).
    pub wsl_windows_picker: bool,
}

/// The answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogResult {
    Picked(Vec<PathBuf>),
    Cancelled,
    /// No system dialog could be shown (the app falls back to its own dialog).
    Unavailable(String),
}

/// What a backend returns: the result, and whether the dialog itself already asked
/// "replace the existing file?" for a save (so the app does not ask a second time).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackendAnswer {
    pub result: DialogResult,
    pub overwrite_confirmed: bool,
    /// Which backend answered (`windows`, `portal`, `zenity`, `kdialog`, `wsl-powershell`, `fake`).
    pub backend: String,
}

impl BackendAnswer {
    pub fn new(backend: &str, result: DialogResult, overwrite_confirmed: bool) -> BackendAnswer {
        BackendAnswer { result, overwrite_confirmed, backend: backend.to_string() }
    }
    pub fn unavailable(backend: &str, why: impl Into<String>) -> BackendAnswer {
        BackendAnswer::new(backend, DialogResult::Unavailable(why.into()), false)
    }
}

/// A finished dialog, as the UI thread receives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialogResponse {
    pub id: u64,
    pub answer: BackendAnswer,
}

/// Shows dialogs. `run` is called on the dialog's own thread and blocks until the user
/// answered (or [`DialogControl::cancel`] closed the dialog).
pub trait DialogBackend: Send + Sync {
    fn run(&self, req: &DialogRequest, ctl: &DialogControl) -> BackendAnswer;
    /// Bring an open dialog to the front (where the platform allows).
    fn focus(&self, _ctl: &DialogControl) {}
}

/// Lets another thread close a running dialog.
#[derive(Clone, Default)]
pub struct DialogControl {
    inner: Arc<ControlInner>,
}

#[derive(Default)]
struct ControlInner {
    cancelled: AtomicBool,
    /// Helper process to kill on cancel.
    child: Mutex<Option<u32>>,
    /// Windows: the dialog thread (its windows get `WM_CLOSE` on cancel).
    thread: Mutex<Option<u32>>,
    /// Unix: the portal connection (shut down on cancel; the portal then closes the dialog).
    #[cfg(unix)]
    socket: Mutex<Option<std::os::unix::net::UnixStream>>,
    /// Fake backend: wakes a scripted answer wait.
    fake: Mutex<Option<mpsc::Sender<FakeAnswer>>>,
}

impl DialogControl {
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    /// Close the dialog (best effort; the backend then answers `Cancelled`).
    pub fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::SeqCst);
        if let Some(pid) = self.inner.child.lock().ok().and_then(|g| *g) {
            kill_pid(pid);
        }
        #[cfg(windows)]
        if let Some(t) = self.inner.thread.lock().ok().and_then(|g| *g) {
            windows::close_thread_windows(t);
        }
        #[cfg(unix)]
        if let Some(s) = self.inner.socket.lock().ok().and_then(|g| g.as_ref().and_then(|s| s.try_clone().ok())) {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
        if let Some(tx) = self.inner.fake.lock().ok().and_then(|g| g.clone()) {
            let _ = tx.send(FakeAnswer::Cancel);
        }
    }

    /// The helper process now showing the dialog (killed on cancel).
    pub fn set_child(&self, pid: Option<u32>) {
        if let Ok(mut g) = self.inner.child.lock() {
            *g = pid;
        }
        if let Some(p) = pid
            && self.is_cancelled()
        {
            kill_pid(p);
        }
    }

    pub fn set_thread(&self, id: Option<u32>) {
        if let Ok(mut g) = self.inner.thread.lock() {
            *g = id;
        }
    }

    pub fn thread(&self) -> Option<u32> {
        self.inner.thread.lock().ok().and_then(|g| *g)
    }

    #[cfg(unix)]
    pub(crate) fn set_socket(&self, s: Option<std::os::unix::net::UnixStream>) {
        if let Ok(mut g) = self.inner.socket.lock() {
            *g = s;
        }
        if self.is_cancelled() {
            self.cancel();
        }
    }
}

fn kill_pid(pid: u32) {
    #[cfg(unix)]
    {
        // SAFETY: kill(2) on a pid we spawned and have not reaped yet (the dialog thread
        // clears it right after `wait` returns, under the same lock discipline).
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// Why a request was not started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestError {
    /// A dialog is already open (only one per window).
    Busy,
    /// The dialog thread could not be started.
    Spawn(String),
}

/// One dialog at a time, answered through a channel + waker.
pub struct DialogService {
    backend: Arc<dyn DialogBackend>,
    waker: Waker,
    tx: mpsc::Sender<DialogResponse>,
    rx: mpsc::Receiver<DialogResponse>,
    open: Option<(u64, DialogControl, DialogRequest)>,
    next_id: u64,
    /// Requests refused because one was open (tests / dump-state).
    pub ignored: u64,
    pub started: u64,
}

impl DialogService {
    pub fn new(backend: Arc<dyn DialogBackend>, waker: Waker) -> DialogService {
        let (tx, rx) = mpsc::channel();
        DialogService { backend, waker, tx, rx, open: None, next_id: 1, ignored: 0, started: 0 }
    }

    /// Start a dialog. A second request while one is open is refused (and the open
    /// dialog is brought to the front where the platform allows).
    pub fn request(&mut self, req: DialogRequest) -> Result<u64, RequestError> {
        if let Some((_, ctl, _)) = &self.open {
            self.ignored += 1;
            self.backend.focus(ctl);
            return Err(RequestError::Busy);
        }
        let id = self.next_id;
        self.next_id += 1;
        let ctl = DialogControl::default();
        let (backend, tx, waker, ctl2, req2) = (self.backend.clone(), self.tx.clone(), self.waker.clone(), ctl.clone(), req.clone());
        std::thread::Builder::new()
            .name("ferrum-dialog".into())
            .spawn(move || {
                let answer = backend.run(&req2, &ctl2);
                let answer = if ctl2.is_cancelled() && matches!(answer.result, DialogResult::Picked(_)) {
                    // Cancelled from our side (quit, window closed): never act on a late pick.
                    BackendAnswer::new(&answer.backend, DialogResult::Cancelled, false)
                } else {
                    answer
                };
                if tx.send(DialogResponse { id, answer }).is_ok() {
                    waker();
                }
            })
            .map_err(|e| RequestError::Spawn(e.to_string()))?;
        self.started += 1;
        self.open = Some((id, ctl, req));
        Ok(id)
    }

    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// The request of the open dialog.
    pub fn open_request(&self) -> Option<&DialogRequest> {
        self.open.as_ref().map(|(_, _, r)| r)
    }

    /// The finished dialog, if any (never blocks).
    pub fn poll(&mut self) -> Option<DialogResponse> {
        let r = self.rx.try_recv().ok()?;
        if self.open.as_ref().is_some_and(|(id, _, _)| *id == r.id) {
            self.open = None;
        }
        Some(r)
    }

    /// Close the open dialog and forget it: its answer (if it still arrives) belongs to no
    /// request any more. Never blocks.
    pub fn cancel(&mut self) {
        if let Some((_, ctl, _)) = self.open.take() {
            ctl.cancel();
        }
    }

    /// Control of the open dialog (tests).
    pub fn control(&self) -> Option<&DialogControl> {
        self.open.as_ref().map(|(_, c, _)| c)
    }
}

impl Drop for DialogService {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// The system dialog backend of this platform.
pub fn native_backend() -> Arc<dyn DialogBackend> {
    #[cfg(windows)]
    {
        Arc::new(windows::ComBackend)
    }
    #[cfg(unix)]
    {
        Arc::new(unix::UnixBackend::new())
    }
    #[cfg(not(any(unix, windows)))]
    {
        Arc::new(NoBackend)
    }
}

/// Always unavailable (the app's own dialog is used).
pub struct NoBackend;

impl DialogBackend for NoBackend {
    fn run(&self, _req: &DialogRequest, _ctl: &DialogControl) -> BackendAnswer {
        BackendAnswer::unavailable("none", "no system file dialog on this platform")
    }
}

/// A scripted answer for [`FakeBackend`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FakeAnswer {
    Pick { paths: Vec<PathBuf>, overwrite_confirmed: bool },
    Cancel,
    Unavailable(String),
}

/// Test backend: `run` blocks (like a real dialog) until [`FakeBackend::answer`] supplies
/// the answer, the optional delay has passed, or the dialog is cancelled. Records every
/// request it saw.
#[derive(Default)]
pub struct FakeBackend {
    state: Mutex<FakeState>,
}

#[derive(Default)]
struct FakeState {
    /// Answers given before the dialog started (consumed in order).
    queued: std::collections::VecDeque<(FakeAnswer, Duration)>,
    /// The running dialog's answer channel.
    waiting: Option<mpsc::Sender<FakeAnswer>>,
    seen: Vec<DialogRequest>,
}

impl FakeBackend {
    pub fn new() -> Arc<FakeBackend> {
        Arc::new(FakeBackend::default())
    }

    /// Answer the open dialog now, or the next one when none is open yet.
    pub fn answer(&self, a: FakeAnswer) {
        self.answer_after(a, Duration::ZERO);
    }

    /// Like [`FakeBackend::answer`], but the dialog returns only after `delay` (queued
    /// answers only; an open dialog answers at once).
    pub fn answer_after(&self, a: FakeAnswer, delay: Duration) {
        let Ok(mut s) = self.state.lock() else { return };
        if let Some(tx) = s.waiting.take()
            && tx.send(a.clone()).is_ok()
        {
            return;
        }
        s.queued.push_back((a, delay));
    }

    /// Requests seen so far (in order).
    pub fn requests(&self) -> Vec<DialogRequest> {
        self.state.lock().map(|s| s.seen.clone()).unwrap_or_default()
    }

    /// Is a dialog waiting for its answer?
    pub fn is_waiting(&self) -> bool {
        self.state.lock().is_ok_and(|s| s.waiting.is_some())
    }
}

impl DialogBackend for FakeBackend {
    fn run(&self, req: &DialogRequest, ctl: &DialogControl) -> BackendAnswer {
        let (tx, rx) = mpsc::channel();
        let queued = {
            let Ok(mut s) = self.state.lock() else { return BackendAnswer::unavailable("fake", "poisoned") };
            s.seen.push(req.clone());
            let q = s.queued.pop_front();
            if q.is_none() {
                s.waiting = Some(tx.clone());
            }
            q
        };
        if let Ok(mut g) = ctl.inner.fake.lock() {
            *g = Some(tx);
        }
        if ctl.is_cancelled() {
            return BackendAnswer::new("fake", DialogResult::Cancelled, false);
        }
        let a = match queued {
            Some((a, delay)) => {
                // Wait the delay, but a cancel ends it early.
                match rx.recv_timeout(delay) {
                    Ok(FakeAnswer::Cancel) if ctl.is_cancelled() => FakeAnswer::Cancel,
                    _ => a,
                }
            }
            None => rx.recv().unwrap_or(FakeAnswer::Cancel),
        };
        if let Ok(mut s) = self.state.lock() {
            s.waiting = None;
        }
        match a {
            FakeAnswer::Pick { paths, overwrite_confirmed } => {
                let confirmed = overwrite_confirmed && matches!(req.kind, DialogKind::SaveFile { .. });
                BackendAnswer::new("fake", DialogResult::Picked(paths), confirmed)
            }
            FakeAnswer::Cancel => BackendAnswer::new("fake", DialogResult::Cancelled, false),
            FakeAnswer::Unavailable(w) => BackendAnswer::unavailable("fake", w),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn service(b: Arc<FakeBackend>) -> (DialogService, Arc<std::sync::atomic::AtomicUsize>) {
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let w = wakes.clone();
        (DialogService::new(b, Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        })), wakes)
    }

    fn wait(s: &mut DialogService) -> DialogResponse {
        let t = Instant::now();
        loop {
            if let Some(r) = s.poll() {
                return r;
            }
            assert!(t.elapsed() < Duration::from_secs(5), "no answer");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn folder() -> DialogRequest {
        DialogRequest { kind: DialogKind::OpenFolder, title: "Open Folder".into(), ..Default::default() }
    }

    #[test]
    fn answers_arrive_through_the_channel_and_waker() {
        let b = FakeBackend::new();
        let (mut s, wakes) = service(b.clone());
        let id = s.request(folder()).unwrap();
        assert!(s.is_open());
        // The caller is never blocked: nothing has arrived yet.
        assert!(s.poll().is_none());
        let t = Instant::now();
        while !b.is_waiting() {
            assert!(t.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(1));
        }
        b.answer(FakeAnswer::Pick { paths: vec!["/x".into()], overwrite_confirmed: true });
        let r = wait(&mut s);
        assert_eq!(r.id, id);
        assert_eq!(r.answer.result, DialogResult::Picked(vec!["/x".into()]));
        assert!(!r.answer.overwrite_confirmed, "only a save dialog confirms an overwrite");
        assert!(!s.is_open());
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn second_request_while_open_is_ignored() {
        let b = FakeBackend::new();
        let (mut s, _) = service(b.clone());
        s.request(folder()).unwrap();
        assert_eq!(s.request(folder()), Err(RequestError::Busy));
        assert_eq!(s.ignored, 1);
        b.answer(FakeAnswer::Cancel);
        assert_eq!(wait(&mut s).answer.result, DialogResult::Cancelled);
        assert!(s.request(folder()).is_ok(), "a new dialog after the first one closed");
        b.answer(FakeAnswer::Unavailable("none".into()));
        assert!(matches!(wait(&mut s).answer.result, DialogResult::Unavailable(_)));
        assert_eq!(b.requests().len(), 2);
    }

    #[test]
    fn delayed_answers_and_cancel_from_our_side() {
        let b = FakeBackend::new();
        let (mut s, _) = service(b.clone());
        b.answer_after(FakeAnswer::Pick { paths: vec!["/late".into()], overwrite_confirmed: false }, Duration::from_secs(30));
        s.request(folder()).unwrap();
        let ctl = s.control().unwrap().clone();
        let t = Instant::now();
        s.cancel();
        assert!(!s.is_open(), "cancel forgets the dialog at once");
        assert!(ctl.is_cancelled());
        // The thread ends promptly (no 30 s wait) and never reports the late pick.
        let tt = Instant::now();
        loop {
            if let Ok(r) = s.rx.try_recv() {
                assert_eq!(r.answer.result, DialogResult::Cancelled);
                break;
            }
            assert!(tt.elapsed() < Duration::from_secs(5), "dialog thread did not end");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn save_answers_carry_the_overwrite_confirmation() {
        let b = FakeBackend::new();
        let (mut s, _) = service(b.clone());
        b.answer(FakeAnswer::Pick { paths: vec!["/a.txt".into()], overwrite_confirmed: true });
        s.request(DialogRequest { kind: DialogKind::SaveFile { suggested_name: "a.txt".into() }, ..Default::default() }).unwrap();
        let r = wait(&mut s);
        assert!(r.answer.overwrite_confirmed);
    }

    #[test]
    fn dropping_the_service_cancels_the_dialog() {
        let b = FakeBackend::new();
        let (mut s, _) = service(b.clone());
        s.request(folder()).unwrap();
        let ctl = s.control().unwrap().clone();
        drop(s);
        assert!(ctl.is_cancelled());
        let t = Instant::now();
        while b.is_waiting() {
            assert!(t.elapsed() < Duration::from_secs(5), "fake dialog still open after drop");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

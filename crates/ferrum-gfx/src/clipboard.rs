//! System clipboard. Wayland uses smithay-clipboard on the window's own connection
//! (works under WSLg, no data-control protocol needed); X11/other use arboard.
//!
//! Reading the clipboard is a round-trip to the selection owner, which may be hung, so
//! the system clipboard lives on a worker thread and the UI thread never blocks on it
//! for more than [`READ_TIMEOUT`]. A worker stuck on a hung owner is abandoned and a fresh
//! one is started for the next request. Failures degrade to an in-process clipboard.

use raw_window_handle::RawDisplayHandle;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Longest the synchronous [`Clipboard::get`] waits for the selection owner.
pub(crate) const READ_TIMEOUT: Duration = Duration::from_millis(500);

enum Backend {
    #[cfg(all(unix, not(target_os = "macos")))]
    Wayland(smithay_clipboard::Clipboard),
    Arboard(arboard::Clipboard),
    /// No system clipboard available.
    None,
    /// Test double: a selection owner that takes this long to answer.
    #[cfg(test)]
    Slow(Duration, Option<String>),
}

type Reply = Box<dyn FnOnce(Option<String>) + Send>;

enum Cmd {
    Get(Reply),
    Set(String),
}

struct Worker {
    tx: mpsc::Sender<Cmd>,
    /// Start time of the read currently in progress on the worker, if any.
    busy_since: Arc<Mutex<Option<Instant>>>,
    /// Signalled after the worker dropped its backend (and its display connection).
    done: mpsc::Receiver<()>,
}

pub(crate) struct Clipboard {
    /// Window display handle (None: arboard / default display); used to (re)start workers.
    display: Option<RawDisplayHandle>,
    #[cfg(test)]
    slow: Option<Duration>,
    worker: Option<Worker>,
    /// Last text set by this process (fallback when the system clipboard fails).
    local: Option<String>,
    system: bool,
}

fn open_backend(display: Option<RawDisplayHandle>) -> Backend {
    #[cfg(all(unix, not(target_os = "macos")))]
    if let Some(RawDisplayHandle::Wayland(h)) = display {
        // SAFETY: guaranteed by the caller of `Clipboard::new` (the display outlives us).
        let cb = unsafe { smithay_clipboard::Clipboard::new(h.display.as_ptr()) };
        log::debug!("clipboard: wayland");
        return Backend::Wayland(cb);
    }
    let _ = display;
    match arboard::Clipboard::new() {
        Ok(cb) => {
            log::debug!("clipboard: arboard");
            Backend::Arboard(cb)
        }
        Err(e) => {
            log::warn!("clipboard unavailable ({e}); using in-process clipboard");
            Backend::None
        }
    }
}

struct SendDisplay(Option<RawDisplayHandle>);
// SAFETY: the raw display pointer is only used by the worker under the validity contract
// of `Clipboard::new` (the display outlives the clipboard, whose drop joins the worker).
unsafe impl Send for SendDisplay {}

fn spawn_worker(
    display: Option<RawDisplayHandle>,
    local: Option<String>,
    #[cfg(test)] slow: Option<Duration>,
) -> Option<Worker> {
    let (tx, rx) = mpsc::channel::<Cmd>();
    let (done_tx, done) = mpsc::channel::<()>();
    let busy_since = Arc::new(Mutex::new(None));
    let busy = busy_since.clone();
    let d = SendDisplay(display);
    let r = std::thread::Builder::new()
        .name("ferrum-clipboard".into())
        .spawn(move || {
            let d = d;
            #[cfg(test)]
            let mut backend = match slow {
                Some(t) => Backend::Slow(t, None),
                None => open_backend(d.0),
            };
            #[cfg(not(test))]
            let mut backend = open_backend(d.0);
            let mut local = local;
            while let Ok(cmd) = rx.recv() {
                match cmd {
                    Cmd::Set(text) => {
                        match &mut backend {
                            #[cfg(all(unix, not(target_os = "macos")))]
                            Backend::Wayland(cb) => cb.store(text.clone()),
                            Backend::Arboard(cb) => {
                                if let Err(e) = cb.set_text(text.clone()) {
                                    log::debug!("clipboard write failed: {e}");
                                }
                            }
                            Backend::None => {}
                            #[cfg(test)]
                            Backend::Slow(_, v) => *v = Some(text.clone()),
                        }
                        local = Some(text);
                    }
                    Cmd::Get(reply) => {
                        *busy.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
                        let r = match &mut backend {
                            #[cfg(all(unix, not(target_os = "macos")))]
                            Backend::Wayland(cb) => cb.load().map_err(|e| e.to_string()),
                            Backend::Arboard(cb) => cb.get_text().map_err(|e| e.to_string()),
                            Backend::None => Err("no system clipboard".into()),
                            #[cfg(test)]
                            Backend::Slow(t, v) => {
                                std::thread::sleep(*t);
                                v.clone().ok_or_else(|| "empty".to_string())
                            }
                        };
                        *busy.lock().unwrap_or_else(|e| e.into_inner()) = None;
                        let text = match r {
                            Ok(s) => Some(s),
                            Err(e) => {
                                log::debug!("clipboard read failed: {e}");
                                local.clone()
                            }
                        };
                        reply(text);
                    }
                }
            }
            drop(backend);
            let _ = done_tx.send(());
        });
    match r {
        Ok(_) => Some(Worker {
            tx,
            busy_since,
            done,
        }),
        Err(e) => {
            log::warn!("clipboard thread: {e}");
            None
        }
    }
}

impl Clipboard {
    /// # Safety
    /// For Wayland the display pointer in `display` must stay valid for the clipboard's
    /// lifetime (it belongs to the window, which outlives the clipboard in `Cx`).
    pub(crate) unsafe fn new(display: Option<RawDisplayHandle>) -> Self {
        Self {
            display,
            #[cfg(test)]
            slow: None,
            worker: None,
            local: None,
            system: true,
        }
    }

    /// In-process clipboard only (offscreen contexts).
    pub(crate) fn local() -> Self {
        Self {
            display: None,
            #[cfg(test)]
            slow: None,
            worker: None,
            local: None,
            system: false,
        }
    }

    /// A worker that is not stuck on a hung selection owner, starting one if needed.
    fn worker(&mut self) -> Option<&Worker> {
        if !self.system {
            return None;
        }
        let stuck = self.worker.as_ref().is_some_and(|w| {
            w.busy_since
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some_and(|t| t.elapsed() > READ_TIMEOUT)
        });
        if stuck {
            log::warn!("clipboard owner not responding; abandoning the stuck clipboard reader");
            self.worker = None;
        }
        if self.worker.is_none() {
            self.worker = spawn_worker(
                self.display,
                self.local.clone(),
                #[cfg(test)]
                self.slow,
            );
            if self.worker.is_none() {
                self.system = false;
            }
        }
        self.worker.as_ref()
    }

    /// Synchronous read, waiting at most [`READ_TIMEOUT`]; None on timeout/empty.
    pub(crate) fn get(&mut self) -> Option<String> {
        let local = self.local.clone();
        let Some(w) = self.worker() else {
            return local;
        };
        let (rtx, rrx) = mpsc::sync_channel(1);
        if w.tx
            .send(Cmd::Get(Box::new(move |r| {
                let _ = rtx.send(r);
            })))
            .is_err()
        {
            self.worker = None;
            return local;
        }
        match rrx.recv_timeout(READ_TIMEOUT) {
            Ok(r) => r,
            Err(_) => {
                log::warn!("clipboard read timed out after {READ_TIMEOUT:?}");
                None
            }
        }
    }

    /// Asynchronous read: `done` runs on the worker thread with the result.
    pub(crate) fn request(&mut self, done: impl FnOnce(Option<String>) + Send + 'static) {
        let local = self.local.clone();
        match self.worker() {
            Some(w) => {
                let done: Reply = Box::new(done);
                if let Err(mpsc::SendError(Cmd::Get(done))) = w.tx.send(Cmd::Get(done)) {
                    self.worker = None;
                    done(local);
                }
            }
            None => done(local),
        }
    }

    /// The image on the clipboard (`crate::clipimage`), bounded in time and size.
    pub(crate) fn image(&mut self) -> Option<crate::clipimage::ClipImage> {
        crate::clipimage::read(self.system)
    }

    pub(crate) fn set(&mut self, text: String) {
        self.local = Some(text.clone());
        if let Some(w) = self.worker()
            && w.tx.send(Cmd::Set(text)).is_err()
        {
            self.worker = None;
        }
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        // The worker's Wayland clipboard uses the window's display connection: wait for it
        // to shut down before the window goes away. A worker stuck on a hung selection
        // owner is left behind (bounded wait) rather than blocking exit.
        if let Some(w) = self.worker.take() {
            drop(w.tx);
            if w.done.recv_timeout(READ_TIMEOUT).is_err() {
                log::warn!("clipboard worker did not stop in time");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slow(t: Duration) -> Clipboard {
        Clipboard {
            display: None,
            slow: Some(t),
            worker: None,
            local: None,
            system: true,
        }
    }

    #[test]
    fn local_clipboard_never_starts_a_system_worker() {
        // Offscreen/scripted contexts must not touch the user's real clipboard.
        let mut cb = Clipboard::local();
        assert_eq!(cb.get(), None);
        cb.set("private".into());
        assert_eq!(cb.get().as_deref(), Some("private"));
        assert!(cb.worker.is_none(), "no clipboard worker (system backend) may be spawned");
    }

    #[test]
    fn sync_get_times_out_on_hung_owner() {
        let mut cb = slow(Duration::from_secs(3));
        cb.set("mine".into());
        let t = Instant::now();
        assert_eq!(cb.get(), None, "hung owner must time out");
        let el = t.elapsed();
        assert!(el >= READ_TIMEOUT && el < READ_TIMEOUT * 3, "waited {el:?}");
        // The stuck worker is abandoned; a fresh one serves the next request (and also
        // times out here, since the test owner is still slow) without waiting for the old.
        let t = Instant::now();
        assert_eq!(cb.get(), None);
        assert!(t.elapsed() < READ_TIMEOUT * 3);
    }

    #[test]
    fn async_request_delivers_and_fast_get_works() {
        let mut cb = slow(Duration::from_millis(20));
        cb.set("hello".into());
        assert_eq!(cb.get().as_deref(), Some("hello"));
        let (tx, rx) = mpsc::channel();
        cb.request(move |t| {
            let _ = tx.send(t);
        });
        let got = rx.recv_timeout(Duration::from_secs(5)).expect("delivered");
        assert_eq!(got.as_deref(), Some("hello"));
        drop(cb); // joins the worker
    }
}

//! `HostTerminal`: the integrated terminal's session on the window's host — a local pty
//! (`ferrum_term::Terminal`) or a shell running inside the distro (`RemoteTerminal`).
//!
//! Queries the local terminal answers synchronously (selected text, link under the mouse,
//! find) are requests on a remote one: they return [`Answer::Later`] with an id and the
//! answer arrives as [`HostTermEvent::Reply`] from `poll`. The view keeps what it asked for
//! per id and finishes the action then; nothing waits.

use super::path::HostPath;
use crate::workbench::Waker;
use ferrum_remote::{Connection, RemoteTermEvent, RemoteTerminal, RemoteTerminalConfig};
use ferrum_term::{LinkInfo, MouseEvent, Palette, RenderBuf, SearchDirection, SearchMatch, SelectionKind, TermEvent, TermKey, TermMods, Terminal, Visibility};
use std::time::Duration;

/// A synchronous answer, or the id of the request that will bring it.
#[derive(Clone, Debug, PartialEq)]
pub enum Answer<T> {
    Now(T),
    Later(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub enum HostTermEvent {
    Title(String),
    Bell,
    /// Only from a terminal started with `notify` (a terminal agent): the program's
    /// notification, raw text the app reveals and bounds.
    Notify { title: String, body: String },
    /// Only from a terminal started with `notify`: a progress state, when it changed.
    Progress(ferrum_term::Progress),
    Exit(Option<i32>),
    CwdChanged(HostPath),
    ClipboardStore(String),
    ClipboardStoreBlocked,
    /// Answer to an [`Answer::Later`] query (already decoded per query kind by the asker).
    Reply { id: u64, text: Option<String>, text2: Option<String>, flag: bool, span: Option<(i32, u32, i32, u32)> },
    /// The session is gone without an exit status (the connection was lost, or the remote
    /// shell could not start).
    Failed(String),
}

pub enum HostTerminal {
    Local(Terminal),
    Remote { t: RemoteTerminal, frames: u64, started: bool },
}

/// Decode a remote link reply.
pub fn link_from_reply(text: Option<String>, text2: Option<String>, flag: bool) -> Option<LinkInfo> {
    let uri = text?;
    Some(LinkInfo { visible_text: text2.unwrap_or_else(|| uri.clone()), uri, is_osc8: flag })
}

/// Decode a remote search reply.
pub fn match_from_span(span: Option<(i32, u32, i32, u32)>) -> Option<SearchMatch> {
    let (l0, c0, l1, c1) = span?;
    Some(SearchMatch { start: ferrum_term::GridPos { line: l0, col: c0 as usize }, end: ferrum_term::GridPos { line: l1, col: c1 as usize } })
}

impl HostTerminal {
    pub fn spawn_local(cfg: ferrum_term::TerminalConfig, waker: Waker) -> anyhow::Result<HostTerminal> {
        Terminal::spawn(cfg, waker).map(HostTerminal::Local)
    }

    /// Ends a remote Vault terminal's address while it runs on (`vault::terminals`).
    pub fn vault_closer(&self) -> Option<ferrum_remote::VaultTermCloser> {
        match self {
            HostTerminal::Local(_) => None,
            HostTerminal::Remote { t, .. } => t.vault_closer(),
        }
    }

    pub fn spawn_remote(conn: &Connection, cfg: RemoteTerminalConfig, waker: Waker) -> HostTerminal {
        HostTerminal::Remote { t: RemoteTerminal::spawn(conn, cfg, waker), frames: 0, started: false }
    }

    pub fn is_remote(&self) -> bool {
        matches!(self, HostTerminal::Remote { .. })
    }

    /// Changes whenever output arrived (local: pty wakes; remote: frames applied).
    pub fn wake_count(&self) -> u64 {
        match self {
            HostTerminal::Local(t) => t.wake_count(),
            HostTerminal::Remote { frames, .. } => *frames,
        }
    }

    pub fn pid(&self) -> u32 {
        match self {
            HostTerminal::Local(t) => t.pid(),
            HostTerminal::Remote { t, .. } => t.pid(),
        }
    }

    /// End the program and keep the screen (a terminal chat's Stop is an
    /// exit): local, the hangup now and the kill escalation, reap and pty close on a reaper
    /// thread, as a drop does; remote, the channel closes (the server hangs it up). Never blocks.
    pub fn end(&mut self) {
        match self {
            HostTerminal::Local(t) => t.end(),
            HostTerminal::Remote { t, .. } => t.end(),
        }
    }

    /// Has [`HostTerminal::end`] run?
    pub fn is_ended(&self) -> bool {
        match self {
            HostTerminal::Local(t) => t.is_ended(),
            HostTerminal::Remote { t, .. } => t.is_ended(),
        }
    }

    pub fn poll(&mut self) -> Vec<HostTermEvent> {
        match self {
            HostTerminal::Local(t) => t
                .poll()
                .into_iter()
                .map(|e| match e {
                    TermEvent::Title(s) => HostTermEvent::Title(s),
                    TermEvent::Bell => HostTermEvent::Bell,
                    TermEvent::Notify { title, body } => HostTermEvent::Notify { title, body },
                    TermEvent::Progress(p) => HostTermEvent::Progress(p),
                    TermEvent::Exit(c) => HostTermEvent::Exit(c),
                    TermEvent::ClipboardStore(s) => HostTermEvent::ClipboardStore(s),
                    TermEvent::ClipboardStoreBlocked { .. } => HostTermEvent::ClipboardStoreBlocked,
                    TermEvent::CwdChanged(p) => HostTermEvent::CwdChanged(HostPath::Local(p)),
                })
                .collect(),
            HostTerminal::Remote { t, frames, started } => {
                let before = t.frames();
                let out: Vec<HostTermEvent> = t
                    .poll()
                    .into_iter()
                    .filter_map(|e| {
                        Some(match e {
                            RemoteTermEvent::Started { .. } => {
                                *started = true;
                                return None;
                            }
                            RemoteTermEvent::Title(s) => HostTermEvent::Title(s),
                            RemoteTermEvent::Bell => HostTermEvent::Bell,
                            RemoteTermEvent::Notify { title, body } => HostTermEvent::Notify { title, body },
                            RemoteTermEvent::Progress(p) => HostTermEvent::Progress(p),
                            RemoteTermEvent::Exit(c) => HostTermEvent::Exit(c),
                            RemoteTermEvent::ClipboardStore(s) => HostTermEvent::ClipboardStore(s),
                            RemoteTermEvent::ClipboardStoreBlocked { .. } => HostTermEvent::ClipboardStoreBlocked,
                            RemoteTermEvent::CwdChanged(p) => HostTermEvent::CwdChanged(HostPath::Remote(p)),
                            RemoteTermEvent::Reply { id, text, text2, flag, span } => HostTermEvent::Reply { id, text, text2, flag, span },
                            RemoteTermEvent::Failed(r) => HostTermEvent::Failed(r),
                        })
                    })
                    .collect();
                *frames += t.frames().wrapping_sub(before);
                out
            }
        }
    }

    pub fn snapshot(&self, buf: &mut RenderBuf) -> bool {
        match self {
            HostTerminal::Local(t) => t.snapshot(buf),
            HostTerminal::Remote { t, .. } => t.snapshot(buf),
        }
    }

    pub fn set_palette(&self, p: Palette) {
        match self {
            HostTerminal::Local(t) => t.set_palette(p),
            HostTerminal::Remote { t, .. } => t.set_palette(p),
        }
    }

    pub fn set_visibility(&mut self, v: Visibility) {
        match self {
            HostTerminal::Local(t) => t.set_visibility(v),
            HostTerminal::Remote { t, .. } => t.set_visibility(v),
        }
    }

    /// A terminal with `notify`: whether it wakes the window for a title while hidden
    /// (while a list showing its row is on screen). An ordinary terminal ignores it.
    pub fn set_title_wakes(&mut self, on: bool) {
        match self {
            HostTerminal::Local(t) => t.set_title_wakes(on),
            HostTerminal::Remote { t, .. } => t.set_title_wakes(on),
        }
    }

    pub fn visibility(&self) -> Visibility {
        match self {
            HostTerminal::Local(t) => t.visibility(),
            HostTerminal::Remote { t, .. } => t.visibility(),
        }
    }

    pub fn focus(&self, f: bool) {
        match self {
            HostTerminal::Local(t) => t.focus(f),
            HostTerminal::Remote { t, .. } => t.focus(f),
        }
    }

    pub fn resize_px(&self, cols: u16, rows: u16, cw: u16, ch: u16) {
        match self {
            HostTerminal::Local(t) => t.resize_px(cols, rows, cw, ch),
            HostTerminal::Remote { t, .. } => t.resize_px(cols, rows, cw, ch),
        }
    }

    pub fn write(&self, b: &[u8]) {
        match self {
            HostTerminal::Local(t) => t.write(b),
            HostTerminal::Remote { t, .. } => t.write(b),
        }
    }

    pub fn paste(&self, s: &str) {
        match self {
            HostTerminal::Local(t) => t.paste(s),
            HostTerminal::Remote { t, .. } => t.paste(s),
        }
    }

    pub fn key_input(&self, key: TermKey, mods: TermMods) -> bool {
        match self {
            HostTerminal::Local(t) => t.key_input(key, mods),
            HostTerminal::Remote { t, .. } => t.key_input(key, mods),
        }
    }

    pub fn mouse_event(&self, ev: MouseEvent) -> bool {
        match self {
            HostTerminal::Local(t) => t.mouse_event(ev),
            HostTerminal::Remote { t, .. } => t.mouse_event(ev),
        }
    }

    pub fn scroll(&self, d: i32) {
        match self {
            HostTerminal::Local(t) => t.scroll(d),
            HostTerminal::Remote { t, .. } => t.scroll(d),
        }
    }

    pub fn scroll_to_bottom(&self) {
        match self {
            HostTerminal::Local(t) => t.scroll_to_bottom(),
            HostTerminal::Remote { t, .. } => t.scroll_to_bottom(),
        }
    }

    pub fn scroll_to_top(&self) {
        match self {
            HostTerminal::Local(t) => t.scroll_to_top(),
            HostTerminal::Remote { t, .. } => t.scroll_to_top(),
        }
    }

    pub fn scroll_offset(&self) -> usize {
        match self {
            HostTerminal::Local(t) => t.scroll_offset(),
            HostTerminal::Remote { t, .. } => t.scroll_offset(),
        }
    }

    pub fn total_lines(&self) -> usize {
        match self {
            HostTerminal::Local(t) => t.total_lines(),
            HostTerminal::Remote { t, .. } => t.total_lines(),
        }
    }

    pub fn selection_start(&self, k: SelectionKind, row: usize, col: usize, right: bool) {
        match self {
            HostTerminal::Local(t) => t.selection_start(k, row, col, right),
            HostTerminal::Remote { t, .. } => t.selection_start(k, row, col, right),
        }
    }

    pub fn selection_update(&self, row: usize, col: usize, right: bool) {
        match self {
            HostTerminal::Local(t) => t.selection_update(row, col, right),
            HostTerminal::Remote { t, .. } => t.selection_update(row, col, right),
        }
    }

    pub fn selection_end(&self) {
        match self {
            HostTerminal::Local(t) => t.selection_end(),
            HostTerminal::Remote { t, .. } => t.selection_end(),
        }
    }

    pub fn selection_clear(&self) {
        match self {
            HostTerminal::Local(t) => t.selection_clear(),
            HostTerminal::Remote { t, .. } => t.selection_clear(),
        }
    }

    pub fn select_all(&self) {
        match self {
            HostTerminal::Local(t) => t.select_all(),
            HostTerminal::Remote { t, .. } => t.select_all(),
        }
    }

    pub fn has_selection(&self) -> bool {
        match self {
            HostTerminal::Local(t) => t.has_selection(),
            HostTerminal::Remote { t, .. } => t.has_selection(),
        }
    }

    pub fn selection_text(&self) -> Answer<Option<String>> {
        match self {
            HostTerminal::Local(t) => Answer::Now(t.selection_text()),
            // a remote terminal after `end`: its kept screen answers here, nothing is asked
            HostTerminal::Remote { t, .. } if t.is_ended() => Answer::Now(t.kept_selection_text()),
            HostTerminal::Remote { t, .. } => Answer::Later(t.request_selection_text()),
        }
    }

    pub fn link_info_at(&self, row: usize, col: usize) -> Answer<Option<LinkInfo>> {
        match self {
            HostTerminal::Local(t) => Answer::Now(t.link_info_at(row, col)),
            HostTerminal::Remote { t, .. } => Answer::Later(t.request_link_info_at(row, col)),
        }
    }

    pub fn search(&self, q: &str, dir: SearchDirection) -> Answer<Option<SearchMatch>> {
        match self {
            HostTerminal::Local(t) => Answer::Now(t.search(q, dir)),
            HostTerminal::Remote { t, .. } => Answer::Later(t.request_search(q, dir)),
        }
    }

    pub fn search_clear(&self) {
        match self {
            HostTerminal::Local(t) => t.search_clear(),
            HostTerminal::Remote { t, .. } => t.search_clear(),
        }
    }

    /// Stop the shell (exit path). A remote shell is stopped by closing its channel (the
    /// server hangs it up); it never blocks here.
    pub fn shutdown_blocking(self, timeout: Duration) -> bool {
        match self {
            HostTerminal::Local(t) => t.shutdown_blocking(timeout),
            HostTerminal::Remote { t, .. } => {
                drop(t);
                true
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    /// Kills the child when a test fails half way.
    struct H(HostTerminal, Arc<AtomicUsize>);
    impl Drop for H {
        fn drop(&mut self) {
            let _ = std::process::Command::new("kill").arg("-9").arg(self.0.pid().to_string()).stderr(std::process::Stdio::null()).status();
        }
    }

    fn spawn(script: &str, notify: bool) -> H {
        let wakes = Arc::new(AtomicUsize::new(0));
        let w = wakes.clone();
        let cfg = ferrum_term::TerminalConfig { shell: Some("/bin/sh".into()), args: vec!["-c".into(), script.into()], notify, ..Default::default() };
        let t = HostTerminal::spawn_local(cfg, Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        }))
        .expect("spawn");
        H(t, wakes)
    }

    /// Waits for the program to end without polling, then takes everything it reported.
    fn run(h: &mut H) -> Vec<HostTermEvent> {
        let HostTerminal::Local(t) = &h.0 else { unreachable!() };
        let end = Instant::now() + Duration::from_secs(20);
        while !t.is_exited() {
            assert!(Instant::now() < end, "timeout waiting for the exit");
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut out = Vec::new();
        while !out.iter().any(|e| matches!(e, HostTermEvent::Exit(_))) {
            assert!(Instant::now() < end, "no exit event: {out:?}");
            out.extend(h.0.poll());
            std::thread::sleep(Duration::from_millis(5));
        }
        out
    }

    const SIGNALS: &str = r"printf 'hello\n\033]9;zq7canary-screen\007\033]9;4;1;50\007\033]777;notify;T;zq7canary-screen\007\033]2;a title\007'";

    /// The integrated terminal (no `notify`) reports what it always reported: no
    /// notification, no progress; a hidden one wakes the window no more than for plain output.
    #[test]
    fn an_ordinary_local_terminal_reports_no_notification_and_no_extra_wake() {
        let mut plain = spawn(r"printf 'hello\n\033]2;a title\007'", false);
        plain.0.set_visibility(Visibility::Hidden);
        let mut signals = spawn(SIGNALS, false);
        signals.0.set_visibility(Visibility::Hidden);
        let (a, b) = (run(&mut plain), run(&mut signals));
        assert_eq!(a, vec![HostTermEvent::Title("a title".into()), HostTermEvent::Exit(Some(0))]);
        assert_eq!(b, a);
        assert!(signals.1.load(Ordering::SeqCst) <= plain.1.load(Ordering::SeqCst), "{:?} {:?}", signals.1, plain.1);
    }

    /// A terminal that asked for `notify` (a terminal agent) passes both through `poll`.
    #[test]
    fn a_notify_terminal_reports_notify_and_progress() {
        let mut h = spawn(SIGNALS, true);
        let ev = run(&mut h);
        assert!(ev.contains(&HostTermEvent::Notify { title: "T".into(), body: "zq7canary-screen".into() }), "{ev:?}");
        assert!(ev.contains(&HostTermEvent::Progress(ferrum_term::Progress::Working)), "{ev:?}");
    }
}

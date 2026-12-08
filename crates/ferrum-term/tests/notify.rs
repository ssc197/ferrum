//! Notifications, progress and coalesced titles (`TerminalConfig::notify`): what a program in
//! the terminal sends arrives as bounded, coalesced events, and a hidden terminal wakes the
//! UI only for what changes its state. The child is `/bin/sh -c` with a literal script.
#![cfg(unix)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ferrum_term::*;

const DEADLINE: Duration = Duration::from_secs(20);

struct H {
    term: Terminal,
    wakes: Arc<AtomicUsize>,
    events: Vec<TermEvent>,
}

/// Kills the child with the terminal when a test fails half way.
impl Drop for H {
    fn drop(&mut self) {
        let _ = std::process::Command::new("kill").arg("-9").arg(self.term.pid().to_string()).status();
    }
}

fn spawn(script: &str, notify: bool) -> H {
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    let waker: Waker = Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    });
    let term = Terminal::spawn(
        TerminalConfig { shell: Some("/bin/sh".into()), args: vec!["-c".into(), script.into()], notify, ..Default::default() },
        waker,
    )
    .expect("spawn");
    H { term, wakes, events: vec![] }
}

impl H {
    fn poll(&mut self) -> Vec<TermEvent> {
        let ev = self.term.poll();
        self.events.extend(ev.iter().cloned());
        ev
    }

    /// Polls (with a deadline, never a fixed sleep) until `pred` holds.
    fn wait(&mut self, what: &str, mut pred: impl FnMut(&H) -> bool) {
        let end = Instant::now() + DEADLINE;
        loop {
            self.poll();
            if pred(self) {
                return;
            }
            assert!(Instant::now() < end, "timeout waiting for {what}; events={:?}", self.events);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Waits for the program to end WITHOUT polling, so nothing pending is drained early.
    fn wait_exited(&self) {
        let end = Instant::now() + DEADLINE;
        while !self.term.is_exited() {
            assert!(Instant::now() < end, "timeout waiting for the exit");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn exited(&self) -> bool {
        self.events.iter().any(|e| matches!(e, TermEvent::Exit(_)))
    }
}

fn notes(ev: &[TermEvent]) -> Vec<(String, String)> {
    ev.iter()
        .filter_map(|e| match e {
            TermEvent::Notify { title, body } => Some((title.clone(), body.clone())),
            _ => None,
        })
        .collect()
}

fn progress(ev: &[TermEvent]) -> Vec<Progress> {
    ev.iter()
        .filter_map(|e| match e {
            TermEvent::Progress(p) => Some(*p),
            _ => None,
        })
        .collect()
}

fn titles(ev: &[TermEvent]) -> Vec<String> {
    ev.iter()
        .filter_map(|e| match e {
            TermEvent::Title(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

/// A file the child `cat`s (bytes too many for a shell loop), removed on drop.
struct Bytes(PathBuf);
impl Bytes {
    fn new(name: &str, bytes: &[u8]) -> Bytes {
        let p = std::env::temp_dir().join(format!("ferrum-term-notify-{}-{name}", std::process::id()));
        std::fs::write(&p, bytes).unwrap();
        Bytes(p)
    }
    fn path(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}
impl Drop for Bytes {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn a_program_notification_arrives_as_one_event() {
    let mut h = spawn(r"printf '\033]9;build done\007'; printf '\033]777;notify;Tests;all green\033\\'", true);
    h.wait("the exit", H::exited);
    assert_eq!(notes(&h.events).last(), Some(&("Tests".to_string(), "all green".to_string())));
    let n = notes(&h.events);
    assert!(n.len() <= 2 && n.contains(&("Tests".into(), "all green".into())), "{n:?}");
    let mut h = spawn(r"printf '\033]9;build done\007'", true);
    h.wait("the exit", H::exited);
    assert_eq!(notes(&h.events), vec![(String::new(), "build done".to_string())]);
}

#[test]
fn nothing_is_reported_without_notify() {
    let mut h = spawn(r"printf '\033]9;build done\007\033]9;4;1;50\007\033]2;a title\007'", false);
    h.wait("the exit", H::exited);
    assert!(notes(&h.events).is_empty() && progress(&h.events).is_empty(), "{:?}", h.events);
    // titles arrive as they always did
    assert_eq!(titles(&h.events), vec!["a title".to_string()]);
}

#[test]
fn a_flood_of_notifications_is_one_pending() {
    let mut flood = Vec::new();
    for i in 0..1000 {
        flood.extend(format!("\x1b]9;n{i}\x07").bytes());
    }
    let f = Bytes::new("flood", &flood);
    let h = spawn(&format!("cat '{}'", f.path()), true);
    h.wait_exited();
    let mut h = h;
    let ev = h.poll();
    assert_eq!(notes(&ev), vec![(String::new(), "n999".to_string())], "one pending, the newest");
}

#[test]
fn progress_is_reported_only_when_the_state_changes() {
    let script = r"i=1; while [ $i -le 30 ]; do printf '\033]9;4;1;%d\007' $i; sleep 0.02; i=$((i+1)); done; sleep 0.3; printf '\033]9;4;0\007'; sleep 0.3";
    let mut h = spawn(script, true);
    h.wait("the exit", H::exited);
    assert_eq!(progress(&h.events), vec![Progress::Working, Progress::Clear], "{:?}", h.events);
}

#[test]
fn titles_are_coalesced_and_cut() {
    let mut many = Vec::new();
    for i in 0..10_000 {
        many.extend(format!("\x1b]2;t{i}\x07").bytes());
    }
    let f = Bytes::new("titles", &many);
    let mut h = spawn(&format!("cat '{}'; sleep 0.3", f.path()), true);
    let end = Instant::now() + DEADLINE;
    while !h.exited() {
        let ev = h.poll();
        assert!(titles(&ev).len() <= 1, "at most one title per poll: {}", titles(&ev).len());
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(titles(&h.events).last().map(String::as_str), Some("t9999"));
    let mut big = b"\x1b]2;".to_vec();
    big.extend(std::iter::repeat_n(b'x', 1 << 20));
    big.push(0x07);
    let f = Bytes::new("big", &big);
    let mut h = spawn(&format!("cat '{}'", f.path()), true);
    h.wait("the exit", H::exited);
    let t = titles(&h.events);
    assert_eq!(t.last().map(String::len), Some(4096), "{:?}", t.iter().map(String::len).collect::<Vec<_>>());
}

#[test]
fn a_hidden_terminal_does_not_wake_for_titles_unless_asked() {
    let mut many = Vec::new();
    for i in 0..1000 {
        many.extend(format!("\x1b]2;t{i}\x07").bytes());
    }
    let f = Bytes::new("hidden-titles", &many);
    let script = format!(
        r"sleep 0.5; cat '{}'; sleep 0.5; printf '\033]9;marker\007'; sleep 0.5; i=0; while [ $i -lt 40 ]; do printf '\033]2;s%d\007' $i; sleep 0.05; i=$((i+1)); done; printf '\033]9;end\007'; sleep 5",
        f.path()
    );
    let mut h = spawn(&script, true);
    h.term.set_visibility(Visibility::Hidden);
    let base = h.wakes.load(Ordering::SeqCst);
    h.wait("the marker", |h| notes(&h.events).iter().any(|n| n.1 == "marker"));
    assert_eq!(h.wakes.load(Ordering::SeqCst) - base, 1, "1000 titles woke nothing; the notification once");
    assert_eq!(titles(&h.events).last().map(String::as_str), Some("t999"), "the title is picked up with the next wake");
    // a list showing the row is on screen: titles wake, at the slow rate
    h.term.set_title_wakes(true);
    let start = Instant::now();
    let before = h.wakes.load(Ordering::SeqCst);
    h.wait("the end", |h| notes(&h.events).iter().any(|n| n.1 == "end"));
    let secs = start.elapsed().as_secs_f64();
    let woke = h.wakes.load(Ordering::SeqCst) - before;
    assert!(woke >= 2, "titles wake once asked: {woke}");
    assert!((woke as f64) <= secs * 4.0 + 2.0, "at most 4 a second: {woke} in {secs:.2} s");
}

/// The wake spacing: a hidden terminal agent with no list on screen that
/// toggles its progress state and floods notifications wakes the UI at most once a second (a
/// trailing wake delivers the newest state; no timer), not four times; with a list on screen
/// (title wakes on) the slow rate of four a second is kept.
#[test]
fn a_hidden_terminal_that_toggles_its_signals_wakes_at_most_once_a_second() {
    let script = r"sleep 0.5; i=0; while [ $i -lt 60 ]; do printf '\033]9;4;1;5\007\033]9;4;4\007\033]9;n%d\007' $i; sleep 0.05; i=$((i+1)); done; printf '\033]9;end\007'; sleep 5";
    let mut h = spawn(script, true);
    h.term.set_visibility(Visibility::Hidden);
    let base = h.wakes.load(Ordering::SeqCst);
    let start = Instant::now();
    h.wait("the end", |h| notes(&h.events).iter().any(|n| n.1 == "end"));
    let secs = start.elapsed().as_secs_f64();
    let woke = h.wakes.load(Ordering::SeqCst) - base;
    assert!(woke >= 2, "{woke}");
    assert!((woke as f64) <= secs + 2.0, "at most one a second: {woke} in {secs:.2} s");
}

#[test]
fn a_hidden_terminal_wakes_for_a_notification_not_for_output() {
    let script = r"sleep 0.5; i=0; while [ $i -lt 2000 ]; do echo 'some output line that nobody sees'; i=$((i+1)); done; sleep 0.5; printf '\033]9;done\007'; sleep 5";
    let mut h = spawn(script, true);
    h.term.set_visibility(Visibility::Hidden);
    let base = h.wakes.load(Ordering::SeqCst);
    h.wait("the notification", |h| !notes(&h.events).is_empty());
    assert_eq!(h.wakes.load(Ordering::SeqCst) - base, 1, "the output woke nothing; the notification once");
}

#[test]
fn the_notification_bytes_do_not_reach_the_screen() {
    let mut h = spawn(r"printf 'before\033]9;zq7canary-screen\007after\n'; printf '\033]99;;zq7canary-screen2\033\\next\n'; sleep 5", true);
    let mut buf = RenderBuf::new();
    // two in one write: one pending, the newest
    h.wait("the notification", |h| notes(&h.events).iter().any(|n| n.0 == "zq7canary-screen2"));
    let end = Instant::now() + DEADLINE;
    let rows = loop {
        h.term.snapshot(&mut buf);
        let rows: Vec<String> = (0..buf.rows).map(|r| buf.row_text(r)).collect();
        if rows.iter().any(|r| r.contains("next")) || Instant::now() > end {
            break rows;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let screen = rows.join("\n");
    assert!(screen.contains("beforeafter") && screen.contains("next"), "{screen}");
    assert!(!screen.contains("zq7canary"), "{screen}");
}

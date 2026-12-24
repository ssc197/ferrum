//! Unix pty tests (`/bin/sh`, `/proc`); the Windows ConPTY equivalents are in `conpty.rs`.
#![cfg(unix)]

//! Regression tests for the hardening review (input flood, EIO spin, drop latency,
//! synchronized-update tail, waker re-entrancy). All tests are serialized because
//! they measure process-wide resources (RSS, CPU) and use deadlines, not sleeps.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use ferrum_term::*;

static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

const DEADLINE: Duration = Duration::from_secs(15);

fn cfg(script: &str) -> TerminalConfig {
    TerminalConfig {
        shell: Some("/bin/sh".into()),
        args: vec!["-c".into(), script.into()],
        ..Default::default()
    }
}

fn counting_waker() -> (Waker, Arc<AtomicUsize>) {
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    (
        Arc::new(move || {
            n2.fetch_add(1, Ordering::SeqCst);
        }),
        n,
    )
}

fn rss_kb() -> u64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap();
    let l = s.lines().find(|l| l.starts_with("VmRSS")).unwrap();
    l.split_whitespace().nth(1).unwrap().parse().unwrap()
}

/// CPU ticks (user+system) consumed by all pty threads in this process.
fn pty_thread_ticks() -> u64 {
    let mut total = 0;
    for ent in std::fs::read_dir("/proc/self/task").unwrap().flatten() {
        let p = ent.path();
        let Ok(comm) = std::fs::read_to_string(p.join("comm")) else { continue };
        if comm.trim() != "ferrum-term-pty" {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(p.join("stat")) else { continue };
        // Fields after the ")" that closes comm: state is 1st, utime 12th, stime 13th.
        let rest = stat.rsplit_once(')').unwrap().1;
        let f: Vec<&str> = rest.split_whitespace().collect();
        total += f[11].parse::<u64>().unwrap() + f[12].parse::<u64>().unwrap();
    }
    total
}

fn wait_until(what: &str, mut pred: impl FnMut() -> bool) {
    let end = Instant::now() + DEADLINE;
    while !pred() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn pid_gone(pid: u32) -> bool {
    !std::path::Path::new(&format!("/proc/{pid}")).exists()
}

#[test]
fn da_query_flood_is_bounded() {
    let _g = serial();
    let before = rss_kb();
    let (waker, wakes) = counting_waker();
    // The child never reads stdin, so every terminal reply stays queued.
    let t = Terminal::spawn(cfg("yes \"$(printf '\\033[c\\033[c\\033[c\\033[c')\""), waker).unwrap();
    let mut buf = RenderBuf::new();
    let start = Instant::now();
    let mut peak = 0;
    while start.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(50));
        t.snapshot(&mut buf);
        let _ = t.poll();
        peak = peak.max(rss_kb().saturating_sub(before));
    }
    let elapsed = start.elapsed();
    let w = wakes.load(Ordering::SeqCst) as u128;
    eprintln!("DA flood: {elapsed:?}, {w} wakes, rss +{peak} kB");
    assert!(peak < 40 * 1024, "reply queue grew without bound: +{peak} kB");
    assert!(w <= elapsed.as_millis() / 8 + 5, "wakes not throttled: {w}");
}

#[test]
fn eio_does_not_spin() {
    let _g = serial();
    let (waker, _) = counting_waker();
    let t = Terminal::spawn(cfg("exec </dev/null >/dev/null 2>&1; sleep 3"), waker).unwrap();
    std::thread::sleep(Duration::from_millis(300)); // let the child detach
    let c0 = pty_thread_ticks();
    std::thread::sleep(Duration::from_millis(1500));
    let used = pty_thread_ticks() - c0;
    eprintln!("EIO pty-thread cpu: {used} ticks (10 ms each)");
    assert!(used <= 5, "pty thread busy-spins after EIO: {used} ticks in 1.5 s");
    assert!(!t.is_exited());
    // Child exit is still noticed.
    wait_until("exit", || t.poll().iter().any(|e| matches!(e, TermEvent::Exit(_))));
}

#[test]
fn drop_returns_immediately_and_reaps() {
    let _g = serial();
    let (waker, _) = counting_waker();
    let t = Terminal::spawn(cfg("trap '' HUP; while :; do sleep 0.05; done"), waker).unwrap();
    let pid = t.pid();
    std::thread::sleep(Duration::from_millis(300)); // let the trap install
    drop(t);
    // Returning while the SIGHUP-ignoring child still runs proves the drop did not wait for
    // the kill / reap (load-independent: no time threshold).
    assert!(std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z")), "drop blocked until the child was reaped");
    wait_until("reaper to kill and reap", || pid_gone(pid));
}

#[test]
fn shutdown_blocking_waits_for_reap() {
    let _g = serial();
    let (waker, _) = counting_waker();
    let t = Terminal::spawn(cfg("trap '' HUP; while :; do sleep 0.05; done"), waker).unwrap();
    let pid = t.pid();
    std::thread::sleep(Duration::from_millis(300));
    assert!(t.shutdown_blocking(Duration::from_secs(5)));
    assert!(pid_gone(pid), "shutdown_blocking returned before the child was reaped");
}

#[test]
fn sync_update_tail_is_flushed_on_exit() {
    let _g = serial();
    let (waker, _) = counting_waker();
    let t = Terminal::spawn(cfg("printf 'BEFORE\\r\\n\\033[?2026hHELLO'; exit 0"), waker).unwrap();
    wait_until("exit", || t.is_exited());
    let mut buf = RenderBuf::new();
    t.snapshot(&mut buf);
    let rows: Vec<String> = (0..buf.rows).map(|r| buf.row_text(r)).collect();
    assert!(rows.iter().any(|r| r == "BEFORE"), "{rows:?}");
    assert!(rows.iter().any(|r| r == "HELLO"), "sync-buffered tail lost: {rows:?}");
}

#[test]
fn exit_drains_all_output_before_exit_event() {
    let _g = serial();
    let (waker, _) = counting_waker();
    // 1 MB of output then immediate exit: more than one read buffer.
    let t = Terminal::spawn(
        cfg("head -c 1000000 /dev/zero | tr '\\0' x | fold -w 70; echo; echo TAIL-MARKER; exit 3"),
        waker,
    )
    .unwrap();
    let mut seen_exit = false;
    wait_until("exit event", || {
        seen_exit |= t.poll().contains(&TermEvent::Exit(Some(3)));
        seen_exit
    });
    let mut buf = RenderBuf::new();
    t.snapshot(&mut buf);
    let rows: Vec<String> = (0..buf.rows).map(|r| buf.row_text(r)).collect();
    assert!(rows.iter().any(|r| r == "TAIL-MARKER"), "tail lost: {rows:?}");
}

#[test]
fn waker_may_lock_terminal() {
    let _g = serial();
    let slot: Arc<OnceLock<Arc<Terminal>>> = Arc::new(OnceLock::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let (s2, c2) = (slot.clone(), calls.clone());
    let waker: Waker = Arc::new(move || {
        if let Some(t) = s2.get() {
            let _ = t.size(); // takes the terminal mutex
            c2.fetch_add(1, Ordering::SeqCst);
        }
    });
    let t = Arc::new(
        Terminal::spawn(cfg("sleep 0.3; printf '\\033]0;hi\\007'; sleep 0.2; echo AFTER; sleep 30"), waker)
            .unwrap(),
    );
    let _ = slot.set(t.clone());
    let mut buf = RenderBuf::new();
    let mut title = false;
    wait_until("title + output after it (waker deadlock?)", || {
        title |= t.poll().contains(&TermEvent::Title("hi".into()));
        t.snapshot(&mut buf);
        title && (0..buf.rows).any(|r| buf.row_text(r) == "AFTER")
    });
    assert!(calls.load(Ordering::SeqCst) > 0);
}

#[test]
fn bell_flood_is_throttled_and_coalesced() {
    let _g = serial();
    let (waker, wakes) = counting_waker();
    let t = Terminal::spawn(cfg("yes \"$(printf '\\a\\a\\a\\a')\""), waker).unwrap();
    let start = Instant::now();
    let mut max_pending_bells = 0;
    while start.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(100));
        let n = t.poll().iter().filter(|e| **e == TermEvent::Bell).count();
        max_pending_bells = max_pending_bells.max(n);
    }
    let elapsed = start.elapsed();
    let w = wakes.load(Ordering::SeqCst) as u128;
    eprintln!("bell flood: {w} wakes in {elapsed:?}, max pending bells {max_pending_bells}");
    assert!(w <= elapsed.as_millis() / 8 + 5, "bell wakes not throttled: {w}");
    assert!(max_pending_bells <= 1, "bells not coalesced: {max_pending_bells}");
}

fn drain_until(t: &Terminal, mut f: impl FnMut(&TermEvent) -> bool) -> bool {
    let end = Instant::now() + DEADLINE;
    while Instant::now() < end {
        if t.poll().iter().any(&mut f) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

#[test]
fn osc52_denied_by_default_and_allowed_on_request() {
    let _g = serial();
    let script = "printf '\\033]52;c;aGVsbG8=\\007\\033]0;marker\\007'; sleep 30";
    let (waker, _) = counting_waker();
    let t = Terminal::spawn(cfg(script), waker.clone()).unwrap();
    assert_eq!(t.osc52_policy(), Osc52Policy::Deny);
    let mut evs = vec![];
    assert!(drain_until(&t, |e| {
        evs.push(e.clone());
        *e == TermEvent::Title("marker".into())
    }));
    assert!(!evs.iter().any(|e| matches!(e, TermEvent::ClipboardStore(_))), "{evs:?}");
    assert!(evs.iter().any(|e| matches!(e, TermEvent::ClipboardStoreBlocked { .. })), "{evs:?}");

    let t = Terminal::spawn(TerminalConfig { osc52: Osc52Policy::Allow, ..cfg(script) }, waker.clone())
        .unwrap();
    assert!(drain_until(&t, |e| *e == TermEvent::ClipboardStore("hello".into())));
    t.set_osc52_policy(Osc52Policy::Deny);
    assert_eq!(t.osc52_policy(), Osc52Policy::Deny);
}

#[test]
fn osc52_oversized_payload_is_dropped_even_when_allowed() {
    let _g = serial();
    let (waker, _) = counting_waker();
    // ~1.5 MiB decoded.
    let script = "printf '\\033]52;c;'; head -c 2100000 /dev/zero | tr '\\0' A; printf '\\007\\033]0;marker\\007'; sleep 30";
    let t = Terminal::spawn(TerminalConfig { osc52: Osc52Policy::Allow, ..cfg(script) }, waker).unwrap();
    let mut evs = vec![];
    assert!(drain_until(&t, |e| {
        evs.push(e.clone());
        *e == TermEvent::Title("marker".into())
    }));
    assert!(!evs.iter().any(|e| matches!(e, TermEvent::ClipboardStore(_))), "oversized store forwarded");
}

fn link_term(script: &str) -> (Terminal, RenderBuf, usize) {
    let (waker, _) = counting_waker();
    let t = Terminal::spawn(cfg(script), waker).unwrap();
    let mut buf = RenderBuf::new();
    let end = Instant::now() + DEADLINE;
    loop {
        t.snapshot(&mut buf);
        if let Some(r) = (0..buf.rows).find(|&r| buf.row_text(r).contains("END")) {
            return (t, buf, r);
        }
        assert!(Instant::now() < end, "no output");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn osc8_scheme_allowlist_and_link_info() {
    let _g = serial();
    let script = concat!(
        "printf '\\033]8;;file:///tmp/x.desktop\\033\\\\https://docs\\033]8;;\\033\\\\ ",
        "\\033]8;;custom-scheme://run?cmd=x\\033\\\\custom\\033]8;;\\033\\\\ ",
        "\\033]8;;HTTPS://ok.example/p\\033\\\\good\\033]8;;\\033\\\\ ",
        "\\033]8;;mailto:a@b.c\\033\\\\mail\\033]8;;\\033\\\\ END\\n'; sleep 30"
    );
    let (t, buf, r) = link_term(script);
    let line = buf.row_text(r);
    let at = |s: &str| line.find(s).unwrap() + 1;
    assert_eq!(t.link_at(r, at("https://docs")), None);
    assert_eq!(t.link_info_at(r, at("https://docs")), None);
    assert_eq!(t.link_at(r, at("custom")), None);
    let g = t.link_info_at(r, at("good")).unwrap();
    assert_eq!(g, LinkInfo { uri: "HTTPS://ok.example/p".into(), is_osc8: true, visible_text: "good".into() });
    assert_eq!(t.link_at(r, at("good")).as_deref(), Some("HTTPS://ok.example/p"));
    assert_eq!(t.link_at(r, at("mail")).as_deref(), Some("mailto:a@b.c"));
}

/// An OSC 8 over the emulator's cap (`osc::Caps::link`, 4096 bytes: a 3000-byte
/// id and a 2000-byte URL) gives no link at its text, never the URL cut at the cap (another
/// address than the program wrote); a link with a long but accepted URL (2048 bytes) still works.
#[test]
fn an_osc8_over_its_cap_is_no_link_and_a_long_legal_one_works() {
    let _g = serial();
    let dir = std::env::temp_dir().join(format!("ferrum-term-osc8-cap-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("out");
    let long_url = format!("https://cut.example/{}", "a".repeat(2000 - "https://cut.example/".len()));
    let good_url = format!("https://ok.example/{}", "b".repeat(2048 - "https://ok.example/".len()));
    assert_eq!((long_url.len(), good_url.len()), (2000, 2048));
    let mut out = Vec::new();
    out.extend_from_slice(format!("\x1b]8;id={};{long_url}\x1b\\LONG\x1b]8;;\x1b\\ ", "i".repeat(3000)).as_bytes());
    out.extend_from_slice(format!("\x1b]8;;{good_url}\x07GOOD\x1b]8;;\x07 ").as_bytes());
    // an open link, then the over-cap one: its text carries neither
    out.extend_from_slice(format!("\x1b]8;;https://first.example/\x1b\\FIRST\x1b]8;id={};{long_url}\x1b\\NEXT\x1b]8;;\x1b\\ ", "j".repeat(3000)).as_bytes());
    // ended by SUB (the emulator dispatches it there, then executes SUB)
    out.extend_from_slice(format!("\x1b]8;id={};{long_url}\x1aSUBX\x1b]8;;\x1b\\ ", "k".repeat(3000)).as_bytes()); // the line goes on
    // a legal link open before a synchronized update survives a normal update
    out.extend_from_slice(b"\x1b]8;;https://keep.example/\x1b\\\x1b[?2026hKEEP\x1b[?2026l\x1b]8;;\x1b\\ ");
    // inside a synchronized update (the emulator buffers it and replays it at its end)
    out.extend_from_slice(format!("\x1b]8;;https://before.example/\x1b\\\x1b[?2026h\x1b]8;id={};{long_url}\x1b\\SYNC\x1b]8;;\x1b\\\x1b[?2026l ", "l".repeat(3000)).as_bytes());
    // an update that is never ended (the 150 ms timeout replays it)
    out.extend_from_slice(format!("\x1b[?2026h\x1b]8;id={};{long_url}\x1b\\TMO\x1b]8;;\x1b\\ END\n", "m".repeat(3000)).as_bytes());
    std::fs::write(&file, &out).unwrap();
    let (t, buf, r) = link_term(&format!("cat '{}'; sleep 30", file.display()));
    let _ = std::fs::remove_dir_all(&dir);
    let line = buf.row_text(r);
    let at = |s: &str| line.find(s).unwrap_or_else(|| panic!("{s} in {line:?}")) + 1;
    for word in ["LONG", "NEXT", "SUBX", "SYNC", "TMO"] { // SYNC, TMO
        let li = t.link_info_at(r, at(word));
        assert!(li.as_ref().is_none_or(|l| l.uri == long_url), "{word}: a cut URL: {:?}", li.map(|l| l.uri.len()));
        assert_eq!(t.link_at(r, at(word)), None, "{word}: no link");
    }
    assert_eq!(t.link_at(r, at("GOOD")).as_deref(), Some(good_url.as_str()), "a 2048-byte URL is a link");
    assert_eq!(t.link_at(r, at("FIRST")).as_deref(), Some("https://first.example/"));
    assert_eq!(t.link_at(r, at("KEEP")).as_deref(), Some("https://keep.example/"), "a link across a normal update");
}

#[test]
fn plain_link_info() {
    let _g = serial();
    let (t, buf, r) = link_term("printf 'see https://example.com/x, END\\n'; sleep 30");
    let c = buf.row_text(r).find("example").unwrap();
    let li = t.link_info_at(r, c).unwrap();
    assert_eq!(li.uri, "https://example.com/x");
    assert_eq!(li.visible_text, "https://example.com/x");
    assert!(!li.is_osc8);
}

#[test]
fn an_address_over_several_rows_is_one_link() {
    let _g = serial();
    let long = format!("https://example.com/{}", "abcdefghi/".repeat(20));
    let (t, buf, r) = link_term(&format!("printf 'see {long} END\\n'; sleep 30"));
    assert!(long.len() > buf.cols, "it wraps");
    let first = (0..buf.rows).find(|&r| buf.row_text(r).contains("example")).unwrap();
    assert!(r > first);
    for (row, col) in [(first, 10), (first + 1, 0), (first + 1, 5)] {
        assert_eq!(t.link_info_at(row, col).unwrap().uri, long, "row {row}");
    }
    // a line that ends by itself does not run on into the next
    let (t, buf, r) = link_term("printf 'https://example.com/x\\nmore END\\n'; sleep 30");
    let c = buf.row_text(r - 1).find("example").unwrap();
    assert_eq!(t.link_info_at(r - 1, c).unwrap().uri, "https://example.com/x");
    assert_eq!(t.link_info_at(r, 1), None);
}

#[test]
fn user_input_survives_reply_flood() {
    let _g = serial();
    let (waker, _) = counting_waker();
    // Floods queries on stdout (the replies land on the child's stdin too), then
    // waits for the user's line to show up on stdin.
    let t = Terminal::spawn(
        cfg("stty raw -echo; (while :; do printf '\\033[c'; done) & grep -a -m1 -o hello; echo DONE-MARK; kill %1; sleep 30"),
        waker,
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(t.try_write(b"hello\n"));
    let mut buf = RenderBuf::new();
    wait_until("user input to arrive", || {
        t.snapshot(&mut buf);
        (0..buf.rows).any(|r| buf.row_text(r).contains("DONE-MARK"))
    });
}

#[test]
fn user_input_backlog_is_capped_with_backpressure() {
    let _g = serial();
    let (waker, _) = counting_waker();
    let t = Terminal::spawn(cfg("sleep 30"), waker).unwrap(); // never reads stdin
    let chunk = vec![b'a'; 1024 * 1024];
    let mut accepted = 0;
    let mut refused = false;
    for _ in 0..64 {
        if t.try_write(&chunk) {
            accepted += 1;
        } else {
            refused = true;
            break;
        }
    }
    assert!(refused, "no backpressure after {accepted} MiB");
    assert!(accepted >= 1);
    assert!(t.input_backlog() <= 16 * 1024 * 1024);
}

/// a long title pushed on the emulator's title stack (`CSI 22 t`, up to 4096
/// entries) is kept only as long as the title cap (4 KiB): a 64 KiB title pushed 4096 times
/// grew the process by about 256 MiB when every OSC could be 2 MiB.
#[test]
fn a_long_title_pushed_on_the_title_stack_stays_bounded() {
    let _g = serial();
    let dir = std::env::temp_dir().join(format!("ferrum-title-stack-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let done = dir.join("done");
    let script = format!(
        "printf '\\033]2;'; head -c 65536 /dev/zero | tr '\\0' T; printf '\\007'; i=0; while [ $i -lt 4096 ]; do printf '\\033[22t'; i=$((i+1)); done; printf 'pushed\\n'; touch '{}'; sleep 30",
        done.display()
    );
    let before = rss_kb();
    let (waker, _) = counting_waker();
    let t = Terminal::spawn(cfg(&script), waker).unwrap();
    let mut buf = RenderBuf::new();
    wait_until("the pushes", || {
        t.snapshot(&mut buf);
        let _ = t.poll();
        done.exists()
    });
    // what the program wrote before the marker is parsed: the screen shows the line
    wait_until("the last line", || {
        t.snapshot(&mut buf);
        let _ = t.poll();
        (0..buf.rows).any(|r| buf.row_text(r).contains("pushed"))
    });
    let grown = rss_kb().saturating_sub(before);
    eprintln!("a 64 KiB title pushed 4096 times: rss +{grown} kB");
    drop(t);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(grown < 48 * 1024, "the title stack grew the process by {grown} kB");
}

/// One cell with endless combining characters: what a snapshot takes of it
/// (and a remote frame carries) is at most `MAX_ZEROWIDTH` characters (each snapshot copied all
/// 200 000, 800 KB, and a frame carried them). (The emulator's own cell keeps them all: its memory grows with
/// what the program writes into that one cell.)
#[test]
fn a_cell_with_endless_combining_characters_is_cut_in_the_snapshot() {
    let _g = serial();
    let dir = std::env::temp_dir().join(format!("ferrum-zw-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let done = dir.join("done");
    // 'e' then 200 000 x U+0301 (2 bytes each), then a line the screen shows
    let script = format!("printf 'e'; head -c 200000 /dev/zero | tr '\\0' '\\001' | sed 's/\\x01/\\xcc\\x81/g'; printf '\\nshown\\n'; touch '{}'; sleep 30", done.display());
    let (waker, _) = counting_waker();
    let t = Terminal::spawn(cfg(&script), waker).unwrap();
    let mut buf = RenderBuf::new();
    wait_until("the output", || {
        t.snapshot(&mut buf);
        let _ = t.poll();
        done.exists() && (0..buf.rows).any(|r| buf.row_text(r).contains("shown"))
    });
    let row = (0..buf.rows).find(|&r| buf.row_text(r).starts_with('e')).expect("the row of the cell");
    let z = buf.cell(row, 0).zerowidth.as_deref().unwrap_or(&[]);
    assert!(!z.is_empty() && z.iter().all(|&c| c == '\u{301}'), "{}", z.len());
    eprintln!("a cell with 200 000 combining characters: a snapshot takes {}", z.len());
    assert_eq!(z.len(), MAX_ZEROWIDTH, "the combining characters a snapshot takes of one cell");
    drop(t);
    let _ = std::fs::remove_dir_all(&dir);
}

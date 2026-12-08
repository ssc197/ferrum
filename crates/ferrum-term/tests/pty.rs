//! Unix pty tests (`/bin/sh`, `/proc`); the Windows ConPTY equivalents are in `conpty.rs`.
#![cfg(unix)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrum_term::*;

const DEADLINE: Duration = Duration::from_secs(15);

struct H {
    term: Terminal,
    buf: RenderBuf,
    wakes: Arc<AtomicUsize>,
    events: Vec<TermEvent>,
}

fn spawn_cfg(args: &[&str], osc52: Osc52Policy) -> H {
    spawn_full(args, 80, 24, 10_000, osc52)
}

fn spawn_with(args: &[&str], cols: u16, rows: u16, scrollback: usize) -> H {
    spawn_full(args, cols, rows, scrollback, Osc52Policy::Deny)
}

fn spawn_full(args: &[&str], cols: u16, rows: u16, scrollback: usize, osc52: Osc52Policy) -> H {
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    let waker: Waker = Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    });
    let term = Terminal::spawn(
        TerminalConfig {
            shell: Some("/bin/sh".into()),
            args: args.iter().map(|s| s.to_string()).collect(),
            cols,
            rows,
            scrollback_lines: scrollback,
            osc52,
            env: vec![("PS1".into(), "$ ".into())],
            ..Default::default()
        },
        waker,
    )
    .expect("spawn");
    H { term, buf: RenderBuf::new(), wakes, events: vec![] }
}

fn sh_c(script: &str) -> H {
    spawn_with(&["-c", script], 80, 24, 10_000)
}

fn interactive() -> H {
    spawn_with(&[], 80, 24, 10_000)
}

impl H {
    fn refresh(&mut self) {
        self.term.snapshot(&mut self.buf);
        let ev = self.term.poll();
        self.events.extend(ev);
    }

    /// Polls (with a deadline, never a fixed sleep) until `pred` holds.
    fn wait(&mut self, what: &str, mut pred: impl FnMut(&H) -> bool) {
        let end = Instant::now() + DEADLINE;
        loop {
            self.refresh();
            if pred(self) {
                return;
            }
            if Instant::now() > end {
                let dump: Vec<String> = (0..self.buf.rows).map(|r| self.buf.row_text(r)).collect();
                panic!("timeout waiting for {what}; events={:?}\n{}", self.events, dump.join("\n"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn wait_row(&mut self, text: &str) -> usize {
        let mut found = 0;
        self.wait(&format!("row == {text:?}"), |h| {
            for r in 0..h.buf.rows {
                if h.buf.row_text(r) == text {
                    found = r;
                    return true;
                }
            }
            false
        });
        found
    }

    fn wait_contains(&mut self, text: &str) -> usize {
        let mut found = 0;
        self.wait(&format!("row containing {text:?}"), |h| {
            for r in 0..h.buf.rows {
                if h.buf.row_text(r).contains(text) {
                    found = r;
                    return true;
                }
            }
            false
        });
        found
    }

    fn wait_event(&mut self, f: impl Fn(&TermEvent) -> bool) -> TermEvent {
        let mut out = None;
        self.wait("event", |h| {
            out = h.events.iter().find(|e| f(e)).cloned();
            out.is_some()
        });
        out.unwrap()
    }
}

#[test]
fn echo_round_trip() {
    let mut h = interactive();
    h.term.write(b"echo hello-$((40+2))\n");
    h.wait_contains("hello-42");
    assert!(h.wakes.load(Ordering::SeqCst) > 0);
}

#[test]
fn sgr_attributes_and_colors() {
    let mut h = sh_c(
        r"printf '\033[1;31mR\033[0m\033[38;2;1;2;3mT\033[0m\033[48;5;200mI\033[0m\033[4mU\033[0m\033[9mS\033[0m\033[7mV\033[0m\033[3;2mD\033[0m\033[4:3mC\033[0m\n'; sleep 30",
    );
    let r = h.wait_contains("RTIUSVDC");
    let c = |i| h.buf.cell(r, i).clone();
    assert_eq!(c(0).fg, TermColor::Ansi(1));
    assert!(c(0).flags.contains(CellFlags::BOLD));
    assert_eq!(c(1).fg, TermColor::Rgb(1, 2, 3));
    assert_eq!(c(2).bg, TermColor::Indexed(200));
    assert!(c(3).flags.contains(CellFlags::UNDERLINE));
    assert!(c(4).flags.contains(CellFlags::STRIKETHROUGH));
    assert!(c(5).flags.contains(CellFlags::INVERSE));
    assert!(c(6).flags.contains(CellFlags::ITALIC | CellFlags::DIM));
    assert!(c(7).flags.contains(CellFlags::CURLY_UNDERLINE));
    // Resolver.
    let p = Palette::default();
    assert_eq!(p.resolve(TermColor::Rgb(1, 2, 3)), [1, 2, 3, 255]);
    assert_eq!(p.resolve(TermColor::Ansi(1)), p.ansi[1]);
    assert_eq!(p.indexed(16), [0, 0, 0, 255]);
    assert_eq!(p.indexed(231), [255, 255, 255, 255]);
    assert_eq!(p.indexed(232), [8, 8, 8, 255]);
    let (fg, bg) = p.resolve_cell(&c(5));
    assert_eq!((fg, bg), (p.bg, p.fg));
    assert_eq!(c(8).fg, TermColor::Foreground);
}

#[test]
fn resize_changes_stty_size() {
    let mut h = interactive();
    h.term.write(b"echo SIZE=$(stty size)\n");
    h.wait_contains("SIZE=24 80");
    h.term.resize(100, 30);
    h.term.write(b"echo SIZE=$(stty size)\n");
    h.wait_contains("SIZE=30 100");
    assert_eq!(h.term.size(), (100, 30));
    h.refresh();
    assert_eq!((h.buf.cols, h.buf.rows), (100, 30));
}

#[test]
fn cursor_position() {
    let mut h = sh_c(r"printf 'abc\r\ndef'; sleep 30");
    h.wait_contains("def");
    let cur = h.buf.cursor;
    assert_eq!((cur.row, cur.col), (1, 3));
    assert!(cur.visible);
    assert_eq!(cur.shape, CursorShape::Block);
    // Hide cursor + beam shape.
    h.term.write(b"");
    let mut h = sh_c(r"printf 'x\033[?25l\033[6 q'; sleep 30");
    h.wait("cursor hidden", |h| h.buf.row_text(0) == "x" && !h.buf.cursor.visible);
    let mut h2 = sh_c(r"printf 'x\033[6 q'; sleep 30");
    h2.wait("beam", |h| h.buf.cursor.shape == CursorShape::Beam);
    drop(h);
}

#[test]
fn alt_screen_and_mode_flags() {
    let mut h = sh_c(
        r"printf 'main\n'; printf '\033[?1049h\033[H\033[?2004h\033[?1h\033[?1000h\033[?1006h\033[?1004h'; echo ALT; read x; printf '\033[?1049l\033[?2004l\033[?1l\033[?1000l\033[?1004l'; sleep 30",
    );
    h.wait("alt on", |h| h.buf.flags.alt_screen && h.buf.row_text(0) == "ALT");
    let f = h.buf.flags;
    assert!(f.bracketed_paste && f.app_cursor && f.mouse_mode && f.focus_reporting);
    h.term.write(b"\n");
    h.wait("alt off", |h| !h.buf.flags.alt_screen && h.buf.row_text(0) == "main");
    let f = h.buf.flags;
    assert!(!f.bracketed_paste && !f.app_cursor && !f.mouse_mode && !f.focus_reporting);
}

/// Runs `cat -v` on a raw tty after enabling `modes`; keys we send come back visibly.
fn cat_v(modes: &str) -> H {
    sh_c(&format!("stty raw -echo; printf '{modes}'; echo READY; cat -v"))
}

#[test]
fn bracketed_paste_wrapping() {
    let mut h = cat_v(r"\033[?2004h");
    h.wait_row("READY");
    h.wait("mode", |h| h.buf.flags.bracketed_paste);
    h.term.paste("hi\nthere\x1b!");
    h.wait_contains("^[[200~hi");
    h.wait_contains("there!^[[201~");

    let mut h = cat_v("");
    h.wait_row("READY");
    h.term.paste("a\nb");
    h.wait_contains("a^Mb");
}

#[test]
fn application_cursor_keys() {
    let mut h = cat_v(r"\033[?1h");
    h.wait_row("READY");
    h.wait("mode", |h| h.buf.flags.app_cursor);
    assert!(h.term.key_input(TermKey::Up, TermMods::NONE));
    h.wait_contains("^[OA");
    h.term.key_input(TermKey::Left, TermMods::CTRL);
    h.wait_contains("^[[1;5D");

    let mut h = cat_v("");
    h.wait_row("READY");
    h.term.key_input(TermKey::Up, TermMods::NONE);
    h.term.key_input(TermKey::Char('c'), TermMods::CTRL);
    h.term.key_input(TermKey::Char('x'), TermMods::ALT);
    h.term.key_input(TermKey::F(5), TermMods::NONE);
    h.wait_contains("^[[A^C^[x^[[15~");
}

#[test]
fn mouse_and_focus_reporting() {
    let mut h = cat_v(r"\033[?1000h\033[?1006h\033[?1004h");
    h.wait_row("READY");
    h.wait("mode", |h| h.buf.flags.mouse_mode && h.buf.flags.focus_reporting);
    let ev = MouseEvent { kind: MouseKind::Press(MouseButton::Left), row: 2, col: 4, mods: TermMods::NONE };
    assert!(h.term.mouse_event(ev));
    h.wait_contains("^[[<0;5;3M");
    h.term.mouse_event(MouseEvent { kind: MouseKind::ScrollUp, ..ev });
    h.wait_contains("^[[<64;5;3M");
    h.term.focus(true);
    h.term.focus(false);
    h.wait_contains("^[[I^[[O");

    // No mouse mode: not consumed.
    let mut h = cat_v("");
    h.wait_row("READY");
    assert!(!h.term.mouse_event(ev));
}

#[test]
fn scrollback_and_scroll_offset() {
    let mut h = sh_c("seq 1 200; sleep 30");
    h.wait_contains("200");
    assert!(h.term.total_lines() >= 200);
    assert_eq!(h.term.scroll_offset(), 0);
    let bottom_top = h.buf.row_text(0);
    h.term.scroll(10);
    h.refresh();
    assert_eq!(h.buf.scroll_offset, 10);
    assert_eq!(h.term.scroll_offset(), 10);
    let n: i32 = h.buf.row_text(0).trim().parse().unwrap();
    let m: i32 = bottom_top.trim().parse().unwrap();
    assert_eq!(n, m - 10);
    assert!(h.buf.total_lines >= 200);
    h.term.scroll(100_000);
    assert_eq!(h.term.scroll_offset(), h.term.total_lines() - 24);
    h.term.scroll_to_bottom();
    assert_eq!(h.term.scroll_offset(), 0);
}

#[test]
fn sticks_to_bottom_unless_scrolled() {
    let mut h = interactive();
    h.term.write(b"seq 1 100; echo END$((1+1))\n");
    h.wait_contains("END2");
    h.term.scroll(5);
    h.term.write(b"seq 1000 1010\n");
    h.wait("output arrives while scrolled", |h| h.term.scroll_offset() > 5);
    // Still scrolled: the last line is not visible.
    h.refresh();
    assert!((0..h.buf.rows).all(|r| h.buf.row_text(r) != "1010"));
    // Typing snaps back to the bottom.
    h.term.key_input(TermKey::Char('x'), TermMods::NONE);
    assert_eq!(h.term.scroll_offset(), 0);
}

#[test]
fn selection_wrapped_and_wide() {
    let mut h = sh_c(
        r"yes a | head -n 100 | tr -d '\n'; echo; printf '日本語 ok\n'; sleep 30",
    );
    h.wait_contains("ok");
    // Row 0 wraps onto row 1 (100 chars on an 80 col grid).
    h.term.selection_start(SelectionKind::Simple, 0, 0, false);
    h.term.selection_update(1, 79, true);
    h.term.selection_end();
    let t = h.term.selection_text().expect("text");
    assert_eq!(t, "a".repeat(100));
    h.refresh();
    assert_eq!(h.buf.selection[0], Some((0, 79)));
    assert_eq!(h.buf.selection[1].map(|s| s.0), Some(0));

    // Wide chars occupy two cells; selection yields each char once.
    let r = (0..h.buf.rows).find(|&r| h.buf.row_text(r).starts_with("日本語")).unwrap();
    assert!(h.buf.cell(r, 0).flags.contains(CellFlags::WIDE));
    assert!(h.buf.cell(r, 1).flags.contains(CellFlags::WIDE_SPACER));
    h.term.selection_start(SelectionKind::Simple, r, 0, false);
    h.term.selection_update(r, 5, true);
    assert_eq!(h.term.selection_text().as_deref(), Some("日本語"));
    // Word (double click) and line (triple click).
    h.term.selection_start(SelectionKind::Word, r, 8, false);
    assert_eq!(h.term.selection_text().as_deref(), Some("ok"));
    h.term.selection_start(SelectionKind::Line, r, 0, false);
    assert_eq!(h.term.selection_text().as_deref(), Some("日本語 ok\n"));
    // Block.
    h.term.selection_start(SelectionKind::Block, 0, 0, false);
    h.term.selection_update(1, 1, true);
    assert_eq!(h.term.selection_text().as_deref(), Some("aa\naa"));
    h.term.select_all();
    let all = h.term.selection_text().unwrap();
    assert!(all.starts_with(&"a".repeat(100)) && all.contains("日本語 ok"));
    h.term.selection_clear();
    assert!(h.term.selection_text().is_none());
    // A plain click leaves no selection.
    h.term.selection_start(SelectionKind::Simple, 3, 3, false);
    h.term.selection_end();
    assert!(!h.term.has_selection());
}

#[test]
fn exit_code_event() {
    let mut h = sh_c("exit 7");
    let ev = h.wait_event(|e| matches!(e, TermEvent::Exit(_)));
    assert_eq!(ev, TermEvent::Exit(Some(7)));
    h.wait("is_exited", |h| h.term.is_exited());
    // Writing to a dead terminal is harmless.
    h.term.write(b"x");
    let mut h = sh_c("kill -9 $$");
    assert_eq!(h.wait_event(|e| matches!(e, TermEvent::Exit(_))), TermEvent::Exit(Some(137)));
}

#[test]
fn title_bell_clipboard_cwd_events() {
    let mut h = spawn_cfg(
        &["-c", r"printf '\033]0;my title\007\a\033]52;c;aGVsbG8=\007\033]7;file://host/tmp/a%%20b\033\\'; sleep 30"],
        Osc52Policy::Allow,
    );
    h.wait_event(|e| *e == TermEvent::Title("my title".into()));
    h.wait_event(|e| *e == TermEvent::Bell);
    h.wait_event(|e| *e == TermEvent::ClipboardStore("hello".into()));
    h.wait_event(|e| *e == TermEvent::CwdChanged("/tmp/a b".into()));
}

#[test]
fn links() {
    let mut h = sh_c(
        r"printf 'see https://example.com/x, now \033]8;;http://osc8.test/\033\\link\033]8;;\033\\ end\n'; sleep 30",
    );
    let r = h.wait_contains("end");
    let line = h.buf.row_text(r);
    let c = line.find("example").unwrap();
    assert_eq!(h.term.link_at(r, c).as_deref(), Some("https://example.com/x"));
    assert_eq!(h.term.link_at(r, 0), None);
    let l = line.find("link").unwrap();
    assert_eq!(h.term.link_at(r, l + 1).as_deref(), Some("http://osc8.test/"));
    h.refresh();
    assert!(h.buf.cell(r, l).flags.contains(CellFlags::LINK));
}

#[test]
fn search_scrollback() {
    let mut h = sh_c("echo alpha one; seq 1 100; echo ALPHA two; seq 1 100; echo alpha three; sleep 30");
    h.wait_contains("alpha three");
    // Backward from the bottom finds the last match first.
    let m1 = h.term.search("alpha", SearchDirection::Backward).unwrap();
    let m2 = h.term.search("alpha", SearchDirection::Backward).unwrap();
    let m3 = h.term.search("alpha", SearchDirection::Backward).unwrap();
    assert!(m1.start.line > m2.start.line && m2.start.line > m3.start.line);
    assert!(m3.start.line < 0, "oldest match is in scrollback");
    assert_eq!(m1.end.col - m1.start.col, 4);
    // Wraps around.
    let m4 = h.term.search("alpha", SearchDirection::Backward).unwrap();
    assert_eq!(m4, m1);
    // Case-sensitive when the query has uppercase.
    h.term.search_clear();
    let m = h.term.search("ALPHA", SearchDirection::Forward).unwrap();
    assert_eq!(m.start.col, 0);
    assert!(h.term.search("nonexistent", SearchDirection::Forward).is_none());
    // The view scrolled to the match.
    h.term.search_clear();
    let m = h.term.search("alpha", SearchDirection::Forward).unwrap();
    h.refresh();
    assert!((0..h.buf.rows).any(|r| h.buf.row_text(r).to_lowercase().contains("alpha")));
    let _ = m;
}

#[test]
fn dirty_line_tracking() {
    let mut h = interactive();
    h.wait_contains("$");
    h.refresh();
    h.refresh();
    assert!(!h.buf.any_dirty(), "idle snapshot must be clean");
    let gens = h.buf.line_gen.clone();
    h.term.write(b"echo zzz$((1+1))\n");
    h.wait_contains("zzz2");
    assert!(h.buf.line_gen.iter().zip(&gens).any(|(a, b)| a != b));
    let g = h.buf.generation;
    h.refresh();
    h.refresh();
    assert!(!h.buf.any_dirty());
    assert_eq!(h.buf.generation, g);
    // Scrolling marks the changed rows only through content diff (none here: no history).
    h.term.resize(60, 20);
    h.refresh();
    assert!(h.buf.all_dirty);
}

#[test]
fn flood_is_fast_bounded_and_coalesced() {
    fn rss_kb() -> u64 {
        let s = std::fs::read_to_string("/proc/self/status").unwrap();
        let l = s.lines().find(|l| l.starts_with("VmRSS")).unwrap();
        l.split_whitespace().nth(1).unwrap().parse().unwrap()
    }
    let before = rss_kb();
    let mut h = sh_c("yes | head -n 2000000; echo FLOOD-DONE; sleep 30");
    let start = Instant::now();
    let mut peak = 0;
    let mut frames = 0u32;
    // Simulated UI: repaint at most every 16 ms and only when woken.
    let mut last_seen = 0;
    loop {
        let w = h.wakes.load(Ordering::SeqCst);
        if w != last_seen {
            last_seen = w;
            h.refresh();
            frames += 1;
            peak = peak.max(rss_kb());
            if (0..h.buf.rows).any(|r| h.buf.row_text(r) == "FLOOD-DONE") {
                break;
            }
        }
        assert!(start.elapsed() < Duration::from_secs(30), "flood too slow");
        std::thread::sleep(Duration::from_millis(16));
    }
    let elapsed = start.elapsed();
    let wakes = h.wakes.load(Ordering::SeqCst);
    println!(
        "FLOOD: {:?} elapsed, {} wakes, {} frames, {} lines, rss delta {} kB",
        elapsed,
        wakes,
        frames,
        h.term.total_lines(),
        peak.saturating_sub(before)
    );
    // 4 MB of output: at most one wake per 8 ms rate-limit window, and fewer in practice.
    assert!(wakes as u128 <= elapsed.as_millis() / 8 + 5, "too many wakes: {wakes}");
    assert!(wakes < 2000);
    assert!(h.term.total_lines() <= 10_000 + 24, "scrollback bounded");
    assert!(peak.saturating_sub(before) < 96 * 1024, "memory growth too large");
}

/// `end` ends the process as a drop does (it gets the hangup and is
/// reaped, the pty thread finishes) and keeps the grid: the screen stays readable.
#[test]
fn end_ends_the_process_and_keeps_the_screen() {
    let mut h = sh_c("echo kept-after-end; trap 'echo got-hup > /dev/null; exit 0' HUP; while :; do sleep 1; done");
    h.wait_contains("kept-after-end");
    assert!(!h.term.is_ended());
    h.term.end();
    assert!(h.term.is_ended());
    h.wait("is_exited", |h| h.term.is_exited());
    h.term.end();
    h.term.snapshot(&mut h.buf);
    assert!((0..h.buf.rows).any(|r| h.buf.row_text(r).contains("kept-after-end")), "the screen was dropped");
    // nothing reaches a process any more, and nothing fails
    h.term.write(b"x");
}

/// After `end` nothing reaches the process, also while it lives on for the
/// kill's grace (it ignores the hangup): no input, paste, key, mouse or focus report, no size.
#[test]
fn nothing_reaches_the_process_after_end() {
    let mut h = sh_c(r"trap '' HUP; stty raw -echo; printf '[?1000h[?1004h'; echo READY; cat -v");
    h.wait_row("READY");
    h.wait("mode", |h| h.buf.flags.mouse_mode && h.buf.flags.focus_reporting);
    let size = h.term.size();
    h.term.end();
    assert!(!h.term.try_write(b"zq1"), "try_write after end");
    h.term.write(b"zq2");
    h.term.paste("zq3");
    assert!(!h.term.key_input(TermKey::Up, TermMods::NONE), "a key after end");
    let ev = MouseEvent { kind: MouseKind::Press(MouseButton::Left), row: 2, col: 4, mods: TermMods::NONE };
    assert!(!h.term.mouse_event(ev), "a mouse report after end");
    h.term.focus(true);
    h.term.resize(40, 10);
    assert_eq!(h.term.size(), size, "a size after end");
    // the kill after the grace: whatever had reached `cat` is on the screen by then
    h.wait("is_exited", |h| h.term.is_exited());
    h.refresh();
    let screen: Vec<String> = (0..h.buf.rows).map(|r| h.buf.row_text(r)).collect();
    assert!(!screen.iter().any(|l| l.contains("zq") || l.contains("^[")), "{}", screen.join("\n"));
}

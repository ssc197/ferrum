//! A scriptable fake terminal agent for Ferrum's integration tests (a test program, not shipped
//! functionality). It stands in for a program
//! such as `claude` or `codex` running in a terminal: it prints, sets titles, sends OSC
//! notifications, ignores hangup, spawns a grandchild, writes down how it was started, floods
//! and exits, exactly as its script says, and does nothing else. No step sleeps and nothing
//! uses a timer; a script that should stay alive ends with `read-key`, `wait-hup` or `block`.
//! No network.
//!
//! `ferrum-fake-term-agent <script file> [more arguments, recorded by args-to]`
//!
//! The script is one step per line; blank lines and lines starting with `#` (so a script
//! can also be an executable with a `#!/usr/bin/env <name>` first line) are skipped. A step is
//! a word and the rest of the line (one space after the word is not part of the rest).
//! Escapes in text (`print`, `title`, `osc*`, `write`): `\e` ESC, `\a` BEL, `\n`, `\r`, `\t`,
//! `\\`, `\xNN` (a byte; text that is not UTF-8 afterwards is written as the bytes).
//!
//! * `print <text>`: the text as is (no newline is added).
//! * `title <text>`: OSC 2 (`ESC ] 2 ; text BEL`).  `bell`: BEL.
//! * `osc <payload>`: `ESC ] payload BEL`.  `osc-st <payload>`: `ESC ] payload ESC \`.
//! * `osc-open <payload>`: `ESC ] payload` and nothing after it (an unterminated OSC).
//! * `alt on|off`: the alternate screen (`CSI ? 1049 h` / `l`).
//! * `read-key`: waits for one byte of input (the terminal in raw mode meanwhile) and prints
//!   `key:<hex>` and a newline (`key:eof` at end of input).
//! * `read-line`: waits for a line and prints `line:<text>` and a newline.
//! * `read-bytes <n> [file]`: waits for exactly `n` bytes of input (the terminal in raw mode
//!   the whole time, so nothing is echoed or edited between them) and prints `bytes:<hex>` and
//!   a newline; with a file, the hex is written there too (what a paste or a key
//!   chord really sent, byte for byte).
//! * `raw`: the terminal on standard input stays in raw mode from now on, except that a printed
//!   newline still starts the next line at the left (never restored; a
//!   test waits for a marker printed after this step before it types).
//! * `size`: prints `size:<cols>x<rows>` and a newline, from the terminal.
//! * `env-to <file>`: its environment, one `NAME=value` per line, mode 0600.
//! * `args-to <file>`: its arguments after the program name, one per line.
//! * `fds-to <file>` (Linux): its open file descriptors, `<fd> <target>` per line (the target of
//!   `/proc/self/fd/<fd>`), read before the file is opened; the directory's own descriptor is
//!   left out.
//! * `cwd-to <file>`, `pid-to <file>`: the working directory, the process id.
//! * `mark <file>`: creates the file (proof that the step ran).
//! * `write <relative path> <text>`: a file in the working directory (folders are created).
//! * `rm <relative path>`: removes that file from the working directory (a deleted file in Review).
//! * `flood <n> <step>`: the step `n` times, flushed once at the end.
//! * `flood-log <prefix> <n> <step>`: as `flood`, and every 256 steps appends `<ms since the
//!   epoch> <steps done>` to `<prefix>-<pid>` (a hidden terminal is still read: tests).
//! * `spawn <pid file> <script file>`: starts this program again on that script, in the same
//!   process group, without input, and writes the new pid to the pid file (a grandchild).
//! * `ignore-hup`: from now on SIGHUP does nothing.
//! * `wait-hup`: blocks until SIGHUP, then writes `hup` to the file named by `FAKE_TERM_HUP`
//!   (if set) and goes on. With `ignore-hup` before it, the process survives the hangup.
//! * `block`: blocks for ever (until a signal that kills it).
//! * `sleep <ms>`: waits that long (output written before it is flushed first).
//! * `exit <code>`: exits with that code. The end of the script is `exit 0`.
//!
//! An unknown step exits with code 97 (a line on stderr); a step that cannot do its work
//! (a file that cannot be written, a bad number) exits with code 98.

use std::io::{Read, Write};

const UNKNOWN: i32 = 97;
const FAILED: i32 = 98;

fn die(code: i32, msg: &str) -> ! {
    eprintln!("ferrum-fake-term-agent: {msg}");
    std::process::exit(code);
}

/// The text with its escapes resolved, as bytes.
fn unescape(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' || i + 1 >= b.len() {
            out.push(b[i]);
            i += 1;
            continue;
        }
        i += 1;
        match b[i] {
            b'e' => out.push(0x1b),
            b'a' => out.push(0x07),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'\\' => out.push(b'\\'),
            b'x' if i + 2 < b.len() && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit() => {
                out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap_or(0));
                i += 2;
            }
            other => {
                out.push(b'\\');
                out.push(other);
            }
        }
        i += 1;
    }
    out
}

fn out(bytes: &[u8]) {
    let mut o = std::io::stdout().lock();
    if o.write_all(bytes).is_err() {
        // the terminal is gone: nothing to print to; the script goes on (its files still matter)
    }
}

fn flush() {
    let _ = std::io::stdout().lock().flush();
}

fn path_arg(rest: &str, step: &str) -> String {
    if rest.is_empty() {
        die(FAILED, &format!("{step} needs a file"));
    }
    rest.to_string()
}

fn write_file(path: &str, bytes: &[u8], private: bool) {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    if private {
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    }
    let _ = private;
    if let Some(dir) = std::path::Path::new(path).parent().filter(|d| !d.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(dir);
    }
    match o.open(path) {
        Ok(mut f) => {
            if let Err(e) = f.write_all(bytes) {
                die(FAILED, &format!("write {path}: {e}"));
            }
        }
        Err(e) => die(FAILED, &format!("create {path}: {e}")),
    }
}

#[cfg(unix)]
mod sys {
    use std::sync::atomic::{AtomicBool, Ordering};

    static HUP: AtomicBool = AtomicBool::new(false);

    extern "C" fn on_hup(_: libc::c_int) {
        HUP.store(true, Ordering::SeqCst);
    }

    /// A handler (not SIG_IGN, so that `wait-hup` can see the signal even when it is ignored).
    pub fn catch_hup() {
        // SAFETY: a handler that only stores to an atomic.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_hup as extern "C" fn(libc::c_int) as usize;
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(libc::SIGHUP, &sa, std::ptr::null_mut());
        }
    }

    /// Blocks until a SIGHUP arrived (before or while waiting).
    pub fn wait_hup() {
        catch_hup();
        // SAFETY: block SIGHUP, then atomically unblock it and sleep until a signal: no
        // lost wake-up between the check and the sleep.
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::sigaddset(&mut set, libc::SIGHUP);
            let mut old: libc::sigset_t = std::mem::zeroed();
            libc::sigprocmask(libc::SIG_BLOCK, &set, &mut old);
            while !HUP.load(Ordering::SeqCst) {
                libc::sigsuspend(&old);
            }
            libc::sigprocmask(libc::SIG_SETMASK, &old, std::ptr::null_mut());
        }
    }

    pub fn block() -> ! {
        loop {
            // SAFETY: pause only waits for a signal.
            unsafe { libc::pause() };
        }
    }

    /// The terminal on standard input in raw mode for the rest of the run.
    pub fn raw_on() {
        // SAFETY: termios calls on fd 0 with a zeroed, then filled, struct.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::isatty(0) == 0 || libc::tcgetattr(0, &mut t) != 0 {
                return;
            }
            libc::cfmakeraw(&mut t);
            // the input is raw (no signal keys, no line editing, CR stays CR); what it prints
            // keeps the terminal's newline (so screen lines start at the left)
            t.c_oflag |= libc::OPOST | libc::ONLCR;
            libc::tcsetattr(0, libc::TCSANOW, &t);
        }
    }

    /// Runs `f` with the terminal on standard input in raw mode (restored afterwards).
    pub fn raw<T>(f: impl FnOnce() -> T) -> T {
        // SAFETY: termios calls on fd 0 with a zeroed, then filled, struct.
        unsafe {
            let mut old: libc::termios = std::mem::zeroed();
            if libc::isatty(0) == 0 || libc::tcgetattr(0, &mut old) != 0 {
                return f();
            }
            let mut raw = old;
            libc::cfmakeraw(&mut raw);
            libc::tcsetattr(0, libc::TCSANOW, &raw);
            let r = f();
            libc::tcsetattr(0, libc::TCSANOW, &old);
            r
        }
    }

    pub fn size() -> Option<(u16, u16)> {
        // SAFETY: TIOCGWINSZ fills a winsize.
        unsafe {
            let mut ws: libc::winsize = std::mem::zeroed();
            for fd in [1, 0, 2] {
                if libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) == 0 {
                    return Some((ws.ws_col, ws.ws_row));
                }
            }
            None
        }
    }
}

#[cfg(not(unix))]
mod sys {
    pub fn catch_hup() {
        super::die(super::FAILED, "hangup steps need Unix");
    }
    pub fn wait_hup() {
        catch_hup();
    }
    pub fn block() -> ! {
        loop {
            std::thread::park();
        }
    }
    pub fn raw<T>(f: impl FnOnce() -> T) -> T {
        f()
    }
    pub fn raw_on() {}
    pub fn size() -> Option<(u16, u16)> {
        None
    }
}

fn step(line: &str) {
    let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
    match word {
        "print" => out(&unescape(rest)),
        "title" => {
            out(b"\x1b]2;");
            out(&unescape(rest));
            out(b"\x07");
        }
        "bell" => out(b"\x07"),
        "osc" | "osc-st" | "osc-open" => {
            out(b"\x1b]");
            out(&unescape(rest));
            match word {
                "osc" => out(b"\x07"),
                "osc-st" => out(b"\x1b\\"),
                _ => {}
            }
        }
        "alt" => match rest {
            "on" => out(b"\x1b[?1049h"),
            "off" => out(b"\x1b[?1049l"),
            _ => die(FAILED, "alt needs on or off"),
        },
        "read-key" => {
            flush();
            let got = sys::raw(|| {
                let mut b = [0u8; 1];
                match std::io::stdin().lock().read(&mut b) {
                    Ok(1) => Some(b[0]),
                    _ => None,
                }
            });
            match got {
                Some(b) => out(format!("key:{b:02x}\n").as_bytes()),
                None => out(b"key:eof\n"),
            }
        }
        "read-bytes" => {
            flush();
            let (n, file) = rest.split_once(' ').unwrap_or((rest, ""));
            let n: usize = n.parse().unwrap_or_else(|_| die(FAILED, "read-bytes needs a count"));
            let got = sys::raw(|| {
                let mut all = Vec::with_capacity(n);
                let mut stdin = std::io::stdin().lock();
                while all.len() < n {
                    let mut b = [0u8; 1];
                    match stdin.read(&mut b) {
                        Ok(1) => all.push(b[0]),
                        _ => break,
                    }
                }
                all
            });
            let hex: String = got.iter().map(|b| format!("{b:02x}")).collect();
            if !file.is_empty() {
                write_file(file, hex.as_bytes(), false);
            }
            out(format!("bytes:{hex}\n").as_bytes());
        }
        "read-line" => {
            flush();
            let mut l = String::new();
            let _ = std::io::stdin().read_line(&mut l);
            out(format!("line:{}\n", l.trim_end_matches(['\r', '\n'])).as_bytes());
        }
        "raw" => sys::raw_on(),
        "size" => match sys::size() {
            Some((c, r)) => out(format!("size:{c}x{r}\n").as_bytes()),
            None => out(b"size:none\n"),
        },
        "env-to" => {
            let mut s = Vec::new();
            for (k, v) in std::env::vars_os() {
                s.extend_from_slice(k.to_string_lossy().as_bytes());
                s.push(b'=');
                s.extend_from_slice(v.to_string_lossy().as_bytes());
                s.push(b'\n');
            }
            write_file(&path_arg(rest, word), &s, true);
        }
        "args-to" => {
            let s: String = std::env::args_os().skip(1).map(|a| format!("{}\n", a.to_string_lossy())).collect();
            write_file(&path_arg(rest, word), s.as_bytes(), false);
        }
        "fds-to" => {
            let mut lines = Vec::new();
            let dir = std::fs::read_dir("/proc/self/fd").unwrap_or_else(|_| die(FAILED, "fds-to needs /proc"));
            let mut fds: Vec<(u32, String)> = dir
                .flatten()
                .filter_map(|e| {
                    let fd: u32 = e.file_name().to_string_lossy().parse().ok()?;
                    let target = std::fs::read_link(e.path()).ok()?;
                    Some((fd, target.to_string_lossy().into_owned()))
                })
                .collect();
            fds.sort();
            for (fd, target) in fds {
                // the listing's own descriptor (a directory that is gone once it is closed)
                if target.starts_with("/proc/") && target.ends_with("/fd") {
                    continue;
                }
                lines.push(format!("{fd} {target}\n"));
            }
            write_file(&path_arg(rest, word), lines.concat().as_bytes(), false);
        }
        "cwd-to" => {
            let cwd = std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
            write_file(&path_arg(rest, word), format!("{cwd}\n").as_bytes(), false);
        }
        "pid-to" => write_file(&path_arg(rest, word), format!("{}\n", std::process::id()).as_bytes(), false),
        "mark" => write_file(&path_arg(rest, word), b"", false),
        "write" => {
            let (path, text) = rest.split_once(' ').unwrap_or((rest, ""));
            if path.is_empty() {
                die(FAILED, "write needs a path");
            }
            write_file(path, &unescape(text), false);
        }
        "rm" => {
            if rest.is_empty() {
                die(FAILED, "rm needs a path");
            }
            if let Err(e) = std::fs::remove_file(rest) {
                die(FAILED, &format!("rm {rest}: {e}"));
            }
        }
        "flood" => {
            let (n, inner) = rest.split_once(' ').unwrap_or((rest, ""));
            let n: u64 = n.parse().unwrap_or_else(|_| die(FAILED, "flood needs a count"));
            for _ in 0..n {
                step(inner);
            }
        }
        "sleep" => {
            let ms: u64 = rest.trim().parse().unwrap_or_else(|_| die(FAILED, "sleep needs milliseconds"));
            flush();
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
        "flood-log" => {
            // flood-log <file prefix> <n> <step>: as flood, and every 256 steps appends
            // "<ms since the epoch> <steps done>" to <prefix>-<pid> (its progress, for tests)
            let mut it = rest.splitn(3, ' ');
            let (prefix, n, inner) = (it.next().unwrap_or(""), it.next().unwrap_or(""), it.next().unwrap_or(""));
            let n: u64 = n.parse().unwrap_or_else(|_| die(FAILED, "flood-log needs a count"));
            let file = format!("{prefix}-{}", std::process::id());
            for i in 0..n {
                step(inner);
                if i % 256 == 0 {
                    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
                    let line = format!("{ms} {i}\n");
                    let _ = std::fs::OpenOptions::new().append(true).create(true).open(&file).and_then(|mut f| f.write_all(line.as_bytes()));
                }
            }
        }
        "spawn" => {
            let (pid_file, script) = rest.split_once(' ').unwrap_or((rest, ""));
            if pid_file.is_empty() || script.is_empty() {
                die(FAILED, "spawn needs a pid file and a script file");
            }
            let exe = std::env::current_exe().unwrap_or_else(|e| die(FAILED, &format!("current_exe: {e}")));
            // never waited for: it is a grandchild that outlives this step (and perhaps this process)
            #[allow(clippy::zombie_processes)]
            let child = std::process::Command::new(exe)
                .arg(script)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap_or_else(|e| die(FAILED, &format!("spawn: {e}")));
            write_file(pid_file, format!("{}\n", child.id()).as_bytes(), false);
        }
        "ignore-hup" => sys::catch_hup(),
        "wait-hup" => {
            flush();
            sys::wait_hup();
            if let Some(f) = std::env::var_os("FAKE_TERM_HUP") {
                write_file(&f.to_string_lossy(), b"hup", false);
            }
        }
        "block" => {
            flush();
            sys::block();
        }
        "exit" => {
            flush();
            let code: i32 = rest.trim().parse().unwrap_or_else(|_| die(FAILED, "exit needs a code"));
            std::process::exit(code);
        }
        _ => die(UNKNOWN, &format!("unknown step: {word}")),
    }
}

fn main() {
    let Some(script) = std::env::args_os().nth(1) else { die(FAILED, "usage: ferrum-fake-term-agent <script file>") };
    let text = std::fs::read_to_string(&script).unwrap_or_else(|e| die(FAILED, &format!("read {}: {e}", script.to_string_lossy())));
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        step(line);
        flush();
    }
    std::process::exit(0);
}

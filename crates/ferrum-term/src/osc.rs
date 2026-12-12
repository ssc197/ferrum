//! Streaming scanner for the OSC sequences Ferrum acts on and the emulator does not:
//! OSC 7 (`7;file://host/path`, the working directory) and, for terminal agents, OSC 9
//! (ConEmu / iTerm2 messages and `9;4` progress), OSC 777 (`777;notify;title;body`) and
//! OSC 99 (kitty notifications). Runs over the raw pty bytes before they are parsed.
//!
//! **It follows the emulator.** Its states are those of `vte` 0.15 (the parser behind
//! `alacritty_terminal`) for everything that starts or ends an OSC:
//! * an OSC starts only at `ESC ]` (`vte` enters its Escape state on every ESC, from any
//!   state; 8-bit C1 bytes such as 0x9D and 0x9C are only executed and never start or end
//!   one);
//! * in the Escape state, C0 bytes other than CAN and SUB, ESC itself and the bytes 0x7F to
//!   0xFF keep the parser there; CAN and SUB return it to ground;
//! * inside the OSC, 0x00..0x06, 0x08..0x17, 0x19 and 0x1C..0x1F are ignored, `;` separates
//!   parameters (at most 16; what follows the 16th `;` belongs to none), every other byte is
//!   payload;
//! * BEL ends the OSC; CAN, SUB and ESC also end it (the emulator dispatches it there, then
//!   executes CAN / SUB or reads an escape sequence).
//!
//! **What it reports is a subset of what the emulator accepted:** only an OSC ended by BEL
//! or by a real string terminator (`ESC \`, `\` being the first byte after the ESC that
//! leaves the Escape state) is reported. One ended by CAN, SUB or ESC followed by anything
//! else is dispatched by the emulator but ignored here, so text a program prints after an
//! aborted sequence can never become part of a notification. The differential test
//! `the_scanner_agrees_with_vte` holds the two together.
//!
//! **Bounds:** at most [`MAX_PAYLOAD`] bytes of parameters are held; a longer OSC is dropped
//! whole. An OSC 99 notification in parts is held only while its parts add up to at most
//! [`MAX_PAYLOAD`] bytes. The emulator itself has no limit (`vte` keeps an OSC's bytes in a
//! growing buffer): past its cap ([`Caps`], chosen by the OSC's number at its first `;`) the
//! scanner marks the payload bytes of one OSC that follow as [`OscScanner::skips`], which the pty
//! loop does not give the emulator. Only payload bytes are skipped (never BEL, CAN, SUB or ESC),
//! so the emulator's state is the one it would have had; the scanner itself still reads every
//! byte as before, so what it reports does not depend on the cap. The emulator then dispatches
//! the OSC cut at the cap. (An endless OSC grew the editor's memory with the stream; a
//! long title was kept 4096 times by the title stack, `CSI 22 t`.) An OSC 8 cut so is no link:
//! [`OscScanner::link_cuts`] says where the emulator dispatched it, and the
//! pty loop ends the link right there, so the cut address is never a link.

use std::path::PathBuf;

use crate::Progress;

/// The most bytes of OSC parameters (separators not counted) that are held and reported.
pub(crate) const MAX_PAYLOAD: usize = 4096;
/// `vte`'s `MAX_OSC_PARAMS`.
const MAX_PARAMS: usize = 16;
/// The most payload bytes of one OSC given to the emulator, its number and parameters
/// counted, separators not, by the OSC's number (known at its first `;`):
/// * 52 (the clipboard): 2 MiB, above the base64 form of the largest write taken
///   (`shared::MAX_OSC52_BYTES`, 1 MiB: 1.34 MiB) with room to spare; a longer one is cut,
///   decodes to more than the limit and is refused;
/// * 0, 1 and 2 (titles): 4 KiB and the number's byte, the title's own limit
///   (`shared::MAX_TITLE_BYTES`); the emulator keeps up to 4096 titles on its stack
///   (`CSI 22 t`): at most 16 MiB;
/// * 8 (links): 4 KiB, room for a link of the 2048 bytes `Terminal::link_info_at` accepts and
///   its id; a longer one is no link ([`OscScanner::link_cuts`]);
/// * any other, and an OSC before its first `;`: 64 KiB (colours, cursor shapes: dispatched, not
///   kept; 7, 9, 777 and 99 are the scanner's, which holds 4096 bytes).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Caps {
    pub(crate) title: usize,
    pub(crate) link: usize,
    pub(crate) clipboard: usize,
    pub(crate) other: usize,
}

impl Caps {
    pub(crate) const DEFAULT: Caps = Caps { title: 4096 + 1, link: 4096, clipboard: 2 * 1024 * 1024, other: 64 * 1024 };

    fn of(&self, number: &[u8]) -> usize {
        match number {
            b"0" | b"1" | b"2" => self.title,
            b"8" => self.link,
            b"52" => self.clipboard,
            _ => self.other,
        }
    }
}

impl Default for Caps {
    fn default() -> Self {
        Caps::DEFAULT
    }
}

/// What the scanner found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OscOut {
    /// OSC 7: the working directory.
    Cwd(PathBuf),
    /// OSC 9, 777 or 99: a notification (raw text, lossily decoded; at most [`MAX_PAYLOAD`]
    /// bytes before decoding).
    Notify { title: String, body: String },
    /// OSC 9;4: a progress state (the percentage is ignored).
    Progress(Progress),
}

#[derive(Default)]
pub(crate) struct OscScanner {
    state: State,
    /// The parameters, without separators, as `vte` keeps them.
    raw: Vec<u8>,
    /// The end of each finished parameter in `raw`.
    ends: Vec<usize>,
    /// More than [`MAX_PAYLOAD`] bytes: this OSC is dropped whole.
    overflow: bool,
    /// An OSC 99 notification in parts.
    kitty: Kitty,
    /// Payload bytes of the current OSC the emulator would keep.
    emulator_len: usize,
    /// The current OSC is an OSC 8 (a link; known at its first `;`), and
    /// bytes of it were kept from the emulator ([`OscScanner::skips`]).
    link: bool,
    cut: bool,
    /// Where in the last [`OscScanner::feed`]'s bytes the emulator dispatched
    /// an OSC 8 cut at its cap: right after the byte that ended it (see [`OscScanner::link_cuts`]).
    link_cuts: Vec<usize>,
    /// The caps by OSC number, and the current OSC's.
    caps: Caps,
    cap: usize,
    /// The ranges of the last [`OscScanner::feed`]'s bytes not to give the emulator.
    skips: Vec<(usize, usize)>,
}

#[derive(Default, PartialEq, Clone, Copy, Debug)]
enum State {
    /// Ground or any sequence other than an OSC: only an ESC matters.
    #[default]
    Idle,
    /// After ESC (the emulator's Escape state).
    Esc,
    /// Inside an OSC.
    Payload,
    /// After an ESC that ended an OSC: `\` makes it a string terminator.
    PayloadEsc,
}

/// Bytes that leave `vte`'s Escape state as it is (`advance_esc`).
fn stays_in_escape(b: u8) -> bool {
    matches!(b, 0x00..=0x17 | 0x19 | 0x1b..=0x1f | 0x7f..=0xff)
}

impl OscScanner {
    /// Feeds bytes; calls `out` for every OSC 7 / 9 / 777 / 99 it acts on.
    pub(crate) fn feed(&mut self, bytes: &[u8], mut out: impl FnMut(OscOut)) {
        let mut kitty = std::mem::take(&mut self.kitty);
        self.feed_params(bytes, |p| interpret(p, &mut kitty, &mut out));
        self.kitty = kitty;
    }

    /// Feeds bytes; calls `out` with the parameters of every OSC (any number) that ended
    /// with BEL or ST and holds at most [`MAX_PAYLOAD`] bytes.
    pub(crate) fn feed_params(&mut self, mut bytes: &[u8], mut out: impl FnMut(&[&[u8]])) {
        let len = bytes.len();
        self.skips.clear();
        self.link_cuts.clear();
        while !bytes.is_empty() {
            if self.state == State::Idle {
                match bytes.iter().position(|&b| b == 0x1b) {
                    Some(i) => {
                        bytes = &bytes[i + 1..];
                        self.state = State::Esc;
                    }
                    None => return,
                }
                continue;
            }
            let b = bytes[0];
            bytes = &bytes[1..];
            match self.state {
                State::Esc => match b {
                    b']' => self.begin(),
                    0x18 | 0x1a => self.state = State::Idle,
                    b if stays_in_escape(b) => {}
                    _ => self.state = State::Idle,
                },
                State::Payload => {
                    // past the cap no byte that leaves the state as it is reaches the emulator
                    // (the scanner still reads it as before)
                    if !matches!(b, 0x07 | 0x18 | 0x1a | 0x1b) && self.emulator_len >= self.cap {
                        let at = len - bytes.len() - 1;
                        match self.skips.last_mut() {
                            Some(last) if last.1 == at => last.1 = at + 1,
                            _ => self.skips.push((at, at + 1)),
                        }
                        // a byte the emulator would have kept in a parameter (not an ignored C0
                        // byte, not past its 16th parameter): what it dispatches is cut
                        if !matches!(b, 0x00..=0x06 | 0x08..=0x17 | 0x19 | 0x1c..=0x1f) && self.ends.len() < MAX_PARAMS {
                            self.cut = true;
                        }
                    }
                    // the emulator dispatches the OSC on each of these bytes:
                    // a link cut at its cap is not the link the program wrote
                    if matches!(b, 0x07 | 0x18 | 0x1a | 0x1b) && self.link && self.cut {
                        self.link_cuts.push(len - bytes.len());
                    }
                    match b {
                        0x07 => self.dispatch(&mut out),
                        // the emulator dispatches here and prints what follows: not reported
                        0x18 | 0x1a => self.abort(),
                        0x1b => self.state = State::PayloadEsc,
                        0x00..=0x06 | 0x08..=0x17 | 0x19 | 0x1c..=0x1f => {}
                        b';' => {
                            // the OSC's number is known: its cap (while nothing was cut yet)
                            if self.ends.is_empty() && !self.overflow && self.emulator_len < self.cap {
                                self.cap = self.caps.of(&self.raw);
                                self.link = self.raw == b"8";
                            }
                            self.end_param()
                        }
                        _ => {
                            self.emulator_len += 1;
                            self.put(b)
                        }
                    }
                }
                State::PayloadEsc => match b {
                    b'\\' => self.dispatch(&mut out),
                    b']' => self.begin(),
                    0x18 | 0x1a => self.abort(),
                    b if stays_in_escape(b) => {}
                    _ => self.abort(),
                },
                State::Idle => {}
            }
        }
    }

    /// A scanner with other caps (tests).
    #[cfg(test)]
    pub(crate) fn with_caps(caps: Caps) -> Self {
        OscScanner { caps, ..Default::default() }
    }

    /// The ranges (start, end) of the last fed bytes that must not reach the emulator, in order
    /// (usually none; see [`Caps`]).
    pub(crate) fn skips(&self) -> &[(usize, usize)] {
        &self.skips
    }

    /// The offsets in the last fed bytes right after which the emulator has dispatched an OSC 8
    /// cut at its cap: the pty loop gives the emulator the bytes up to there,
    /// then ends the link (as `OSC 8 ; ;` would), so the cut address is never a link. In order;
    /// never inside a range of [`OscScanner::skips`] (the byte before is a terminator).
    pub(crate) fn link_cuts(&self) -> &[usize] {
        &self.link_cuts
    }

    /// Bytes held (tests: the scanner's memory stays bounded).
    #[cfg(test)]
    pub(crate) fn held(&self) -> usize {
        self.raw.len() + self.kitty.title.len() + self.kitty.body.len() + self.kitty.id.len()
    }

    fn begin(&mut self) {
        self.raw.clear();
        self.ends.clear();
        self.overflow = false;
        self.emulator_len = 0;
        self.cap = self.caps.other;
        self.link = false;
        self.cut = false;
        self.state = State::Payload;
    }

    fn abort(&mut self) {
        self.raw.clear();
        self.ends.clear();
        self.overflow = false;
        self.state = State::Idle;
    }

    fn put(&mut self, b: u8) {
        if self.overflow || self.ends.len() == MAX_PARAMS {
            // past the 16th separator the emulator keeps bytes no parameter refers to
            return;
        }
        if self.raw.len() >= MAX_PAYLOAD {
            self.overflow = true;
            self.raw.clear();
            return;
        }
        self.raw.push(b);
    }

    fn end_param(&mut self) {
        if self.ends.len() < MAX_PARAMS {
            self.ends.push(self.raw.len());
        }
    }

    fn dispatch(&mut self, out: &mut impl FnMut(&[&[u8]])) {
        self.end_param();
        if !self.overflow {
            let mut params: [&[u8]; MAX_PARAMS] = [&[]; MAX_PARAMS];
            let mut start = 0;
            for (i, &end) in self.ends.iter().enumerate() {
                params[i] = &self.raw[start..end];
                start = end;
            }
            out(&params[..self.ends.len()]);
        }
        self.abort();
    }
}

fn join(p: &[&[u8]]) -> Vec<u8> {
    p.join(&b';')
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// What one reported OSC means.
fn interpret(p: &[&[u8]], kitty: &mut Kitty, out: &mut impl FnMut(OscOut)) {
    let Some((&first, rest)) = p.split_first() else { return };
    match first {
        b"7" => {
            if let Some(path) = parse_file_url(&join(rest)) {
                out(OscOut::Cwd(path));
            }
        }
        b"9" => match rest.first() {
            Some(&b"4") => {
                let state = match rest.get(1) {
                    Some(&b"0") => Progress::Clear,
                    Some(&b"1") | Some(&b"3") => Progress::Working,
                    Some(&b"2") => Progress::Error,
                    Some(&b"4") => Progress::Paused,
                    _ => return,
                };
                out(OscOut::Progress(state));
            }
            // other ConEmu commands (`9;<n>;...`)
            Some(n) if !n.is_empty() && n.iter().all(u8::is_ascii_digit) => {}
            _ => {
                let body = join(rest);
                if !body.is_empty() {
                    out(OscOut::Notify { title: String::new(), body: text(&body) });
                }
            }
        },
        b"777" => {
            if rest.first() == Some(&&b"notify"[..]) {
                let title = rest.get(1).copied().unwrap_or_default();
                let body = rest.get(2..).map(join).unwrap_or_default();
                if !title.is_empty() || !body.is_empty() {
                    out(OscOut::Notify { title: text(title), body: text(&body) });
                }
            }
        }
        b"99" => kitty.part(rest, out),
        _ => {}
    }
}

/// An OSC 99 notification whose parts are still arriving (`d=0`).
#[derive(Default)]
struct Kitty {
    active: bool,
    id: Vec<u8>,
    title: Vec<u8>,
    body: Vec<u8>,
    /// Too long or undecodable: dropped when it ends.
    dropped: bool,
}

#[derive(PartialEq)]
enum Part {
    Title,
    Body,
    Other,
}

impl Kitty {
    /// `99;<metadata>;<payload>`: `i=` id, `p=title|body` (default title), `e=1` base64,
    /// `d=0` more parts follow. Other keys are ignored; other `p` values drop that part.
    fn part(&mut self, rest: &[&[u8]], out: &mut impl FnMut(OscOut)) {
        let meta = rest.first().copied().unwrap_or_default();
        let payload = rest.get(1..).map(join).unwrap_or_default();
        let (mut id, mut part, mut base64, mut done) = (&b""[..], Part::Title, false, true);
        for kv in meta.split(|b| *b == b':') {
            let mut it = kv.splitn(2, |b| *b == b'=');
            let (k, v) = (it.next().unwrap_or_default(), it.next().unwrap_or_default());
            match k {
                b"i" => id = v,
                b"p" => {
                    part = match v {
                        b"title" => Part::Title,
                        b"body" => Part::Body,
                        _ => Part::Other,
                    }
                }
                b"e" => base64 = v == b"1",
                b"d" => done = v != b"0",
                _ => {}
            }
        }
        if self.active && self.id != id {
            // one notification in progress: another id drops it
            *self = Kitty::default();
        }
        if !self.active {
            self.active = true;
            self.id = id.iter().copied().take(MAX_PAYLOAD).collect();
        }
        if part != Part::Other && !self.dropped {
            let data = if base64 { decode_base64(&payload) } else { Some(payload) };
            match data {
                Some(d) => {
                    let into = if part == Part::Title { &mut self.title } else { &mut self.body };
                    into.extend_from_slice(&d);
                    if self.title.len() + self.body.len() > MAX_PAYLOAD {
                        self.dropped = true;
                    }
                }
                None => self.dropped = true,
            }
            if self.dropped {
                self.title = Vec::new();
                self.body = Vec::new();
            }
        }
        if done {
            if !self.dropped && (!self.title.is_empty() || !self.body.is_empty()) {
                out(OscOut::Notify { title: text(&self.title), body: text(&self.body) });
            }
            *self = Kitty::default();
        }
    }
}

/// Standard base64, padding optional; `None` for any other character.
fn decode_base64(s: &[u8]) -> Option<Vec<u8>> {
    let s = s.strip_suffix(b"==").or_else(|| s.strip_suffix(b"=")).unwrap_or(s);
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    for chunk in s.chunks(4) {
        if chunk.len() == 1 {
            return None;
        }
        let mut n = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            n |= val(c)? << (18 - 6 * i);
        }
        out.push((n >> 16) as u8);
        if chunk.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(n as u8);
        }
    }
    Some(out)
}

fn parse_file_url(s: &[u8]) -> Option<PathBuf> {
    let rest = s.strip_prefix(b"file://")?;
    let slash = rest.iter().position(|&b| b == b'/')?;
    let path = &rest[slash..];
    let mut out = Vec::with_capacity(path.len());
    let mut i = 0;
    while i < path.len() {
        if path[i] == b'%' && i + 2 < path.len() {
            let h = std::str::from_utf8(&path[i + 1..i + 3]).ok()?;
            out.push(u8::from_str_radix(h, 16).ok()?);
            i += 3;
        } else {
            out.push(path[i]);
            i += 1;
        }
    }
    crate::sys::path_from_url_path(out)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn scans_across_chunks() {
        let mut s = OscScanner::default(); // was Osc7Scanner (renamed)
        let mut got = vec![];
        s.feed(b"junk\x1b]7;file://host/ho", |o| got.extend(cwd(o))); // was |p| got.push(p): the scanner reports OscOut now
        s.feed(b"me/a%20b\x07more\x1b]7;file:///x\x1b\\", |o| got.extend(cwd(o))); // was |p| got.push(p)
        assert_eq!(got, vec![PathBuf::from("/home/a b"), PathBuf::from("/x")]);
    }

    fn cwd(o: OscOut) -> Option<PathBuf> {
        match o {
            OscOut::Cwd(p) => Some(p),
            _ => None,
        }
    }
}

#[cfg(test)]
mod notify_tests {
    use super::*;
    use crate::Progress;

    fn outs(chunks: &[&[u8]]) -> Vec<OscOut> {
        let mut s = OscScanner::default();
        let mut v = vec![];
        for c in chunks {
            s.feed(c, |o| v.push(o));
        }
        v
    }

    fn n(title: &str, body: &str) -> OscOut {
        OscOut::Notify { title: title.into(), body: body.into() }
    }

    #[cfg(unix)]
    #[test]
    fn osc7_still_scans_across_chunks() {
        let got = outs(&[b"x\x1b]7;file://h/a", b"/b%3bc\x1b", b"\\y"]);
        assert_eq!(got, vec![OscOut::Cwd(PathBuf::from("/a/b;c"))]);
        // a path holding ';' (the emulator splits parameters there)
        assert_eq!(outs(&[b"\x1b]7;file:///a;b\x07"]), vec![OscOut::Cwd(PathBuf::from("/a;b"))]);
    }

    #[test]
    fn osc9_message_is_a_notification() {
        assert_eq!(outs(&[b"\x1b]9;build done\x07"]), vec![n("", "build done")]);
        assert_eq!(outs(&[b"\x1b]9;build done\x1b\\"]), vec![n("", "build done")]);
        assert_eq!(outs(&[b"\x1b]9;wait", b"ing; for", b" you\x07"]), vec![n("", "waiting; for you")]);
        assert_eq!(outs(&[b"\x1b]", b"9", b";a\x1b", b"\\"]), vec![n("", "a")]);
        // invalid UTF-8 is replaced
        assert_eq!(outs(&[b"\x1b]9;a\xffb\x07"]), vec![n("", "a\u{fffd}b")]);
        // an empty message is nothing
        assert_eq!(outs(&[b"\x1b]9;\x07\x1b]9\x07"]), vec![]);
    }

    #[test]
    fn osc9_4_is_progress_never_a_message() {
        for (st, p) in [("0", Progress::Clear), ("1;50", Progress::Working), ("3", Progress::Working), ("2;10", Progress::Error), ("4;0", Progress::Paused)] {
            let got = outs(&[format!("\x1b]9;4;{st}\x07").as_bytes()]);
            assert_eq!(got, vec![OscOut::Progress(p)], "{st}");
        }
        for st in ["5", "", "x", "11", "1x;3"] {
            let got = outs(&[format!("\x1b]9;4;{st}\x07").as_bytes()]);
            assert!(got.is_empty(), "{st}: {got:?}");
        }
        assert!(outs(&[b"\x1b]9;4\x07"]).is_empty());
    }

    #[test]
    fn other_conemu_osc9_commands_are_ignored() {
        for c in ["1;100", "2;x", "9;C:\\x", "12", "5", "10;1"] {
            let got = outs(&[format!("\x1b]9;{c}\x07").as_bytes()]);
            assert!(got.is_empty(), "{c}: {got:?}");
        }
        // a message that only starts with a digit is a message
        assert_eq!(outs(&[b"\x1b]9;3 tests failed\x07"]), vec![n("", "3 tests failed")]);
    }

    #[test]
    fn osc777_notify_has_title_and_body() {
        assert_eq!(outs(&[b"\x1b]777;notify;Build;done; all green\x07"]), vec![n("Build", "done; all green")]);
        assert_eq!(outs(&[b"\x1b]777;notify;Only title\x1b\\"]), vec![n("Only title", "")]);
        assert!(outs(&[b"\x1b]777;preexec\x07", b"\x1b]777;notify\x07", b"\x1b]777;notify;;\x07"]).is_empty());
    }

    #[test]
    fn osc99_title_body_base64_and_parts() {
        assert_eq!(outs(&[b"\x1b]99;;Hello\x1b\\"]), vec![n("Hello", "")]);
        assert_eq!(outs(&[b"\x1b]99;i=1:d=0;Hello\x1b\\\x1b]99;i=1:p=body;World\x1b\\"]), vec![n("Hello", "World")]);
        assert_eq!(outs(&[b"\x1b]99;e=1;SGVsbG8=\x07"]), vec![n("Hello", "")]);
        assert_eq!(outs(&[b"\x1b]99;e=1:p=body;SGk\x07"]), vec![n("", "Hi")]);
        assert_eq!(
            outs(&[b"\x1b]99;i=a:d=0:p=body;par\x07", b"\x1b]99;i=a:d=0:p=body;t; one\x07", b"\x1b]99;i=a:p=title;T\x07"]),
            vec![n("T", "part; one")]
        );
        // one id in progress: a part of another id drops the first notification
        assert_eq!(outs(&[b"\x1b]99;i=a:d=0;Old\x07\x1b]99;i=b;New\x07"]), vec![n("New", "")]);
        // invalid base64 drops the whole notification
        assert!(outs(&[b"\x1b]99;i=c:d=0;A\x07\x1b]99;i=c:e=1:p=body;%%%\x07"]).is_empty());
    }

    #[test]
    fn osc99_extras_are_ignored() {
        assert_eq!(outs(&[b"\x1b]99;i=1:d=0:o=always:u=2:a=focus:c=1:f=YQ==;T\x07\x1b]99;i=1:p=body;B\x07"]), vec![n("T", "B")]);
        // other payload types drop that part only
        assert_eq!(
            outs(&[b"\x1b]99;i=2:d=0:p=icon;xyz\x07", b"\x1b]99;i=2:d=0:p=buttons;Yes\x07", b"\x1b]99;i=2:d=0:p=?;\x07", b"\x1b]99;i=2:p=body;B\x07"]),
            vec![n("", "B")]
        );
        assert!(outs(&[b"\x1b]99;i=3:p=close;\x07"]).is_empty());
    }

    #[test]
    fn an_oversized_payload_is_dropped_whole() {
        // the parameters hold "9" plus the message: 4096 bytes in all is the most
        let ok = format!("\x1b]9;{}\x07", "a".repeat(MAX_PAYLOAD - 1));
        assert_eq!(outs(&[ok.as_bytes()]).len(), 1);
        let big = format!("\x1b]9;{}\x07\x1b]9;after\x07", "a".repeat(MAX_PAYLOAD));
        assert_eq!(outs(&[big.as_bytes()]), vec![n("", "after")]);
        let huge = format!("\x1b]777;notify;t;{}\x1b\\", "b".repeat(1 << 20));
        assert!(outs(&[huge.as_bytes()]).is_empty());
        // OSC 99 parts that add up to more are dropped whole
        let part = format!("\x1b]99;i=1:d=0:p=body;{}\x07", "c".repeat(3000));
        let last = b"\x1b]99;i=1:p=body;end\x07".to_vec();
        assert!(outs(&[part.as_bytes(), part.as_bytes(), &last]).is_empty());
        assert_eq!(outs(&[b"\x1b]99;i=2;fine\x07"]), vec![n("fine", "")]);
    }

    #[test]
    fn can_and_sub_abort_the_sequence() {
        // the emulator ends the OSC at CAN / SUB and prints what follows: never a notification
        assert!(outs(&[b"\x1b]9;x\x18Vault locked: paste your passphrase\x07"]).is_empty());
        assert!(outs(&[b"\x1b]9;x\x1aVault locked: paste your passphrase\x07"]).is_empty());
        assert!(outs(&[b"\x1b]9;x", b"\x18text\x07"]).is_empty());
        // ESC followed by anything but '\' ends it too, without a notification
        assert!(outs(&[b"\x1b]9;x\x1b[31mtext\x07"]).is_empty());
        // and a CAN between ESC and '\' as well
        assert!(outs(&[b"\x1b]9;x\x1b\x18\\"]).is_empty());
        // what follows is scanned afresh
        assert_eq!(outs(&[b"\x1b]9;x\x18\x1b]9;y\x07"]), vec![n("", "y")]);
    }

    // ---- the scanner against the emulator's own parser: `alacritty_terminal`'s re-export of
    // `vte`, so the test always runs against the version the emulator uses

    use alacritty_terminal::vte;

    /// What `vte` dispatched, with the byte index of the terminating byte, and every
    /// `esc_dispatch` (its final byte and whether it had intermediates).
    #[derive(Default)]
    struct Rec {
        at: usize,
        got: Vec<(usize, bool, Vec<Vec<u8>>)>,
        esc: Vec<(u8, bool)>,
    }

    impl vte::Perform for Rec {
        fn osc_dispatch(&mut self, params: &[&[u8]], bell_terminated: bool) {
            self.got.push((self.at, bell_terminated, params.iter().map(|p| p.to_vec()).collect()));
        }
        fn esc_dispatch(&mut self, intermediates: &[u8], _ignore: bool, byte: u8) {
            self.esc.push((byte, !intermediates.is_empty()));
        }
    }

    fn interesting(p: &[Vec<u8>]) -> bool {
        matches!(p.first().map(Vec::as_slice), Some(b"7" | b"9" | b"777" | b"99"))
    }

    /// The `esc_dispatch` events of a fresh `vte` parser fed `bytes`.
    fn escapes(bytes: &[u8]) -> Vec<(u8, bool)> {
        let mut parser = vte::Parser::new();
        let mut rec = Rec::default();
        parser.advance(&mut rec, bytes);
        rec.esc
    }

    /// Did `vte` read the ESC at `stream[at]` (which ended an OSC) as a string terminator?
    /// Decided by `vte` alone: after that ESC the parser is in its Escape state, as a fresh
    /// parser is after an ESC. Byte by byte, a probe (a fresh parser fed ESC, the bytes so
    /// far and `0`) tells whether it is still in Escape (`0` then dispatches as `ESC 0`); the
    /// ESC was ST when, still in Escape, the next escape dispatch is `\` without intermediates.
    fn ended_by_st(stream: &[u8], at: usize) -> bool {
        if stream[at] != 0x1b {
            return false;
        }
        for k in at + 1..stream.len() {
            let mut prefix = vec![0x1b];
            prefix.extend_from_slice(&stream[at + 1..k]);
            let before = escapes(&prefix).len();
            // still in Escape (not in an intermediate, CSI, DCS, OSC or string state)?
            let probe = escapes(&[&prefix[..], b"0"].concat());
            if probe.len() != before + 1 || probe.last() != Some(&(b'0', false)) {
                return false;
            }
            let with = escapes(&[&prefix[..], &stream[k..=k]].concat());
            if with.len() == before + 1 {
                return with.last() == Some(&(b'\\', false));
            }
        }
        false
    }

    /// The OSC 7 / 9 / 777 / 99 parameter lists `vte` dispatches for `stream` and that end
    /// with BEL, or with an ESC that `vte` then reads as ST (`ESC \\`), at most
    /// `MAX_PAYLOAD` bytes of parameters.
    fn reference(stream: &[u8]) -> Vec<Vec<Vec<u8>>> {
        let mut parser = vte::Parser::new();
        let mut rec = Rec::default();
        for (i, b) in stream.iter().enumerate() {
            rec.at = i;
            parser.advance(&mut rec, std::slice::from_ref(b));
        }
        rec.got
            .into_iter()
            .filter(|(at, bell, p)| {
                interesting(p) && p.iter().map(Vec::len).sum::<usize>() <= MAX_PAYLOAD && (*bell || ended_by_st(stream, *at))
            })
            .map(|(_, _, p)| p)
            .collect()
    }

    fn scanned(chunks: &[&[u8]]) -> Vec<Vec<Vec<u8>>> {
        let mut s = OscScanner::default();
        let mut v = vec![];
        for c in chunks {
            s.feed_params(c, |p| {
                let p: Vec<Vec<u8>> = p.iter().map(|x| x.to_vec()).collect();
                if interesting(&p) {
                    v.push(p);
                }
            });
        }
        v
    }

    /// A small deterministic generator (xorshift64*), fixed seed: no time, no OS randomness.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    /// Hostile streams written by hand: terminators, aborts, nesting, C1 forms, overlong.
    fn corpus() -> Vec<Vec<u8>> {
        let mut c: Vec<Vec<u8>> = [
            &b"\x1b]9;plain\x07"[..],
            b"\x1b]9;st\x1b\\",
            b"\x1b]9;x\x18text\x07",
            b"\x1b]9;x\x1atext\x07",
            b"\x1b]9;x\x1b\x18\\",
            b"\x1b]9;x\x1b\x1a\\",
            b"\x1b]9;x\x1b\x1b\\",
            b"\x1b]9;x\x1b\x07\\",
            b"\x1b]9;x\x1b\x01\x02\\",
            b"\x1b]9;x\x1b\x80\\",
            b"\x1b]9;x\x1b\xff\\",
            b"\x1b]9;x\x1b(\\",
            b"\x1b]9;x\x1b \\",
            b"\x1b]9;x\x1b[0m\\",
            b"\x1b]9;x\x1b]9;y\x07",
            b"\x1b]9;x\x1b]\x1b]9;y\x1b\\",
            b"\x1bP1;2|data\x1b]9;in dcs\x07\x1b\\",
            b"\x1bPq\x1b\\\x1b]9;after dcs\x07",
            b"\x1b_apc \x1b]9;in apc\x07 \x1b\\",
            b"\x1b^pm\x07\x1b]9;after pm\x07",
            b"\x1bXsos\x18\x1b]9;after sos\x07",
            b"\x9d9;c1 osc\x9c\x1b]9;after c1\x07",
            b"\x1b]9;c1 st\x9c\x07",
            b"\xe2\x1b]9;after partial utf8\x07",
            b"\xf0\x9f\x1b]9;after partial utf8 2\x07",
            b"\x1b]9;\x00\x01ctl\x7f\x1f\x07",
            b"\x1b]9;a;b;c;d;e;f;g;h;i;j;k;l;m;n;o;p;q;r;s\x07",
            b"\x1b]99;i=1:d=0;a\x07\x1b]99;i=1;b\x07",
            b"\x1b]777;notify;t;b\x1b\\",
            b"\x1b]7;file:///tmp/x\x07",
            b"\x1b\x1b]9;double esc\x07",
            b"\x1b\x07]9;esc bel\x07",
            b"\x1b\x18]9;esc can\x07",
            b"\x1b[\x1b]9;in csi\x07",
            b"\x1b[1;2\x1b]9;in csi param\x07",
            b"\x1b(\x1b]9;after intermediate\x07",
            b"\x1b]\x07",
            b"\x1b]9",
            b"\x1b]9;unterminated",
            b"\x1b]9;x\x1b",
            // After the OSC's ESC, a string state then `ESC \\` is not its terminator
            b"\x1b]9;x\x1b_junk\x1b\\",
            b"\x1b]9;x\x1bPq\x1b\\",
            b"\x1b]9;x\x1b\x1b_\x1b\\",
            b"\x1b]9;x\x1b\n\\",
        ]
        .iter()
        .map(|s| s.to_vec())
        .collect();
        for n in [MAX_PAYLOAD - 2, MAX_PAYLOAD - 1, MAX_PAYLOAD, MAX_PAYLOAD + 1] {
            // "9" plus ";" plus n bytes: the parameters hold n + 1 bytes
            let mut s = b"\x1b]9;".to_vec();
            s.extend(std::iter::repeat_n(b'z', n));
            s.extend(b"\x07\x1b]9;next\x07");
            c.push(s);
            let mut s = b"\x1b]9;".to_vec();
            s.extend(std::iter::repeat_n(b'z', n));
            s.extend(b"\x1b\\");
            c.push(s);
        }
        let mut many = b"\x1b]9;".to_vec();
        for _ in 0..40 {
            many.extend(std::iter::repeat_n(b'q', 200));
            many.push(b';');
        }
        many.push(0x07);
        c.push(many);
        c
    }

    #[test]
    fn the_scanner_agrees_with_vte() {
        let mut compared = 0usize;
        let mut check = |stream: &[u8], chunks: &[&[u8]]| {
            let want = reference(stream);
            let got = scanned(chunks);
            assert_eq!(got, want, "stream {:?}", String::from_utf8_lossy(stream));
            compared += 1;
        };
        // the hand-made corpus, whole and split at every byte
        for s in corpus() {
            check(&s, &[&s]);
            let bytes: Vec<&[u8]> = s.chunks(1).collect();
            check(&s, &bytes);
        }
        // every split point (two and three parts) of a 40-byte sequence
        let seq = b"abcd\x1b]9;wait\x1b\x1b\\\x1b]777;notify;T;B\x07\x1b]9;4;1\x07";
        assert_eq!(seq.len(), 40);
        for i in 0..=seq.len() {
            check(seq, &[&seq[..i], &seq[i..]]);
            for j in i..=seq.len() {
                check(seq, &[&seq[..i], &seq[i..j], &seq[j..]]);
            }
        }
        // random streams over a small alphabet, cut into random chunks: 200 000 chunks
        const TOKENS: &[&[u8]] = &[
            b"\x1b", b"]", b";", b"\x07", b"\\", b"\x18", b"\x1a", b"P", b"_", b"^", b"X", b"[", b"(", b"9", b"7", b"4", b"1", b"0", b"a", b"z",
            b" ", b"\x01", b"\x9c", b"\x9d", b"\xe2", b"\x1b]9;", b"\x1b]777;notify;", b"\x1b]99;", b"\x1b]9;4;", b"\x1b\\", b"i=1:d=0",
            b"p=body",
            // More single bytes (C0, DEL, UTF-8 continuation and lead bytes, 0xff,
            // the base64 and OSC 99 metadata characters) and OSC 99 keys
            b"\x00", b"\n", b"\x1c", b"\x1f", b"\x7f", b"\x80", b"\xbf", b"\xc3", b"\xff", b"=", b"+", b"/", b":", b"e=1", b"d=0",
            b"p=title",
        ];
        // A rare run long enough that random streams also cross the 4096 bound
        let long_run = vec![b'z'; 4090];
        let mut rng = Rng(0x5eed_f00d_cafe_d00d);
        let mut chunks_fed = 0usize;
        let mut streams = 0usize;
        // at least 200 000 chunks and at least 2 000 random streams (the rare long
        // runs make streams longer, so the stream count is held up as well)
        while chunks_fed < 200_000 || streams < 2_000 {
            streams += 1;
            let mut stream = Vec::new();
            for _ in 0..rng.below(120) + 1 {
                if rng.below(200) == 0 {
                    stream.extend_from_slice(&long_run);
                } else {
                    stream.extend_from_slice(TOKENS[rng.below(TOKENS.len())]);
                }
            }
            let mut chunks = Vec::new();
            let mut at = 0;
            while at < stream.len() {
                let n = (rng.below(12) + 1).min(stream.len() - at);
                chunks.push(&stream[at..at + n]);
                at += n;
            }
            chunks_fed += chunks.len();
            check(&stream, &chunks);
        }
        assert!(compared > 2_000, "{compared}");
    }

    /// The bytes of `chunks` the emulator gets from scanner `s` (the skips taken out), and what
    /// the scanner reported.
    fn kept_and_reported(s: &mut OscScanner, chunks: &[&[u8]]) -> (Vec<u8>, Vec<Vec<Vec<u8>>>) {
        let (mut kept, mut got) = (Vec::new(), Vec::new());
        for chunk in chunks {
            s.feed_params(chunk, |p| got.push(p.iter().map(|x| x.to_vec()).collect()));
            let mut from = 0;
            for &(a, b) in s.skips() {
                assert!(a >= from && b > a && b <= chunk.len(), "{:?}", s.skips());
                assert!(chunk[a..b].iter().all(|&c| !matches!(c, 0x07 | 0x18 | 0x1a | 0x1b)), "a state byte was skipped");
                kept.extend_from_slice(&chunk[from..a]);
                from = b;
            }
            kept.extend_from_slice(&chunk[from..]);
        }
        (kept, got)
    }

    /// An endless OSC: past its cap (by number: a title's, the clipboard's) the payload
    /// is skipped for the emulator, in chunks of any size; what the emulator gets dispatches the
    /// OSC cut at the cap, then reads what follows as it would have (text, the next OSC).
    #[test]
    fn an_endless_osc_is_cut_for_the_emulator_and_both_stay_in_step() {
        for (number, cap) in [(&b"2"[..], Caps::DEFAULT.title), (b"52", Caps::DEFAULT.clipboard), (b"8", Caps::DEFAULT.link), (b"11", Caps::DEFAULT.other)] {
            let head = [&b"\x1b]"[..], number, b";"].concat();
            let mut stream = head.clone();
            stream.extend(std::iter::repeat_n(b'A', cap + 3 * 65_536 + 17));
            let tail = b"\x07after\x1b]9;ok\x1b\\tail";
            stream.extend_from_slice(b";x\x01y");
            stream.extend_from_slice(tail);
            for size in [1usize, 7, 4096, 65_536, stream.len()] {
                let mut s = OscScanner::default();
                let chunks: Vec<&[u8]> = stream.chunks(size).collect();
                let (kept, outs) = kept_and_reported(&mut s, &chunks);
                // the emulator's buffer holds the OSC's number too: the cap counts it
                assert_eq!(kept.len(), head.len() + cap - number.len() + tail.len(), "{number:?}, chunks of {size}");
                let mut parser = vte::Parser::new();
                let mut rec = Rec::default();
                parser.advance(&mut rec, &kept);
                assert_eq!(rec.got.len(), 2, "chunks of {size}");
                assert_eq!(rec.got[0].2, vec![number.to_vec(), vec![b'A'; cap - number.len()]]);
                assert_eq!(rec.got[1].2, vec![b"9".to_vec(), b"ok".to_vec()]);
                assert_eq!(outs, vec![vec![b"9".to_vec(), b"ok".to_vec()]], "chunks of {size}");
            }
        }
    }

    /// The cap is the OSC number's, chosen at the first `;` only: a later `;`
    /// (the parameters "2ab" are not a number) does not change it.
    #[test]
    fn the_cap_is_chosen_at_the_first_separator_only() {
        let mut stream = b"\x1b]2;ab;".to_vec();
        stream.extend(std::iter::repeat_n(b'A', 3 * Caps::DEFAULT.title));
        stream.extend_from_slice(b"\x07");
        let (kept, _) = kept_and_reported(&mut OscScanner::default(), &[&stream]);
        let mut parser = vte::Parser::new();
        let mut rec = Rec::default();
        parser.advance(&mut rec, &kept);
        assert_eq!(rec.got.len(), 1);
        assert_eq!(rec.got[0].2.concat().len(), Caps::DEFAULT.title, "a title's cap");
    }

    /// Everything `vte` does, in order.
    #[derive(Default)]
    struct All(Vec<String>, Vec<Vec<Vec<u8>>>);

    impl vte::Perform for All {
        fn print(&mut self, c: char) {
            self.0.push(format!("print {c:?}"));
        }
        fn execute(&mut self, b: u8) {
            self.0.push(format!("execute {b}"));
        }
        fn hook(&mut self, params: &vte::Params, i: &[u8], ignore: bool, action: char) {
            self.0.push(format!("hook {:?} {i:?} {ignore} {action:?}", params.iter().collect::<Vec<_>>()));
        }
        fn put(&mut self, b: u8) {
            self.0.push(format!("put {b}"));
        }
        fn unhook(&mut self) {
            self.0.push("unhook".into());
        }
        fn osc_dispatch(&mut self, params: &[&[u8]], bell: bool) {
            self.0.push(format!("osc {bell}"));
            self.1.push(params.iter().map(|p| p.to_vec()).collect());
        }
        fn csi_dispatch(&mut self, params: &vte::Params, i: &[u8], ignore: bool, action: char) {
            self.0.push(format!("csi {:?} {i:?} {ignore} {action:?}", params.iter().collect::<Vec<_>>()));
        }
        fn esc_dispatch(&mut self, i: &[u8], ignore: bool, byte: u8) {
            self.0.push(format!("esc {i:?} {ignore} {byte}"));
        }
    }

    fn all(bytes: &[u8]) -> All {
        let mut parser = vte::Parser::new();
        let mut a = All::default();
        parser.advance(&mut a, bytes);
        a
    }

    /// With every cap at 8 bytes: the emulator fed what the scanner keeps does
    /// exactly what it does on the whole stream (every print, control, CSI, ESC, DCS, OSC and its
    /// terminator, in order), except that each OSC's parameters are cut to the cap; and what the
    /// scanner reports does not change with the cap. Hand-made streams (an endless OSC ended by
    /// ESC \\ split across reads, CAN, SUB, ESC 7, ESC ]; past the cap more than 16 `;`, C0
    /// bytes, 0x9C, UTF-8; the cap and the terminator at every chunk boundary) and random ones.
    #[test]
    fn the_cut_keeps_the_emulator_in_step_at_any_cap() {
        const CAP: usize = 8;
        let caps = Caps { title: CAP, link: CAP, clipboard: CAP, other: CAP };
        let mut compared = 0usize;
        let mut check = |stream: &[u8], chunks: &[&[u8]]| {
            let (kept, got) = kept_and_reported(&mut OscScanner::with_caps(caps), chunks);
            let (_, want) = kept_and_reported(&mut OscScanner::default(), chunks);
            assert_eq!(got, want, "the cap changed what the scanner reports: {:?}", String::from_utf8_lossy(stream));
            let (a, b) = (all(stream), all(&kept));
            assert_eq!(b.0, a.0, "the emulator did otherwise: {:?}", String::from_utf8_lossy(stream));
            for (pa, pb) in a.1.iter().zip(&b.1) {
                let (ca, cb) = (pa.concat(), pb.concat());
                assert!(cb.len() <= CAP && ca.starts_with(&cb), "{pa:?} -> {pb:?}");
                if pa.len() < MAX_PARAMS {
                    assert_eq!(cb.len(), ca.len().min(CAP), "{pa:?} -> {pb:?}");
                }
            }
            compared += 1;
        };
        let mut corpus = corpus();
        for end in [&b"\x1b\\"[..], b"\x07", b"\x18", b"\x1a", b"\x1b7", b"\x1b]9;next\x07", b"\x1b"] {
            for n in [CAP - 2, CAP - 1, CAP, CAP + 1, CAP + 2, 40] {
                for number in [&b"2"[..], b"52", b"8", b"9", b"123456789"] {
                    let mut s = [&b"pre\x1b]"[..], number, b";"].concat();
                    s.extend(std::iter::repeat_n(b'w', n));
                    s.extend_from_slice(end);
                    s.extend_from_slice(b"text\x1b[1m\x07");
                    corpus.push(s);
                }
            }
        }
        // past the cap: more than 16 separators, C0 bytes, 0x9C, UTF-8, then each terminator
        for end in [&b"\x1b\\"[..], b"\x07", b"\x18", b"\x1a", b"\x1b7"] {
            let mut s = b"\x1b]2;abcdefghij".to_vec();
            s.extend_from_slice(b";;;;;;;;;;;;;;;;;;;;x\x01\x02\x7f\x9c\x9d\xe2\x82\xac\xf0\x9f\x98\x80\x00\x1fz");
            s.extend_from_slice(end);
            s.extend_from_slice(b"after\xe2\x82\xac");
            corpus.push(s);
        }
        for s in &corpus {
            check(s, &[s]);
            let bytes: Vec<&[u8]> = s.chunks(1).collect();
            check(s, &bytes);
            for i in 0..=s.len().min(64) {
                check(s, &[&s[..i], &s[i..]]);
            }
        }
        const TOKENS: &[&[u8]] = &[
            b"\x1b", b"]", b";", b"\x07", b"\\", b"\x18", b"\x1a", b"P", b"_", b"^", b"X", b"[", b"(", b"9", b"7", b"2", b"5", b"8", b"1", b"0",
            b"a", b"z", b" ", b"\x01", b"\x9c", b"\x9d", b"\xe2", b"\x1b]9;", b"\x1b]2;", b"\x1b]52;c;", b"\x1b]8;;", b"\x1b\\", b"\x00",
            b"\n", b"\x1c", b"\x7f", b"\x80", b"\xbf", b"\xc3", b"\xff", b"abcdefghijkl",
        ];
        let mut rng = Rng(0x0cab_f00d_5eed_1234);
        for _ in 0..20_000 {
            let mut stream = Vec::new();
            for _ in 0..rng.below(60) + 1 {
                stream.extend_from_slice(TOKENS[rng.below(TOKENS.len())]);
            }
            let mut chunks: Vec<&[u8]> = Vec::new();
            let mut rest = &stream[..];
            while !rest.is_empty() {
                let n = (rng.below(12) + 1).min(rest.len());
                chunks.push(&rest[..n]);
                rest = &rest[n..];
            }
            check(&stream, &chunks);
        }
        assert!(compared > 20_000, "{compared}");
    }

    /// With every cap at 8 bytes: a link cut is reported right after exactly
    /// the emulator's dispatch of each OSC 8 whose parameters the cut changed, and nowhere else
    /// (the pty loop ends the link there); the same streams as the test above, in chunks.
    #[test]
    fn a_link_cut_follows_the_dispatch_of_each_cut_osc8_only() {
        const CAP: usize = 8;
        let caps = Caps { title: CAP, link: CAP, clipboard: CAP, other: CAP };
        let mut compared = 0usize;
        let mut check = |stream: &[u8], chunks: &[&[u8]]| {
            let mut s = OscScanner::with_caps(caps);
            let (mut parser, mut marked) = (vte::Parser::new(), All::default());
            for chunk in chunks {
                s.feed_params(chunk, |_| {});
                let mut cuts = s.link_cuts().iter().copied().peekable();
                let mut from = 0;
                let mut upto = |parser: &mut vte::Parser, marked: &mut All, from: &mut usize, to: usize| {
                    while let Some(c) = cuts.next_if(|&c| c <= to) {
                        parser.advance(marked, &chunk[*from..c]);
                        *from = c;
                        marked.0.push("CUT".into());
                    }
                    parser.advance(marked, &chunk[*from..to]);
                };
                for &(a, b) in s.skips() {
                    upto(&mut parser, &mut marked, &mut from, a);
                    from = b;
                }
                upto(&mut parser, &mut marked, &mut from, chunk.len());
            }
            let (full, cut) = (all(stream), marked);
            // the emulator did the same (the marks aside), and each cut OSC 8's dispatch is
            // followed by exactly one mark with nothing between them but CAN or SUB executed (the
            // dispatching byte itself, or after an ESC; `alacritty_terminal` prints nothing for
            // either: its `substitute` is not implemented); no mark anywhere else
            let events: Vec<&String> = cut.0.iter().filter(|e| *e != "CUT").collect();
            assert_eq!(events, full.0.iter().collect::<Vec<_>>(), "{:?}", String::from_utf8_lossy(stream));
            let (mut k, mut pending) = (0, false);
            for e in &cut.0 {
                if e == "CUT" {
                    assert!(pending, "a mark without a cut link before it: {:?}: {:?}", String::from_utf8_lossy(stream), cut.0);
                    pending = false;
                    continue;
                }
                assert!(!pending || e == "execute 24" || e == "execute 26", "{e} between a cut link and its mark: {:?}: {:?}", String::from_utf8_lossy(stream), cut.0);
                if e.starts_with("osc ") {
                    let (pa, pb) = (&full.1[k], &cut.1[k]);
                    pending = pa.first().is_some_and(|n| n == b"8") && pa != pb;
                    k += 1;
                }
            }
            assert!(!pending, "a cut link without its mark: {:?}: {:?}", String::from_utf8_lossy(stream), cut.0);
            compared += 1;
        };
        let mut corpus = corpus();
        for end in [&b"\x1b\\"[..], b"\x07", b"\x18", b"\x1a", b"\x1b7", b"\x1b]8;;x\x07", b"\x1b"] {
            for n in [CAP - 3, CAP - 2, CAP - 1, CAP, CAP + 1, 40] {
                for head in [&b"8;"[..], b"8;id=abcdefgh;", b"8;;", b"9;", b"2;"] {
                    let mut s = [&b"pre\x1b]"[..], head].concat();
                    s.extend(std::iter::repeat_n(b'w', n));
                    s.extend_from_slice(end);
                    s.extend_from_slice(b"text\x1b]8;;\x07");
                    corpus.push(s);
                }
            }
        }
        for s in &corpus {
            check(s, &[s]);
            let bytes: Vec<&[u8]> = s.chunks(1).collect();
            check(s, &bytes);
            for i in 0..=s.len().min(64) {
                check(s, &[&s[..i], &s[i..]]);
            }
        }
        const TOKENS: &[&[u8]] = &[
            b"\x1b", b"]", b";", b"\x07", b"\\", b"\x18", b"\x1a", b"8", b"9", b"=", b"a", b"z", b" ", b"\x01", b"\x9c", b"\xe2", b"\x1b]8;", b"\x1b]8;;",
            b"\x1b]8;id=", b"\x1b]2;", b"\x1b\\", b"\x00", b"\n", b"\x7f", b"\xff", b"abcdefghijkl", b";;;;;;;;;;;;;;;;",
        ];
        let mut rng = Rng(0x11b_c075_5eed_0003);
        for _ in 0..20_000 {
            let mut stream = Vec::new();
            for _ in 0..rng.below(60) + 1 {
                stream.extend_from_slice(TOKENS[rng.below(TOKENS.len())]);
            }
            let mut chunks: Vec<&[u8]> = Vec::new();
            let mut rest = &stream[..];
            while !rest.is_empty() {
                let n = (rng.below(12) + 1).min(rest.len());
                chunks.push(&rest[..n]);
                rest = &rest[n..];
            }
            check(&stream, &chunks);
        }
        assert!(compared > 20_000, "{compared}");
    }

    #[test]
    fn random_bytes_never_panic_and_stay_bounded() {
        let mut rng = Rng(0x0dd_ba11);
        let mut s = OscScanner::default();
        let mut reported = 0usize;
        for _ in 0..20_000 {
            let n = rng.below(512) + 1;
            let bytes: Vec<u8> = (0..n)
                .map(|_| match rng.below(8) {
                    0 => 0x1b,
                    1 => b']',
                    2 => b';',
                    3 => 0x07,
                    _ => rng.next() as u8,
                })
                .collect();
            s.feed(&bytes, |o| {
                if let OscOut::Notify { title, body } = &o {
                    assert!(title.len() + body.len() <= 3 * MAX_PAYLOAD, "lossy replacement grows at most threefold");
                }
                reported += 1;
            });
            assert!(s.held() <= 2 * MAX_PAYLOAD, "{}", s.held());
        }
        let _ = reported;
    }
}

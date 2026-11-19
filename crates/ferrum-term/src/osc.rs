//! Tiny streaming scanner for OSC 7 (`ESC ] 7 ; file://host/path ST`), which the
//! emulator itself ignores. Runs over raw pty bytes before they are parsed.

use std::path::PathBuf;

const MAX_PAYLOAD: usize = 4096;

#[derive(Default)]
pub(crate) struct Osc7Scanner {
    state: State,
    buf: Vec<u8>,
}

#[derive(Default, PartialEq, Clone, Copy)]
enum State {
    #[default]
    Idle,
    Esc,
    Payload,
    PayloadEsc,
}

impl Osc7Scanner {
    /// Feeds bytes; calls `out` for every complete OSC 7 path found.
    pub(crate) fn feed(&mut self, mut bytes: &[u8], mut out: impl FnMut(PathBuf)) {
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
                State::Esc => {
                    if b == b']' {
                        self.buf.clear();
                        self.state = State::Payload;
                    } else if b == 0x1b {
                        // stay in Esc
                    } else {
                        self.state = State::Idle;
                    }
                }
                State::Payload => match b {
                    0x07 => self.finish(&mut out),
                    0x1b => self.state = State::PayloadEsc,
                    _ => {
                        if self.buf.len() >= MAX_PAYLOAD {
                            self.state = State::Idle;
                        } else {
                            self.buf.push(b);
                        }
                    }
                },
                State::PayloadEsc => {
                    // ESC \ is ST; any other ESC aborts the OSC.
                    if b == b'\\' {
                        self.finish(&mut out);
                    } else {
                        self.state = if b == b']' { State::Payload } else { State::Idle };
                        self.buf.clear();
                    }
                }
                State::Idle => {}
            }
        }
    }

    fn finish(&mut self, out: &mut impl FnMut(PathBuf)) {
        self.state = State::Idle;
        if let Some(rest) = self.buf.strip_prefix(b"7;")
            && let Some(p) = parse_file_url(rest)
        {
            out(p);
        }
        self.buf.clear();
    }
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
        let mut s = Osc7Scanner::default();
        let mut got = vec![];
        s.feed(b"junk\x1b]7;file://host/ho", |p| got.push(p));
        s.feed(b"me/a%20b\x07more\x1b]7;file:///x\x1b\\", |p| got.push(p));
        assert_eq!(got, vec![PathBuf::from("/home/a b"), PathBuf::from("/x")]);
    }
}

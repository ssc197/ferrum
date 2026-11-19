//! JSON-RPC 2.0 over stdio with `Content-Length` framing.

use std::io::{self, BufRead, Read, Write};

use serde_json::Value;

/// Upper bound for a single message body; protects against garbage headers.
const MAX_BODY: usize = 256 * 1024 * 1024;

/// Encode a message with its header. `Content-Length` counts **bytes**.
pub fn encode_message(msg: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(msg).unwrap_or_else(|_| b"null".to_vec());
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(&body);
    out
}

pub fn write_message<W: Write>(w: &mut W, msg: &Value) -> io::Result<()> {
    w.write_all(&encode_message(msg))?;
    w.flush()
}

/// Longest accepted header line (including the line ending).
const MAX_HEADER_LINE: usize = 8 * 1024;
/// Most header lines accepted in one message.
const MAX_HEADERS: usize = 64;

fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

/// Read one framed message.
///
/// * `Ok(None)` — clean EOF between messages.
/// * `Err(_)` — IO error, EOF in the middle of a message, or a framing
///   violation (`InvalidData`: unparseable or missing `Content-Length`,
///   over-long header line, too many headers, body above 256 MiB). After a
///   framing error the stream cannot be resynchronised; the caller must stop
///   reading (and, for a child process, restart it).
///
/// Tolerates extra headers (`Content-Type`), header-name case differences,
/// bare `\n` line endings, partial reads (it is driven by `BufRead`) and
/// bodies that are not valid JSON (skipped with a warning; the frame is intact).
pub fn read_message<R: BufRead>(r: &mut R) -> io::Result<Option<Value>> {
    loop {
        let mut content_length: Option<usize> = None;
        let mut headers = 0usize;
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = r.by_ref().take(MAX_HEADER_LINE as u64 + 1).read_until(b'\n', &mut line)?;
            if n == 0 {
                return if headers > 0 {
                    Err(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF inside message header"))
                } else {
                    Ok(None)
                };
            }
            if !line.ends_with(b"\n") {
                if line.len() > MAX_HEADER_LINE {
                    return Err(invalid("header line too long"));
                }
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF inside message header"));
            }
            let text = String::from_utf8_lossy(&line);
            let text = text.trim_end_matches(['\r', '\n']);
            if text.is_empty() {
                if headers == 0 {
                    continue; // stray blank line between messages
                }
                break;
            }
            headers += 1;
            if headers > MAX_HEADERS {
                return Err(invalid("too many header lines"));
            }
            if let Some((name, value)) = text.split_once(':')
                && name.trim().eq_ignore_ascii_case("content-length")
            {
                match value.trim().parse::<usize>() {
                    Ok(n) => content_length = Some(n),
                    Err(_) => return Err(invalid(format!("invalid Content-Length: {:?}", value.trim()))),
                }
            }
        }
        let Some(len) = content_length else {
            return Err(invalid("message without a Content-Length header"));
        };
        if len > MAX_BODY {
            return Err(invalid(format!("message too large: {len} bytes (limit {MAX_BODY})")));
        }
        // grow incrementally: never trust a peer-supplied length for the allocation
        let mut body = Vec::new();
        r.by_ref().take(len as u64).read_to_end(&mut body)?;
        if body.len() < len {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF inside message body"));
        }
        match serde_json::from_slice::<Value>(&body) {
            Ok(v) => return Ok(Some(v)),
            Err(e) => {
                log::warn!("lsp: dropping malformed JSON body: {e}");
                continue;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{BufReader, Read};

    /// Reader yielding at most `n` bytes per `read` call.
    struct Drip<'a>(&'a [u8], usize);
    impl Read for Drip<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.1.min(buf.len()).min(self.0.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    #[test]
    fn roundtrip_unicode_length_in_bytes() {
        let msg = json!({"jsonrpc":"2.0","method":"x","params":{"s":"héllo 日本語 😀"}});
        let bytes = encode_message(&msg);
        let header_end = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let header = std::str::from_utf8(&bytes[..header_end]).unwrap();
        let n: usize = header.strip_prefix("Content-Length: ").unwrap().parse().unwrap();
        assert_eq!(n, bytes.len() - header_end - 4);
        assert!(n > serde_json::to_string(&msg).unwrap().chars().count());
        let mut r = BufReader::new(&bytes[..]);
        assert_eq!(read_message(&mut r).unwrap().unwrap(), msg);
        assert!(read_message(&mut r).unwrap().is_none());
    }

    #[test]
    fn byte_at_a_time_and_many_messages() {
        let mut all = Vec::new();
        let msgs: Vec<Value> = (0..5).map(|i| json!({"id": i, "s": "日本"})).collect();
        for m in &msgs {
            all.extend(encode_message(m));
        }
        for chunk in [1, 2, 7, 4096] {
            let mut r = BufReader::with_capacity(3, Drip(&all, chunk));
            for m in &msgs {
                assert_eq!(&read_message(&mut r).unwrap().unwrap(), m);
            }
            assert!(read_message(&mut r).unwrap().is_none());
        }
    }

    #[test]
    fn extra_headers_case_and_lf_endings() {
        let body = br#"{"a":1}"#;
        let raw = format!(
            "content-type: application/vscode-jsonrpc; charset=utf-8\r\nCONTENT-LENGTH:   {}\r\n\r\n{}",
            body.len(),
            String::from_utf8_lossy(body)
        );
        let mut r = BufReader::new(raw.as_bytes());
        assert_eq!(read_message(&mut r).unwrap().unwrap(), json!({"a":1}));
        let raw = "Content-Length: 7\n\n{\"a\":2}";
        let mut r = BufReader::new(raw.as_bytes());
        assert_eq!(read_message(&mut r).unwrap().unwrap(), json!({"a":2}));
    }

    #[test]
    fn skips_bad_json_body_but_keeps_framing() {
        let mut raw = Vec::new();
        raw.extend(b"Content-Length: 3\r\n\r\n{{{");
        raw.extend(encode_message(&json!({"ok":true})));
        let mut r = BufReader::new(&raw[..]);
        assert_eq!(read_message(&mut r).unwrap().unwrap(), json!({"ok":true}));
    }

    fn kind(raw: &[u8]) -> io::ErrorKind {
        let mut r = BufReader::new(raw);
        read_message(&mut r).unwrap_err().kind()
    }

    #[test]
    fn bad_or_missing_length_is_invalid_data() {
        assert_eq!(kind(b"Content-Length: 7x\r\n\r\n{\"a\":0}"), io::ErrorKind::InvalidData);
        assert_eq!(kind(b"Content-Length: -1\r\n\r\n"), io::ErrorKind::InvalidData);
        assert_eq!(kind(b"X-Foo: bar\r\n\r\n{}"), io::ErrorKind::InvalidData);
    }

    #[test]
    fn header_limits() {
        let mut long = b"X: ".to_vec();
        long.extend(std::iter::repeat_n(b'a', 100_000)); // no newline at all
        assert_eq!(kind(&long), io::ErrorKind::InvalidData);
        let mut many = Vec::new();
        for i in 0..200 {
            many.extend(format!("X-{i}: v\r\n").bytes());
        }
        assert_eq!(kind(&many), io::ErrorKind::InvalidData);
    }

    #[test]
    fn oversized_body_rejected_without_allocating() {
        let raw = format!("Content-Length: {}\r\n\r\n", MAX_BODY + 1);
        let mut r = BufReader::new(raw.as_bytes());
        let e = read_message(&mut r).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(e.to_string().contains("too large"));
        // a huge but legal claim with a short stream is an EOF error, not an OOM
        let raw = format!("Content-Length: {}\r\n\r\nabc", MAX_BODY);
        let mut r = BufReader::new(raw.as_bytes());
        assert_eq!(read_message(&mut r).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn truncated_is_error() {
        let mut r = BufReader::new(&b"Content-Length: 10\r\n\r\n{\"a\""[..]);
        assert!(read_message(&mut r).is_err());
        let mut r = BufReader::new(&b"Content-Len"[..]);
        assert!(read_message(&mut r).is_err());
    }
}

//! JSON-RPC 2.0 framing for the ACP stdio transport: one UTF-8 JSON message per line,
//! `\n`-delimited, no embedded newlines (<https://agentclientprotocol.com/protocol/v1/transports>).
//!
//! Everything read from the agent is untrusted: lines are bounded ([`LineReader`]), a line
//! that is too long is skipped to its newline without being buffered, invalid UTF-8 / JSON
//! / shapes are reported as [`DecodeError`] and never panic. serde_json bounds nesting
//! depth (128) so deeply nested input cannot overflow the stack.

use std::io::{BufRead, ErrorKind, Read};

use serde_json::{Map, Value, json};

/// A request id: ACP uses JSON-RPC ids (numbers or strings). `null` ids are refused.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Id {
    Num(i64),
    Str(String),
}

impl Id {
    pub fn to_value(&self) -> Value {
        match self {
            Id::Num(n) => json!(n),
            Id::Str(s) => json!(s),
        }
    }

    pub(crate) fn from_value(v: &Value) -> Option<Id> {
        match v {
            Value::Number(n) => n.as_i64().map(Id::Num),
            Value::String(s) if s.len() <= MAX_ID_LEN => Some(Id::Str(s.clone())),
            _ => None,
        }
    }
}

impl std::fmt::Display for Id {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Id::Num(n) => write!(f, "{n}"),
            Id::Str(s) => write!(f, "{s:?}"),
        }
    }
}

/// Longest string id accepted.
pub const MAX_ID_LEN: usize = 256;
/// Longest method name accepted.
pub const MAX_METHOD_LEN: usize = 256;

/// A JSON-RPC error object.
#[derive(Clone, Debug, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        RpcError { code, message: message.into(), data: None }
    }

    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("code".into(), json!(self.code));
        m.insert("message".into(), json!(self.message));
        if let Some(d) = &self.data {
            m.insert("data".into(), d.clone());
        }
        Value::Object(m)
    }
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

impl std::error::Error for RpcError {}

/// ACP / JSON-RPC error codes (<https://agentclientprotocol.com/protocol/v1/error>).
pub mod codes {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL_ERROR: i64 = -32603;
    pub const REQUEST_CANCELLED: i64 = -32800;
    pub const AUTH_REQUIRED: i64 = -32000;
    pub const RESOURCE_NOT_FOUND: i64 = -32002;
    /// Ferrum's own: the editor's policy refused the operation (outside the reserved
    /// ranges -32768..=-32000 and -32899..=-32800, as the spec asks).
    pub const DENIED_BY_EDITOR: i64 = -31001;
    /// Ferrum's own: the user refused the operation in a permission prompt.
    pub const DENIED_BY_USER: i64 = -31002;
    /// Ferrum's own: the request did not get an answer in time.
    pub const TIMED_OUT: i64 = -31003;
    /// Ferrum's own: the agent process is gone.
    pub const AGENT_EXITED: i64 = -31004;
}

/// One decoded message.
#[derive(Clone, Debug, PartialEq)]
pub enum Incoming {
    Request { id: Id, method: String, params: Value },
    Notification { method: String, params: Value },
    Response { id: Id, result: Result<Value, RpcError> },
}

/// Why a line was not a usable message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// Not UTF-8 / not JSON.
    Parse(String),
    /// JSON, but not a JSON-RPC 2.0 message we accept (batch, bad id, missing fields...).
    Invalid(String),
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecodeError::Parse(m) => write!(f, "parse error: {m}"),
            DecodeError::Invalid(m) => write!(f, "invalid message: {m}"),
        }
    }
}

/// Decode one line (without its newline). Never panics.
pub fn decode(line: &[u8]) -> Result<Incoming, DecodeError> {
    let text = std::str::from_utf8(line).map_err(|e| DecodeError::Parse(format!("not UTF-8: {e}")))?;
    let v: Value = serde_json::from_str(text).map_err(|e| DecodeError::Parse(e.to_string()))?;
    let Value::Object(mut m) = v else {
        return Err(DecodeError::Invalid(if v.is_array() { "batches are not supported".into() } else { "not an object".into() }));
    };
    if m.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(DecodeError::Invalid("missing \"jsonrpc\": \"2.0\"".into()));
    }
    let id = match m.get("id") {
        None => None,
        Some(v) => Some(Id::from_value(v).ok_or_else(|| DecodeError::Invalid("bad id".into()))?),
    };
    if let Some(method) = m.get("method") {
        let Some(method) = method.as_str() else { return Err(DecodeError::Invalid("method is not a string".into())) };
        if method.is_empty() || method.len() > MAX_METHOD_LEN {
            return Err(DecodeError::Invalid("bad method name".into()));
        }
        let method = method.to_string();
        let params = m.remove("params").unwrap_or(Value::Null);
        return Ok(match id {
            Some(id) => Incoming::Request { id, method, params },
            None => Incoming::Notification { method, params },
        });
    }
    let Some(id) = id else { return Err(DecodeError::Invalid("response without id".into())) };
    if let Some(err) = m.remove("error") {
        let code = err.get("code").and_then(Value::as_i64).ok_or_else(|| DecodeError::Invalid("error without code".into()))?;
        let message = err.get("message").and_then(Value::as_str).unwrap_or("").chars().take(4096).collect();
        let data = err.get("data").cloned();
        return Ok(Incoming::Response { id, result: Err(RpcError { code, message, data }) });
    }
    match m.remove("result") {
        Some(r) => Ok(Incoming::Response { id, result: Ok(r) }),
        None => Err(DecodeError::Invalid("response without result or error".into())),
    }
}

/// Serialize a message as one line (compact JSON never contains a raw newline: newlines
/// inside strings are escaped).
pub fn encode(v: &Value) -> Vec<u8> {
    let mut out = serde_json::to_vec(v).unwrap_or_else(|_| b"{}".to_vec());
    out.push(b'\n');
    out
}

pub fn request(id: &Id, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id.to_value(), "method": method, "params": params})
}

pub fn notification(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
}

pub fn response(id: &Id, result: Result<Value, RpcError>) -> Value {
    match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id.to_value(), "result": r}),
        Err(e) => json!({"jsonrpc": "2.0", "id": id.to_value(), "error": e.to_value()}),
    }
}

/// One line from [`LineReader::next_line`].
#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    Message(Vec<u8>),
    /// A line longer than the limit was skipped (its length in bytes, counted up to the
    /// limit plus what was discarded).
    TooLong(u64),
}

/// Bounded line splitter over a byte stream. A line never occupies more than `max` bytes
/// of memory: past the limit the rest of it is discarded as it is read.
pub struct LineReader<R: Read> {
    inner: std::io::BufReader<R>,
    max: usize,
    buf: Vec<u8>,
}

impl<R: Read> LineReader<R> {
    pub fn new(inner: R, max: usize) -> Self {
        LineReader { inner: std::io::BufReader::with_capacity(64 * 1024, inner), max: max.max(16), buf: Vec::new() }
    }

    /// The next non-empty line, `Ok(None)` at EOF (a final unterminated line is returned
    /// as a message). Blank lines (and a CR before the LF) are ignored.
    pub fn next_line(&mut self) -> std::io::Result<Option<Line>> {
        loop {
            self.buf.clear();
            let mut overflow: u64 = 0;
            let mut eof = false;
            loop {
                let (used, done) = match self.inner.fill_buf() {
                    Ok([]) => {
                        eof = true;
                        break;
                    }
                    Ok(chunk) => {
                        let (part, done, used) = match chunk.iter().position(|&b| b == b'\n') {
                            Some(i) => (&chunk[..i], true, i + 1),
                            None => (chunk, false, chunk.len()),
                        };
                        if overflow > 0 || self.buf.len() + part.len() > self.max {
                            if overflow == 0 {
                                overflow = self.buf.len() as u64;
                                self.buf.clear();
                                self.buf.shrink_to(64 * 1024);
                            }
                            overflow += part.len() as u64;
                        } else {
                            self.buf.extend_from_slice(part);
                        }
                        (used, done)
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                };
                self.inner.consume(used);
                if done {
                    break;
                }
            }
            if overflow > 0 {
                return Ok(Some(Line::TooLong(overflow)));
            }
            if self.buf.last() == Some(&b'\r') {
                self.buf.pop();
            }
            if self.buf.iter().all(|b| b.is_ascii_whitespace()) {
                if eof {
                    return Ok(None);
                }
                continue;
            }
            let line = std::mem::take(&mut self.buf);
            return Ok(Some(Line::Message(line)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_the_three_shapes() {
        assert_eq!(
            decode(br#"{"jsonrpc":"2.0","id":3,"method":"fs/read_text_file","params":{"path":"/a"}}"#).unwrap(),
            Incoming::Request { id: Id::Num(3), method: "fs/read_text_file".into(), params: json!({"path":"/a"}) }
        );
        assert_eq!(
            decode(br#"{"jsonrpc":"2.0","method":"session/update"}"#).unwrap(),
            Incoming::Notification { method: "session/update".into(), params: Value::Null }
        );
        assert_eq!(
            decode(br#"{"jsonrpc":"2.0","id":"x","result":{}}"#).unwrap(),
            Incoming::Response { id: Id::Str("x".into()), result: Ok(json!({})) }
        );
        match decode(br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"auth"}}"#).unwrap() {
            Incoming::Response { result: Err(e), .. } => assert_eq!(e.code, codes::AUTH_REQUIRED),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn refuses_bad_shapes() {
        for bad in [
            &b"[]"[..],
            b"[{\"jsonrpc\":\"2.0\",\"method\":\"x\"}]",
            b"{\"method\":\"x\"}",
            b"{\"jsonrpc\":\"2.0\",\"id\":null,\"method\":\"x\"}",
            b"{\"jsonrpc\":\"2.0\",\"id\":1.5,\"result\":1}",
            b"{\"jsonrpc\":\"2.0\",\"id\":1}",
            b"{\"jsonrpc\":\"2.0\",\"method\":7}",
            b"\xff\xfe",
            b"{",
            b"42",
        ] {
            assert!(decode(bad).is_err(), "{:?}", String::from_utf8_lossy(bad));
        }
    }

    #[test]
    fn deep_nesting_is_an_error_not_a_crash() {
        let mut s = String::new();
        for _ in 0..100_000 {
            s.push('[');
        }
        assert!(decode(s.as_bytes()).is_err());
    }

    #[test]
    fn line_reader_bounds_and_skips() {
        let mut data = Vec::new();
        data.extend_from_slice(b"short\r\n\n\n");
        data.extend(std::iter::repeat_n(b'x', 1000));
        data.extend_from_slice(b"\nafter\nlast");
        let mut r = LineReader::new(&data[..], 100);
        assert_eq!(r.next_line().unwrap(), Some(Line::Message(b"short".to_vec())));
        assert_eq!(r.next_line().unwrap(), Some(Line::TooLong(1000)));
        assert_eq!(r.next_line().unwrap(), Some(Line::Message(b"after".to_vec())));
        assert_eq!(r.next_line().unwrap(), Some(Line::Message(b"last".to_vec())));
        assert_eq!(r.next_line().unwrap(), None);
    }

    /// Deterministic fuzzing of the decoder and the line splitter: random bytes, random
    /// mutations of valid messages, random chunking. Nothing may panic.
    #[test]
    fn fuzz_decoder() {
        let seeds: [&[u8]; 6] = [
            br#"{"jsonrpc":"2.0","id":1,"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi"}}}}"#,
            br#"{"jsonrpc":"2.0","id":2,"result":{"stopReason":"end_turn"}}"#,
            br#"{"jsonrpc":"2.0","id":"a","error":{"code":-32603,"message":"x","data":[1,2]}}"#,
            br#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"t","locations":[{"path":"/x","line":4}]}}}"#,
            br#"{"jsonrpc":"2.0","id":9,"method":"terminal/create","params":{"command":"ls","args":["-l"],"env":[{"name":"A","value":"b"}]}}"#,
            b"\"\\ud800\"",
        ];
        let mut rng = crate::util::XorShift::new(0x5eed);
        for round in 0..20_000 {
            let mut msg = seeds[round % seeds.len()].to_vec();
            let n = rng.below(8);
            for _ in 0..n {
                if msg.is_empty() {
                    break;
                }
                let i = rng.below(msg.len());
                match rng.below(4) {
                    0 => msg[i] = rng.next() as u8,
                    1 => {
                        msg.remove(i);
                    }
                    2 => {
                        let alphabet = b"{}[]\":,\\0123456789eE-+.tfnul\n\r\x00\xff";
                        msg.insert(i, alphabet[rng.below(alphabet.len())])
                    }
                    _ => msg.truncate(i),
                }
            }
            let _ = decode(&msg);
            if let Incoming::Request { params, .. } | Incoming::Notification { params, .. } =
                decode(&msg).unwrap_or(Incoming::Notification { method: String::new(), params: Value::Null })
            {
                let _ = crate::protocol::SessionUpdate::parse(&params);
                let _ = crate::protocol::FsReadParams::parse(&params);
                let _ = crate::protocol::TerminalCreateParams::parse(&params);
                let _ = crate::protocol::PermissionRequest::parse(&params);
            }
            let mut r = LineReader::new(&msg[..], 64);
            while let Ok(Some(_)) = r.next_line() {}
        }
        // pure random bytes
        for _ in 0..2_000 {
            let len = rng.below(300);
            let bytes: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
            let _ = decode(&bytes);
            let mut r = LineReader::new(&bytes[..], 32);
            while let Ok(Some(_)) = r.next_line() {}
        }
    }
}

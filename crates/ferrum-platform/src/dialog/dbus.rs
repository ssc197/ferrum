//! A minimal, blocking D-Bus client: just enough for `org.freedesktop.portal.FileChooser`
//! (connect to the session bus, SASL `EXTERNAL`, `Hello`, `AddMatch`, one method call, wait
//! for the `Request::Response` signal).
//!
//! Why our own: `gdbus call` / `busctl call` return the portal's request handle but cannot
//! wait for its `Response` signal (a second `gdbus monitor` process would race the call),
//! and the D-Bus crates either link libdbus (C, a -dev package to build) or bring an async
//! executor (zbus). The wire format we need is small: the marshalling below covers
//! `y b n q i u x t d s o g a ( ) { } v`, both byte orders, bounded lengths and nesting
//! (the bus and the portal are another user process: malformed input is an error, never
//! a panic or an unbounded allocation).

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

/// Largest message we accept (the portal's answers are tiny).
const MAX_MESSAGE: usize = 4 << 20;
const MAX_DEPTH: usize = 32;

#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Byte(u8),
    Bool(bool),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    Double(f64),
    Str(String),
    Path(String),
    Sig(String),
    /// Element signature + elements.
    Array(String, Vec<Val>),
    Struct(Vec<Val>),
    DictEntry(Box<Val>, Box<Val>),
    Variant(Box<Val>),
}

impl Val {
    pub fn sig(&self) -> String {
        match self {
            Val::Byte(_) => "y".into(),
            Val::Bool(_) => "b".into(),
            Val::I16(_) => "n".into(),
            Val::U16(_) => "q".into(),
            Val::I32(_) => "i".into(),
            Val::U32(_) => "u".into(),
            Val::I64(_) => "x".into(),
            Val::U64(_) => "t".into(),
            Val::Double(_) => "d".into(),
            Val::Str(_) => "s".into(),
            Val::Path(_) => "o".into(),
            Val::Sig(_) => "g".into(),
            Val::Array(e, _) => format!("a{e}"),
            Val::Struct(v) => format!("({})", v.iter().map(Val::sig).collect::<String>()),
            Val::DictEntry(k, v) => format!("{{{}{}}}", k.sig(), v.sig()),
            Val::Variant(_) => "v".into(),
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Val::Str(s) | Val::Path(s) | Val::Sig(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_u32(&self) -> Option<u32> {
        if let Val::U32(u) = self { Some(*u) } else { None }
    }

    /// `a{sv}` lookup.
    pub fn dict_get(&self, key: &str) -> Option<&Val> {
        let Val::Array(_, items) = self else { return None };
        items.iter().find_map(|e| match e {
            Val::DictEntry(k, v) if k.as_str() == Some(key) => Some(match v.as_ref() {
                Val::Variant(inner) => inner.as_ref(),
                other => other,
            }),
            _ => None,
        })
    }
}

/// `a{sv}` from pairs.
pub fn dict(pairs: Vec<(&str, Val)>) -> Val {
    Val::Array("{sv}".into(), pairs.into_iter().map(|(k, v)| Val::DictEntry(Box::new(Val::Str(k.into())), Box::new(Val::Variant(Box::new(v))))).collect())
}

/// `ay` with a trailing NUL (portal file names / folders).
pub fn bytes_nul(b: &[u8]) -> Val {
    Val::Array("y".into(), b.iter().copied().chain(std::iter::once(0)).map(Val::Byte).collect())
}

fn align_of(c: u8) -> usize {
    match c {
        b'y' | b'g' | b'v' => 1,
        b'n' | b'q' => 2,
        b'b' | b'i' | b'u' | b's' | b'o' | b'a' => 4,
        b'x' | b't' | b'd' | b'(' | b'{' => 8,
        _ => 1,
    }
}

// ------------------------------------------------------------------ encoding (little endian)

struct Enc {
    buf: Vec<u8>,
}

impl Enc {
    fn pad(&mut self, a: usize) {
        while !self.buf.len().is_multiple_of(a) {
            self.buf.push(0);
        }
    }
    fn u32(&mut self, v: u32) {
        self.pad(4);
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn str(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.buf.extend_from_slice(s.as_bytes());
        self.buf.push(0);
    }
    fn sig(&mut self, s: &str) {
        self.buf.push(s.len() as u8);
        self.buf.extend_from_slice(s.as_bytes());
        self.buf.push(0);
    }
    fn val(&mut self, v: &Val) {
        match v {
            Val::Byte(b) => self.buf.push(*b),
            Val::Bool(b) => self.u32(u32::from(*b)),
            Val::I16(x) => {
                self.pad(2);
                self.buf.extend_from_slice(&x.to_le_bytes());
            }
            Val::U16(x) => {
                self.pad(2);
                self.buf.extend_from_slice(&x.to_le_bytes());
            }
            Val::I32(x) => {
                self.pad(4);
                self.buf.extend_from_slice(&x.to_le_bytes());
            }
            Val::U32(x) => self.u32(*x),
            Val::I64(x) => {
                self.pad(8);
                self.buf.extend_from_slice(&x.to_le_bytes());
            }
            Val::U64(x) => {
                self.pad(8);
                self.buf.extend_from_slice(&x.to_le_bytes());
            }
            Val::Double(x) => {
                self.pad(8);
                self.buf.extend_from_slice(&x.to_le_bytes());
            }
            Val::Str(s) | Val::Path(s) => self.str(s),
            Val::Sig(s) => self.sig(s),
            Val::Array(elem, items) => {
                self.pad(4);
                let len_at = self.buf.len();
                self.buf.extend_from_slice(&[0; 4]);
                self.pad(align_of(elem.as_bytes().first().copied().unwrap_or(b'y')));
                let start = self.buf.len();
                for it in items {
                    self.val(it);
                }
                let n = (self.buf.len() - start) as u32;
                self.buf[len_at..len_at + 4].copy_from_slice(&n.to_le_bytes());
            }
            Val::Struct(fields) => {
                self.pad(8);
                for f in fields {
                    self.val(f);
                }
            }
            Val::DictEntry(k, v) => {
                self.pad(8);
                self.val(k);
                self.val(v);
            }
            Val::Variant(inner) => {
                self.sig(&inner.sig());
                self.val(inner);
            }
        }
    }
}

pub const METHOD_CALL: u8 = 1;
pub const METHOD_RETURN: u8 = 2;
pub const ERROR: u8 = 3;
pub const SIGNAL: u8 = 4;

/// Encode a method call.
pub fn encode_call(serial: u32, dest: &str, path: &str, iface: &str, member: &str, body: &[Val]) -> Vec<u8> {
    let mut b = Enc { buf: Vec::new() };
    for v in body {
        b.val(v);
    }
    let sig: String = body.iter().map(Val::sig).collect();
    let mut fields = vec![
        Val::Struct(vec![Val::Byte(1), Val::Variant(Box::new(Val::Path(path.into())))]),
        Val::Struct(vec![Val::Byte(3), Val::Variant(Box::new(Val::Str(member.into())))]),
    ];
    if !iface.is_empty() {
        fields.push(Val::Struct(vec![Val::Byte(2), Val::Variant(Box::new(Val::Str(iface.into())))]));
    }
    if !dest.is_empty() {
        fields.push(Val::Struct(vec![Val::Byte(6), Val::Variant(Box::new(Val::Str(dest.into())))]));
    }
    if !sig.is_empty() {
        fields.push(Val::Struct(vec![Val::Byte(8), Val::Variant(Box::new(Val::Sig(sig)))]));
    }
    let mut h = Enc { buf: vec![b'l', METHOD_CALL, 0, 1] };
    h.buf.extend_from_slice(&(b.buf.len() as u32).to_le_bytes());
    h.buf.extend_from_slice(&serial.to_le_bytes());
    h.val(&Val::Array("(yv)".into(), fields));
    h.pad(8);
    h.buf.extend_from_slice(&b.buf);
    h.buf
}

// ------------------------------------------------------------------ decoding

struct Dec<'a> {
    b: &'a [u8],
    pos: usize,
    big: bool,
}

type R<T> = Result<T, String>;

impl<'a> Dec<'a> {
    fn pad(&mut self, a: usize) -> R<()> {
        let n = self.pos.div_ceil(a) * a;
        if n > self.b.len() {
            return Err("truncated message".into());
        }
        self.pos = n;
        Ok(())
    }
    fn take(&mut self, n: usize) -> R<&'a [u8]> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.b.len()).ok_or("truncated message")?;
        let s = &self.b[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    fn fixed<const N: usize>(&mut self) -> R<[u8; N]> {
        self.pad(N)?;
        let s = self.take(N)?;
        let mut a = [0u8; N];
        a.copy_from_slice(s);
        if self.big {
            a.reverse();
        }
        Ok(a)
    }
    fn u32(&mut self) -> R<u32> {
        Ok(u32::from_le_bytes(self.fixed::<4>()?))
    }
    fn string(&mut self) -> R<String> {
        let n = self.u32()? as usize;
        if n > MAX_MESSAGE {
            return Err("string too long".into());
        }
        let s = self.take(n)?;
        if self.take(1)? != [0] {
            return Err("string not NUL-terminated".into());
        }
        String::from_utf8(s.to_vec()).map_err(|_| "string is not UTF-8".to_string())
    }
    fn signature(&mut self) -> R<String> {
        let n = self.take(1)?[0] as usize;
        let s = self.take(n)?;
        if self.take(1)? != [0] {
            return Err("signature not NUL-terminated".into());
        }
        String::from_utf8(s.to_vec()).map_err(|_| "bad signature".to_string())
    }

    /// Decode one value of the single complete type `sig`.
    fn val(&mut self, sig: &[u8], depth: usize) -> R<Val> {
        if depth > MAX_DEPTH {
            return Err("nesting too deep".into());
        }
        let c = *sig.first().ok_or("empty signature")?;
        Ok(match c {
            b'y' => Val::Byte(self.take(1)?[0]),
            b'b' => match self.u32()? {
                0 => Val::Bool(false),
                1 => Val::Bool(true),
                _ => return Err("bad boolean".into()),
            },
            b'n' => Val::I16(i16::from_le_bytes(self.fixed::<2>()?)),
            b'q' => Val::U16(u16::from_le_bytes(self.fixed::<2>()?)),
            b'i' => Val::I32(i32::from_le_bytes(self.fixed::<4>()?)),
            b'u' => Val::U32(self.u32()?),
            b'x' => Val::I64(i64::from_le_bytes(self.fixed::<8>()?)),
            b't' => Val::U64(u64::from_le_bytes(self.fixed::<8>()?)),
            b'd' => Val::Double(f64::from_le_bytes(self.fixed::<8>()?)),
            b's' => Val::Str(self.string()?),
            b'o' => Val::Path(self.string()?),
            b'g' => Val::Sig(self.signature()?),
            b'h' => return Err("file descriptors are not supported".into()),
            b'v' => {
                let s = self.signature()?;
                if single_type_len(s.as_bytes())? != s.len() {
                    return Err("variant signature is not one type".into());
                }
                Val::Variant(Box::new(self.val(s.as_bytes(), depth + 1)?))
            }
            b'a' => {
                let elem = &sig[1..single_type_len(sig)?];
                let n = self.u32()? as usize;
                if n > MAX_MESSAGE {
                    return Err("array too long".into());
                }
                self.pad(align_of(elem[0]))?;
                let end = self.pos.checked_add(n).filter(|&e| e <= self.b.len()).ok_or("truncated array")?;
                let mut items = Vec::new();
                while self.pos < end {
                    items.push(self.val(elem, depth + 1)?);
                }
                if self.pos != end {
                    return Err("array length mismatch".into());
                }
                Val::Array(String::from_utf8_lossy(elem).into_owned(), items)
            }
            b'(' | b'{' => {
                self.pad(8)?;
                let len = single_type_len(sig)?;
                let inner = &sig[1..len - 1];
                let mut fields = Vec::new();
                let mut i = 0;
                while i < inner.len() {
                    let l = single_type_len(&inner[i..])?;
                    fields.push(self.val(&inner[i..i + l], depth + 1)?);
                    i += l;
                }
                if c == b'{' {
                    if fields.len() != 2 {
                        return Err("dict entry needs two fields".into());
                    }
                    let v = fields.pop().ok_or("dict")?;
                    let k = fields.pop().ok_or("dict")?;
                    Val::DictEntry(Box::new(k), Box::new(v))
                } else {
                    Val::Struct(fields)
                }
            }
            other => return Err(format!("unsupported type `{}`", other as char)),
        })
    }
}

/// Length of the first complete type in `sig`.
pub fn single_type_len(sig: &[u8]) -> R<usize> {
    fn go(sig: &[u8], depth: usize) -> R<usize> {
        if depth > MAX_DEPTH {
            return Err("signature nesting too deep".into());
        }
        let c = *sig.first().ok_or("incomplete signature")?;
        match c {
            b'a' => Ok(1 + go(&sig[1..], depth + 1)?),
            b'(' | b'{' => {
                let close = if c == b'(' { b')' } else { b'}' };
                let mut i = 1;
                while sig.get(i).copied() != Some(close) {
                    if i >= sig.len() {
                        return Err("unbalanced signature".into());
                    }
                    i += go(&sig[i..], depth + 1)?;
                }
                Ok(i + 1)
            }
            b'y' | b'b' | b'n' | b'q' | b'i' | b'u' | b'x' | b't' | b'd' | b's' | b'o' | b'g' | b'v' | b'h' => Ok(1),
            _ => Err(format!("bad signature character `{}`", c as char)),
        }
    }
    go(sig, 0)
}

/// Decode a body with signature `sig` (several complete types).
pub fn decode_body(body: &[u8], sig: &str, big: bool) -> R<Vec<Val>> {
    let mut d = Dec { b: body, pos: 0, big };
    let s = sig.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let l = single_type_len(&s[i..])?;
        out.push(d.val(&s[i..i + l], 0)?);
        i += l;
    }
    Ok(out)
}

/// A received message.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Msg {
    pub kind: u8,
    pub serial: u32,
    pub reply_serial: Option<u32>,
    pub path: Option<String>,
    pub interface: Option<String>,
    pub member: Option<String>,
    pub error_name: Option<String>,
    pub body: Vec<Val>,
}

/// Bytes needed for the whole message, from its first 16 bytes.
pub fn message_len(head: &[u8; 16]) -> R<usize> {
    let big = match head[0] {
        b'l' => false,
        b'B' => true,
        _ => return Err("bad byte order".into()),
    };
    let rd = |o: usize| {
        let mut a = [head[o], head[o + 1], head[o + 2], head[o + 3]];
        if big {
            a.reverse();
        }
        u32::from_le_bytes(a) as usize
    };
    let body = rd(4);
    let fields = rd(12);
    let header = (16 + fields).div_ceil(8) * 8;
    let total = header.checked_add(body).ok_or("message too large")?;
    if total > MAX_MESSAGE {
        return Err("message too large".into());
    }
    Ok(total)
}

/// Parse a complete message.
pub fn parse_message(m: &[u8]) -> R<Msg> {
    if m.len() < 16 {
        return Err("short message".into());
    }
    let big = m[0] == b'B';
    let mut d = Dec { b: m, pos: 4, big };
    let body_len = d.u32()? as usize;
    let serial = d.u32()?;
    let fields = d.val(b"a(yv)", 0)?;
    d.pad(8)?;
    let body_start = d.pos;
    if body_start + body_len != m.len() {
        return Err("body length mismatch".into());
    }
    let mut msg = Msg { kind: m[1], serial, ..Default::default() };
    let mut sig = String::new();
    if let Val::Array(_, items) = fields {
        for it in items {
            let Val::Struct(f) = it else { continue };
            let (Some(Val::Byte(code)), Some(Val::Variant(v))) = (f.first(), f.get(1)) else { continue };
            match (code, v.as_ref()) {
                (1, Val::Path(p)) => msg.path = Some(p.clone()),
                (2, Val::Str(s)) => msg.interface = Some(s.clone()),
                (3, Val::Str(s)) => msg.member = Some(s.clone()),
                (4, Val::Str(s)) => msg.error_name = Some(s.clone()),
                (5, Val::U32(u)) => msg.reply_serial = Some(*u),
                (8, Val::Sig(s)) => sig = s.clone(),
                _ => {}
            }
        }
    }
    msg.body = decode_body(&m[body_start..], &sig, big)?;
    Ok(msg)
}

// ------------------------------------------------------------------ connection

/// The session bus address (`DBUS_SESSION_BUS_ADDRESS`, else `$XDG_RUNTIME_DIR/bus`).
pub fn session_address() -> Option<String> {
    if let Ok(a) = std::env::var("DBUS_SESSION_BUS_ADDRESS")
        && !a.is_empty()
    {
        return Some(a);
    }
    let rt = std::env::var_os("XDG_RUNTIME_DIR")?;
    let p = std::path::Path::new(&rt).join("bus");
    p.exists().then(|| format!("unix:path={}", p.display()))
}

/// `unix:path=...` / `unix:abstract=...` entries of an address list, decoded.
pub fn parse_address(addr: &str) -> Vec<(bool, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in addr.split(';') {
        let Some(kv) = entry.strip_prefix("unix:") else { continue };
        for pair in kv.split(',') {
            let Some((k, v)) = pair.split_once('=') else { continue };
            let abstract_ = match k {
                "path" => false,
                "abstract" => true,
                _ => continue,
            };
            let mut b = Vec::new();
            let raw = v.as_bytes();
            let mut i = 0;
            while i < raw.len() {
                if raw[i] == b'%'
                    && let Some(x) = std::str::from_utf8(raw.get(i + 1..i + 3).unwrap_or(b"")).ok().and_then(|h| u8::from_str_radix(h, 16).ok())
                {
                    b.push(x);
                    i += 3;
                    continue;
                }
                b.push(raw[i]);
                i += 1;
            }
            out.push((abstract_, b));
        }
    }
    out
}

pub struct Conn {
    sock: UnixStream,
    serial: u32,
    pub unique: String,
    stash: std::collections::VecDeque<Msg>,
}

impl Conn {
    /// Connect to the session bus and say Hello (bounded: 5 s per step).
    pub fn session() -> io::Result<Conn> {
        let addr = session_address().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no session bus"))?;
        let mut last = io::Error::new(io::ErrorKind::NotFound, "no usable session bus address");
        for (abstract_, name) in parse_address(&addr) {
            let r = if abstract_ { connect_abstract(&name) } else { UnixStream::connect(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&name)) };
            match r {
                Ok(s) => return Conn::handshake(s),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn handshake(mut sock: UnixStream) -> io::Result<Conn> {
        sock.set_read_timeout(Some(Duration::from_secs(5)))?;
        sock.set_write_timeout(Some(Duration::from_secs(5)))?;
        // SAFETY: getuid never fails.
        let uid = unsafe { libc::getuid() };
        let hex: String = uid.to_string().bytes().map(|b| format!("{b:02x}")).collect();
        sock.write_all(format!("\0AUTH EXTERNAL {hex}\r\n").as_bytes())?;
        let line = read_line(&mut sock)?;
        if !line.starts_with("OK ") {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("D-Bus authentication refused: {line}")));
        }
        sock.write_all(b"BEGIN\r\n")?;
        let mut c = Conn { sock, serial: 0, unique: String::new(), stash: Default::default() };
        let r = c.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "Hello", &[])?;
        c.unique = r.first().and_then(Val::as_str).unwrap_or_default().to_string();
        Ok(c)
    }

    pub fn try_clone_socket(&self) -> Option<UnixStream> {
        self.sock.try_clone().ok()
    }

    /// No read timeout from now on (waiting for the user).
    pub fn wait_forever(&self) -> io::Result<()> {
        self.sock.set_read_timeout(None)
    }

    fn read_msg(&mut self) -> io::Result<Msg> {
        let mut head = [0u8; 16];
        self.sock.read_exact(&mut head)?;
        let total = message_len(&head).map_err(io::Error::other)?;
        let mut m = head.to_vec();
        m.resize(total, 0);
        self.sock.read_exact(&mut m[16..])?;
        parse_message(&m).map_err(io::Error::other)
    }

    /// Call a method and wait for its reply (signals arriving meanwhile are kept).
    pub fn call(&mut self, dest: &str, path: &str, iface: &str, member: &str, body: &[Val]) -> io::Result<Vec<Val>> {
        self.serial += 1;
        let serial = self.serial;
        self.sock.write_all(&encode_call(serial, dest, path, iface, member, body))?;
        loop {
            let m = self.read_msg()?;
            if m.reply_serial == Some(serial) && (m.kind == METHOD_RETURN || m.kind == ERROR) {
                if m.kind == ERROR {
                    let detail = m.body.first().and_then(Val::as_str).unwrap_or("").to_string();
                    return Err(io::Error::other(format!("{}: {detail}", m.error_name.unwrap_or_default())));
                }
                return Ok(m.body);
            }
            if m.kind == SIGNAL && self.stash.len() < 64 {
                self.stash.push_back(m);
            }
        }
    }

    /// The next signal (stashed first).
    pub fn next_signal(&mut self) -> io::Result<Msg> {
        if let Some(m) = self.stash.pop_front() {
            return Ok(m);
        }
        loop {
            let m = self.read_msg()?;
            if m.kind == SIGNAL {
                return Ok(m);
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn connect_abstract(name: &[u8]) -> io::Result<UnixStream> {
    use std::os::linux::net::SocketAddrExt;
    let a = std::os::unix::net::SocketAddr::from_abstract_name(name)?;
    UnixStream::connect_addr(&a)
}

#[cfg(not(target_os = "linux"))]
fn connect_abstract(_name: &[u8]) -> io::Result<UnixStream> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "abstract sockets"))
}

fn read_line(s: &mut UnixStream) -> io::Result<String> {
    let mut v = Vec::new();
    let mut b = [0u8; 1];
    while !v.ends_with(b"\r\n") {
        if v.len() > 512 {
            return Err(io::Error::other("D-Bus authentication line too long"));
        }
        s.read_exact(&mut b)?;
        v.push(b[0]);
    }
    Ok(String::from_utf8_lossy(&v[..v.len() - 2]).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures() {
        assert_eq!(single_type_len(b"a{sv}u").unwrap(), 5);
        assert_eq!(single_type_len(b"a(sa(us))").unwrap(), 9);
        assert_eq!(single_type_len(b"(yv)").unwrap(), 4);
        assert!(single_type_len(b"a").is_err());
        assert!(single_type_len(b"(ss").is_err());
        assert!(single_type_len(b"z").is_err());
        let deep = "a".repeat(100) + "y";
        assert!(single_type_len(deep.as_bytes()).is_err());
    }

    #[test]
    fn roundtrip_portal_shapes() {
        let filters = Val::Array("(sa(us))".into(), vec![Val::Struct(vec![Val::Str("Rust".into()), Val::Array("(us)".into(), vec![Val::Struct(vec![Val::U32(0), Val::Str("*.rs".into())])])])]);
        let opts = dict(vec![("handle_token", Val::Str("t1".into())), ("multiple", Val::Bool(true)), ("current_folder", bytes_nul(b"/home/me")), ("filters", filters)]);
        let body = vec![Val::Str("x11:1a".into()), Val::Str("Open File".into()), opts.clone()];
        let m = encode_call(7, "org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", "org.freedesktop.portal.FileChooser", "OpenFile", &body);
        let mut head = [0u8; 16];
        head.copy_from_slice(&m[..16]);
        assert_eq!(message_len(&head).unwrap(), m.len());
        let p = parse_message(&m).unwrap();
        assert_eq!(p.kind, METHOD_CALL);
        assert_eq!(p.serial, 7);
        assert_eq!(p.member.as_deref(), Some("OpenFile"));
        assert_eq!(p.path.as_deref(), Some("/org/freedesktop/portal/desktop"));
        assert_eq!(p.body, body);
        assert_eq!(p.body[2].dict_get("multiple"), Some(&Val::Bool(true)));
        assert!(p.body[2].dict_get("nope").is_none());
    }

    /// A `Response` signal as xdg-desktop-portal sends it (big-endian variant too).
    #[test]
    fn response_signal_both_byte_orders() {
        let results = dict(vec![("uris", Val::Array("s".into(), vec![Val::Str("file:///tmp/a%20b".into())]))]);
        let body = vec![Val::U32(0), results];
        let m = encode_call(3, "", "/org/freedesktop/portal/desktop/request/1_5/t1", "org.freedesktop.portal.Request", "Response", &body);
        let mut sig = m.clone();
        sig[1] = SIGNAL;
        let p = parse_message(&sig).unwrap();
        assert_eq!(p.kind, SIGNAL);
        assert_eq!(p.body[0].as_u32(), Some(0));
        let uris = p.body[1].dict_get("uris").unwrap();
        assert_eq!(uris, &Val::Array("s".into(), vec![Val::Str("file:///tmp/a%20b".into())]));
        // Hand-made big-endian message: body "u" = 1, header fields: path + member + sig.
        let mut be = vec![b'B', SIGNAL, 0, 1, 0, 0, 0, 4, 0, 0, 0, 9];
        let mut fields = Vec::new();
        // (yv) path "/a"
        fields.extend_from_slice(&[1, 1, b'o', 0, 0, 0, 0, 2, b'/', b'a', 0]);
        while fields.len() % 8 != 0 {
            fields.push(0);
        }
        fields.extend_from_slice(&[3, 1, b's', 0, 0, 0, 0, 8]);
        fields.extend_from_slice(b"Response\0");
        while fields.len() % 8 != 0 {
            fields.push(0);
        }
        fields.extend_from_slice(&[8, 1, b'g', 0, 1, b'u', 0]);
        be.extend_from_slice(&(fields.len() as u32).to_be_bytes());
        be.extend_from_slice(&fields);
        while be.len() % 8 != 0 {
            be.push(0);
        }
        be.extend_from_slice(&1u32.to_be_bytes());
        let p = parse_message(&be).unwrap();
        assert_eq!(p.member.as_deref(), Some("Response"));
        assert_eq!(p.path.as_deref(), Some("/a"));
        assert_eq!(p.body, vec![Val::U32(1)]);
    }

    #[test]
    fn hostile_messages_are_errors_not_panics() {
        let good = encode_call(1, "a.b", "/x", "a.b", "M", &[Val::Str("hi".into()), dict(vec![("k", Val::U32(1))])]);
        for cut in 0..good.len() {
            let _ = parse_message(&good[..cut]);
        }
        for i in 0..good.len() {
            for v in [0u8, 0xff, 0x7f, b'(', b'a'] {
                let mut m = good.clone();
                m[i] = v;
                let _ = parse_message(&m);
            }
        }
        let mut huge = [0u8; 16];
        huge[0] = b'l';
        huge[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(message_len(&huge).is_err());
        huge[0] = b'X';
        assert!(message_len(&huge).is_err());
    }

    #[test]
    fn addresses() {
        assert_eq!(parse_address("unix:path=/run/user/1000/bus"), vec![(false, b"/run/user/1000/bus".to_vec())]);
        assert_eq!(parse_address("unix:abstract=/tmp/dbus-x,guid=12;tcp:host=x"), vec![(true, b"/tmp/dbus-x".to_vec())]);
        assert_eq!(parse_address("unix:path=/tmp/a%20b"), vec![(false, b"/tmp/a b".to_vec())]);
        assert!(parse_address("tcp:host=localhost,port=1").is_empty());
    }

    /// Talks to the real session bus with harmless calls only (no portal method is
    /// called, nothing is activated, no window can open). Skipped without a bus.
    #[test]
    fn real_session_bus_harmless_calls() {
        if session_address().is_none() {
            return;
        }
        let Ok(mut c) = Conn::session() else { return };
        assert!(c.unique.starts_with(':'), "{}", c.unique);
        let r = c.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner", &[Val::Str("org.freedesktop.DBus".into())]).unwrap();
        assert_eq!(r, vec![Val::Bool(true)]);
        let names = c.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "ListNames", &[]).unwrap();
        assert!(matches!(&names[0], Val::Array(s, v) if s == "s" && !v.is_empty()));
        let e = c.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "NoSuchMethod", &[]);
        assert!(e.is_err());
    }
}

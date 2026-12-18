//! A release server for tests: plain http on 127.0.0.1, one thread per connection, with
//! faults that can be set per path. It is public so that the app's tests can use it too; the
//! editor itself never constructs one.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Flip one bit of the first byte (same length, same `Content-Length`).
    Tamper,
    /// Send only the first `n` bytes, with an honest `Content-Length` of `n`.
    Truncate(u64),
    /// Append `n` extra bytes, with a `Content-Length` that says so.
    Oversize(u64),
    /// Append `n` extra bytes and send no `Content-Length` (the body ends when the connection closes).
    OversizeNoLength(u64),
    /// Answer 302 with this `Location`.
    Redirect(String),
    /// Send the headers and half of the body, then nothing until the server is dropped.
    Stall,
    /// Answer with this status and an empty body.
    Status(u16),
    /// Promise the whole body, send `n` bytes and close.
    DropAfter(u64),
    /// Send the headers and `after` bytes, then nothing until the file `release` exists, then
    /// the rest. The file is looked for every 20 ms on the connection thread (test server only).
    HoldUntil { after: u64, release: PathBuf },
}

struct State {
    files: HashMap<String, Vec<u8>>,
    faults: HashMap<String, Fault>,
    hits: HashMap<String, usize>,
}

pub struct FakeRelease {
    addr: SocketAddr,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
}

impl FakeRelease {
    /// `files` are `(path, bytes)`, paths like `/v0.1.0/<file>`.
    pub fn start(files: Vec<(String, Vec<u8>)>) -> io::Result<FakeRelease> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let addr = listener.local_addr()?;
        let state = Arc::new(Mutex::new(State { files: files.into_iter().collect(), faults: HashMap::new(), hits: HashMap::new() }));
        let stop = Arc::new(AtomicBool::new(false));
        let (st, sp) = (state.clone(), stop.clone());
        std::thread::Builder::new().name("fake-release".into()).spawn(move || {
            for conn in listener.incoming() {
                if sp.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(conn) = conn else { continue };
                let (st, sp) = (st.clone(), sp.clone());
                let _ = std::thread::Builder::new().name("fake-release-conn".into()).spawn(move || {
                    let _ = serve(conn, &st, &sp);
                });
            }
        })?;
        Ok(FakeRelease { addr, state, stop })
    }

    /// `http://127.0.0.1:<port>`, no trailing slash.
    pub fn origin(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn set_fault(&self, path: &str, f: Option<Fault>) {
        let mut s = self.state.lock().unwrap();
        match f {
            Some(f) => s.faults.insert(path.to_string(), f),
            None => s.faults.remove(path),
        };
    }

    /// How many requests for `path` have arrived.
    pub fn hits(&self, path: &str) -> usize {
        self.state.lock().unwrap().hits.get(path).copied().unwrap_or(0)
    }
}

impl Drop for FakeRelease {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop so that it sees the flag.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(500));
    }
}

fn read_request_path(conn: &mut TcpStream) -> io::Result<String> {
    let mut buf = Vec::new();
    let mut one = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = conn.read(&mut one)?;
        if n == 0 || buf.len() > 64 * 1024 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf.extend_from_slice(&one[..n]);
    }
    let text = String::from_utf8_lossy(&buf);
    let line = text.lines().next().unwrap_or("");
    line.split_whitespace().nth(1).map(str::to_string).ok_or_else(|| io::ErrorKind::InvalidData.into())
}

fn head(status: u16, extra: &str, length: Option<u64>) -> String {
    let reason = match status {
        200 => "OK",
        302 => "Found",
        404 => "Not Found",
        _ => "Status",
    };
    let len = length.map(|l| format!("Content-Length: {l}\r\n")).unwrap_or_default();
    format!("HTTP/1.1 {status} {reason}\r\n{len}{extra}Connection: close\r\n\r\n")
}

fn sleep_until_stopped(stop: &AtomicBool) {
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn serve(mut conn: TcpStream, st: &Mutex<State>, stop: &AtomicBool) -> io::Result<()> {
    let path = read_request_path(&mut conn)?;
    let (body, fault) = {
        let mut s = st.lock().unwrap();
        *s.hits.entry(path.clone()).or_insert(0) += 1;
        (s.files.get(&path).cloned(), s.faults.get(&path).cloned())
    };
    match fault {
        Some(Fault::Redirect(to)) => {
            conn.write_all(head(302, &format!("Location: {to}\r\n"), Some(0)).as_bytes())?;
            return finish(conn);
        }
        Some(Fault::Status(n)) => {
            conn.write_all(head(n, "", Some(0)).as_bytes())?;
            return finish(conn);
        }
        _ => {}
    }
    let Some(mut body) = body else {
        conn.write_all(head(404, "", Some(0)).as_bytes())?;
        return finish(conn);
    };
    let full = body.len() as u64;
    match fault {
        Some(Fault::Tamper) => {
            if let Some(b) = body.first_mut() {
                *b ^= 1;
            }
            send_all(&mut conn, &body, Some(full))?;
        }
        Some(Fault::Truncate(n)) => {
            body.truncate(n as usize);
            send_all(&mut conn, &body, Some(body.len() as u64))?;
        }
        Some(Fault::Oversize(n)) => {
            body.extend(std::iter::repeat_n(0xA5u8, n as usize));
            send_all(&mut conn, &body, Some(body.len() as u64))?;
        }
        Some(Fault::OversizeNoLength(n)) => {
            body.extend(std::iter::repeat_n(0xA5u8, n as usize));
            send_all(&mut conn, &body, None)?;
        }
        Some(Fault::Stall) => {
            conn.write_all(head(200, "", Some(full)).as_bytes())?;
            conn.write_all(&body[..body.len() / 2])?;
            conn.flush()?;
            sleep_until_stopped(stop);
            return Ok(());
        }
        Some(Fault::DropAfter(n)) => {
            conn.write_all(head(200, "", Some(full)).as_bytes())?;
            conn.write_all(&body[..(n as usize).min(body.len())])?;
        }
        Some(Fault::HoldUntil { after, release }) => {
            let cut = (after as usize).min(body.len());
            conn.write_all(head(200, "", Some(full)).as_bytes())?;
            conn.write_all(&body[..cut])?;
            conn.flush()?;
            while !release.exists() {
                if stop.load(Ordering::SeqCst) {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            conn.write_all(&body[cut..])?;
        }
        _ => send_all(&mut conn, &body, Some(full))?,
    }
    finish(conn)
}

fn send_all(conn: &mut TcpStream, body: &[u8], length: Option<u64>) -> io::Result<()> {
    conn.write_all(head(200, "", length).as_bytes())?;
    conn.write_all(body)
}

fn finish(mut conn: TcpStream) -> io::Result<()> {
    conn.flush()?;
    conn.shutdown(Shutdown::Write)
}

/// A several-file language server for tests: the archive of `files` (`(path, bytes)`, as the
/// release scripts would build it) and the entry that names it, its size, its SHA-256 and the
/// digest of its files.
pub fn tree_server(server: &str, platform: &str, version: &str, files: &[(&str, &[u8])]) -> (crate::manifest::Entry, Vec<u8>) {
    use crate::hash::Sha256;
    let sha = |data: &[u8]| {
        let mut h = Sha256::new();
        h.update(data);
        h.finish()
    };
    let entries: Vec<ferrum_unpack::fixture::Entry> = files.iter().map(|(path, data)| ferrum_unpack::fixture::file(path, data)).collect();
    let archive = ferrum_unpack::fixture::tar_gz(&entries);
    let tree = sha(ferrum_unpack::fixture::listing_text(&entries, &sha).as_bytes());
    let entry = crate::manifest::Entry {
        id: format!("lsp-{server}-{platform}"),
        file: format!("ferrum-lsp-{server}-{version}-{platform}.tar.gz"),
        size: archive.len() as u64,
        sha256: sha(&archive),
        tree: Some(tree),
    };
    (entry, archive)
}

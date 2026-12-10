//! A tiny TCP pipe for Ferrum's integration tests (not shipped functionality): what the fake
//! `ssh` of `tests/remote_fakes` runs for the collaboration transport's `-W` and `-R`,
//! standing in for sshd's forwarding on this machine.
//!
//! * `ferrum-fake-netcat connect <host:port>`: connect, then copy stdin to the socket and the
//!   socket to stdout until either side ends (ssh `-W`).
//! * `ferrum-fake-netcat rforward <host:port>`: listen on `127.0.0.1:0`, print ssh's line
//!   "Allocated port <n> for remote forward to <host:port>" on stderr, then forward every
//!   connection to `<host:port>` until killed (ssh `-N -R 127.0.0.1:0:<host:port>`).

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};

fn copy(mut from: impl Read, mut to: impl Write) {
    let mut buf = [0u8; 64 * 1024];
    while let Ok(n) = from.read(&mut buf) {
        if n == 0 || to.write_all(&buf[..n]).is_err() || to.flush().is_err() {
            break;
        }
    }
}

fn pipe(a: TcpStream, b: TcpStream) {
    let (a2, b2) = (a.try_clone().expect("clone"), b.try_clone().expect("clone"));
    let t = std::thread::spawn(move || {
        copy(&a2, &b2);
        let _ = b2.shutdown(Shutdown::Write);
    });
    copy(&b, &a);
    let _ = a.shutdown(Shutdown::Write);
    let _ = t.join();
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match (args.first().map(String::as_str), args.get(1)) {
        (Some("connect"), Some(addr)) => {
            let s = match TcpStream::connect(addr) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("channel 0: open failed: connect failed: {e}");
                    std::process::exit(255);
                }
            };
            let s2 = s.try_clone().expect("clone");
            std::thread::spawn(move || {
                copy(std::io::stdin().lock(), &s2);
                let _ = s2.shutdown(Shutdown::Write);
            });
            copy(&s, std::io::stdout().lock());
        }
        (Some("rforward"), Some(target)) => {
            let l = TcpListener::bind("127.0.0.1:0").expect("bind");
            let port = l.local_addr().expect("addr").port();
            eprintln!("Allocated port {port} for remote forward to {target}");
            for c in l.incoming().flatten() {
                let target = target.clone();
                std::thread::spawn(move || {
                    if let Ok(t) = TcpStream::connect(&target) {
                        pipe(c, t);
                    }
                });
            }
        }
        _ => {
            eprintln!("usage: ferrum-fake-netcat connect <host:port> | rforward <host:port>");
            std::process::exit(2);
        }
    }
}

//! The fake HTTP server as a program, for manual checks and other crates' tests
//! Prints the origin on the first line, then serves until stdin
//! closes.
//!
//! Usage: `fake_http [--tls CERT.pem KEY.pem] [--script SCRIPT.json]`
//! (the script: `{"faults": {"<project>": {"status": 409}}, "keys": {...}, "other_origin": "..."}`)

use std::io::Read;
use std::path::PathBuf;

use ferrum_connections::fake_http::{FakeServer, Script};

fn main() {
    let mut args = std::env::args().skip(1);
    let mut tls: Option<(PathBuf, PathBuf)> = None;
    let mut script = Script::default();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--tls" => match (args.next(), args.next()) {
                (Some(c), Some(k)) => tls = Some((c.into(), k.into())),
                _ => fail("--tls needs CERT.pem KEY.pem"),
            },
            "--script" => {
                let Some(p) = args.next() else { fail("--script needs a file") };
                let text = std::fs::read_to_string(&p).unwrap_or_else(|e| fail(&format!("{p}: {e}")));
                script = serde_json::from_str(&text).unwrap_or_else(|e| fail(&format!("{p}: {e}")));
            }
            _ => fail(&format!("unknown argument {a}")),
        }
    }
    let server = match tls {
        Some((c, k)) => FakeServer::start_tls(script, &c, &k),
        None => FakeServer::start(script),
    }
    .unwrap_or_else(|e| fail(&e.to_string()));
    println!("{}", server.origin());
    let mut sink = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut sink);
}

fn fail(msg: &str) -> ! {
    eprintln!("fake_http: {msg}");
    std::process::exit(2)
}

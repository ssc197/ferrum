//! The `http` steps of the fake agents (`fake_claude`, `fake_codex`): one real HTTP/1.1 request to the local Vault address in this process's OWN
//! `FERRUM_VAULT_URL`, `127.0.0.1` only. Included by both with `#[path]`; the answer never
//! holds the address.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

use serde_json::{Value, json};

/// `(127.0.0.1:<port>, /k/<token>)` of `FERRUM_VAULT_URL`.
fn address() -> Result<(SocketAddr, String, String), &'static str> {
    let v = std::env::var("FERRUM_VAULT_URL").map_err(|_| "no variable")?;
    let rest = v.strip_prefix("http://").ok_or("refused")?;
    let slash = rest.find('/').ok_or("refused")?;
    let (hostport, path) = rest.split_at(slash);
    let (host, port) = hostport.split_once(':').ok_or("refused")?;
    let port: u16 = port.parse().map_err(|_| "refused")?;
    if host != "127.0.0.1" || port == 0 {
        return Err("refused");
    }
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    Ok((addr, hostport.to_string(), path.to_string()))
}

fn request(r: &Value, hostport: &str, base: &str) -> Vec<u8> {
    let method = r.get("method").and_then(Value::as_str).unwrap_or("GET");
    let path = r.get("path").and_then(Value::as_str).unwrap_or("");
    let body = r.get("body").and_then(Value::as_str);
    let mut head = format!("{method} {base}{path} HTTP/1.1\r\nHost: {hostport}\r\n");
    let mut has_length = false;
    for h in r.get("headers").and_then(Value::as_array).into_iter().flatten() {
        let (Some(k), Some(v)) = (h.get(0).and_then(Value::as_str), h.get(1).and_then(Value::as_str)) else { continue };
        has_length |= k.eq_ignore_ascii_case("content-length");
        // `{TOKEN}` in a value: this process's own token (a model sending its address's token
        // as a bearer)
        let v = v.replace("{TOKEN}", base.rsplit('/').next().unwrap_or(""));
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(b) = body
        && !has_length
    {
        head.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    head.push_str("\r\n");
    let mut bytes = head.into_bytes();
    bytes.extend_from_slice(body.unwrap_or("").as_bytes());
    bytes
}

/// Status, headers and body of what the server sent (`None`: no status line).
fn parse(raw: &[u8]) -> Option<Value> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&raw[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let status: u16 = lines.next()?.strip_prefix("HTTP/1.1 ")?.get(..3)?.parse().ok()?;
    let headers: Vec<Value> = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| json!([k.trim(), v.trim()])).collect();
    let mut body = &raw[end + 4..];
    let length = headers.iter().find(|h| h[0].as_str().is_some_and(|k| k.eq_ignore_ascii_case("content-length"))).and_then(|h| h[1].as_str()?.parse::<usize>().ok());
    if let Some(n) = length {
        body = &body[..n.min(body.len())];
    }
    Some(json!({ "status": status, "headers": headers, "body": String::from_utf8_lossy(body) }))
}

pub fn step(s: &Value) -> Value {
    let (addr, hostport, base) = match address() {
        Ok(a) => a,
        Err(e) => return json!({ "error": e }),
    };
    let r = s.get("http").cloned().unwrap_or(json!({}));
    let bytes = match s.get("http_raw").and_then(Value::as_str) {
        Some(raw) => raw.replace("{URLPATH}", &base).replace("{HOSTPORT}", &hostport).into_bytes(),
        None => request(&r, &hostport, &base),
    };
    let Ok(mut c) = TcpStream::connect_timeout(&addr, Duration::from_secs(5)) else { return json!({ "error": "refused" }) };
    if c.write_all(&bytes).and_then(|_| c.flush()).is_err() {
        return json!({ "error": "closed" });
    }
    if let Some(ms) = s.get("http_close_after_ms").and_then(Value::as_u64) {
        let ms = ms.clamp(1, 60_000);
        let _ = c.set_read_timeout(Some(Duration::from_millis(ms)));
        let _ = c.read(&mut [0u8; 1]);
        let _ = c.shutdown(std::net::Shutdown::Both);
        return json!({ "closed_after_ms": ms });
    }
    let wait = r.get("read_timeout_ms").and_then(Value::as_u64).unwrap_or(30_000).clamp(1, 600_000);
    let _ = c.set_read_timeout(Some(Duration::from_millis(wait)));
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match c.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() > 8 << 20 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    parse(&raw).unwrap_or_else(|| json!({ "error": "closed" }))
}

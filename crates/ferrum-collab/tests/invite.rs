//! The invite link: round trip, every malformed field refused,
//! the secret never shown by `Debug`.

use ferrum_collab::invite::{HostAddr, Invite, InviteError};
use ferrum_collab::keys::{Secret, SessionId};
use std::net::{Ipv4Addr, Ipv6Addr};

fn sample() -> Invite {
    Invite {
        session: SessionId([0x5a; 16]),
        secret: Secret::from_bytes([0xc3; 32]),
        port: 47123,
        addrs: vec![
            HostAddr::V4(Ipv4Addr::new(100, 101, 102, 103)),
            HostAddr::V4(Ipv4Addr::new(192, 168, 1, 7)),
            HostAddr::V6("fd7a:115c:a1e0::1".parse().unwrap()),
            HostAddr::Dns("box.tail1234.ts.net".into()),
        ],
        ssh: Some("me@build-box".into()),
        name: "proj é/日本 & x=y".into(),
    }
}

#[test]
fn round_trip() {
    let i = sample();
    let link = i.to_link();
    assert!(link.starts_with("ferrum://collab/join?v=1&s="), "{link}");
    let back = Invite::parse(&link).unwrap();
    assert_eq!(back, i);
    assert_eq!(back.secret.expose(), &[0xc3; 32]);
    // Field encodings: 26 chars of base32, 43 of base64url.
    let s = field(&link, "s");
    assert_eq!(s.len(), 26);
    assert!(s.bytes().all(|c| c.is_ascii_lowercase() || (b'2'..=b'7').contains(&c)));
    let k = field(&link, "k");
    assert_eq!(k.len(), 43);
    // No ssh, no name, one address.
    let mut j = sample();
    j.ssh = None;
    j.name = String::new();
    j.addrs.truncate(1);
    assert_eq!(Invite::parse(&j.to_link()).unwrap(), j);
    // Random values.
    for _ in 0..200 {
        let mut r = sample();
        r.session = SessionId::generate();
        r.secret = Secret::generate();
        assert_eq!(Invite::parse(&r.to_link()).unwrap(), r);
    }
}

fn field<'a>(link: &'a str, name: &str) -> &'a str {
    let q = link.split_once('?').unwrap().1;
    q.split('&').find_map(|kv| kv.strip_prefix(&format!("{name}="))).unwrap()
}

#[test]
fn whitespace_and_angle_brackets_and_nothing_else() {
    let link = sample().to_link();
    for ok in [format!("  {link}\n"), format!("<{link}>"), format!(" \t<{link}> \r\n")] {
        assert_eq!(Invite::parse(&ok).unwrap(), sample(), "{ok}");
    }
    for bad in [format!("x{link}"), format!("{link} x"), format!("<{link}"), format!("\"{link}\""), format!("<<{link}>>")] {
        assert!(Invite::parse(&bad).is_err(), "{bad}");
    }
    // Unknown fields are ignored.
    assert_eq!(Invite::parse(&format!("{link}&future=1&z")).unwrap(), sample());
}

/// Replace (or with `None`, remove) every occurrence of field `name`.
fn with(name: &str, value: Option<&str>) -> String {
    let link = sample().to_link();
    let (head, q) = link.split_once('?').unwrap();
    let mut parts: Vec<String> = Vec::new();
    let mut done = false;
    for kv in q.split('&') {
        if kv.starts_with(&format!("{name}=")) {
            if let (Some(v), false) = (value, done) {
                parts.push(format!("{name}={v}"));
            }
            done = true;
        } else {
            parts.push(kv.to_string());
        }
    }
    if !done && let Some(v) = value {
        parts.push(format!("{name}={v}"));
    }
    format!("{head}?{}", parts.join("&"))
}

#[test]
fn every_malformed_field_is_refused() {
    let s = field(&sample().to_link(), "s").to_string();
    let k = field(&sample().to_link(), "k").to_string();
    let not_link = |l: &str| matches!(Invite::parse(l), Err(InviteError::Invalid(_)));
    // Version.
    assert!(matches!(Invite::parse(&with("v", Some("2"))), Err(InviteError::NeedsNewer)));
    for v in [None, Some("0"), Some(""), Some("01"), Some("1x"), Some("+1"), Some("99999999999999999999")] {
        assert!(not_link(&with("v", v)), "v={v:?}");
    }
    // Session id.
    let mut upper = s.clone();
    upper.make_ascii_uppercase();
    let mut noncanon = s.clone();
    noncanon.pop();
    noncanon.push('z'); // the last char's two low bits must be zero
    for v in [None, Some(""), Some(&s[1..]), Some(&format!("{s}a")[..]), Some(&upper[..]), Some(&noncanon[..]), Some(&format!("{}1", &s[1..])[..]), Some(&format!("{}=", &s[1..])[..])] {
        assert!(not_link(&with("s", v)), "s={v:?}");
    }
    // Secret.
    let mut knc = k.clone();
    knc.pop();
    knc.push('B'); // low bits set
    for v in [None, Some(""), Some(&k[1..]), Some(&format!("{k}A")[..]), Some(&knc[..]), Some(&format!("{}+", &k[1..])[..]), Some(&format!("{}/", &k[1..])[..]), Some(&format!("{}=", &k[1..])[..])] {
        assert!(not_link(&with("k", v)), "k={v:?}");
    }
    // Port.
    for v in [None, Some("0"), Some("65536"), Some(""), Some("-1"), Some("+80"), Some("80a"), Some("0080")] {
        assert!(not_link(&with("p", v)), "p={v:?}");
    }
    // Addresses.
    for v in [
        "127.0.0.1",
        "169.254.1.1",
        "0.0.0.0",
        "224.0.0.1",
        "[::1]",
        "[fe80::1]",
        "::1",
        "[fd7a:115c:a1e0::1",
        "1.2.3",
        "1.2.3.4.5",
        "256.1.1.1",
        "a_b.example",
        "-x.example",
        "x..example",
        "",
        "%00",
        "a b",
    ] {
        assert!(not_link(&with("a", Some(v))), "a={v:?}");
    }
    let long = format!("{}.com", "a".repeat(250));
    assert!(not_link(&with("a", Some(&long))));
    // At most 8 addresses.
    let base = sample().to_link();
    let nine = format!("{base}{}", "&a=10.0.0.1".repeat(6));
    assert!(not_link(&nine));
    let eight = format!("{base}{}", "&a=10.0.0.1".repeat(4));
    assert_eq!(Invite::parse(&eight).unwrap().addrs.len(), 8);
    // No address and no ssh: nothing to connect to.
    let mut lone = sample();
    lone.addrs.clear();
    assert!(Invite::parse(&lone.to_link()).is_ok());
    lone.ssh = None;
    assert!(not_link(&lone.to_link()));
    // ssh destination.
    for v in ["-oProxyCommand=x", "a@b@c", "%2Dx", "a%20b", "", "x;y", "%zz"] {
        assert!(not_link(&with("ssh", Some(v))), "ssh={v:?}");
    }
    // Name.
    assert!(not_link(&with("n", Some(&"x".repeat(65)))));
    assert!(Invite::parse(&with("n", Some(&"%C3%A9".repeat(64)))).is_ok());
    assert!(not_link(&with("n", Some(&"%C3%A9".repeat(65)))));
    assert!(not_link(&with("n", Some("é"))), "raw non-ASCII");
    assert!(not_link(&with("n", Some("%0A"))), "control character");
    for v in ["%ff", "%e9", "%4", "%", "%gg"] {
        assert!(not_link(&with("n", Some(v))), "n={v:?}");
    }
    // Duplicated single fields.
    for f in ["v", "s", "k", "p", "ssh", "n"] {
        let l = sample().to_link();
        let dup = format!("{l}&{f}={}", field(&l, f));
        assert!(not_link(&dup), "duplicate {f}");
    }
    // Scheme, host and path.
    let l = sample().to_link();
    for bad in [l.replacen("ferrum://", "http://", 1), l.replacen("collab/join", "collab/joins", 1), l.replacen("?", "", 1), l.replacen("ferrum://collab", "ferrum://other", 1), String::new(), "ferrum://collab/join".into()] {
        assert!(Invite::parse(&bad).is_err(), "{bad}");
    }
}

#[test]
fn the_secret_never_shows() {
    let i = sample();
    let link = i.to_link();
    let k = field(&link, "k").to_string();
    let dbg = format!("{i:?} {:#?}", i);
    assert!(!dbg.contains(&k), "{dbg}");
    assert!(dbg.contains("<redacted>"), "{dbg}");
    assert!(!dbg.contains("195"), "the secret's bytes (0xc3 = 195) appear: {dbg}");
    // The error of a bad link names the field, never its value.
    let bad = with("k", Some("not!a!secret!but!a!value!that!must!not!leak"));
    let e = Invite::parse(&bad).unwrap_err();
    assert!(!format!("{e} {e:?}").contains("must!not!leak"));
    assert_eq!(e.to_string(), "This is not a collaboration session link.");
    assert_eq!(InviteError::NeedsNewer.to_string(), "This link needs a newer Ferrum.");
}

#[test]
fn hostile_inputs_never_panic() {
    let link = sample().to_link();
    let mut x = 0x1234_5678_9abc_def0u64;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    for _ in 0..50_000 {
        let mut b = link.clone().into_bytes();
        for _ in 0..1 + next() % 4 {
            let i = (next() % b.len() as u64) as usize;
            match next() % 3 {
                0 => b[i] = next() as u8,
                1 => {
                    b.remove(i);
                }
                _ => b.insert(i, b"%&=?<>[]:.@ \x00\xff"[(next() % 14) as usize]),
            }
        }
        let s = String::from_utf8_lossy(&b);
        let _ = Invite::parse(&s);
    }
    let _ = Ipv6Addr::LOCALHOST;
}

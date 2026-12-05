//! Every form of every secret is masked. The expected encodings are
//! computed here independently of the masker's own `forms`.

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use ferrum_vault::engine::mask::{MaskItem, Masker, sent_items};

const SECRET: &str = "sk-lf/ab+cd=\"q\\x é<1>&";
const TOKEN: &str = "tok_8f3a9c2e1d";

fn masker() -> Masker {
    Masker::new(vec![
        MaskItem::new("loremapi/catalog/stage#secret_key", SECRET.as_bytes()),
        MaskItem::new("mcp:github", TOKEN.as_bytes()),
        MaskItem::new("short#x", b"abc"),
    ])
}

fn hex(b: &[u8], upper: bool) -> String {
    b.iter().map(|x| if upper { format!("{x:02X}") } else { format!("{x:02x}") }).collect()
}

fn pct(b: &[u8], upper: bool, plus: bool) -> String {
    let mut o = String::new();
    for &x in b {
        if x.is_ascii_alphanumeric() || b"-._~".contains(&x) {
            o.push(x as char);
        } else if plus && x == b' ' {
            o.push('+');
        } else if upper {
            o.push_str(&format!("%{x:02X}"));
        } else {
            o.push_str(&format!("%{x:02x}"));
        }
    }
    o
}

/// The base64 characters that depend on `s` alone when `k` bytes precede it.
fn core(engine: &impl base64::Engine, s: &[u8], k: usize) -> String {
    let mut v = vec![0x55u8; k];
    v.extend_from_slice(s);
    let enc = engine.encode(&v);
    let start = (8 * k).div_ceil(6);
    let end = 8 * (k + s.len()) / 6;
    enc[start..end].to_string()
}

fn every_form(s: &[u8]) -> Vec<String> {
    let mut f = vec![String::from_utf8(s.to_vec()).unwrap()];
    for e in [&STANDARD, &URL_SAFE] {
        f.push(e.encode(s));
    }
    for e in [&STANDARD_NO_PAD, &URL_SAFE_NO_PAD] {
        f.push(e.encode(s));
        for k in 0..3 {
            f.push(core(e, s, k));
        }
    }
    for (u, p) in [(true, false), (false, false), (true, true), (false, true)] {
        f.push(pct(s, u, p));
    }
    f.push(hex(s, false));
    f.push(hex(s, true));
    let st = std::str::from_utf8(s).unwrap();
    let json = serde_json::to_string(st).unwrap();
    f.push(json[1..json.len() - 1].to_string());
    f
}

#[test]
fn every_listed_form_is_masked() {
    let m = masker();
    for form in every_form(SECRET.as_bytes()).into_iter().chain(every_form(TOKEN.as_bytes())) {
        let text = format!("before {form} after");
        let (out, n) = m.mask_text(&text);
        assert!(n >= 1, "{form:?} not masked: {out}");
        assert!(!out.contains(&form), "{form:?} still in {out}");
        assert!(out.starts_with("before ") && out.ends_with(" after"), "{out}");
    }
}

#[test]
fn labels_and_count() {
    let m = masker();
    let (out, n) = m.mask_text(&format!("a={SECRET} b={TOKEN} c={}", STANDARD.encode(TOKEN)));
    assert_eq!(n, 3);
    assert_eq!(
        out,
        "a=[masked:loremapi/catalog/stage#secret_key] b=[masked:mcp:github] c=[masked:mcp:github]"
    );
    // Values under 8 bytes are not secrets.
    assert_eq!(m.mask_text("abc abc").1, 0);
}

#[test]
fn json_escapes() {
    let m = masker();
    // serde_json's form, the `\/` form, `\u` for non-ASCII (both cases), and HTML-safe
    // escapes as Go's encoder writes them.
    let forms = [
        r#"sk-lf/ab+cd=\"q\\x é<1>&"#,
        r#"sk-lf\/ab+cd=\"q\\x é<1>&"#,
        r#"sk-lf/ab+cd=\"q\\x é<1>&"#,
        r#"sk-lf/ab+cd=\"q\\x é<1>&"#,
        r#"sk-lf/ab+cd=\"q\\x é<1>&"#,
        r#"sk-lf\/ab+cd=\"q\\x é<1>&"#,
    ];
    for f in forms {
        let (out, n) = m.mask_text(&format!("{{\"k\":\"{f}\"}}"));
        assert_eq!(n, 1, "{f}: {out}");
        assert!(!out.contains("sk-lf"), "{out}");
    }
}

#[test]
fn basic_pair() {
    let user = "pk-ex-0123456789";
    let pass = "sk-ex-abcdefghij";
    let m = Masker::new(vec![
        MaskItem::new("l/c/s#public_key", user.as_bytes()),
        MaskItem::new("l/c/s#secret_key", pass.as_bytes()),
        MaskItem::new("l/c/s#public_key:secret_key", format!("{user}:{pass}").as_bytes()),
    ]);
    let header = format!("Authorization: Basic {}", STANDARD.encode(format!("{user}:{pass}")));
    let (out, n) = m.mask_text(&header);
    assert_eq!(n, 1);
    assert_eq!(out, "Authorization: Basic [masked:l/c/s#public_key:secret_key]");
    // Inside a larger base64 text at every alignment.
    for pre in ["", "x", "xy", "xyz"] {
        let enc = STANDARD.encode(format!("{pre}{user}:{pass}tail"));
        let (out, n) = m.mask_text(&enc);
        assert!(n >= 1, "{pre:?}: {out}");
        for k in 0..3 {
            assert!(!out.contains(&core(&STANDARD_NO_PAD, format!("{user}:{pass}").as_bytes(), k)) || k != pre.len() % 3);
        }
    }
}

/// The credential header value as sent, `Basic <base64(user:pass)>`, is masked one encoding
/// step away (base64 / base64url at every alignment and whole, hex, percent, JSON), whole and
/// without its scheme word: two steps from the keys, which the pair's own forms do not reach.
/// The masker gets the sent credential ([`sent_items`]); the plain header keeps its scheme word.
#[test]
fn a_sent_header_value_is_masked_one_encoding_step_away() {
    let user = "pk-ex-0123456789";
    let pass = "sk-ex-abcdefghij+/";
    let pair = format!("{user}:{pass}");
    let scheme_less = STANDARD.encode(&pair);
    let basic = format!("Basic {scheme_less}");
    let label = "l/c/s#public_key:secret_key";
    let mut items = vec![MaskItem::new(label, pair.as_bytes())];
    items.extend(sent_items(label, basic.as_bytes()));
    let m = Masker::new(items);
    for v in [&basic, &scheme_less] {
        for form in every_form(v.as_bytes()) {
            let (out, n) = m.mask_text(&format!("before {form} after"));
            assert!(n >= 1, "a form {} bytes long of a {}-byte sent value is not masked", form.len(), v.len());
            assert!(!out.contains(&form), "a form {} bytes long survived", form.len());
        }
        // inside a larger encoded text, at each alignment
        for pre in ["", "x", "xy"] {
            for e in [&STANDARD, &URL_SAFE] {
                let (out, n) = m.mask_text(&e.encode(format!("{pre}{v}tail")));
                assert!(n >= 1, "{pre:?}");
                assert!(!out.contains(&core(e, v.as_bytes(), pre.len())), "{pre:?}");
            }
        }
    }
    assert_eq!(m.mask_text(&format!("Authorization: {basic}")).0, format!("Authorization: Basic [masked:{label}]"));
    // the credential after the scheme word; the whole value when there is none; none when
    // under the minimum length
    assert_eq!(Masker::new(sent_items("x#y", b"Basic abcdefgh")).find(b"abcdefgh"), Some("x#y"));
    assert_eq!(Masker::new(sent_items("x#y", b"abcdefghijkl")).find(b"abcdefghijkl"), Some("x#y"));
    assert_eq!(Masker::new(sent_items("x#y", b"Basic abcdefg")).values(), 0, "7 bytes: no secret");
    assert!(sent_items("x#y", b"Basic ").is_empty());
    // ordinary text stays
    assert_eq!(m.mask_text("Basic auth and Bearer tokens").1, 0);
}

#[test]
fn find_names_the_secret() {
    let m = masker();
    assert_eq!(m.find(b"nothing here"), None);
    assert_eq!(m.find(hex(TOKEN.as_bytes(), true).as_bytes()), Some("mcp:github"));
    assert_eq!(m.find(pct(SECRET.as_bytes(), false, true).as_bytes()), Some("loremapi/catalog/stage#secret_key"));
    assert_eq!(Masker::empty().find(SECRET.as_bytes()), None);
    assert_eq!(Masker::empty().mask_text(SECRET), (SECRET.to_string(), 0));
}

#[test]
fn debug_prints_no_value() {
    let m = masker();
    let d = format!("{m:?} {:?}", MaskItem::new("x#y", TOKEN.as_bytes()));
    assert!(!d.contains(TOKEN) && !d.contains("8f3a"), "{d}");
}

/// Property: a secret embedded in random text under each encoding never survives.
#[test]
fn random_embedding_never_survives() {
    let mut seed: u64 = 0x2545_F491_4F6C_DD1D;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let alphabet = b"abcXYZ019 -_.~/+=%\"\\{}:,";
    for round in 0..3000 {
        // A random secret of 8..40 printable bytes.
        let len = 8 + (next() % 33) as usize;
        let secret: Vec<u8> = (0..len).map(|_| b'!' + (next() % 94) as u8).collect();
        let m = Masker::new(vec![MaskItem::new("r#s", &secret)]);
        let mut rnd = |n: usize| -> Vec<u8> { (0..n).map(|_| alphabet[(next() % alphabet.len() as u64) as usize]).collect() };
        let pre = rnd((round % 7) as usize);
        let post = rnd((round % 5) as usize);
        let mut whole = pre.clone();
        whole.extend_from_slice(&secret);
        whole.extend_from_slice(&post);
        let st = String::from_utf8(secret.clone()).unwrap();
        let json = serde_json::to_string(&st).unwrap();
        let k = pre.len() % 3;
        let candidates: Vec<(String, String)> = vec![
            (String::from_utf8(whole.clone()).unwrap(), st.clone()),
            (STANDARD.encode(&whole), core(&STANDARD_NO_PAD, &secret, k)),
            (URL_SAFE_NO_PAD.encode(&whole), core(&URL_SAFE_NO_PAD, &secret, k)),
            (pct(&whole, next() % 2 == 0, next() % 2 == 0), pct(&secret, true, false)),
            (hex(&whole, next() % 2 == 0), hex(&secret, false)),
            (serde_json::to_string(&String::from_utf8(whole.clone()).unwrap()).unwrap(), json[1..json.len() - 1].to_string()),
        ];
        for (i, (text, core_form)) in candidates.iter().enumerate() {
            let (out, n) = m.mask_text(text);
            assert!(n >= 1, "round {round} enc {i}: {text:?} -> {out:?}");
            let lower = out.to_ascii_lowercase();
            assert!(!out.contains(core_form.as_str()), "round {round} enc {i}: {out:?} still has {core_form:?}");
            if i == 3 || i == 4 {
                assert!(!lower.contains(&core_form.to_ascii_lowercase()), "round {round} enc {i}: {out:?}");
            }
        }
    }
}

/// Hex and percent forms are matched whatever the case of each
/// hex digit (`%2f` next to `%2F`, `aB` hex), as some encoders write them.
#[test]
fn mixed_case_hex_and_percent_are_masked() {
    let m = masker();
    let mixed = |s: String| -> String { s.chars().enumerate().map(|(i, c)| if i % 2 == 0 { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() }).collect() };
    for secret in [SECRET, TOKEN] {
        for form in [mixed(hex(secret.as_bytes(), false)), mixed(pct(secret.as_bytes(), false, false)), mixed(pct(secret.as_bytes(), true, true))] {
            let text = format!("before {form} after");
            let (out, n) = m.mask_text(&text);
            assert!(n >= 1 && !out.contains(&form), "{form:?} not masked: {out}");
            assert!(out.starts_with("before ") && out.ends_with(" after"), "{out}");
        }
    }
    // ordinary text that only resembles nothing stays
    let (out, n) = m.mask_text("Before AND after: no key here, 0123456789abcdef.");
    assert_eq!((out.as_str(), n), ("Before AND after: no key here, 0123456789abcdef.", 0));
}

/// Percent-encoding that leaves some reserved bytes as they are.
fn pct_keep(b: &[u8], keep: &[u8]) -> String {
    let mut o = String::new();
    for &x in b {
        if x.is_ascii_alphanumeric() || b"-._~".contains(&x) || keep.contains(&x) {
            o.push(x as char);
        } else {
            o.push_str(&format!("%{x:02X}"));
        }
    }
    o
}

/// The percent forms of encoders that leave bytes unescaped:
/// `/` (Python's `quote`), `!'()*` (JavaScript's `encodeURIComponent`), the path-segment set
/// `!$&'()*+,;=:@`, and `encodeURI`'s reserved set.
#[test]
fn percent_forms_that_keep_reserved_bytes_are_masked() {
    let m = masker();
    let secret = "sk-lf/ab+cd=(q)!*'x;y,z?w:v@u&t$s#r é";
    let m2 = Masker::new(vec![MaskItem::new("r#s", secret.as_bytes())]);
    for keep in [&b"/"[..], b"!'()*", b"!$&'()*+,;=:@", b"!'()*;,/?:@&=+$#"] {
        for (mm, s) in [(&m, SECRET), (&m2, secret)] {
            let form = pct_keep(s.as_bytes(), keep);
            let text = format!("x={form}&y=1");
            let (out, n) = mm.mask_text(&text);
            assert!(n >= 1 && !out.contains(&form), "{form:?} not masked: {out}");
            assert!(out.starts_with("x=") && out.ends_with("&y=1"), "{out}");
        }
    }
}

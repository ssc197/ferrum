//! The URL rules as tables: base URLs, placeholders, agent paths,
//! queries, and the parse-back check.

use std::collections::BTreeMap;

use ferrum_vault::engine::url::{
    build, check_path, encode_component, encode_query, parse_back, parse_base, substitute, UrlError,
};
use serde_json::json;

fn base(s: &str) -> ferrum_vault::engine::url::Base {
    parse_base(s, false).unwrap_or_else(|e| panic!("{s}: {e:?}"))
}

#[test]
fn base_urls_accepted() {
    // (text, allow_http, origin, prefix)
    let ok: &[(&str, bool, &str, &str)] = &[
        ("https://api.example.com", false, "https://api.example.com", ""),
        ("https://api.example.com/", false, "https://api.example.com", ""),
        ("https://api.example.com/v1", false, "https://api.example.com", "/v1"),
        ("https://api.example.com/v1/", false, "https://api.example.com", "/v1"),
        ("https://api.example.com/api/public", false, "https://api.example.com", "/api/public"),
        ("https://API.Example.COM/v1", false, "https://api.example.com", "/v1"),
        ("HTTPS://api.example.com", false, "https://api.example.com", ""),
        ("https://api.example.com:8443/v1", false, "https://api.example.com:8443", "/v1"),
        ("https://api.example.com:443/v1", false, "https://api.example.com", "/v1"),
        ("https://10.0.0.5/api", false, "https://10.0.0.5", "/api"),
        ("https://[2001:db8::1]:9000/x", false, "https://[2001:db8::1]:9000", "/x"),
        ("https://bücher.example/api", false, "https://xn--bcher-kva.example", "/api"),
        ("http://localhost:8080/api", false, "http://localhost:8080", "/api"),
        ("http://127.0.0.1:3000", false, "http://127.0.0.1:3000", ""),
        ("http://127.1.2.3/x", false, "http://127.1.2.3", "/x"),
        ("http://[::1]:3000/x", false, "http://[::1]:3000", "/x"),
        ("http://intranet.example/api", true, "http://intranet.example", "/api"),
        ("https://h.example/a-b_c~d/e.f", false, "https://h.example", "/a-b_c~d/e.f"),
    ];
    for (text, allow_http, origin, prefix) in ok {
        let b = parse_base(text, *allow_http).unwrap_or_else(|e| panic!("{text}: {e:?}"));
        assert_eq!(b.origin(), *origin, "{text}");
        assert_eq!(b.prefix(), *prefix, "{text}");
    }
}

#[test]
fn base_urls_refused() {
    let bad: &[(&str, bool)] = &[
        ("", false),
        ("api.example.com", false),
        ("https:api.example.com", false),
        ("https:/api.example.com", false),
        ("ftp://api.example.com", false),
        ("file:///etc/passwd", false),
        ("http://api.example.com", false),
        ("http://10.0.0.5/api", false),
        ("http://localhost.evil.example", false),
        ("https://user@api.example.com", false),
        ("https://user:pass@api.example.com", false),
        ("https://@api.example.com", false),
        ("https://api.example.com?x=1", false),
        ("https://api.example.com/v1?", false),
        ("https://api.example.com/#frag", false),
        ("https://api.example.com/v1/../admin", false),
        ("https://api.example.com/v1/./x", false),
        ("https://api.example.com/v1//x", false),
        ("https://api.example.com/v1%2Fx", false),
        ("https://api.example.com/v%41", false),
        ("https://api.example.com\\v1", false),
        ("https://api.example.com/v1\\x", false),
        ("https://api.example.com/v 1", false),
        ("https://api.example.com/v1\n", false),
        ("https://api.example.com/vé", false),
        ("https:///v1", false),
        ("https://", false),
        ("https://api.example.com/{project}", false),
        (" https://api.example.com", false),
    ];
    for (text, allow_http) in bad {
        assert!(
            matches!(parse_base(text, *allow_http), Err(UrlError::BadBase(_))),
            "{text:?} should be refused, got {:?}",
            parse_base(text, *allow_http)
        );
    }
}

#[test]
fn placeholders() {
    let mut vars = BTreeMap::new();
    vars.insert("region".to_string(), "eu".to_string());
    vars.insert("bad".to_string(), "Evil.com/".to_string());
    vars.insert("dots".to_string(), "..".to_string());
    let ok: &[(&str, Option<&str>, &str, &str)] = &[
        ("https://{env}.orders.example/api", None, "stage", "https://stage.orders.example/api"),
        ("https://api.example.com/{project}/{env}", Some("catalog"), "tst", "https://api.example.com/catalog/tst"),
        ("https://{region}.example.com", None, "prod", "https://eu.example.com"),
        ("https://x.example/{project}", Some("a.b-c"), "prod", "https://x.example/a.b-c"),
    ];
    for (text, project, env, want) in ok {
        let got = substitute(text, *project, env, &vars).unwrap_or_else(|e| panic!("{text}: {e:?}"));
        assert_eq!(got, *want);
        parse_base(&got, false).unwrap();
    }
    let bad: &[(&str, Option<&str>, &str)] = &[
        ("https://{unknown}.example", None, "stage"),
        ("https://{bad}.example", None, "stage"),
        ("https://x.example/{dots}", None, "stage"),
        ("https://x.example/{project}", None, "stage"),
        ("https://x.example/{project}", Some("Upper"), "stage"),
        ("https://x.example/{project}", Some("a/b"), "stage"),
        ("https://x.example/{project}", Some("a@b"), "stage"),
        ("https://x.example/{env", None, "stage"),
        ("https://x.example/env}", None, "stage"),
        ("{env}://x.example", None, "https"),
        ("http{env}://x.example", None, "s"),
    ];
    for (text, project, env) in bad {
        assert!(substitute(text, *project, env, &vars).is_err(), "{text} with {project:?}/{env} should fail");
    }
}

#[test]
fn paths_accepted() {
    let ok = [
        "/",
        "/api/public/v2/prompts",
        "/api/public/v2/prompts/",
        "/a-b_c.d~e",
        "/v1/items/42",
        "/!$&'()*+,;=:@",
        "/users/%20name",
        "/x/%41%42",
        "/x/%e2%82%ac",
        "/x/%C3%A9",
        "/a.b/..c/c..",
        "/@evil.example",
        "/:8080/x",
        "/x/%2a",
    ];
    for p in ok {
        check_path(p, false).unwrap_or_else(|e| panic!("{p}: {e:?}"));
    }
}

#[test]
fn paths_refused() {
    let bad: &[&str] = &[
        "",
        "api/x",
        "x",
        "//evil.example/x",
        "/a//b",
        "/a/./b",
        "/a/../b",
        "/..",
        "/.",
        "/a/..",
        "/a?b=1",
        "/a#frag",
        "/a\\b",
        "\\\\evil.example\\x",
        "/a b",
        "/a\tb",
        "/a\nb",
        "/a\rb",
        "/a\0b",
        "/a\u{7f}b",
        "/é",
        "/a\"b",
        "/a<b",
        "/a>b",
        "/a`b",
        "/a{b}",
        "/a|b",
        "/a^b",
        "/a[b]",
        "/%2F",
        "/a%2fb",
        "/a%5Cb",
        "/a%5cb",
        "/%2e%2e/x",
        "/%2E",
        "/a%00",
        "/a%1f",
        "/a%7F",
        "/a%25",
        "/a%252F",
        "/a%",
        "/a%4",
        "/a%zz",
        "/a%g0",
        "https://evil.example/x",
        "http://evil.example",
        "/https://evil.example",
    ];
    // The last one is a legal path (it stays under the base); everything else is refused.
    for p in &bad[..bad.len() - 1] {
        assert!(matches!(check_path(p, false), Err(UrlError::BadPath(_))), "{p:?} should be refused");
    }
    // "/https://evil.example" has an empty segment ("//").
    assert!(check_path(bad[bad.len() - 1], false).is_err());
    let long = format!("/{}", "a".repeat(2047));
    check_path(&long, false).unwrap();
    let too_long = format!("/{}", "a".repeat(2048));
    assert!(check_path(&too_long, false).is_err());
}

#[test]
fn encoded_slash_switch() {
    assert!(check_path("/prompts/folder%2Fname", false).is_err());
    check_path("/prompts/folder%2Fname", true).unwrap();
    check_path("/prompts/folder%2fname", true).unwrap();
    // Nothing else changes.
    for p in ["/a%5Cb", "/a%2e", "/a%25", "/a%00", "/a//b", "/a/../b"] {
        assert!(check_path(p, true).is_err(), "{p}");
    }
}

#[test]
fn query_encoding() {
    let q = json!({"limit": 10, "name": "a b/c?d=e&f#g", "flag": true, "tags": ["x", "y z"], "f": 1.5});
    let got = encode_query(q.as_object().unwrap(), None).unwrap();
    assert_eq!(got, "f=1.5&flag=true&limit=10&name=a%20b%2Fc%3Fd%3De%26f%23g&tags=x&tags=y%20z");
    assert_eq!(encode_query(json!({}).as_object().unwrap(), None).unwrap(), "");
    assert_eq!(encode_component("é~-._"), "%C3%A9~-._");
    // Refused: nested values, null, the auth parameter in any case, too many members.
    for q in [json!({"a": {"b": 1}}), json!({"a": null}), json!({"a": [[1]]}), json!({"a": [{"b": 1}]}), json!({"": "x"})] {
        assert!(matches!(encode_query(q.as_object().unwrap(), None), Err(UrlError::BadRequest(_))), "{q}");
    }
    let q = json!({"API_KEY": "x"});
    assert!(encode_query(q.as_object().unwrap(), Some("api_key")).is_err());
    let mut many = serde_json::Map::new();
    for i in 0..65 {
        many.insert(format!("k{i}"), json!(i));
    }
    assert!(encode_query(&many, None).is_err());
    many.remove("k64");
    encode_query(&many, None).unwrap();
    let arr: Vec<_> = (0..65).collect();
    assert!(encode_query(json!({"a": arr}).as_object().unwrap(), None).is_err());
}

#[test]
fn build_concatenates() {
    let b = base("https://api.example.com/api/public");
    assert_eq!(
        build(&b, "/v2/prompts", "limit=5", false).unwrap(),
        "https://api.example.com/api/public/v2/prompts?limit=5"
    );
    assert_eq!(build(&b, "/", "", false).unwrap(), "https://api.example.com/api/public/");
    let root = base("https://api.example.com:8443");
    assert_eq!(build(&root, "/x", "", false).unwrap(), "https://api.example.com:8443/x");
    // The tricks: whatever the path, the host is the base's or the call is refused.
    let tricks = [
        "//evil.example/x",
        "/@evil.example",
        "/..%2F..%2Fadmin",
        "/%2e%2e/admin",
        "/x/../../admin",
        "\\evil.example",
        "/x?y=1",
        "/x#y",
        "https://evil.example/",
        "/:@evil.example",
        "/x%2F..%2F..",
    ];
    for p in tricks {
        match build(&b, p, "", false) {
            Ok(u) => {
                let parsed = url::Url::parse(&u).unwrap();
                assert_eq!(parsed.host_str(), Some("api.example.com"), "{p} -> {u}");
                assert!(parsed.path().starts_with("/api/public/"), "{p} -> {u}");
            }
            Err(e) => assert!(matches!(e, UrlError::BadPath(_)), "{p}: {e:?}"),
        }
    }
}

#[test]
fn parse_back_catches_differences() {
    let b = base("https://api.example.com/api");
    parse_back(&b, "https://api.example.com/api/x").unwrap();
    parse_back(&b, "https://api.example.com/api/x?y=1").unwrap();
    for u in [
        "https://evil.example/api/x",
        "http://api.example.com/api/x",
        "https://api.example.com:444/api/x",
        "https://api.example.com/apix",
        "https://api.example.com/api",
        "https://api.example.com/other/x",
        "https://u@api.example.com/api/x",
        "https://api.example.com/api/x#f",
        "https://api.example.com/api/../x",
        "not a url",
    ] {
        assert!(matches!(parse_back(&b, u), Err(UrlError::BadPath(_))), "{u}");
    }
}

/// Property: random paths over a hostile alphabet. Every path the rule accepts builds a URL
/// whose host, port and scheme are the base's and whose path is under the prefix.
#[test]
fn random_paths_never_leave_the_base() {
    let b = base("https://api.example.com:8443/base");
    let alphabet: &[&str] = &[
        "/", "/", "a", "Z", "0", ".", "..", "%", "%2F", "%2e", "%5C", "%41", "@", ":", "?", "#", "\\", " ", "//",
        "evil.example", "~", "-", "_", "!", "$", "&", "'", "(", ")", "*", "+", ",", ";", "=", "%25", "%00", "é", "\t",
        "http:", "https://", "[", "]",
    ];
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut accepted = 0;
    for _ in 0..20_000 {
        let n = 1 + (next() % 12) as usize;
        let mut p = String::new();
        if next() % 4 != 0 {
            p.push('/');
        }
        for _ in 0..n {
            p.push_str(alphabet[(next() % alphabet.len() as u64) as usize]);
        }
        for slash in [false, true] {
            if let Ok(u) = build(&b, &p, "a=1", slash) {
                accepted += 1;
                let parsed = url::Url::parse(&u).unwrap();
                assert_eq!(parsed.scheme(), "https", "{p:?}");
                assert_eq!(parsed.host_str(), Some("api.example.com"), "{p:?}");
                assert_eq!(parsed.port(), Some(8443), "{p:?}");
                assert!(parsed.path().starts_with("/base/"), "{p:?} -> {}", parsed.path());
                assert_eq!(parsed.query(), Some("a=1"), "{p:?}");
                assert_eq!(parsed.fragment(), None, "{p:?}");
            }
        }
    }
    assert!(accepted > 1000, "the generator should produce legal paths too ({accepted})");
}

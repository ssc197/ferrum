//! A key's path rules, as the matcher decides them: which patterns may be saved, how an
//! `allow` rule matches (narrowly) and how an `ask` or `block` rule matches (widely), and that
//! the strongest matching decision wins whatever the order of the list. A path spelled in
//! another way than the user wrote it never lands on `allow`.

use ferrum_vault::engine::path_rules::{MAX_PATTERN, MAX_RULES, PathRule, Then, Verdict, allowed, check_rule, check_rules, is_plain, matches_narrowly, matches_widely, read_runs, verdict};
use ferrum_vault::engine::url::check_path;
use ferrum_vault::model::Template;
use serde_json::{Value, json};

/// The rules' answer for a request whose method alone says whether it reads.
fn decide(rules: &[PathRule], method: &str, path: &str, any_method: bool) -> Verdict {
    verdict(rules, method, path, matches!(method, "GET" | "HEAD"), any_method)
}

fn allow(path: &str) -> PathRule {
    PathRule::new("GET", path, Then::Allow)
}

fn ask(path: &str) -> PathRule {
    PathRule::new("GET", path, Then::Ask)
}

fn block(path: &str) -> PathRule {
    PathRule::new("*", path, Then::Block)
}

fn get(rules: &[PathRule], path: &str) -> Verdict {
    decide(rules, "GET", path, false)
}

// ---------------------------------------------------------------- what may be saved

#[test]
fn a_rule_names_a_method_a_pattern_and_a_decision() {
    for m in ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "*"] {
        for then in [Then::Allow, Then::Ask, Then::Block] {
            assert_eq!(check_rule(&PathRule::new(m, "/customers/*", then.clone())), Ok(()), "{m} {then:?}");
        }
    }
    for m in ["", "get", "Get", "OPTIONS", "TRACE", "CONNECT", "**", "GET ", "GET,POST"] {
        assert!(check_rule(&PathRule::new(m, "/a", Then::Allow)).is_err(), "method {m:?}");
    }
    assert!(check_rule(&PathRule::new("GET", "/a", Then::Other("deny".into()))).is_err(), "a decision Ferrum does not know");
}

#[test]
fn a_pattern_is_literal_segments_stars_and_a_last_double_star() {
    for p in ["/", "/a", "/a/", "/a/b", "/*", "/a/*", "/*/b", "/a/*/b/*", "/**", "/a/**", "/a/*/**", "/v1.2/x-y_z~", "/a%20b", "/a%2Fb", "/a;v=1", "/a:b@c", "/A/B"] {
        assert_eq!(check_rule(&allow(p)), Ok(()), "{p}");
    }
    let refused = [
        "", "a", "a/b", "*", "//", "/a//b", "/a/./b", "/a/../b", "/..", "/.", // not a path
        "/a*", "/*a", "/a*b", "/a/b*", "/***", "/a/***", "/a/*x/b", // a star inside a segment
        "/**/a", "/a/**/b", "/**/", "/a/**/", "/**/**", // ** anywhere but last
        "/a b", "/a?x=1", "/a#b", "/a\\b", "/a\u{e9}", "/a\tb", "/a{id}", "/a|b", "/a\"b", // not path characters
        "/a%", "/a%2", "/a%zz", "/a%2e", "/a%2E%2E", "/a%25", "/a%5C", "/a%00", "/a%0a", "/a%7f", // escapes a path may not carry
    ];
    for p in refused {
        assert!(check_rule(&allow(p)).is_err(), "{p:?} is not a pattern");
        assert!(check_rule(&block(p)).is_err(), "{p:?} is not a pattern");
    }
}

#[test]
fn a_literal_segment_follows_the_rules_of_a_request_path() {
    // every pattern without a star is a path a request could carry (with the encoded slash on)
    for p in ["/a", "/a/", "/a%20b", "/a%2Fb/c", "/a;v=1", "/-._~!$&'()+,;=:@"] {
        assert_eq!(check_rule(&allow(p)).is_ok(), check_path(p, true).is_ok(), "{p}");
        assert!(check_rule(&allow(p)).is_ok(), "{p}");
    }
}

#[test]
fn the_list_and_each_pattern_have_a_limit() {
    let many = |n: usize| -> Vec<PathRule> { (0..n).map(|i| allow(&format!("/r{i}"))).collect() };
    assert_eq!(check_rules(&many(MAX_RULES)), Ok(()));
    assert!(check_rules(&many(MAX_RULES + 1)).is_err());
    let long = |n: usize| format!("/{}", "a".repeat(n - 1));
    assert_eq!(check_rule(&allow(&long(MAX_PATTERN))), Ok(()));
    assert!(check_rule(&allow(&long(MAX_PATTERN + 1))).is_err());
    assert_eq!((MAX_RULES, MAX_PATTERN), (64, 512));
    // one bad rule refuses the list
    let mut v = many(3);
    v.push(allow("/a*b"));
    assert!(check_rules(&v).is_err());
}

#[test]
fn an_error_never_repeats_the_pattern() {
    for p in ["/zq7canary*", "/zq7canary/**/x", "zq7canary", "/zq7canary%zz"] {
        let e = check_rule(&allow(p)).unwrap_err();
        assert!(!e.contains("zq7canary"), "{e}");
    }
    assert!(!check_rule(&PathRule::new("zq7canary", "/a", Then::Allow)).unwrap_err().contains("zq7canary"));
}

// ---------------------------------------------------------------- how the file holds them

#[test]
fn a_rule_is_three_members_and_keeps_what_it_does_not_know() {
    let r: PathRule = serde_json::from_value(json!({"method": "GET", "path": "/customers/*", "then": "allow"})).unwrap();
    assert_eq!(r, allow("/customers/*"));
    assert_eq!(serde_json::to_value(&r).unwrap(), json!({"method": "GET", "path": "/customers/*", "then": "allow"}));
    for (text, then) in [("allow", Then::Allow), ("ask", Then::Ask), ("block", Then::Block)] {
        assert_eq!(serde_json::to_value(&then).unwrap(), json!(text));
        assert_eq!(serde_json::from_value::<Then>(json!(text)).unwrap(), then);
    }
    // a decision or a member of another version is kept as written, and the rule is not applied
    let v = json!({"method": "GET", "path": "/a", "then": "deny", "query": {"x": "1"}});
    let r: PathRule = serde_json::from_value(v.clone()).unwrap();
    assert_eq!(r.then, Then::Other("deny".into()));
    assert_eq!(serde_json::to_value(&r).unwrap(), v);
    assert!(check_rule(&r).is_err());
    let known: PathRule = serde_json::from_value(json!({"method": "GET", "path": "/a", "then": "allow", "query": {"x": "1"}})).unwrap();
    assert!(check_rule(&known).is_err(), "a member Ferrum cannot follow may narrow the rule");
    assert_eq!(get(&[known], "/a"), Verdict::NoMatch);
}

fn template(extra: Value) -> Value {
    let mut t = json!({
        "name": "orders", "description": "", "base_url": "https://api.example.com/v1", "has_projects": false,
        "environments": [{"name": "default", "reads": "allow"}], "auth": {"scheme": "bearer", "token": "token"},
        "methods": ["GET", "HEAD", "POST"], "read_posts": [], "fixed_headers": {}, "agent_headers": [],
    });
    for (k, v) in extra.as_object().unwrap() {
        t[k] = v.clone();
    }
    t
}

#[test]
fn a_template_without_rules_is_written_as_before() {
    let t: Template = serde_json::from_value(template(json!({}))).unwrap();
    assert!(t.path_rules.is_empty());
    let out = serde_json::to_value(&t).unwrap();
    assert!(out.get("path_rules").is_none(), "no member for a key without rules: {out}");
    // and one with rules holds them in order
    let rules = json!([{"method": "GET", "path": "/a/*", "then": "allow"}, {"method": "*", "path": "/a/keys", "then": "block"}]);
    let t: Template = serde_json::from_value(template(json!({"path_rules": rules}))).unwrap();
    assert_eq!(t.path_rules, vec![allow("/a/*"), block("/a/keys")]);
    assert_eq!(serde_json::to_value(&t).unwrap()["path_rules"], rules);
    assert_eq!(t.validate(), Ok(()));
}

#[test]
fn a_template_with_a_rule_that_is_not_one_is_refused() {
    for rules in [
        json!([{"method": "GET", "path": "/a*", "then": "allow"}]),
        json!([{"method": "FETCH", "path": "/a", "then": "allow"}]),
        json!([{"method": "GET", "path": "/a", "then": "sometimes"}]),
        json!([{"method": "GET", "path": "/a", "then": "allow", "unless": "x"}]),
        Value::Array((0..65).map(|i| json!({"method": "GET", "path": format!("/r{i}"), "then": "allow"})).collect()),
    ] {
        let t: Template = serde_json::from_value(template(json!({"path_rules": rules}))).unwrap();
        assert!(t.validate().is_err(), "{rules}");
    }
}

// ---------------------------------------------------------------- an allow rule matches narrowly

#[test]
fn a_wildcard_of_an_allow_rule_stands_for_a_plain_segment_only() {
    for s in ["7", "abc", "A-b_c.d", "v1.2", ".hidden", "a.", "0123456789abcdef", "x".repeat(2000).as_str()] {
        assert!(is_plain(s), "{s}");
        assert!(matches_narrowly("/customers/*", &format!("/customers/{s}")), "{s}");
    }
    for s in ["", ".", "..", "...", "a%20b", "%61", "7%2Fkeys", "a;x=1", "a~", "a!", "a$", "a&b", "a'", "(a)", "*", "**", "a*", "a+b", "a,b", "a=b", "a:b", "a@b", "\u{e9}"] {
        assert!(!is_plain(s), "{s:?}");
        assert!(!matches_narrowly("/customers/*", &format!("/customers/{s}")), "{s:?}");
        assert!(!matches_narrowly("/customers/**", &format!("/customers/{s}")), "{s:?}");
        assert!(!matches_narrowly("/customers/**", &format!("/customers/a/{s}")), "{s:?}");
        assert!(!matches_narrowly("/customers/**", &format!("/customers/{s}/a")), "{s:?}");
    }
}

#[test]
fn an_allow_rule_matches_its_own_spelling_only() {
    let cases: [(&str, &[&str], &[&str]); 8] = [
        ("/customers", &["/customers"], &["/customers/", "/Customers", "/customers/7", "/customer", "/customers.json", "/customers;a", "/%63ustomers", "/", "/customers/7/8"]),
        ("/customers/", &["/customers/"], &["/customers", "/customers/7", "/customers//"]),
        ("/customers/*", &["/customers/7", "/customers/abc.json"], &["/customers", "/customers/", "/customers/7/", "/customers/7/keys", "/CUSTOMERS/7", "/customers/7%2Fkeys", "/customers/*", "/customers/**"]),
        ("/customers/*/orders", &["/customers/7/orders"], &["/customers/7/orders/", "/customers/7/Orders", "/customers//orders", "/customers/7/8/orders", "/customers/7/orders/9"]),
        ("/v1/**", &["/v1/a", "/v1/a/b", "/v1/a/b/c.json"], &["/v1", "/v1/", "/v1/a/", "/V1/a", "/v1/a/b%20c", "/v1/a;x/b", "/v2/a", "/v1/*", "/v1/**"]),
        ("/**", &["/a", "/a/b"], &["/", "/a/", "/a/b%2Fc", "/a/~b"]),
        ("/", &["/"], &["/a", "//"]),
        ("/a%20b/*", &["/a%20b/7"], &["/a b/7", "/a%20B/7", "/a%20b/7%20"]),
    ];
    for (pattern, yes, no) in cases {
        assert_eq!(check_rule(&allow(pattern)), Ok(()), "{pattern}");
        for p in yes {
            assert!(matches_narrowly(pattern, p), "{pattern} allows {p}");
            assert_eq!(get(&[allow(pattern)], p), Verdict::Allow, "{pattern} {p}");
        }
        for p in no {
            assert!(!matches_narrowly(pattern, p), "{pattern} does not allow {p}");
            assert_eq!(get(&[allow(pattern)], p), Verdict::NoMatch, "{pattern} {p}");
        }
    }
}

#[test]
fn an_allow_rule_is_for_its_own_method() {
    let rules = [allow("/a")];
    assert_eq!(decide(&rules, "GET", "/a", false), Verdict::Allow);
    for m in ["HEAD", "POST", "PUT", "PATCH", "DELETE", "get"] {
        assert_eq!(decide(&rules, m, "/a", false), Verdict::NoMatch, "{m}");
    }
    let any = [PathRule::new("*", "/a", Then::Allow)];
    for m in ["GET", "HEAD", "POST"] {
        assert_eq!(decide(&any, m, "/a", false), Verdict::Allow, "{m}");
    }
}

// ---------------------------------------------------------------- ask and block match widely

/// Other ways to spell the last segment `export` of `/reports/export`.
const EXPORT_SPELLINGS: [&str; 22] = [
    "/reports/export",
    "/reports/export/",
    "/reports/Export",
    "/reports/EXPORT",
    "/Reports/export",
    "/reports/%65xport",
    "/reports/%45xport",
    "/reports/e%78port",
    "/reports/export.json",
    "/reports/export.csv.gz",
    "/reports/export.",
    "/reports/export%20",
    "/reports/export%22x",
    "/reports/export%3Bx=1",
    "/reports/export%3f",
    "/reports/export;x=1",
    "/reports/export;",
    "/reports;v=1/export",
    "/reports/EXPORT.JSON;x/",
    "/reports/export%2F",
    "/reports/export%2f",
    "/%72eports/expor%74",
];

#[test]
fn an_ask_or_block_rule_matches_every_spelling_of_its_path() {
    for p in EXPORT_SPELLINGS {
        assert!(check_path(p, true).is_ok(), "{p} is a path a request may carry");
        assert!(matches_widely("/reports/export", p), "{p}");
        assert!(matches_widely("/reports/*", p), "{p}");
        assert!(matches_widely("/reports/**", p), "{p}");
        assert!(matches_widely("/**", p), "{p}");
        assert!(matches_widely("/REPORTS/Export", p), "a pattern is folded like the path: {p}");
    }
    for p in ["/reports/exports", "/reports/export2", "/reports/exportold", "/reports/exporter.json", "/reports/x/export", "/reports", "/export"] {
        assert!(!matches_widely("/reports/export", p), "another path: {p}");
    }
}

#[test]
fn a_double_star_of_an_ask_or_block_rule_covers_its_own_path_too() {
    for p in ["/v1/admin", "/v1/admin/", "/v1/Admin", "/v1/admin/users", "/v1/admin/users/7/keys", "/v1/admin.json", "/v1/admin;x/users", "/v1/admin%2Fusers", "/v1/%61dmin/x"] {
        assert!(matches_widely("/v1/admin/**", p), "{p}");
    }
    for p in ["/v1", "/v1/administrators", "/v2/admin", "/v1/x/admin"] {
        assert!(!matches_widely("/v1/admin/**", p), "{p}");
    }
    assert!(matches_widely("/**", "/"), "everything");
}

#[test]
fn an_ask_or_block_rule_covers_everything_under_its_path() {
    for p in ["/reports/export/2024", "/reports/export/2024/q1.csv", "/reports/export/", "/reports/export.json/x", "/reports/EXPORT/x", "/reports/export;v=1/x/y", "/reports/%65xport/x", "/reports/export%2F2024", "/reports/export%20/x"] {
        assert!(matches_widely("/reports/export", p), "{p}");
        assert!(matches_widely("/reports/export/", p), "a pattern spelled with a trailing slash: {p}");
        assert!(matches_widely("/reports/*", p), "{p}");
        assert!(matches_widely("/reports", p), "{p}");
    }
    // the rule's last segment ends where the path's does: a sibling is another path
    for p in ["/reports/exports", "/reports/exportx", "/reports/exports/2024", "/reports/exportold/x", "/reports", "/report/export/x", "/x/reports/export"] {
        assert!(!matches_widely("/reports/export", p), "{p}");
    }
    assert!(matches_widely("/admin", "/admin/users/7"));
    assert!(matches_widely("/", "/anything/at/all"), "the root covers every path");
    // a pattern that ends in ** is as it was
    assert!(matches_widely("/v1/admin/**", "/v1/admin") && matches_widely("/v1/admin/**", "/v1/admin/x/y") && !matches_widely("/v1/admin/**", "/v1/adminx"));
    // an allow rule covers its own path and nothing under it
    for p in ["/reports/export/2024", "/reports/export/", "/reports/export.json"] {
        assert!(!matches_narrowly("/reports/export", p), "{p}");
    }
    let rules = [allow("/reports/**"), ask("/reports/export")];
    assert_eq!(get(&rules, "/reports/export/2024"), Verdict::Ask);
    assert_eq!(get(&rules, "/reports/export.json/x"), Verdict::Ask);
    assert_eq!(get(&rules, "/reports/exports"), Verdict::Allow);
    assert_eq!(get(&rules, "/reports/exportx/2024"), Verdict::Allow);
    let rules = [allow("/reports/**"), PathRule::new("GET", "/reports/export", Then::Block), allow("/reports/exports")];
    assert_eq!(get(&rules, "/reports/export/2024"), Verdict::Block);
    assert_eq!(get(&rules, "/reports/exports"), Verdict::Allow, "an allow on another literal still works");
}

#[test]
fn a_literal_of_an_ask_or_block_rule_covers_lenient_spellings_of_it() {
    // the literal, then anything that is not a letter or a digit
    for p in ["/reports/export.json", "/reports/export-x", "/reports/export_0", "/reports/export%20", "/reports/export~", "/reports/export!x", "/reports/export:1", "/reports/EXPORT-old"] {
        assert!(matches_widely("/reports/export", p), "{p}");
    }
    for p in ["/reports/exports", "/reports/exportx", "/reports/export2", "/reports/expor", "/reports/xexport"] {
        assert!(!matches_widely("/reports/export", p), "{p}");
    }
    // a number is the same number with zeros in front, and with anything but a digit behind
    for p in ["/users/1", "/users/01", "/users/0001", "/users/1-x", "/users/1abc", "/users/1_0", "/users/1e0", "/users/1.0", "/users/%31", "/users/0%31"] {
        assert!(matches_widely("/users/1", p), "{p}");
        assert!(matches_widely("/users/01", p), "a literal with zeros in front: {p}");
    }
    for p in ["/users/10", "/users/12", "/users/21", "/users/011", "/users/2", "/users/0x1", "/users/a1", "/users/0", "/users/x"] {
        assert!(!matches_widely("/users/1", p), "{p}");
    }
    for p in ["/n/0", "/n/00", "/n/0abc", "/n/0-1"] {
        assert!(matches_widely("/n/0", p), "{p}");
    }
    for p in ["/n/01", "/n/10", "/n/1", "/n/a0"] {
        assert!(!matches_widely("/n/0", p), "{p}");
    }
    let rules = [allow("/users/*"), block("/users/1")];
    for p in ["/users/01", "/users/0001", "/users/1-x", "/users/1abc", "/users/1_0", "/users/1e0"] {
        assert_eq!(get(&rules, p), Verdict::Block, "{p}");
    }
    assert_eq!(get(&rules, "/users/10"), Verdict::Allow);
    assert_eq!(get(&rules, "/users/2"), Verdict::Allow);
    let rules = [allow("/accounts/**"), ask("/accounts/42/keys")];
    assert_eq!(get(&rules, "/accounts/042/keys"), Verdict::Ask);
    assert_eq!(get(&rules, "/accounts/42-a/keys"), Verdict::Ask);
    assert_eq!(get(&rules, "/accounts/420/keys"), Verdict::Allow);
    // an allow rule is for the segment as written
    for p in ["/users/01", "/users/1-x", "/users/1abc"] {
        assert!(!matches_narrowly("/users/1", p), "{p}");
    }
}

#[test]
fn a_literal_with_an_extension_covers_its_stem_in_any_format() {
    for p in ["/reports/export", "/reports/export.json", "/reports/export.csv", "/reports/export.csv.gz", "/reports/EXPORT.CSV", "/reports/export-old.csv", "/reports/export/2024"] {
        assert!(matches_widely("/reports/export.csv", p), "{p}");
    }
    for p in ["/reports/exports", "/reports/exports.csv", "/reports/exportx.csv", "/reports/csv"] {
        assert!(!matches_widely("/reports/export.csv", p), "{p}");
    }
    // the stem ends at the first dot; a number as a stem is read as a number
    assert!(matches_widely("/a/data.tar.gz", "/a/data") && matches_widely("/a/data.tar.gz", "/a/data.zip") && !matches_widely("/a/data.tar.gz", "/a/datax.tar.gz"));
    assert!(matches_widely("/a/7.json", "/a/07") && matches_widely("/a/7.json", "/a/7.xml") && !matches_widely("/a/7.json", "/a/70.json"));
    // a name that starts with a dot is compared whole
    assert!(matches_widely("/.well-known", "/.well-known") && matches_widely("/.well-known", "/.well-known/x") && matches_widely("/.well-known", "/.well-known.json"));
    assert!(!matches_widely("/.well-known", "/.well") && !matches_widely("/.well-known", "/x") && !matches_widely("/.well-known", "/.other"));
    let rules = [allow("/reports/*"), block("/reports/export.csv")];
    assert_eq!(get(&rules, "/reports/export"), Verdict::Block);
    assert_eq!(get(&rules, "/reports/export.json"), Verdict::Block);
    assert_eq!(get(&rules, "/reports/exports.csv"), Verdict::Allow);
    assert!(!matches_narrowly("/reports/export.csv", "/reports/export") && !matches_narrowly("/reports/export.csv", "/reports/export.json"));
}

#[test]
fn an_ask_or_block_rule_of_a_read_method_covers_every_read() {
    let read = |rules: &[PathRule], method: &str, path: &str| verdict(rules, method, path, true, false);
    let write = |rules: &[PathRule], method: &str, path: &str| verdict(rules, method, path, false, false);
    let rules = [PathRule::new("*", "/reports/*", Then::Allow), ask("/reports/export")];
    assert_eq!(read(&rules, "GET", "/reports/export"), Verdict::Ask);
    assert_eq!(read(&rules, "HEAD", "/reports/export"), Verdict::Ask);
    assert_eq!(read(&rules, "POST", "/reports/export"), Verdict::Ask, "a POST the key counts as a read");
    assert_eq!(read(&rules, "HEAD", "/reports/daily"), Verdict::Allow);
    assert_eq!(write(&rules, "POST", "/reports/export"), Verdict::Allow, "a write is not a read (and a write always has its card)");
    // a block that names HEAD refuses a GET; one that names GET leaves a write alone
    let rules = [PathRule::new("*", "/x", Then::Allow), PathRule::new("HEAD", "/x", Then::Block)];
    assert_eq!(read(&rules, "GET", "/x"), Verdict::Block);
    assert_eq!(read(&rules, "POST", "/x"), Verdict::Block);
    assert_eq!(write(&rules, "DELETE", "/x"), Verdict::Allow);
    let rules = [PathRule::new("GET", "/x", Then::Block)];
    assert_eq!(write(&rules, "DELETE", "/x"), Verdict::NoMatch);
    assert_eq!(write(&rules, "POST", "/x"), Verdict::NoMatch);
    // a rule of a write method is for that method
    for m in ["POST", "PUT", "PATCH", "DELETE"] {
        let rules = [PathRule::new("*", "/x", Then::Allow), PathRule::new(m, "/x", Then::Block)];
        assert_eq!(read(&rules, "GET", "/x"), Verdict::Allow, "{m}");
        assert_eq!(read(&rules, "HEAD", "/x"), Verdict::Allow, "{m}");
        assert_eq!(write(&rules, m, "/x"), Verdict::Block, "{m}");
    }
    // an allow rule stays with the method it names
    let rules = [allow("/x")];
    assert_eq!(read(&rules, "HEAD", "/x"), Verdict::NoMatch);
    assert_eq!(read(&rules, "POST", "/x"), Verdict::NoMatch);
}

#[test]
fn an_encoded_slash_is_also_read_as_a_separator() {
    // one segment as sent, two to a service that decodes it
    assert!(matches_widely("/customers/*/keys", "/customers/7%2Fkeys"));
    assert!(matches_widely("/customers/*/keys", "/customers/7%2fkeys"));
    assert!(matches_widely("/customers/*/keys", "/customers%2F7%2Fkeys"));
    assert!(matches_widely("/a/b", "/a%2Fb/"));
    assert!(!matches_widely("/customers/*/keys", "/customers/7%2Fnotes"));
    // and as the one segment it is
    assert!(matches_widely("/customers/*", "/customers/7%2Fkeys"));
}

#[test]
fn an_ask_or_block_rule_of_any_method_or_its_own() {
    let rules = [PathRule::new("DELETE", "/items/*", Then::Block), PathRule::new("POST", "/items", Then::Ask)];
    assert_eq!(decide(&rules, "DELETE", "/items/7", false), Verdict::Block);
    assert_eq!(decide(&rules, "GET", "/items/7", false), Verdict::NoMatch);
    assert_eq!(decide(&rules, "POST", "/items", false), Verdict::Ask);
    assert_eq!(decide(&rules, "PUT", "/items", false), Verdict::NoMatch);
    // a request whose method the service may take from a header or a parameter: every method's rules
    assert_eq!(decide(&rules, "POST", "/items/7", true), Verdict::Block);
    assert_eq!(decide(&rules, "GET", "/items", true), Verdict::Ask);
    // an allow rule is never widened that way
    assert_eq!(decide(&[PathRule::new("GET", "/a", Then::Allow)], "POST", "/a", true), Verdict::NoMatch);
}

// ---------------------------------------------------------------- the strongest decision wins

fn permutations(rules: &[PathRule]) -> Vec<Vec<PathRule>> {
    if rules.len() <= 1 {
        return vec![rules.to_vec()];
    }
    let mut out = Vec::new();
    for i in 0..rules.len() {
        let mut rest = rules.to_vec();
        let first = rest.remove(i);
        for mut p in permutations(&rest) {
            p.insert(0, first.clone());
            out.push(p);
        }
    }
    out
}

#[test]
fn block_beats_ask_beats_allow_in_every_order() {
    let rules = [allow("/a/*"), ask("/a/*"), block("/a/*"), allow("/a/**")];
    for p in permutations(&rules) {
        assert_eq!(get(&p, "/a/x"), Verdict::Block, "{p:?}");
    }
    for p in permutations(&[allow("/a/*"), ask("/a/x"), allow("/a/**"), allow("/a/x")]) {
        assert_eq!(get(&p, "/a/x"), Verdict::Ask, "{p:?}");
        assert_eq!(get(&p, "/a/y"), Verdict::Allow, "{p:?}");
        assert_eq!(get(&p, "/b"), Verdict::NoMatch, "{p:?}");
    }
    assert_eq!(get(&[], "/a/x"), Verdict::NoRules, "a key without rules");
}

#[test]
fn a_block_under_an_allowed_wildcard_is_not_passed_by_an_encoded_slash() {
    let rules = [allow("/customers/*"), block("/customers/*/keys")];
    assert_eq!(get(&rules, "/customers/7"), Verdict::Allow);
    assert_eq!(get(&rules, "/customers/7/keys"), Verdict::Block);
    let v = get(&rules, "/customers/7%2Fkeys");
    assert!(matches!(v, Verdict::Block | Verdict::Ask | Verdict::NoMatch), "never allowed: {v:?}");
    assert_eq!(v, Verdict::Block);
    // the allow rule alone does not take it either
    assert_eq!(get(&[allow("/customers/*")], "/customers/7%2Fkeys"), Verdict::NoMatch);
}

#[test]
fn an_ask_under_an_allowed_wildcard_takes_an_extension_and_an_escape() {
    let rules = [allow("/reports/*"), ask("/reports/export")];
    assert_eq!(get(&rules, "/reports/daily"), Verdict::Allow);
    assert_eq!(get(&rules, "/reports/export"), Verdict::Ask);
    assert_eq!(get(&rules, "/reports/export.json"), Verdict::Ask);
    assert_eq!(get(&rules, "/reports/export%20"), Verdict::Ask);
    for p in EXPORT_SPELLINGS {
        assert_ne!(get(&rules, p), Verdict::Allow, "{p}");
        assert_eq!(get(&[allow("/reports/*"), block("/reports/export")], p), Verdict::Block, "{p}");
    }
}

#[test]
fn a_block_of_a_subtree_covers_its_root_under_an_allowed_double_star() {
    let rules = [PathRule::new("GET", "/v1/**", Then::Allow), block("/v1/admin/**")];
    assert_eq!(get(&rules, "/v1/users"), Verdict::Allow);
    assert_eq!(get(&rules, "/v1/admin"), Verdict::Block);
    assert_eq!(get(&rules, "/v1/admin/"), Verdict::Block);
    assert_eq!(get(&rules, "/v1/admin/keys"), Verdict::Block);
    assert_eq!(get(&rules, "/v1/ADMIN/keys"), Verdict::Block);
}

/// The ways to write a path that a service may read as `/x/7`, and paths that only look
/// like it: against `allow /x/*` none of them is allowed except the plain ones.
#[test]
fn no_other_spelling_of_a_path_lands_on_allow() {
    let long = format!("/x/{}", "a".repeat(2040));
    let spellings = ["/x/7/", "/X/7", "/x/%37", "/%78/7", "/x/7%20", "/x/7;a=1", "/x;a=1/7", "/x/7%2F", "/x/7%2F8", "/x/*", "/x/**", "/x/7*", "/x/~7", "/x/7!", "/x/7,8", "/x/7=8", "/x/7:8", "/x/7@8", "/x/7+8", "/x/(7)", "/x/'7'", "/x/$7", "/x/7&8", "/x/", "/x", "/x/7/8"];
    for (rules, plain_verdict) in [(vec![allow("/x/*")], Verdict::Allow), (vec![allow("/x/*"), ask("/x/*")], Verdict::Ask), (vec![allow("/x/*"), block("/x/*")], Verdict::Block), (vec![allow("/x/**"), ask("/x/**")], Verdict::Ask)] {
        assert_eq!(get(&rules, "/x/7"), plain_verdict);
        assert_eq!(get(&rules, &long), plain_verdict, "a very long segment is a segment");
        for p in spellings {
            assert!(check_path(p, true).is_ok(), "{p}");
            assert_ne!(get(&rules, p), Verdict::Allow, "{p} with {rules:?}");
        }
    }
    // against ask and block every spelling of the path under them is taken
    for p in ["/x/7/", "/X/7", "/x/%37", "/%78/7", "/x/7%20", "/x/7;a=1", "/x;a=1/7", "/x/7%2F", "/x/*", "/x/**", "/x/7*", "/x/~7"] {
        assert_eq!(get(&[allow("/x/*"), ask("/x/*")], p), Verdict::Ask, "{p}");
        assert_eq!(get(&[allow("/x/*"), block("/x/*")], p), Verdict::Block, "{p}");
    }
}

#[test]
fn a_list_with_a_rule_that_is_not_one_allows_nothing() {
    let bad = PathRule::new("GET", "/a*", Then::Allow);
    let rules = [allow("/a"), bad.clone(), block("/keys"), ask("/export")];
    assert_eq!(get(&rules, "/a"), Verdict::NoMatch, "the sound allow rule is not applied either");
    assert_eq!(get(&rules, "/keys"), Verdict::Block, "a sound block still refuses");
    assert_eq!(get(&rules, "/export"), Verdict::Ask);
    assert!(allowed(&rules).is_empty());
    // too many rules: the same
    let mut many: Vec<PathRule> = (0..=MAX_RULES).map(|i| allow(&format!("/r{i}"))).collect();
    assert_eq!(get(&many, "/r1"), Verdict::NoMatch);
    many.truncate(MAX_RULES);
    assert_eq!(get(&many, "/r1"), Verdict::Allow);
    // the rule that stands for rules the confirmed settings lost
    let lost = [PathRule::matches_nothing()];
    assert!(check_rule(&lost[0]).is_err());
    for p in ["/", "/a", "/a/b"] {
        for m in ["GET", "HEAD", "POST", "DELETE"] {
            assert_eq!(decide(&lost, m, p, false), Verdict::NoMatch, "{m} {p}");
            assert_eq!(decide(&lost, m, p, true), Verdict::NoMatch, "{m} {p}");
        }
    }
}

#[test]
fn the_agent_is_told_allow_rules_only() {
    let rules = [allow("/a/*"), ask("/a/export"), block("/a/keys"), PathRule::new("HEAD", "/b", Then::Allow)];
    let told: Vec<(&str, &str)> = allowed(&rules).into_iter().map(|r| (r.method.as_str(), r.path.as_str())).collect();
    assert_eq!(told, vec![("GET", "/a/*"), ("HEAD", "/b")]);
    assert!(allowed(&[]).is_empty());
}

// ---------------------------------------------------------------- rules never loosen

#[test]
fn a_read_runs_only_when_the_setting_and_the_rules_both_let_it() {
    for today in [false, true] {
        for v in [Verdict::NoRules, Verdict::Block, Verdict::Ask, Verdict::NoMatch, Verdict::Allow] {
            let runs = read_runs(today, v);
            assert_eq!(runs, today && matches!(v, Verdict::NoRules | Verdict::Allow), "{today} {v:?}");
            assert!(!runs || read_runs(today, Verdict::NoRules), "what runs with rules runs without them");
        }
    }
}

/// A small fixed-seed generator (xorshift), so a failure repeats.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

const SEGMENTS: [&str; 46] = [
    "1", "01", "0001", "10", "1-x", "1abc", "1e0", "0", "00", "07", "70", "7.xml", "export.csv", "exports.csv", "export-old", "exportx", "v1.0", "v10",
    "a", "b", "A", "admin", "Admin", "keys", "export", "export.json", "7", "0123", "v1", "%61", "a%20", "a%2Fb", "7%2Fkeys", "a;x=1", ";x", "a.", ".a", "*", "**", "a~", "a!", "x-y_z", "export%20", "KEYS", "a%2fkeys", "b:c",
];
const PATTERN_SEGMENTS: [&str; 19] = ["1", "0", "07", "export.csv", "7.json", ".a", "v1.0", "a", "b", "admin", "keys", "export", "7", "v1", "*", "*", "A", "a%2Fb", "x-y_z"];

fn random_path(rng: &mut Rng) -> String {
    let n = 1 + rng.below(4);
    let mut p = String::new();
    for _ in 0..n {
        p.push('/');
        // half of the segments are ones the patterns name, so rules match often
        p.push_str(if rng.below(2) == 0 { rng.pick(&PATTERN_SEGMENTS[..7]) } else { rng.pick(&SEGMENTS) });
    }
    if rng.below(6) == 0 {
        p.push('/');
    }
    p
}

fn random_rule(rng: &mut Rng) -> PathRule {
    let n = 1 + rng.below(3);
    let mut p = String::new();
    for _ in 0..n {
        p.push('/');
        p.push_str(rng.pick(&PATTERN_SEGMENTS));
    }
    match rng.below(8) {
        0 | 1 => p.push_str("/**"),
        2 => p.push('/'),
        _ => {}
    }
    let then = match rng.below(5) {
        0 => Then::Block,
        1 => Then::Ask,
        _ => Then::Allow,
    };
    PathRule::new(rng.pick(&["GET", "GET", "*", "HEAD", "POST"]), &p, then)
}

/// The narrow match, written a second time and plainly: the test does not trust the matcher
/// to say what it matched.
fn narrowly(pattern: &str, path: &str) -> bool {
    let plain = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) && s.chars().any(|c| c != '.');
    let p: Vec<&str> = pattern[1..].split('/').collect();
    let s: Vec<&str> = path[1..].split('/').collect();
    let mut i = 0;
    while i < p.len() {
        if p[i] == "**" && i == p.len() - 1 {
            return s.len() > i && s[i..].iter().all(|x| plain(x));
        }
        let Some(seg) = s.get(i) else { return false };
        if !(if p[i] == "*" { plain(seg) } else { p[i] == *seg }) {
            return false;
        }
        i += 1;
    }
    s.len() == p.len()
}

/// The wide match, written a second time: each reading of the path (as sent, folded, folded
/// with an encoded slash as a separator) against the pattern as a prefix of whole segments.
fn widely(pattern: &str, path: &str) -> bool {
    fn fold(seg: &str) -> String {
        let seg = seg.split(';').next().unwrap();
        let (mut out, mut rest) = (String::new(), seg);
        while let Some(c) = rest.chars().next() {
            let hex = rest.get(1..3).filter(|_| c == '%').and_then(|h| u8::from_str_radix(h, 16).ok());
            match hex {
                Some(v) if (v as char).is_ascii_alphanumeric() || "-._~".contains(v as char) => out.push((v as char).to_ascii_lowercase()),
                Some(_) => out.push_str(&rest[..3].to_ascii_lowercase()),
                None => out.push(c.to_ascii_lowercase()),
            }
            rest = &rest[if hex.is_some() { 3 } else { c.len_utf8() }..];
        }
        out
    }
    fn trimmed(mut v: Vec<String>) -> Vec<String> {
        if v.len() > 1 && v.last().unwrap().is_empty() {
            v.pop();
        }
        v
    }
    // one literal against one segment: the same text; the literal and then no letter or
    // digit; a segment with an escape left that starts with it; the same number
    fn one(a: &str, b: &str) -> bool {
        if a == b {
            return true;
        }
        if let Some(tail) = b.strip_prefix(a) {
            let next = tail.chars().next();
            if next.is_none_or(|c| !c.is_ascii_alphanumeric()) || b.contains('%') {
                return true;
            }
        }
        if !a.is_empty() && a.chars().all(|c| c.is_ascii_digit()) {
            let run: String = b.chars().take_while(char::is_ascii_digit).collect();
            return !run.is_empty() && run.trim_start_matches('0') == a.trim_start_matches('0');
        }
        false
    }
    // a literal with an extension: its stem too
    let literal = |a: &str, b: &str| one(a, b) || a.find('.').is_some_and(|dot| dot > 0 && one(&a[..dot], b));
    let covers = |p: &[String], s: &[String], empty_ok: bool| s.len() >= p.len() && p.iter().zip(s).all(|(a, b)| if a == "*" { empty_ok || !b.is_empty() } else { literal(a, b) }) && (empty_ok || s[p.len()..].iter().all(|b| !b.is_empty()));
    let mut p: Vec<String> = pattern[1..].split('/').map(str::to_string).collect();
    if p.last().is_some_and(|x| x.is_empty()) {
        p.pop();
    }
    if p.last().is_some_and(|x| x == "**") {
        p.pop();
    }
    let raw: Vec<String> = path[1..].split('/').map(str::to_string).collect();
    let pf: Vec<String> = p.iter().map(|x| if x == "*" { x.clone() } else { fold(x) }).collect();
    let folded = trimmed(raw.iter().map(|x| fold(x)).collect());
    let split = trimmed(folded.iter().flat_map(|x| x.split("%2f")).map(str::to_string).collect());
    covers(&p, &raw, false) || covers(&pf, &folded, true) || covers(&pf, &split, true)
}

#[test]
fn whatever_runs_with_rules_runs_without_them_and_is_narrowly_allowed() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let (mut ran, mut blocked, mut asked) = (0, 0, 0);
    for round in 0..40_000 {
        let rules: Vec<PathRule> = (0..rng.below(6)).map(|_| random_rule(&mut rng)).collect();
        assert_eq!(check_rules(&rules), Ok(()), "{rules:?}");
        let path = random_path(&mut rng);
        // a path a request may carry (an escaped slash only on a key that takes it)
        assert!(check_path(&path, true).is_ok(), "{path}");
        let method = rng.pick(&["GET", "HEAD", "POST"]);
        // a GET and a HEAD read; a POST reads when the key counts its path as a read
        let read = method != "POST" || rng.below(2) == 0;
        let v = verdict(&rules, method, &path, read, false);
        // the test's own reading of an ask or block rule: its method, or any read when it
        // names a read method; its path and everything under it
        let wide = |then: Then| rules.iter().any(|r| r.then == then && (r.method == "*" || r.method == method || (read && (r.method == "GET" || r.method == "HEAD"))) && widely(&r.path, &path));
        let narrow = rules.iter().any(|r| r.then == Then::Allow && (r.method == "*" || r.method == method) && narrowly(&r.path, &path));
        // the verdict is the strongest match, by the test's own reading of the rules
        let want = if rules.is_empty() {
            Verdict::NoRules
        } else if wide(Then::Block) {
            Verdict::Block
        } else if wide(Then::Ask) {
            Verdict::Ask
        } else if narrow {
            Verdict::Allow
        } else {
            Verdict::NoMatch
        };
        assert_eq!(v, want, "round {round}: {method} {path} with {rules:?}");
        for today in [false, true] {
            if read_runs(today, v) {
                assert!(read_runs(today, verdict(&[], method, &path, read, false)), "rules loosened {method} {path}: {rules:?}");
                assert!(rules.is_empty() || (narrow && !wide(Then::Ask) && !wide(Then::Block)), "{method} {path} ran with {rules:?}");
            }
        }
        // an allow match is a narrow one, and a rule matched narrowly is matched widely too:
        // moving a rule from allow to ask or block never leaves its paths running
        for r in &rules {
            assert_eq!(matches_narrowly(&r.path, &path), narrowly(&r.path, &path), "{} {path}", r.path);
            assert_eq!(matches_widely(&r.path, &path), widely(&r.path, &path), "{} {path}", r.path);
            if matches_narrowly(&r.path, &path) {
                assert!(matches_widely(&r.path, &path), "{} matches {path} narrowly but not widely", r.path);
            }
        }
        // the order of the list never matters
        let mut reversed = rules.clone();
        reversed.reverse();
        assert_eq!(verdict(&reversed, method, &path, read, false), v);
        match v {
            Verdict::Allow => ran += 1,
            Verdict::Block => blocked += 1,
            Verdict::Ask => asked += 1,
            _ => {}
        }
    }
    assert!(ran > 300 && blocked > 300 && asked > 300, "the generator reaches every verdict: {ran} {blocked} {asked}");
}

#[test]
fn a_path_of_the_longest_length_is_decided() {
    let path = format!("/{}", vec!["a"; 1024].join("/"));
    assert_eq!(path.len(), 2048);
    assert_eq!(get(&[allow("/**")], &path), Verdict::Allow);
    assert_eq!(get(&[allow("/**"), block("/a/**")], &path), Verdict::Block);
    assert_eq!(get(&[allow("/a/*")], &path), Verdict::NoMatch);
    let escaped = format!("/{}", "%41".repeat(600));
    assert_eq!(get(&[allow("/*"), ask(&format!("/{}", "a".repeat(500)))], &escaped), Verdict::NoMatch);
}

// ---------------------------------------------------------------- the rule a card offers

/// The pattern offered for a `GET` of `path` on a key that allows `/base` already.
fn offered(path: &str) -> Option<String> {
    ferrum_vault::engine::path_rules::suggest(&[allow("/base")], "GET", path).map(|r| {
        assert_eq!((r.method.as_str(), &r.then, r.extra.is_empty()), ("GET", &Then::Allow, true), "{path}");
        assert_eq!(check_rule(&r), Ok(()), "{path}");
        assert!(matches_narrowly(&r.path, path), "the offered rule allows the path asked for: {path}");
        r.path
    })
}

#[test]
fn an_offered_pattern_keeps_names_and_stars_only_numbers_and_uuids() {
    let table = [
        ("/customers", "/customers"),
        ("/customers/7", "/customers/*"),
        ("/customers/0007/orders/12", "/customers/*/orders/*"),
        ("/customers/123e4567-e89b-12d3-a456-426614174000", "/customers/*"),
        ("/customers/123E4567-E89B-12D3-A456-426614174000/keys", "/customers/*/keys"),
        // a word is a name, however much it looks like an id
        ("/keys/0123456789abcdef", "/keys/0123456789abcdef"),
        ("/keys/deadbeefdeadbeefdeadbeefdeadbeef", "/keys/deadbeefdeadbeefdeadbeefdeadbeef"),
        ("/keys/3fZk9Qw2LmN8xYt1", "/keys/3fZk9Qw2LmN8xYt1"),
        ("/items/a1", "/items/a1"),
        ("/items/1a", "/items/1a"),
        ("/items/1.5", "/items/1.5"),
        ("/items/-1", "/items/-1"),
        ("/v2/items", "/v2/items"),
        ("/items/123e4567e89b12d3a456426614174000", "/items/123e4567e89b12d3a456426614174000"),
        ("/items/123e4567-e89b-12d3-a456-42661417400", "/items/123e4567-e89b-12d3-a456-42661417400"),
        ("/items/123e4567-e89b-12d3-a456-42661417400g", "/items/123e4567-e89b-12d3-a456-42661417400g"),
        ("/Customers/7", "/Customers/*"),
        ("/reports/export.csv", "/reports/export.csv"),
    ];
    for (path, pattern) in table {
        assert_eq!(offered(path).as_deref(), Some(pattern), "{path}");
    }
}

/// The first segment says which part of the service the rule is for: it is never a wildcard,
/// whatever it looks like.
#[test]
fn an_offered_pattern_keeps_its_first_segment() {
    let table = [
        ("/0/keys", "/0/keys"),
        ("/7", "/7"),
        ("/7/8", "/7/*"),
        ("/2/users/7", "/2/users/*"),
        ("/123e4567-e89b-12d3-a456-426614174000", "/123e4567-e89b-12d3-a456-426614174000"),
        ("/123e4567-e89b-12d3-a456-426614174000/keys", "/123e4567-e89b-12d3-a456-426614174000/keys"),
        ("/7/123e4567-e89b-12d3-a456-426614174000", "/7/*"),
    ];
    for (path, pattern) in table {
        assert_eq!(offered(path).as_deref(), Some(pattern), "{path}");
    }
    // the rule offered for /0/keys allows that path and no other first segment
    assert!(!matches_narrowly("/0/keys", "/admin/keys"));
}

/// At most two segments become wildcards, the first two numbers or UUIDs from the left; one
/// further to the right stays as it was sent.
#[test]
fn an_offered_pattern_has_at_most_two_wildcards() {
    let table = [
        ("/2/0/users/7", "/2/*/users/*"),
        ("/a/1/b/2/c/3", "/a/*/b/*/c/3"),
        ("/a/1/2/3", "/a/*/*/3"),
        ("/a/1/2/3/4", "/a/*/*/3/4"),
        ("/a/1/b/123e4567-e89b-12d3-a456-426614174000/c/123e4567-e89b-12d3-a456-426614174001", "/a/*/b/*/c/123e4567-e89b-12d3-a456-426614174001"),
    ];
    for (path, pattern) in table {
        assert_eq!(offered(path).as_deref(), Some(pattern), "{path}");
        assert!(pattern.split('/').filter(|s| *s == "*").count() <= 2, "{pattern}");
    }
}

/// A wildcard is not offered over a path an `ask` or `block` rule of the key names: the
/// path asked for is offered as it was sent.
#[test]
fn an_offered_pattern_is_the_path_itself_next_to_a_rule_that_asks_or_blocks() {
    let suggest = ferrum_vault::engine::path_rules::suggest;
    let get = |rules: &[PathRule], path: &str| suggest(rules, "GET", path).map(|r| r.path);
    for then in [Then::Ask, Then::Block] {
        for method in ["GET", "HEAD", "*"] {
            let rules = [allow("/base"), PathRule::new(method, "/customers/export", then.clone())];
            assert_eq!(get(&rules, "/customers/7").as_deref(), Some("/customers/7"), "{method} {then:?}");
            assert_eq!(suggest(&rules, "HEAD", "/customers/7").map(|r| r.path).as_deref(), Some("/customers/7"), "{method} {then:?}");
            // another branch of the service is not near that rule
            assert_eq!(get(&rules, "/orders/7").as_deref(), Some("/orders/*"), "{method} {then:?}");
            // the rule covers everything under its path, so a longer pattern reaches it too
            assert_eq!(get(&rules, "/customers/7/orders").as_deref(), Some("/customers/7/orders"), "{method} {then:?}");
        }
        // a name under the second wildcard, and a rule with a wildcard of its own
        let rules = [allow("/base"), PathRule::new("GET", "/customers/*/orders/latest", then.clone())];
        assert_eq!(get(&rules, "/customers/7/orders/12").as_deref(), Some("/customers/7/orders/12"));
        let rules = [allow("/base"), PathRule::new("GET", "/*/export", then.clone())];
        assert_eq!(get(&rules, "/customers/7").as_deref(), Some("/customers/7"));
        // the path itself is in the list already: nothing
        let rules = [allow("/base"), PathRule::new("GET", "/customers/export", then.clone()), allow("/customers/7")];
        assert_eq!(get(&rules, "/customers/7"), None);
        // a rule that covers the path asked for leaves nothing to offer
        let rules = [allow("/base"), PathRule::new("GET", "/customers", then.clone())];
        assert_eq!(get(&rules, "/customers/7"), None);
        let rules = [allow("/base"), PathRule::new("*", "/customers/7", then.clone())];
        assert_eq!(get(&rules, "/customers/07"), None);
    }
    // a rule for a method that only writes says nothing about reads
    for method in ["POST", "PUT", "PATCH", "DELETE"] {
        let rules = [allow("/base"), PathRule::new(method, "/customers/export", Then::Block)];
        assert_eq!(get(&rules, "/customers/7").as_deref(), Some("/customers/*"), "{method}");
    }
    // nor does an allow rule
    assert_eq!(get(&[allow("/base"), allow("/customers/export")], "/customers/7").as_deref(), Some("/customers/*"));
}

/// Which `ask` or `block` rules an `allow` rule's wildcard covers.
#[test]
fn an_allow_rule_covers_the_names_under_its_wildcards() {
    use ferrum_vault::engine::path_rules::allow_covers;
    let a = |m: &str, p: &str| PathRule::new(m, p, Then::Allow);
    let r = |m: &str, p: &str| PathRule::new(m, p, Then::Ask);
    let table = [
        (a("GET", "/customers/*"), r("GET", "/customers/export"), true),
        (a("GET", "/customers/*"), r("GET", "/customers/export/"), true),
        (a("GET", "/customers/*"), r("GET", "/customers/export/**"), true),
        (a("GET", "/customers/*"), r("*", "/customers/export"), true),
        (a("GET", "/customers/*"), r("HEAD", "/customers/export"), true),
        (a("POST", "/customers/*"), r("GET", "/customers/export"), true),
        (a("*", "/customers/*"), r("DELETE", "/customers/export"), true),
        (a("GET", "/customers/*"), r("DELETE", "/customers/export"), false),
        (a("GET", "/customers/*"), r("GET", "/customers/export/all"), false),
        (a("GET", "/customers/*"), r("GET", "/customers"), false),
        (a("GET", "/customers/*"), r("GET", "/customers/*"), false),
        (a("GET", "/customers/*"), r("GET", "/orders/export"), false),
        (a("GET", "/customers/7"), r("GET", "/customers/export"), false),
        (a("GET", "/customers/export"), r("GET", "/customers/export"), false),
        (a("GET", "/**"), r("GET", "/admin"), true),
        (a("GET", "/v1/**"), r("GET", "/v1/admin/keys"), true),
        (a("GET", "/v1/**"), r("GET", "/v2/admin"), false),
        (a("GET", "/*/keys"), r("GET", "/admin"), true),
        (a("GET", "/*/keys"), r("GET", "/admin/users"), false),
    ];
    for (allow, rule, want) in table {
        assert_eq!(allow_covers(&allow, &rule), want, "{} {} over {} {}", allow.method, allow.path, rule.method, rule.path);
        let blocks = PathRule::new(&rule.method, &rule.path, Then::Block);
        assert_eq!(allow_covers(&allow, &blocks), want, "block: {} over {}", allow.path, rule.path);
    }
    // only an allow rule covers, and only a rule that asks or blocks is covered
    assert!(!allow_covers(&r("GET", "/customers/*"), &r("GET", "/customers/export")));
    assert!(!allow_covers(&a("GET", "/customers/*"), &a("GET", "/customers/export")));
    // a rule that is not sound covers nothing and is covered by nothing
    assert!(!allow_covers(&a("GET", "/a*b/*"), &r("GET", "/a*b/export")));
}

#[test]
fn nothing_is_offered_for_a_path_that_is_not_plain() {
    for path in [
        "/",
        "/customers/", "/customers//7", "/customers/7/", // an empty segment
        "/customers/%37", "/customers/7%2Fkeys", "/customers/7;v=1", "/customers/a:b", "/customers/a@b", "/customers/a~b", "/customers/a+b", "/customers/a,b", "/customers/a=b", "/customers/a!b", "/customers/(a)", "/customers/a$b",
        "/customers/*", "/customers/**", "/*", "/a*b/7", // a star sent as text
        "/customers/..", "/./customers", "/customers/...", // dots only
        "customers/7", "", // not a path
    ] {
        assert_eq!(offered(path), None, "{path:?}");
    }
}

#[test]
fn a_rule_is_offered_for_get_and_head_only() {
    let rules = [allow("/base")];
    let suggest = ferrum_vault::engine::path_rules::suggest;
    assert_eq!(suggest(&rules, "HEAD", "/customers/7"), Some(PathRule::new("HEAD", "/customers/*", Then::Allow)));
    for m in ["POST", "PUT", "PATCH", "DELETE", "*", "get", "", "OPTIONS"] {
        assert_eq!(suggest(&rules, m, "/customers/7"), None, "{m}");
    }
}

#[test]
fn a_rule_is_offered_only_to_a_sound_list_with_room_that_lacks_it() {
    let suggest = ferrum_vault::engine::path_rules::suggest;
    // never a key's first rule
    assert_eq!(suggest(&[], "GET", "/customers/7"), None);
    // the rule standing for rules the confirmed settings lost, and every list that is not sound
    assert_eq!(suggest(&[PathRule::matches_nothing()], "GET", "/customers/7"), None);
    assert_eq!(suggest(&[allow("/base"), PathRule::matches_nothing()], "GET", "/customers/7"), None);
    assert_eq!(suggest(&[allow("/base"), PathRule::new("GET", "/a*b", Then::Allow)], "GET", "/customers/7"), None);
    assert_eq!(suggest(&[allow("/base"), PathRule::new("GET", "/a", Then::Other("deny".into()))], "GET", "/customers/7"), None);
    // a full list: 63 rules take one more, 64 none
    let many = |n: usize| -> Vec<PathRule> { (0..n).map(|i| allow(&format!("/r{i}"))).collect() };
    assert!(suggest(&many(MAX_RULES - 1), "GET", "/customers/7").is_some());
    assert_eq!(suggest(&many(MAX_RULES), "GET", "/customers/7"), None);
    assert_eq!(suggest(&many(MAX_RULES + 1), "GET", "/customers/7"), None);
    // the same method and pattern is in the list, whatever it decides
    for then in [Then::Allow, Then::Ask, Then::Block] {
        assert_eq!(suggest(&[allow("/base"), PathRule::new("GET", "/customers/*", then)], "GET", "/customers/7"), None);
    }
    assert!(suggest(&[allow("/base"), PathRule::new("HEAD", "/customers/*", Then::Allow)], "GET", "/customers/7").is_some(), "another method's rule is another rule");
}

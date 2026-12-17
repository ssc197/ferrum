//! A key's path rules, as the matcher decides them: which patterns may be saved, how an
//! `allow` rule matches (narrowly) and how an `ask` or `block` rule matches (widely), and that
//! the strongest matching decision wins whatever the order of the list. A path spelled in
//! another way than the user wrote it never lands on `allow`.

use ferrum_vault::engine::path_rules::{MAX_PATTERN, MAX_RULES, PathRule, Then, Verdict, allowed, check_rule, check_rules, is_plain, matches_narrowly, matches_widely, read_runs, verdict};
use ferrum_vault::engine::url::check_path;
use ferrum_vault::model::Template;
use serde_json::{Value, json};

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
    verdict(rules, "GET", path, false)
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
    assert_eq!(verdict(&rules, "GET", "/a", false), Verdict::Allow);
    for m in ["HEAD", "POST", "PUT", "PATCH", "DELETE", "get"] {
        assert_eq!(verdict(&rules, m, "/a", false), Verdict::NoMatch, "{m}");
    }
    let any = [PathRule::new("*", "/a", Then::Allow)];
    for m in ["GET", "HEAD", "POST"] {
        assert_eq!(verdict(&any, m, "/a", false), Verdict::Allow, "{m}");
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
    for p in ["/reports/exports", "/reports/export-old", "/reports/export_2", "/reports/exporter.json", "/reports/x/export", "/reports", "/reports/export/x", "/export"] {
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
    assert_eq!(verdict(&rules, "DELETE", "/items/7", false), Verdict::Block);
    assert_eq!(verdict(&rules, "GET", "/items/7", false), Verdict::NoMatch);
    assert_eq!(verdict(&rules, "POST", "/items", false), Verdict::Ask);
    assert_eq!(verdict(&rules, "PUT", "/items", false), Verdict::NoMatch);
    // a request whose method the service may take from a header or a parameter: every method's rules
    assert_eq!(verdict(&rules, "POST", "/items/7", true), Verdict::Block);
    assert_eq!(verdict(&rules, "GET", "/items", true), Verdict::Ask);
    // an allow rule is never widened that way
    assert_eq!(verdict(&[PathRule::new("GET", "/a", Then::Allow)], "POST", "/a", true), Verdict::NoMatch);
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
            assert_eq!(verdict(&lost, m, p, false), Verdict::NoMatch, "{m} {p}");
            assert_eq!(verdict(&lost, m, p, true), Verdict::NoMatch, "{m} {p}");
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

const SEGMENTS: [&str; 28] = [
    "a", "b", "A", "admin", "Admin", "keys", "export", "export.json", "7", "0123", "v1", "%61", "a%20", "a%2Fb", "7%2Fkeys", "a;x=1", ";x", "a.", ".a", "*", "**", "a~", "a!", "x-y_z", "export%20", "KEYS", "a%2fkeys", "b:c",
];
const PATTERN_SEGMENTS: [&str; 12] = ["a", "b", "admin", "keys", "export", "7", "v1", "*", "*", "A", "a%2Fb", "x-y_z"];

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
        let v = verdict(&rules, method, &path, false);
        let wide = |then: Then| rules.iter().any(|r| r.then == then && (r.method == "*" || r.method == method) && matches_widely(&r.path, &path));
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
                assert!(read_runs(today, verdict(&[], method, &path, false)), "rules loosened {method} {path}: {rules:?}");
                assert!(rules.is_empty() || (narrow && !wide(Then::Ask) && !wide(Then::Block)), "{method} {path} ran with {rules:?}");
            }
        }
        // an allow match is a narrow one, and a rule matched narrowly is matched widely too:
        // moving a rule from allow to ask or block never leaves its paths running
        for r in &rules {
            assert_eq!(matches_narrowly(&r.path, &path), narrowly(&r.path, &path), "{} {path}", r.path);
            if matches_narrowly(&r.path, &path) {
                assert!(matches_widely(&r.path, &path), "{} matches {path} narrowly but not widely", r.path);
            }
        }
        // the order of the list never matters
        let mut reversed = rules.clone();
        reversed.reverse();
        assert_eq!(verdict(&reversed, method, &path, false), v);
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

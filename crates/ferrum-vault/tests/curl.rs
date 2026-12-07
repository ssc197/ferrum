//! A pasted
//! `curl` command is read for its address, its scheme and its key, and **nothing of it is
//! plain text an agent could read unless the parser is sure it is not a secret**. Every key
//! here is a made-up fixture holding the leak oracle `zq7canary`; the plain parts of a result
//! (`base_url`, `fixed_headers`, `example`, `test`, `plain`, the scheme's names), every
//! error's sentence and every `Debug` output are searched for it.

use ferrum_vault::curl::{self, CREDENTIAL_NAME_PARTS, CurlError, MAX_PASTE, Parsed};
use ferrum_vault::model::Auth;

/// The leak oracle: every secret of every fixture holds it.
const NEEDLE: &str = "zq7canary";

const BEARER: &str = "zq7canaryBearer0123456789abcdef";
const PASSWORD: &str = "zq7canaryPassword0123456789";
const HEADER_KEY: &str = "zq7canaryHeader0123456789abcdef";
const QUERY_KEY: &str = "zq7canaryQuery0123456789abcdef";
const OTHER_KEY: &str = "zq7canaryOther0123456789abcdef";
/// Short secrets with no key's shape: recognised only by the name they sit under.
const SHORT_COOKIE: &str = "sid=zq7canary1";
const SHORT_SECRET: &str = "zq7canary2";

const UNREADABLE: &str = "Ferrum could not read that command safely. Type the address and the key.";

fn ok(text: &str) -> Parsed {
    match curl::parse(text) {
        Ok(p) => p,
        // The sentence is fixed: it never holds the paste.
        Err(e) => panic!("a fixture was refused: {e}"),
    }
}

fn refused(text: &str) -> CurlError {
    match curl::parse(text) {
        Ok(_) => panic!("a fixture that must be refused was read"),
        Err(e) => e,
    }
}

/// The value of the secret field `field`.
fn secret(p: &Parsed, field: &str) -> Option<String> {
    p.secrets.iter().find(|(n, _)| n == field).map(|(_, v)| v.expose().to_string())
}

fn names(p: &Parsed) -> Vec<String> {
    p.secrets.iter().map(|(n, _)| n.clone()).collect()
}

/// Everything of a result an agent could later read.
fn plain_text(p: &Parsed) -> String {
    let mut s = String::new();
    s.push_str(&p.base_url);
    s.push('\n');
    for (n, v) in &p.fixed_headers {
        s.push_str(&format!("{n}: {v}\n"));
    }
    if let Some(e) = &p.example {
        s.push_str(e);
        s.push('\n');
    }
    if let Some((m, path)) = &p.test {
        s.push_str(&format!("{m} {path}\n"));
    }
    for (k, v) in &p.plain {
        s.push_str(&format!("{k}={v}\n"));
    }
    s.push_str(&format!("{:?}\n", p.auth));
    s
}

fn assert_clean(p: &Parsed) {
    let plain = plain_text(p);
    assert!(!plain.contains(NEEDLE), "a fixture secret is in a plain part of the result");
}

fn bearer() -> Auth {
    Auth::Bearer { token: "token".into() }
}

fn header(name: &str, prefix: Option<&str>) -> Auth {
    Auth::Header { header: name.into(), prefix: prefix.map(str::to_string), value: "value".into() }
}

fn b64(s: &str) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(s)
}

/// Every paste of this file that is read (`Ok`), for the sweeping tests.
fn ok_fixtures() -> Vec<String> {
    vec![
        format!("curl -H \"Authorization: Bearer {BEARER}\" https://api.example.com/v1/items?limit=10"),
        format!("curl -H 'Authorization: Basic {}' https://api.example.com/v1/me", b64(&format!("alice:{PASSWORD}"))),
        format!("curl -u alice:{PASSWORD} https://api.example.com/v1/me"),
        format!("curl -u {OTHER_KEY}: https://api.stripe.example/v1/charges"),
        format!("curl -H 'x-api-key: {HEADER_KEY}' https://api.example.com/v1/items"),
        format!("curl https://apim.example.net/orders -H \"Ocp-Apim-Subscription-Key: {HEADER_KEY}\""),
        format!("curl -H 'Authorization: Token {HEADER_KEY}' https://api.example.com/v1/items"),
        format!("curl 'https://api.example.com/v1/search?q=rust&api_key={QUERY_KEY}&page=2'"),
        format!("curl 'https://api.example.com/v1/search?q=rust&x={QUERY_KEY}'"),
        format!("curl -G https://api.example.com/v1/search -d q=rust -d api_key={QUERY_KEY}"),
        format!("curl 'https://acct.blob.example.net/c/b?sv=2022-11-02&sp=r&se=2030-01-01T00:00:00Z&sig={QUERY_KEY}%2B%3D'"),
        format!("curl https://api.example.com/v1/items \\\n  -H 'Authorization: Bearer {BEARER}' \\\n  -H 'Accept: application/json'"),
        format!("curl https://api.example.com/v1/items ^\r\n  -H \"Authorization: Bearer {BEARER}\" ^\r\n  -s"),
        format!("curl.exe https://api.example.com/v1/items `\r\n  -H \"Authorization: Bearer {BEARER}\" `\r\n  -sS"),
        format!("curl -H'Authorization: Bearer {BEARER}' https://api.example.com/v1/items"),
        format!("curl '--header=Authorization: Bearer {BEARER}' https://api.example.com/v1/items"),
        format!("curl -HX-Api-Key:{HEADER_KEY} https://api.example.com/v1/items"),
        format!("curl $'-HAuthorization: Bearer {BEARER}\\'' https://api.example.com/v1/items"),
        format!("curl -H \"X-Note: say \\\"hi\\\"\" -H \"Authorization: Bearer {BEARER}\" https://api.example.com/v1/items"),
        format!("$ curl -sSL -X POST 'https://api.example.com/v1/runs?changed_since=2026-11-01' -H 'Authorization: Bearer {BEARER}' -d '{{\"name\":\"{OTHER_KEY}\"}}'"),
        format!("> curl -I https://api.example.com/v1/items -H 'Authorization: Bearer {BEARER}'"),
        format!(
            "curl https://api.example.com/v1/items -H 'X-Tenant: acme' -H 'Accept: application/json' -H 'Authorization: Bearer {BEARER}' -H 'X-Other: {OTHER_KEY}'"
        ),
        format!("curl https://api.telegram.example/bot{OTHER_KEY}:AAbbCCdd/getMe"),
        format!("curl -X POST https://hooks.slack.example/services/T0123ABCD/B0123ABCD/{OTHER_KEY}"),
        format!("curl https://discord.example/api/webhooks/123456789012345678/{OTHER_KEY}"),
        format!("curl 'https://api.example.com/v1;sig={OTHER_KEY}/x'"),
        format!("curl -H 'Authorization: Bearer {BEARER}' -H 'Cookie: {SHORT_COOKIE}' https://api.example.com/v1/items"),
        format!("curl -H 'Authorization: Bearer {BEARER}' -H 'X-Tenant-Secret: {SHORT_SECRET}' https://api.example.com/v1/items"),
        format!("curl -H 'Authorization: Bearer {BEARER}' -H 'Proxy-Authorization: Basic {SHORT_SECRET}' https://api.example.com/v1/items"),
        format!("curl -H 'Authorization: Bearer {BEARER}' -H 'X-Session-Id: {SHORT_SECRET}' https://api.example.com/v1/items"),
        format!("curl -H 'Authorization: Bearer {BEARER}' -H 'X-Signature: {SHORT_SECRET}' https://api.example.com/v1/items"),
        format!("curl -H 'X-Tenant-Secret: {SHORT_SECRET}' https://api.example.com/v1/items"),
        format!("curl -H 'Cookie: {SHORT_COOKIE}' https://api.example.com/v1/items"),
        format!("curl --oauth2-bearer {BEARER} https://api.example.com/v1/items"),
        format!("curl --oauth2-bearer {BEARER} -b '{SHORT_COOKIE}' https://api.example.com/v1/items"),
        format!("curl --oauth2-bearer {BEARER} --cookie '{SHORT_COOKIE}' https://api.example.com/v1/items"),
        format!("curl --oauth2-bearer {BEARER} --proxy-user bob:{SHORT_SECRET} https://api.example.com/v1/items"),
        format!("curl --oauth2-bearer {BEARER} -E client.pem:{SHORT_SECRET} https://api.example.com/v1/items"),
        format!("curl --oauth2-bearer {BEARER} --cert client.pem:{SHORT_SECRET} https://api.example.com/v1/items"),
        format!("curl --oauth2-bearer {BEARER} --key {SHORT_SECRET}.pem https://api.example.com/v1/items"),
        format!("curl --oauth2-bearer {BEARER} --pass {SHORT_SECRET} https://api.example.com/v1/items"),
        format!("curl -b '{SHORT_COOKIE}' https://api.example.com/v1/items"),
        format!("curl -H 'Authorization: Bearer {BEARER}' --data-raw '{OTHER_KEY}' https://api.example.com/v1/items"),
        format!("curl -H 'Authorization: Bearer {BEARER}' --data-binary 'password={SHORT_SECRET}' https://api.example.com/v1/items"),
        format!("curl -H 'Authorization: Bearer {BEARER}' --json '{{\"token\":\"{SHORT_SECRET}\"}}' https://api.example.com/v1/items"),
        format!("curl -H 'Authorization: Bearer {BEARER}' -F 'secret={SHORT_SECRET}' https://api.example.com/v1/items"),
    ]
}

/// Pastes that are refused, one for each error and each kind of doubt.
fn refused_fixtures() -> Vec<String> {
    vec![
        format!("curl --frobnicate {OTHER_KEY} https://api.example.com/x"),
        format!("curl -K {OTHER_KEY}.conf https://api.example.com/x"),
        format!("curl -H \"Authorization: Bearer {BEARER} https://api.example.com/x"),
        format!("curl https://bob:{PASSWORD}@api.example.com/x"),
        format!("curl http://api.example.com/x -H 'Authorization: Bearer {BEARER}'"),
        format!("curl -H 'Authorization: Bearer {BEARER}'"),
        format!("curl -H 'Authorization: Bearer $TOKEN_{OTHER_KEY}' https://api.example.com/x"),
        format!("curl {} {BEARER}", "x".repeat(MAX_PASTE)),
        format!("wget --header 'Authorization: Bearer {BEARER}' https://api.example.com/x"),
        format!("curl https://api.example.com/a https://{OTHER_KEY}.example.com/b"),
    ]
}

#[test]
fn a_bearer_header_gives_the_base_the_scheme_and_the_key() {
    let p = ok(&format!("curl -H \"Authorization: Bearer {BEARER}\" https://api.example.com/v1/items?limit=10"));
    assert_eq!(p.base_url, "https://api.example.com");
    assert_eq!(p.auth, bearer());
    assert_eq!(names(&p), ["token"]);
    assert_eq!(secret(&p, "token").as_deref(), Some(BEARER));
    assert!(p.plain.is_empty());
    assert!(p.fixed_headers.is_empty());
    assert!(!p.path_key);
    assert!(!p.more_keys);
    assert_eq!(p.example.as_deref(), Some("GET /v1/items?limit=…"));
    assert_eq!(p.test, Some(("GET".to_string(), "/v1/items".to_string())));
    // A port that is not the default is part of the base; case of the scheme and host is not.
    let p = ok(&format!("curl HTTPS://API.Example.com:8443/v1 -H 'authorization: bearer {BEARER}'"));
    assert_eq!(p.base_url, "https://api.example.com:8443");
    assert_eq!(secret(&p, "token").as_deref(), Some(BEARER));
    assert_clean(&p);
}

#[test]
fn a_basic_header_and_dash_u_give_user_and_password() {
    let want = Auth::Basic { username: "username".into(), password: "password".into(), username_is_secret: false };
    let from_header = ok(&format!(
        "curl -H 'Authorization: Basic {}' https://api.example.com/v1/me",
        b64(&format!("alice:{PASSWORD}"))
    ));
    let from_u = ok(&format!("curl -u alice:{PASSWORD} https://api.example.com/v1/me"));
    let from_long = ok(&format!("curl --user 'alice:{PASSWORD}' https://api.example.com/v1/me"));
    for p in [&from_header, &from_u, &from_long] {
        assert_eq!(p.auth, want);
        assert_eq!(p.plain.get("username").map(String::as_str), Some("alice"));
        assert_eq!(names(p), ["password"]);
        assert_eq!(secret(p, "password").as_deref(), Some(PASSWORD));
        assert!(!p.more_keys);
        assert_clean(p);
    }
    // A key as the user name (`-u <key>:`): the user name is a secret too, never plain.
    let p = ok(&format!("curl -u {OTHER_KEY}: https://api.stripe.example/v1/charges"));
    assert_eq!(p.auth, Auth::Basic { username: "username".into(), password: "password".into(), username_is_secret: true });
    assert!(p.plain.is_empty());
    assert_eq!(secret(&p, "username").as_deref(), Some(OTHER_KEY));
    assert_clean(&p);
    // A Basic value that is not base64 of `user:password`: doubt.
    assert_eq!(refused("curl -H 'Authorization: Basic %%%' https://api.example.com/x"), CurlError::Unreadable);
    assert_eq!(refused(&format!("curl -H 'Authorization: Basic {}' https://api.example.com/x", b64("nocolon"))), CurlError::Unreadable);
    // `-u` with nothing: the password is asked for by curl, nothing here is a key.
    assert_eq!(refused("curl -u : https://api.example.com/x"), CurlError::Unreadable);
    // `-u` with another scheme than Basic: Ferrum would send it as Basic. Doubt.
    assert_eq!(refused(&format!("curl --digest -u alice:{PASSWORD} https://api.example.com/x")), CurlError::Unreadable);
    assert_eq!(refused(&format!("curl -u alice:{PASSWORD} --aws-sigv4 aws:amz https://api.example.com/x")), CurlError::Unreadable);
}

#[test]
fn an_api_key_header_gives_the_header_scheme_and_its_name() {
    let p = ok(&format!("curl -H 'x-api-key: {HEADER_KEY}' https://api.example.com/v1/items"));
    assert_eq!(p.auth, header("x-api-key", None));
    assert_eq!(secret(&p, "value").as_deref(), Some(HEADER_KEY));
    assert!(p.fixed_headers.is_empty());
    assert_clean(&p);

    let p = ok(&format!("curl https://apim.example.net/orders -H \"Ocp-Apim-Subscription-Key: {HEADER_KEY}\""));
    assert_eq!(p.auth, header("Ocp-Apim-Subscription-Key", None));
    assert_eq!(secret(&p, "value").as_deref(), Some(HEADER_KEY));
    assert_clean(&p);

    let p = ok(&format!("curl -H 'Authorization: Token {HEADER_KEY}' https://api.example.com/v1/items"));
    assert_eq!(p.auth, header("Authorization", Some("Token ")));
    assert_eq!(secret(&p, "value").as_deref(), Some(HEADER_KEY));
    assert_clean(&p);

    // A bare token in Authorization: no prefix.
    let p = ok(&format!("curl -H 'Authorization: {HEADER_KEY}' https://api.example.com/v1/items"));
    assert_eq!(p.auth, header("Authorization", None));
    assert_eq!(secret(&p, "value").as_deref(), Some(HEADER_KEY));
    assert_clean(&p);

    // An innocent name with a key-shaped value is the key, by its name.
    let p = ok(&format!("curl -H 'X-Client: {HEADER_KEY}' https://api.example.com/v1/items"));
    assert_eq!(p.auth, header("X-Client", None));
    assert!(p.fixed_headers.is_empty());
    assert_clean(&p);

    // A prefix word that has a key's shape is never plain: refused.
    assert_eq!(refused(&format!("curl -H 'Authorization: {OTHER_KEY} {HEADER_KEY}' https://api.example.com/x")), CurlError::Unreadable);
    // An empty credential header: doubt.
    assert_eq!(refused("curl -H 'Authorization:' https://api.example.com/x"), CurlError::Unreadable);
    assert_eq!(refused("curl -H 'x-api-key: ' https://api.example.com/x"), CurlError::Unreadable);
    assert_eq!(refused("curl -H 'Authorization: Bearer' https://api.example.com/x"), CurlError::Unreadable);
    // Also when it is not the key that was taken: an empty cookie, an empty key header next to
    // a bearer, an empty secret-named header.
    for h in ["Cookie;", "Cookie:", "x-api-key:", "X-Session-Id: ", "Proxy-Authorization:"] {
        assert_eq!(refused(&format!("curl -H 'Authorization: Bearer {BEARER}' -H '{h}' https://api.example.com/x")), CurlError::Unreadable);
    }
}

#[test]
fn a_query_key_gives_the_query_scheme_and_leaves_the_example_without_it() {
    let p = ok(&format!("curl 'https://api.example.com/v1/search?q=rust&api_key={QUERY_KEY}&page=2'"));
    assert_eq!(p.auth, Auth::Query { param: "api_key".into(), value: "value".into() });
    assert_eq!(secret(&p, "value").as_deref(), Some(QUERY_KEY));
    assert_eq!(p.example.as_deref(), Some("GET /v1/search?q=…&page=…"));
    assert_eq!(p.test, Some(("GET".to_string(), "/v1/search".to_string())));
    assert_clean(&p);

    // A key-shaped value under an innocent name.
    let p = ok(&format!("curl 'https://api.example.com/v1/search?q=rust&x={QUERY_KEY}'"));
    assert_eq!(p.auth, Auth::Query { param: "x".into(), value: "value".into() });
    assert_eq!(p.example.as_deref(), Some("GET /v1/search?q=…"));
    assert_clean(&p);

    // `-G` turns `-d` into the query.
    let p = ok(&format!("curl -G https://api.example.com/v1/search -d q=rust -d api_key={QUERY_KEY}"));
    assert_eq!(p.auth, Auth::Query { param: "api_key".into(), value: "value".into() });
    assert_eq!(secret(&p, "value").as_deref(), Some(QUERY_KEY));
    assert_eq!(p.example.as_deref(), Some("GET /v1/search?q=…"));
    assert_clean(&p);

    // A SAS URL: `sig` is the key, stored decoded (the engine encodes it again).
    let p = ok(&format!("curl 'https://acct.blob.example.net/c/b?sv=2022-11-02&sp=r&se=2030-01-01T00:00:00Z&sig={QUERY_KEY}%2B%3D'"));
    assert_eq!(p.auth, Auth::Query { param: "sig".into(), value: "value".into() });
    assert_eq!(secret(&p, "value"), Some(format!("{QUERY_KEY}+=")));
    assert_eq!(p.example.as_deref(), Some("GET /c/b?sv=…&sp=…&se=…"));
    assert_clean(&p);

    // A header key comes first; the query key is then a further key and its value is `…`.
    let p = ok(&format!("curl -H 'Authorization: Bearer {BEARER}' 'https://api.example.com/v1/s?token={QUERY_KEY}'"));
    assert_eq!(p.auth, bearer());
    assert!(p.more_keys);
    assert_eq!(p.example.as_deref(), Some("GET /v1/s?token=…"));
    assert_clean(&p);
}

#[test]
fn quotes_continuations_and_glued_options_are_read() {
    let want_items = |p: &Parsed| {
        assert_eq!(p.base_url, "https://api.example.com");
        assert_eq!(p.auth, bearer());
        assert_eq!(secret(p, "token").as_deref(), Some(BEARER));
        assert_eq!(p.example.as_deref(), Some("GET /v1/items"));
        assert_clean(p);
    };
    // bash, with `\` continuations.
    want_items(&ok(&format!("curl https://api.example.com/v1/items \\\n  -H 'Authorization: Bearer {BEARER}' \\\n  -H 'Accept: application/json'")));
    // cmd, with `^` continuations and CR LF.
    want_items(&ok(&format!("curl https://api.example.com/v1/items ^\r\n  -H \"Authorization: Bearer {BEARER}\" ^\r\n  -s")));
    // PowerShell, with backtick continuations.
    want_items(&ok(&format!("curl.exe https://api.example.com/v1/items `\r\n  -H \"Authorization: Bearer {BEARER}\" `\r\n  -sS")));
    // Glued and `=` forms.
    want_items(&ok(&format!("curl -H'Authorization: Bearer {BEARER}' https://api.example.com/v1/items")));
    want_items(&ok(&format!("curl '--header=Authorization: Bearer {BEARER}' https://api.example.com/v1/items")));
    want_items(&ok(&format!("curl -sSLH 'Authorization: Bearer {BEARER}' https://api.example.com/v1/items")));
    want_items(&ok(&format!("curl --url https://api.example.com/v1/items -H 'Authorization: Bearer {BEARER}'")));
    let p = ok(&format!("curl -HX-Api-Key:{HEADER_KEY} https://api.example.com/v1/items"));
    assert_eq!(p.auth, header("X-Api-Key", None));
    assert_eq!(secret(&p, "value").as_deref(), Some(HEADER_KEY));
    // `$'…'` with `\'`; `"…"` with `\"`.
    let p = ok(&format!("curl $'-HAuthorization: Bearer {BEARER}\\'' https://api.example.com/v1/items"));
    assert_eq!(secret(&p, "token"), Some(format!("{BEARER}'")));
    let p = ok(&format!("curl -H \"X-Note: say \\\"hi\\\"\" -H \"Authorization: Bearer {BEARER}\" https://api.example.com/v1/items"));
    assert_eq!(p.fixed_headers, [("X-Note".to_string(), "say \"hi\"".to_string())]);
    // A prompt, and what follows a pipe, are not the command.
    let p = ok(&format!("$ curl -s https://api.example.com/v1/items -H 'Authorization: Bearer {BEARER}' | jq .items"));
    want_items(&p);
    assert!(curl::looks_like_curl("  $ curl https://x"));
    assert!(curl::looks_like_curl("> curl.exe -s https://x"));
    assert!(curl::looks_like_curl("curl\thttps://x"));
    assert!(!curl::looks_like_curl("curly https://x"));
    assert!(!curl::looks_like_curl("https://api.example.com"));
    assert!(!curl::looks_like_curl("curl"));
    // Shapes that read differently in two shells: refused.
    for text in [
        format!("curl -H 'Authorization: Bearer {BEARER}''x' https://api.example.com/v1"), // PowerShell's '' or bash's concatenation
        format!("curl -H \"Authorization: Bearer `cat {OTHER_KEY}`\" https://api.example.com/v1"),
        format!("curl ^\"https://api.example.com/v1^\" -H ^\"Authorization: Bearer {BEARER}^\""),
        format!("curl https://api.example.com/v1\n-H 'Authorization: Bearer {BEARER}'"), // a line break with no continuation
        format!("curl https://api.example.com/v1 -H\u{a0}'Authorization: Bearer {BEARER}'"),
        format!("curl https://api.example.com/v1 -H \u{201c}Authorization: Bearer {BEARER}\u{201d}"),
        format!("curl $'-HAuthorization: Bearer {BEARER}\\x41' https://api.example.com/v1"),
    ] {
        assert_eq!(refused(&text), CurlError::Unreadable);
    }
}

#[test]
fn the_example_and_the_test_hold_names_and_no_values() {
    let p = ok(&format!(
        "$ curl -sSL -X POST 'https://api.example.com/v1/runs?changed_since=2026-11-01' -H 'Authorization: Bearer {BEARER}' -d '{{\"name\":\"{OTHER_KEY}\"}}'"
    ));
    assert_eq!(p.example.as_deref(), Some("POST /v1/runs?changed_since=…"));
    assert_eq!(p.test, None);
    assert_clean(&p);

    let p = ok(&format!("> curl -I https://api.example.com/v1/items -H 'Authorization: Bearer {BEARER}'"));
    assert_eq!(p.example.as_deref(), Some("HEAD /v1/items"));
    assert_eq!(p.test, None);

    // A `-d` without `-G` is a POST; `-X` wins.
    let p = ok(&format!("curl https://api.example.com/v1/items -d a=1 -H 'Authorization: Bearer {BEARER}'"));
    assert_eq!(p.example.as_deref(), Some("POST /v1/items"));
    let p = ok(&format!("curl -XPUT https://api.example.com/v1/items -d a=1 -H 'Authorization: Bearer {BEARER}'"));
    assert_eq!(p.example.as_deref(), Some("PUT /v1/items"));

    // Every query value is `…`; a part with no `=` is a value, `…` alone.
    let p = ok(&format!("curl 'https://api.example.com/v1/items?a=1&b=two&secretish&c=' -H 'Authorization: Bearer {BEARER}'"));
    assert_eq!(p.example.as_deref(), Some("GET /v1/items?a=…&b=…&…&c=…"));
    assert_eq!(p.test, Some(("GET".to_string(), "/v1/items".to_string())));
    for v in ["two", "secretish"] {
        assert!(!plain_text(&p).contains(v));
    }

    // No path: the root; a fragment is never kept.
    let p = ok(&format!("curl 'https://api.example.com#{OTHER_KEY}' -H 'Authorization: Bearer {BEARER}'"));
    assert_eq!(p.example.as_deref(), Some("GET /"));
    assert_eq!(p.test, Some(("GET".to_string(), "/".to_string())));
    assert_clean(&p);

    // A method that is not a word: doubt.
    assert_eq!(refused(&format!("curl -X '{OTHER_KEY}!' https://api.example.com/v1")), CurlError::Unreadable);
    // A word that is no method could be a short secret: refused.
    assert_eq!(refused("curl -X FROB https://api.example.com/v1"), CurlError::Unreadable);
    assert_eq!(ok("curl -X delete https://api.example.com/v1/x").example.as_deref(), Some("DELETE /v1/x"));
}

#[test]
fn other_headers_become_fixed_headers_unless_key_shaped() {
    let p = ok(&format!(
        "curl https://api.example.com/v1/items -H 'X-Tenant: acme' -H 'Accept: application/json' -H 'Authorization: Bearer {BEARER}' -H 'X-Other: {OTHER_KEY}'"
    ));
    assert_eq!(p.auth, bearer());
    assert_eq!(p.fixed_headers, [("X-Tenant".to_string(), "acme".to_string())]);
    assert!(p.more_keys, "the second key-shaped header is a further key");
    assert_clean(&p);

    // Headers curl or a browser adds are dropped, not kept.
    let p = ok(&format!(
        "curl https://api.example.com/v1 -H 'User-Agent: x' -H 'Content-Type: application/json' -H 'Host: other.example' -H 'Content-Length: 3' -H 'Referer: https://a.example/?q=1' -H 'If-None-Match: \"33a64df551425fcc55e4d42a148795d9f25f89d4\"' -H 'Authorization: Bearer {BEARER}'"
    ));
    assert!(p.fixed_headers.is_empty());
    assert!(!p.more_keys);
    // A random-looking value (mixed case and digits, no key prefix): a key, not a fixed header.
    let p = ok(&format!("curl https://api.example.com/v1 -H 'Authorization: Bearer {BEARER}' -H 'X-Id: AbCdEfGh12345678'"));
    assert!(p.fixed_headers.is_empty());
    assert!(p.more_keys);
    // A header name with a key's shape: never plain, refused.
    assert_eq!(refused(&format!("curl https://api.example.com/v1 -H 'X-{OTHER_KEY}: 1'")), CurlError::Unreadable);
}

#[test]
fn a_key_shaped_path_segment_is_never_in_the_example_or_the_test() {
    for (text, origin) in [
        (format!("curl https://api.telegram.example/bot{OTHER_KEY}:AAbbCCdd/getMe"), "https://api.telegram.example"),
        (format!("curl -X POST https://hooks.slack.example/services/T0123ABCD/B0123ABCD/{OTHER_KEY}"), "https://hooks.slack.example"),
        (format!("curl https://discord.example/api/webhooks/123456789012345678/{OTHER_KEY}"), "https://discord.example"),
        (format!("curl 'https://api.example.com/v1;sig={OTHER_KEY}/x'"), "https://api.example.com"),
        ("curl https://hooks.slack.example/services/T0123ABCD/B0123ABCD/AbCdEfGhIjKlMn0123456789".to_string(), "https://hooks.slack.example"),
    ] {
        let p = ok(&text);
        assert!(p.path_key);
        assert_eq!(p.example, None);
        assert_eq!(p.test, None);
        assert_eq!(p.base_url, origin);
        assert_clean(&p);
        assert!(!plain_text(&p).contains("AbCdEfGhIjKlMn0123456789"));
    }
    // Unquoted, `;` ends the command in a shell: the rest is not read, and nothing of it is kept.
    let p = ok(&format!("curl https://api.example.com/v1;sig={OTHER_KEY}/x"));
    assert_eq!(p.example.as_deref(), Some("GET /v1"));
    assert_clean(&p);
    // A plain path is kept.
    let p = ok("curl https://api.example.com/v1/users/42/posts");
    assert!(!p.path_key);
    assert_eq!(p.example.as_deref(), Some("GET /v1/users/42/posts"));
    // A key in the host: refused.
    assert_eq!(refused(&format!("curl https://{OTHER_KEY}.example.com/x")), CurlError::Unreadable);
}

#[test]
fn a_cookie_or_a_secret_named_header_is_never_a_fixed_header() {
    for h in [
        format!("Cookie: {SHORT_COOKIE}"),
        format!("X-Tenant-Secret: {SHORT_SECRET}"),
        format!("Proxy-Authorization: Basic {SHORT_SECRET}"),
        format!("X-Session-Id: {SHORT_SECRET}"),
        format!("X-Signature: {SHORT_SECRET}"),
        format!("X-CSRF-Token: {SHORT_SECRET}"),
        format!("X-Db-Password: {SHORT_SECRET}"),
        format!("X-Credential: {SHORT_SECRET}"),
        format!("X-Hub-Sig: {SHORT_SECRET}"),
        format!("X-Passwd: {SHORT_SECRET}"),
        format!("X-Auth-User: {SHORT_SECRET}"),
        format!("X-Key-Id: {SHORT_SECRET}"),
    ] {
        let p = ok(&format!("curl -H 'Authorization: Bearer {BEARER}' -H '{h}' https://api.example.com/v1/items"));
        assert!(p.fixed_headers.is_empty());
        assert!(p.more_keys);
        assert_eq!(p.auth, bearer());
        assert_clean(&p);
    }
    // Alone: a secret-named header is the key, by its name.
    let p = ok(&format!("curl -H 'X-Tenant-Secret: {SHORT_SECRET}' https://api.example.com/v1/items"));
    assert_eq!(p.auth, header("X-Tenant-Secret", None));
    assert_eq!(secret(&p, "value").as_deref(), Some(SHORT_SECRET));
    assert!(!p.more_keys);
    assert_clean(&p);
    // Alone: a cookie is no scheme the form can store: a further key, and nothing kept.
    let p = ok(&format!("curl -H 'Cookie: {SHORT_COOKIE}' https://api.example.com/v1/items"));
    assert_eq!(p.auth, Auth::None);
    assert!(p.secrets.is_empty());
    assert!(p.more_keys);
    assert!(p.fixed_headers.is_empty());
    assert_clean(&p);
    assert!(CREDENTIAL_NAME_PARTS.contains(&"sig") && CREDENTIAL_NAME_PARTS.contains(&"session"));
}

#[test]
fn oauth2_bearer_is_the_key() {
    let p = ok(&format!("curl --oauth2-bearer {BEARER} https://api.example.com/v1/items"));
    assert_eq!(p.auth, bearer());
    assert_eq!(secret(&p, "token").as_deref(), Some(BEARER));
    assert_eq!(p.example.as_deref(), Some("GET /v1/items"));
    assert!(!p.more_keys);
    assert_clean(&p);
    // Before a header key too.
    let p = ok(&format!("curl -H 'x-api-key: {HEADER_KEY}' --oauth2-bearer={BEARER} https://api.example.com/v1/items"));
    assert_eq!(p.auth, bearer());
    assert_eq!(secret(&p, "token").as_deref(), Some(BEARER));
    assert!(p.more_keys);
    assert_clean(&p);
}

#[test]
fn cookie_proxy_user_cert_key_and_pass_options_count_as_keys_and_keep_nothing() {
    for opt in [
        format!("-b '{SHORT_COOKIE}'"),
        format!("--cookie '{SHORT_COOKIE}'"),
        format!("-b{SHORT_COOKIE}"),
        format!("--proxy-user bob:{SHORT_SECRET}"),
        format!("-U bob:{SHORT_SECRET}"),
        format!("-E client.pem:{SHORT_SECRET}"),
        format!("--cert client.pem:{SHORT_SECRET}"),
        format!("--key {SHORT_SECRET}.pem"),
        format!("--pass {SHORT_SECRET}"),
        format!("--proxy-pass {SHORT_SECRET}"),
        format!("--tlspassword {SHORT_SECRET}"),
        format!("-x https://bob:{SHORT_SECRET}@proxy.example:8080"),
    ] {
        let p = ok(&format!("curl --oauth2-bearer {BEARER} {opt} https://api.example.com/v1/items"));
        assert_eq!(p.auth, bearer());
        assert!(p.more_keys);
        assert_eq!(names(&p), ["token"]);
        assert_clean(&p);
        // Alone: no key, a further key, nothing kept.
        let p = ok(&format!("curl {opt} https://api.example.com/v1/items"));
        assert_eq!(p.auth, Auth::None);
        assert!(p.secrets.is_empty());
        assert!(p.more_keys);
        assert_clean(&p);
    }
}

#[test]
fn an_unknown_option_refuses_the_whole_paste() {
    for text in [
        format!("curl --frobnicate {OTHER_KEY} https://api.example.com/x"),
        format!("curl https://api.example.com/x --frobnicate={OTHER_KEY}"),
        format!("curl -% {OTHER_KEY} https://api.example.com/x"),
        format!("curl -s%{OTHER_KEY} https://api.example.com/x"),
        format!("curl --expand-header 'Authorization: Bearer {{{{t}}}}' --variable t={OTHER_KEY} https://api.example.com/x"),
        format!("curl --url-query token={OTHER_KEY} https://api.example.com/x"),
        format!("curl -- https://api.example.com/x {OTHER_KEY}"),
        format!("curl --silent={OTHER_KEY} https://api.example.com/x"),
        format!("curl https://api.example.com/x --next https://api.example.com/y -H 'x-api-key: {OTHER_KEY}'"),
    ] {
        let e = refused(&text);
        assert_eq!(e, CurlError::Unreadable);
        assert_eq!(e.to_string(), UNREADABLE);
        assert!(!format!("{e:?}").contains(NEEDLE));
    }
    // A known option that is not a credential is skipped with its value.
    let p = ok(&format!("curl -o out.json -w '%{{http_code}}' --retry 3 -A agent https://api.example.com/x -H 'Authorization: Bearer {BEARER}'"));
    assert_eq!(p.example.as_deref(), Some("GET /x"));
    // `--no-` before a boolean option.
    ok("curl --no-progress-meter --no-location https://api.example.com/x");
}

#[test]
fn config_netrc_and_file_references_are_refused() {
    for text in [
        format!("curl -K {OTHER_KEY}.conf https://api.example.com/x"),
        "curl --config=x.conf https://api.example.com/x".to_string(),
        "curl -n https://api.example.com/x".to_string(),
        "curl -sn https://api.example.com/x".to_string(),
        "curl --netrc https://api.example.com/x".to_string(),
        "curl --netrc-optional https://api.example.com/x".to_string(),
        "curl --netrc-file ~/.netrc https://api.example.com/x".to_string(),
        "curl -d @body.json https://api.example.com/x".to_string(),
        "curl --data-binary @body.json https://api.example.com/x".to_string(),
        "curl --json @body.json https://api.example.com/x".to_string(),
        "curl --data-urlencode name@file.txt https://api.example.com/x".to_string(),
        "curl --data-urlencode @file.txt https://api.example.com/x".to_string(),
        "curl -H @headers.txt https://api.example.com/x".to_string(),
        "curl -F file=@a.png https://api.example.com/x".to_string(),
        "curl -F 'text=<a.txt' https://api.example.com/x".to_string(),
        "curl --proxy-header @h.txt https://api.example.com/x".to_string(),
    ] {
        assert_eq!(refused(&text), CurlError::Unreadable);
    }
    // `--data-raw` takes `@` as itself.
    ok("curl --data-raw @handle https://api.example.com/x");
}

#[test]
fn nine_fixed_headers_or_a_long_value_refuse_the_paste() {
    let headers = |n: usize| (0..n).map(|i| format!(" -H 'X-H{i}: v{i}'")).collect::<String>();
    let p = ok(&format!("curl https://api.example.com/x{}", headers(8)));
    assert_eq!(p.fixed_headers.len(), 8);
    assert_eq!(refused(&format!("curl https://api.example.com/x{}", headers(9))), CurlError::Unreadable);
    let p = ok(&format!("curl https://api.example.com/x -H 'X-Long: {}'", "a ".repeat(128).trim_end().to_string() + "a"));
    assert_eq!(p.fixed_headers.first().map(|(_, v)| v.len()), Some(256));
    assert_eq!(refused(&format!("curl https://api.example.com/x -H 'X-Long: {}'", "a ".repeat(129))), CurlError::Unreadable);
}

#[test]
fn everything_plain_in_a_result_is_free_of_every_fixture_secret() {
    let fixtures = ok_fixtures();
    assert!(fixtures.len() >= 40);
    for text in &fixtures {
        let p = ok(text);
        assert_clean(&p);
        // Every fixture's key is either kept as a secret or counted as a further key.
        assert!(!p.secrets.is_empty() || p.more_keys || p.path_key);
    }
}

#[test]
fn a_variable_as_the_key_is_not_a_key() {
    for text in [
        "curl -H 'Authorization: Bearer $TOKEN' https://api.example.com/x",
        "curl -H \"Authorization: Bearer ${TOKEN}\" https://api.example.com/x",
        "curl -H \"Authorization: Bearer %TOKEN%\" https://api.example.com/x",
        "curl.exe -H \"Authorization: Bearer $env:TOKEN\" https://api.example.com/x",
        "curl -H \"x-api-key: $(cat ~/.key)\" https://api.example.com/x",
        "curl -u \"alice:$PASS\" https://api.example.com/x",
        "curl -u $USER:$PASS https://api.example.com/x",
        "curl --oauth2-bearer $TOKEN https://api.example.com/x",
        "curl 'https://api.example.com/x?api_key=$KEY'",
    ] {
        let e = refused(text);
        assert_eq!(e, CurlError::VariableKey);
        assert!(e.to_string().contains("variable"));
    }
}

#[test]
fn http_is_refused_and_a_missing_url_says_so() {
    assert_eq!(refused(&format!("curl http://api.example.com/x -H 'Authorization: Bearer {BEARER}'")), CurlError::NotHttps);
    assert_eq!(refused("curl api.example.com/x"), CurlError::NotHttps);
    assert_eq!(refused(&format!("curl -H 'Authorization: Bearer {BEARER}'")), CurlError::NoUrl);
    assert_eq!(refused("curl -s "), CurlError::NoUrl);
    assert_eq!(refused("https://api.example.com"), CurlError::NotCurl);
    assert_eq!(refused(&format!("wget --header 'Authorization: Bearer {BEARER}' https://api.example.com/x")), CurlError::NotCurl);
    // Other schemes, a second URL: doubt.
    assert_eq!(refused("curl ftp://files.example.com/x"), CurlError::Unreadable);
    assert_eq!(refused(&format!("curl https://api.example.com/a https://{OTHER_KEY}.example.com/b")), CurlError::Unreadable);
    assert_eq!(refused("curl --url https://api.example.com/a https://api.example.com/b"), CurlError::Unreadable);
    // The loopback address is allowed plain, as the base rule allows it.
    let p = ok("curl http://localhost:8080/v1/x");
    assert_eq!(p.base_url, "http://localhost:8080");
}

#[test]
fn data_bodies_are_never_kept() {
    for opt in [
        format!("-d '{{\"name\":\"{OTHER_KEY}\"}}'"),
        format!("--data 'password={SHORT_SECRET}'"),
        format!("--data-raw '{OTHER_KEY}'"),
        format!("--data-binary 'password={SHORT_SECRET}'"),
        format!("--data-ascii 'password={SHORT_SECRET}'"),
        format!("--data-urlencode 'password={SHORT_SECRET}'"),
        format!("--json '{{\"token\":\"{SHORT_SECRET}\"}}'"),
        format!("-F 'secret={SHORT_SECRET}'"),
        format!("--form-string 'secret={SHORT_SECRET}'"),
        format!("-d $'multi\\nline {SHORT_SECRET}'"),
    ] {
        let p = ok(&format!("curl -H 'Authorization: Bearer {BEARER}' {opt} https://api.example.com/v1/items"));
        assert_eq!(p.example.as_deref(), Some("POST /v1/items"));
        assert_eq!(p.test, None);
        assert_clean(&p);
        assert!(!format!("{p:?}").contains(NEEDLE));
    }
    // A multi-line body in quotes is read past.
    let p = ok(&format!("curl https://api.example.com/v1/items -H 'Authorization: Bearer {BEARER}' -d '{{\n  \"a\": \"{OTHER_KEY}\"\n}}'"));
    assert_eq!(p.example.as_deref(), Some("POST /v1/items"));
    assert_clean(&p);
}

#[test]
fn no_error_and_no_debug_output_holds_any_pasted_text() {
    for text in refused_fixtures() {
        let e = refused(&text);
        for shown in [e.to_string(), format!("{e:?}"), e.sentence().to_string()] {
            assert!(!shown.contains(NEEDLE));
            assert!(!shown.contains("example.com"));
        }
    }
    let mut kinds = Vec::new();
    for text in refused_fixtures() {
        let e = refused(&text);
        if !kinds.contains(&e) {
            kinds.push(e);
        }
    }
    for want in [CurlError::NotCurl, CurlError::NoUrl, CurlError::NotHttps, CurlError::TooLong, CurlError::Unreadable, CurlError::VariableKey] {
        assert!(kinds.contains(&want), "a refused fixture gives each error");
    }
    assert_eq!(CurlError::Unreadable.sentence(), UNREADABLE);
    for text in ok_fixtures() {
        let p = ok(&text);
        let dbg = format!("{p:?}");
        assert!(!dbg.contains(NEEDLE));
        // Neither the example nor the test nor a fixed header's value is printed.
        if let Some(e) = &p.example {
            assert!(!dbg.contains(e.as_str()));
        }
        if let Some((_, path)) = &p.test {
            assert!(!dbg.contains(path.as_str()) || path == "/");
        }
        for (_, v) in &p.fixed_headers {
            assert!(!dbg.contains(v.as_str()));
        }
    }
    let p = ok(&format!("curl -H 'X-Tenant: acme-visible' -H 'Authorization: Bearer {BEARER}' https://api.example.com/v1/runs-visible"));
    let dbg = format!("{p:?}");
    assert!(!dbg.contains("acme-visible") && !dbg.contains("runs-visible") && !dbg.contains(NEEDLE));
}

#[test]
fn a_paste_over_64_kib_is_refused_unread() {
    let head = format!("curl -H 'Authorization: Bearer {BEARER}' https://api.example.com/x ");
    let pad = |n: usize| format!("{head}{}", " ".repeat(n - head.len()));
    assert_eq!(refused(&pad(MAX_PASTE + 1)), CurlError::TooLong);
    assert_eq!(pad(MAX_PASTE).len(), MAX_PASTE);
    let p = ok(&pad(MAX_PASTE));
    assert_eq!(p.auth, bearer());
    // Too long is said before anything else, even for text that is not curl at all.
    assert_eq!(refused(&"x".repeat(MAX_PASTE + 1)), CurlError::TooLong);
}

#[test]
fn hostile_lines_do_not_panic() {
    // Unbalanced quotes.
    for text in [
        format!("curl -H \"Authorization: Bearer {BEARER} https://api.example.com/x"),
        format!("curl -H 'Authorization: Bearer {BEARER} https://api.example.com/x"),
        format!("curl $'-H Authorization: Bearer {BEARER} https://api.example.com/x"),
        "curl https://api.example.com/x \\".to_string(),
        "curl https://api.example.com/x '".to_string(),
    ] {
        assert_eq!(refused(&text), CurlError::Unreadable);
    }
    // A URL with user info: the base rule refuses it, and the whole paste with it.
    for text in [
        format!("curl https://bob:{PASSWORD}@api.example.com/x"),
        format!("curl https://{OTHER_KEY}@api.example.com/x"),
        format!("curl 'https://api.example.com@{OTHER_KEY}.evil.example/x'"),
        format!("curl 'https://bob:{PASSWORD}@api.example.com?x=1'"),
    ] {
        assert_eq!(refused(&text), CurlError::Unreadable);
    }
    // Many options: read, in linear time.
    let many = format!("curl{} https://api.example.com/x -H 'Authorization: Bearer {BEARER}'", " -s".repeat(10_000));
    assert!(many.len() < MAX_PASTE);
    assert_eq!(ok(&many).auth, bearer());
    let many_h = format!("curl https://api.example.com/x{}", " -H 'X: y'".repeat(5_000));
    assert_eq!(refused(&many_h), CurlError::Unreadable);
    let many_q = format!("curl 'https://api.example.com/x?{}'", "a=1&".repeat(10_000));
    let _ = curl::parse(&many_q);
    // NUL bytes and other control bytes.
    for text in [
        format!("curl https://api.example.com/x\0 -H 'Authorization: Bearer {BEARER}'"),
        format!("curl -H 'Authorization: Bearer {BEARER}\0' https://api.example.com/x"),
        format!("curl -H 'X-A: b\u{7}' https://api.example.com/x -H 'Authorization: Bearer {BEARER}'"),
        "curl \0".to_string(),
    ] {
        assert_eq!(refused(&text), CurlError::Unreadable);
    }
    // Odd shapes: never a panic, whatever the answer.
    let odd = [
        "curl", "curl ", "curl -", "curl --", "curl -H", "curl -u", "curl --url", "curl -X", "curl -H ''", "curl -H ':'",
        "curl -H ': v' https://a.example", "curl https://", "curl https:///x", "curl https://[::1", "curl https://[::1]:99999/",
        "curl 'https://a.example/%'", "curl 'https://a.example/%zz'", "curl 'https://a.example/../x'", "curl https://a.example/?",
        "curl https://a.example/?&&=&", "curl -G -d '' https://a.example", "curl -G -d = https://a.example",
        "curl \"\\", "curl $'\\", "curl $'", "curl ^", "curl `", "curl \\\r", "curl 'a'\"b\"$'c'", "curl \u{feff}https://a.example",
        "curl -H 'Authorization: Basic ' https://a.example", "curl -H 'Authorization: Basic ==' https://a.example",
        "curl -u : https://a.example", "curl -u '' https://a.example", "curl https://a.example/ä", "curl 'https://ä.example/'",
        "curl https://a.example:0/", "curl https://a.example:/", "curl https://a.example\\@b.example/",
    ];
    for text in odd {
        let _ = curl::parse(text);
    }
    // Every prefix of a long valid command, cut at every byte boundary.
    let full = format!(
        "curl -sS -X POST 'https://api.example.com/v1/x?a=1&api_key={QUERY_KEY}' -H \"Authorization: Bearer {BEARER}\" -u alice:{PASSWORD} $'-HX-Y: z' --data-raw 'q' `\r\n -b c=d"
    );
    for i in 0..=full.len() {
        if let Some(Ok(p)) = full.get(..i).map(curl::parse) {
            assert_clean(&p);
        }
    }
}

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
        format!("curl -H 'X-Api-Version: 2024-01-01' -H 'X-Tenant: acme' -H 'Authorization: Bearer {BEARER}' https://api.example.com/v1/items"),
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
        format!("curl 'https://acct.blob.example.net/c/b?sv=2022-11-02&sp=r&se=2030-01-01T00:00:00Z&sig={QUERY_KEY}%2B%3D'"),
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
    // A Basic value of a lone user name: the user name is the key.
    let p = ok(&format!("curl -H 'Authorization: Basic {}' https://api.example.com/x", b64("nocolon")));
    assert_eq!(secret(&p, "username").as_deref(), Some("nocolon"));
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

    // A SAS URL carries a signature that expires: not a stored key, refused whole. //
    assert_eq!(refused(&format!("curl 'https://acct.blob.example.net/c/b?sv=2022-11-02&sp=r&se=2030-01-01T00:00:00Z&sig={QUERY_KEY}%2B%3D'")), CurlError::Unreadable);
    // A query key stored decoded (the engine encodes it again).
    let p = ok(&format!("curl 'https://api.example.com/v1/s?api_key={QUERY_KEY}%2B%3D'"));
    assert_eq!(secret(&p, "value"), Some(format!("{QUERY_KEY}+=")));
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
    let p = ok(&format!("curl -H \"Authorization: Bearer {BEARER}\\\"hi\\\"\" https://api.example.com/v1/items")); // (a version header keeps a date or a version only)
    assert_eq!(secret(&p, "token"), Some(format!("{BEARER}\"hi\""))); // (a version header keeps a date or a version only)
    // A prompt, and what follows a pipe, are not the command.
    let p = ok(&format!("$ curl -s https://api.example.com/v1/items -H 'Authorization: Bearer {BEARER}' | jq .items"));
    want_items(&p);
    assert!(curl::looks_like_curl("  $ curl https://x"));
    assert!(curl::looks_like_curl("> curl.exe -s https://x"));
    assert!(curl::looks_like_curl("curl\thttps://x"));
    assert!(!curl::looks_like_curl("curly https://x"));
    assert!(!curl::looks_like_curl("https://api.example.com"));
    assert!(curl::looks_like_curl("curl")); // (the word curl alone goes to the parser)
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
    assert!(p.fixed_headers.is_empty()); // (X-Tenant is not on the allow-list)
    assert!(p.dropped_headers);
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
    let headers = |n: usize| (0..n).map(|i| format!(" -H 'X-H{i}-Version: v{i}'")).collect::<String>();
    let p = ok(&format!("curl https://api.example.com/x{}", headers(8)));
    assert_eq!(p.fixed_headers.len(), 8);
    assert_eq!(refused(&format!("curl https://api.example.com/x{}", headers(9))), CurlError::Unreadable);
    let p = ok(&format!("curl https://api.example.com/x -H 'OpenAI-Beta: abc=v1{}'", ",b=v1".repeat(50))); // (a version header keeps a date or a version only)
    assert!(p.fixed_headers.is_empty()); // (a version header keeps a date or a version only)
    assert_eq!(refused(&format!("curl https://api.example.com/x -H 'OpenAI-Beta: abcd=v1{}'", ",b=v1".repeat(50))), CurlError::Unreadable); // (a version header keeps a date or a version only)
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
    let p = ok(&format!("curl -H 'X-Api-Version: 2099-01-02' -H 'Authorization: Bearer {BEARER}' https://api.example.com/v1/runs-visible")); // (a version header keeps a date or a version only)
    assert_eq!(p.fixed_headers.len(), 1);
    let dbg = format!("{p:?}");
    assert!(!dbg.contains("2099-01-02") && !dbg.contains("runs-visible") && !dbg.contains(NEEDLE)); // (a version header keeps a date or a version only)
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
    let many_h = format!("curl https://api.example.com/x{}", " -H 'X-Version: 1'".repeat(3_000)); // (a version header keeps a date or a version only)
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

// ---------------------------------------------------------------------------------------
// 60 probe shapes. The rule takes the strict side: losing the
// example or refusing a paste is acceptable, a plain secret never is.

/// Hostile inputs, every one either refused or read with nothing plain.
fn review_probes() -> Vec<String> {
    let n = NEEDLE;
    let jwt = format!("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ4In0.{n}Sig0123");
    vec![
        format!("curl -X POST -H 'Content-type: application/json' --data '{{\"text\":\"hi\"}}' https://hooks.slack.com/services/T0AAAAAAA/B0BBBBBBB/{n}AbCdEfGhIjKlMnO"),
        format!("curl -X POST -H 'Content-type: application/json' --data '{{\"text\":\"hi\"}}' https://hooks.slack.com/services/T0AAAAAAA/B0BBBBBBB/{n}abcdefghijklmno"),
        format!("curl -H 'Content-Type: application/json' -d '{{\"content\":\"x\"}}' https://discord.com/api/webhooks/123456789012345678/{n}-AbCdEfGh_IjKlMnOpQrStUvWxYz0123456789abcdefghijklmnopqrstu"),
        format!("curl https://api.telegram.org/bot123456789:AAH{n}-xyzABCdefGHIjklMNOpqr/getMe"),
        format!("curl -X POST https://hooks.zapier.com/hooks/catch/1234567/{n}/ -d a=b"),
        format!("curl 'https://acct.blob.core.windows.net/c/b.txt?sv=2022-11-02&ss=b&srt=o&sp=r&se=2026-12-31T00:00:00Z&st=2026-12-01T00:00:00Z&spr=https&sig={n}AbC%2Bdef%3D'"),
        format!("curl 'https://bucket.s3.amazonaws.com/obj.txt?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIA{n}X%2F20261207%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20261207T000000Z&X-Amz-Expires=3600&X-Amz-SignedHeaders=host&X-Amz-Security-Token={n}tok&X-Amz-Signature={n}0123456789abcdef0123456789abcdef0123456789abcdef0123456'"),
        format!("curl -b 'session={n}1' https://app.example.com/api/me"),
        format!("curl -H 'Cookie: session={n}1; theme=dark' https://app.example.com/api/me"),
        "curl -K secrets.txt https://api.example.com/x".to_string(),
        format!("curl https://api.example.com/v1/charges -u {n}1:"),
        format!("curl https://api.example.com/v1/charges -u {n}1"),
        format!("curl -H 'Authorization: Basic {}' https://api.example.com/v1/me", b64(&format!("{n}1:"))),
        "curl -H @headers.txt https://api.example.com/x".to_string(),
        format!("curl https://{n}1x.ngrok.example/api"),
        format!("curl https://{n}0123456789abcdef.example.com/api"),
        format!("curl 'https://api.example.com/v1/items#{n}AbC0123'"),
        format!("curl -G https://api.example.com/v1/s --data-urlencode 'api_key={n}AbC0123' --data-urlencode 'q=a b'"),
        format!("curl -G https://api.example.com/v1/s -d '{n}1'"),
        format!("curl -G https://api.example.com/v1/s -d 'q=1' -d 'apiPass={n}1'"),
        format!("curl -G https://api.example.com/v1/s -d '{n}1=1'"),
        format!("curl --url https://api.example.com/v1/items -H 'Authorization: Bearer {n}AbC0123'"),
        "curl -H \"Authorization: Bearer $(cat token.txt)\" https://api.example.com/v1/items".to_string(),
        format!("curl 'https://app.example.com/api/graphql?op=Me' \\\n  -H 'accept: */*' \\\n  -H 'accept-language: en-US,en;q=0.9' \\\n  -H 'content-type: application/json' \\\n  -b 'sid={n}1; _ga=GA1.1.1' \\\n  -H 'origin: https://app.example.com' \\\n  -H 'priority: u=1, i' \\\n  -H 'referer: https://app.example.com/home' \\\n  -H 'sec-ch-ua: \"Chromium\";v=\"131\"' \\\n  -H 'sec-ch-ua-mobile: ?0' \\\n  -H 'sec-fetch-mode: cors' \\\n  -H 'user-agent: Mozilla/5.0' \\\n  -H 'x-csrf-token: {n}2' \\\n  -H 'x-client-data: CIa2yQEIo7bJAQ==' \\\n  -H 'x-request-id: 4f1c' \\\n  --data-raw '{{\"q\":\"x\"}}'"),
        format!("curl.exe -sS `\r\n  -H \"Authorization: Bearer {n}AbC0123\" `\r\n  \"https://api.example.com/v1/items?limit=5\""),
        format!("curl --json '{{\"api_key\":\"{n}1\"}}' https://api.example.com/v1/items"),
        format!("curl -F 'api_key={n}1' -F 'file=x' https://api.example.com/v1/upload"),
        format!("curl --aws-sigv4 'aws:amz:us-east-1:execute-api' --user 'AKIAEXAMPLE:{n}1' https://abc.execute-api.us-east-1.amazonaws.com/prod/x"),
        format!("curl https://api.example.com/v1/verify/{jwt}"),
        format!("curl https://api.example.com/v1/a; curl -H 'Authorization: Bearer {n}1' https://api.example.com/v1/b"),
        format!("curl -H 'X-Tenant: acme' https://api.example.com/v1/a && curl -H 'X-Tenant: {n}1' https://b.example.com"),
        format!("curl --header 'X-Api-Key: {n}AbC0123' --header 'X-Api-Key: {n}Second99' https://api.example.com/v1"),
        format!("curl -H 'aUtHoRiZaTiOn: bEaReR {n}AbC0123' -H 'X-API-KEY: {n}2' https://api.example.com/v1"),
        format!("curl -XGET -H 'Authorization: Bearer {n}AbC0123' https://api.example.com/v1/items"),
        format!("curl -H 'Authorization: Bearer {n}AbC0123' -- https://api.example.com/v1/items"),
        format!("curl -H 'X-Pass: {n}1' https://api.example.com/v1/items"),
        format!("curl -H 'X-Forwarded-Bearer: x' -H 'X-Upstream: Bearer {n}1' https://api.example.com/v1/items"),
        format!("curl https://api.example.com/hook/{n}+AbCdEf12"),
        format!("curl https://api.example.com/hook/{n}%2BAbCdE1"),
        format!("curl https://api.example.com/trigger/{n}abcdef0123456"),
        format!("curl -H 'Authorization: {n}1 xyz' https://api.example.com/v1"),
        format!("curl -X GET -d 'token={n}1' https://api.example.com/v1/x"),
        format!("curl https://api.example.com/v1/x?a=1&api_key={n}AbC0123 -H 'X: y'"),
        format!("curl -H \"X-Api-Key: {n}AbC0123\" ^\r\n https://api.example.com/v1"),
        format!("sudo curl -H 'Authorization: Bearer {n}AbC0123' https://api.example.com/v1"),
        format!("PS C:\\> curl.exe -H 'Authorization: Bearer {n}AbC0123' https://api.example.com/v1"),
        format!("curl --request-target '/v1/x?token={n}1' https://api.example.com/"),
        format!("curl -e 'https://x/?t={n}1' -A '{n}2' https://api.example.com/v1"),
        format!("curl -Uri https://api.example.com/v1/{n}1 -Headers @{{Authorization=\"Bearer {n}2\"}}"),
        format!("curl 'https://api.example.com/v1/x?{n}AbC0123'"),
        format!("curl 'https://api.example.com/v1;jsessionid={n}1/x'"),
        format!("curl -H 'X-Custom: id {n}1' https://api.example.com/v1"),
        format!("curl -u 'sk_live_{n}:' https://api.example.com/v1"),
        format!("curl --proxy-header 'X-Proxy-Thing: {n}1' https://api.example.com/v1"),
        format!("curl -H 'X-Hub-Signature-256: sha256={n}1' https://api.example.com/v1"),
        format!("curl -G --data-urlencode '={n}1' https://api.example.com/v1"),
        format!("curl -H 'X-Api-Pwd: {n}1' https://api.example.com/v1"),
        format!("curl -H 'X-Creds: {n}1' https://api.example.com/v1"),
        format!("curl https://u:{n}1@api.example.com/v1"),
        format!("curl http://localhost:8080/v1 -H 'Authorization: Bearer {n}AbC0123'"),
        // 47 more shapes (N01 to N47).
        format!("env -i X=1 curl -H 'Authorization: Bearer {n}AbC0123' https://api.example.com/v1"), // N01
        format!("env API_KEY={n}AbC0123 curl https://api.example.com/v1 -H 'Authorization: Bearer $API_KEY'"), // N02
        format!("API_KEY={n}1 curl https://api.example.com/v1/x"), // N03
        format!("sudo -u bob curl -H 'Authorization: Bearer {n}AbC0123' https://api.example.com/v1"), // N04
        format!("time -p curl -H 'Authorization: Bearer {n}AbC0123' https://api.example.com/v1"), // N05
        format!("time curl -H 'X-Api-Key: {n}AbC0123' https://api.example.com/v1"), // N06
        format!("% curl -H 'X-Api-Key: {n}AbC0123' https://api.example.com/v1"), // N07
        format!("# curl -H 'X-Api-Key: {n}AbC0123' https://api.example.com/v1"), // N08
        format!("C:\\Users\\me>curl.exe -H \"Authorization: Bearer {n}AbC0123\" https://api.example.com/v1"), // N09
        format!("curl -H 'X-Note: a>b' -H 'Authorization: Bearer {n}AbC0123' https://api.example.com/v1"), // N10
        format!("PS C:\\src> curl.exe -H 'X-Api-Version: 1>{n}1' https://api.example.com/v1"), // N11
        format!("curl -H 'X-Api-Version: {n}' https://api.example.com/v1"), // N12
        format!("curl -H 'X-Api-Version: {n}1' https://api.example.com/v1"), // N13
        format!("curl -H 'x-secret-version: {n}1' https://api.example.com/v1"), // N14
        format!("curl -H 'OpenAI-Beta: {n}' https://api.example.com/v1"), // N15
        format!("curl https://api.example.com/v1/{n}ab"), // N16
        format!("curl https://api.example.com/v1/{n}abcdefghij"), // N17
        format!("curl https://api.example.com/v1/{n}-ab12-cdef"), // N18
        "curl https://api.example.com/v1/zq7can.ary_ab~cd12".to_string(), // N19
        format!("curl https://evilhooks.slack.com/services/T0/B0/{n}"), // N20
        format!("curl https://hooks.slack.com.evil.test/services/T0/B0/{n}"), // N21
        format!("curl https://eu.hooks.slack.com/services/T0/B0/{n}"), // N22
        format!("curl 'https://d1.cloudfront.net/a.mp4?Expires=1767225600&Signature={n}AbC&Key-Pair-Id=K2ABC'"), // N23
        format!("curl 'https://cdn.example.com/f?token={n}1&exp=1767225600'"), // N24
        format!("curl -G https://storage.googleapis.com/b/o -d 'X-Goog-Credential=x' -d 'X-Goog-Signature={n}abc'"), // N25
        format!("curl 'https://cdn.example.com/f?hmac={n}1&expires_in=60'"), // N26
        format!("curl -H 'Authorization: Basic {}' https://api.example.com/v1/me", b64(&format!("{n}1"))), // N27
        "curl -u alice: https://api.example.com/v1".to_string(), // N28
        format!("curl -u :{n}1 https://api.example.com/v1"), // N29
        format!("curl -u {n}:pw https://api.example.com/v1"), // N30
        format!("curl https://{n}.example.com/v1"), // N31
        format!("curl https://{n}1.example.com/v1"), // N32
        "curl 'https://api.example.com/v1?zq%37canary=1'".to_string(), // N33
        format!("echo hi && curl -H 'X-Api-Key: {n}AbC0123' https://api.example.com/v1"), // N34
        format!("X=1 Y={n}2 curl https://api.example.com/v1"), // N35
        format!("sudo env T={n}AbC123 curl https://api.example.com/v1"), // N36
        format!("\"curl\" -H 'X-Api-Key: {n}AbC0123' https://api.example.com/v1"), // N37
        format!("curl\" -H \"X-Api-Key: {n}AbC0123\" https://api.example.com/v1"), // N38
        format!("/usr/bin/curl -u {n}1: https://api.example.com/v1"), // N39
        format!("C:\\Windows\\System32\\curl.exe -H \"X-Api-Key: {n}AbC0123\" https://api.example.com/v1"), // N40
        format!("PS C:\\> & curl.exe -H 'X-Api-Key: {n}AbC0123' https://api.example.com/v1"), // N41
        format!("curl -H 'X-Thing: Token {n}1' https://api.example.com/v1"), // N42
        format!("curl -H 'X-Thing: k={n}1' https://api.example.com/v1"), // N43
        format!("TOKEN='{n}1' curl https://api.example.com/v1"), // N44
        format!("$ K={n}1 curl https://api.example.com/v1"), // N45
        format!("curl https://acme.webhook.office.com/webhookb2/{n}"), // N46
        "curl -H 'X-Api-Version: zqcanaryab' https://api.example.com/v1".to_string(), // N47
    ]
}

/// The probes that may leave a fixture secret plain: exactly the limit
/// and the documented case (a short, ordinary-looking secret under the piece rule), nothing else.
const DOCUMENTED_LIMIT: [usize; 5] = [
    76, // An 11-character path piece with one run of digits (under 12)
    80, // A 9-character path word under a host that only looks like a webhook host
    81, // The same under `hooks.slack.com.evil.test`
    90, // A 9-character user name given with a password
    91, // A 9-character host label with one run of digits
];

#[test]
fn every_review_probe_leaves_nothing_plain() {
    let probes = review_probes();
    assert_eq!(probes.len(), 107); // (the 47 new shapes)
    let mut leaks = Vec::new();
    for (i, text) in probes.iter().enumerate() {
        match curl::parse(text) {
            Ok(p) => {
                if plain_text(&p).contains(NEEDLE) || format!("{p:?}").contains(NEEDLE) {
                    leaks.push(i + 1);
                }
            }
            Err(e) => assert!(!format!("{e} {e:?}").contains(NEEDLE)),
        }
    }
    assert_eq!(leaks, DOCUMENTED_LIMIT, "probes that leave a fixture secret plain"); // (only the documented limit)
}

#[test]
fn a_lone_user_name_is_the_key() {
    let secret_user = Auth::Basic { username: "username".into(), password: "password".into(), username_is_secret: true };
    for text in [
        format!("curl https://api.example.com/v1/charges -u {SHORT_SECRET}:"),
        format!("curl https://api.example.com/v1/charges -u {SHORT_SECRET}"),
        format!("curl -H 'Authorization: Basic {}' https://api.example.com/v1/me", b64(&format!("{SHORT_SECRET}:"))),
        format!("curl -H 'Authorization: Basic {}' https://api.example.com/v1/me", b64(SHORT_SECRET)),
    ] {
        let p = ok(&text);
        assert_eq!(p.auth, secret_user);
        assert!(p.plain.is_empty());
        assert_eq!(secret(&p, "username").as_deref(), Some(SHORT_SECRET));
        assert_clean(&p);
    }
    // An ordinary-looking lone user name is the key all the same: no shape rule decides it.
    for text in ["curl -u alice: https://api.example.com/v1", "curl -u alice https://api.example.com/v1"] {
        let p = ok(text);
        assert_eq!(p.auth, secret_user);
        assert!(p.plain.is_empty());
        assert_eq!(secret(&p, "username").as_deref(), Some("alice"));
    }
    // With a password, a user name that trips the piece rule is a secret too.
    let p = ok(&format!("curl -u acct{SHORT_SECRET}x:{PASSWORD} https://api.example.com/v1"));
    assert_eq!(p.auth, secret_user);
    assert_clean(&p);
    // An ordinary user name with a password stays plain.
    assert_eq!(ok(&format!("curl -u alice:{PASSWORD} https://api.example.com/v1")).plain.get("username").map(String::as_str), Some("alice"));
    // A variable as the user.
    assert_eq!(refused("curl -u '$U:pw' https://api.example.com/v1"), CurlError::VariableKey);
}

#[test]
fn a_path_is_judged_piece_by_piece() {
    for text in [
        format!("curl https://api.example.com/hook/{SHORT_SECRET}abc"),         // 12+ with a letter and a digit
        "curl https://api.example.com/t/abcdefghijklmnopqrstu".to_string(),     // 20+ of any kind
        "curl https://api.example.com/t/ab+cd".to_string(),                     // a `+`
        "curl https://api.example.com/t/ab%2Fcd".to_string(),                   // a `%`
        "curl 'https://api.example.com/t/k=AbCdEf0123456789'".to_string(),      // a `;,=:&@` part
        "curl 'https://api.example.com/t/x=ghp_abc'".to_string(),               // a key prefix in a `;,=:&@` part only
        "curl https://api.example.com/t/x-ab12cd34ef56-y".to_string(),           // a `-_.~` piece
        "curl https://hooks.zapier.com/hooks/catch/1/abc/".to_string(),         // a webhook host
        "curl https://x.webhook.office.com/webhookb2/abc".to_string(),
        "curl https://discordapp.com/api/webhooks/1/abc".to_string(),
        "curl https://maker.ifttt.com/trigger/e/with/key/abc".to_string(),
        "curl https://outlook.office.com/webhook/abc".to_string(),
        "curl https://api.telegram.org/botabc/getMe".to_string(),
        "curl https://hooks.slack.com/services/a/b/c".to_string(),
    ] {
        let p = ok(&text);
        assert!(p.path_key);
        assert_eq!(p.example, None);
        assert_eq!(p.test, None);
        assert_eq!(p.base_url.matches('/').count(), 2, "the base is the origin");
    }
    // Ordinary paths, and hosts that only look like a webhook host, keep their example.
    for (text, ex) in [
        ("curl https://api.example.com/v1/users/42/orders/ord123abc", "GET /v1/users/42/orders/ord123abc"),
        ("curl https://api.example.com/repos/rust-lang/rust/issues", "GET /repos/rust-lang/rust/issues"),
        ("curl https://notdiscord.com/api/webhooks", "GET /api/webhooks"),
        ("curl https://discord.com/api/users/me", "GET /api/users/me"),
    ] {
        assert_eq!(ok(text).example.as_deref(), Some(ex));
    }
}

#[test]
fn query_names_are_judged_and_signed_urls_are_refused() {
    // A name that trips the piece rule: no example, and the name is nowhere.
    let p = ok(&format!("curl -G https://api.example.com/v1/s -d '{SHORT_SECRET}abc=1' -H 'Authorization: Bearer {BEARER}'"));
    assert!(p.path_key);
    assert_eq!(p.example, None);
    assert_clean(&p);
    let p = ok(&format!("curl 'https://api.example.com/v1/s?{SHORT_SECRET}abc={QUERY_KEY}'"));
    assert!(!format!("{:?}", p.auth).contains(NEEDLE));
    assert_clean(&p);
    // A random name: refused.
    assert_eq!(refused("curl 'https://api.example.com/v1/s?AbCdEfGh12345678=1'"), CurlError::Unreadable);
    // URLs that carry a signature.
    for q in [
        "sig=abc",
        "Signature=abc",
        "X-Amz-Signature=abc&X-Amz-Date=1",
        "x-goog-signature=abc",
        "token=abc&expires=1",
        "token=abc&se=1",
    ] {
        assert_eq!(refused(&format!("curl 'https://api.example.com/v1/f?{q}'")), CurlError::Unreadable);
    }
    assert_eq!(refused("curl -G https://api.example.com/v1/f -d token=abc -d Expires=1"), CurlError::Unreadable);
    // A token alone is a key, not a signature.
    assert_eq!(ok(&format!("curl 'https://api.example.com/v1/f?token={QUERY_KEY}'")).auth, Auth::Query { param: "token".into(), value: "value".into() });
}

#[test]
fn fixed_headers_come_from_the_allow_list_only() {
    let p = ok(&format!(
        "curl https://api.example.com/v1 -H 'anthropic-version: 2023-06-01' -H 'X-GitHub-Api-Version: 2022-11-28' -H 'OpenAI-Beta: assistants=v2' -H 'X-Tenant: acme' -H 'Authorization: Bearer {BEARER}'"
    ));
    assert_eq!(
        p.fixed_headers,
        [
            ("anthropic-version".to_string(), "2023-06-01".to_string()),
            ("X-GitHub-Api-Version".to_string(), "2022-11-28".to_string()),
            ("OpenAI-Beta".to_string(), "assistants=v2".to_string()),
        ]
    );
    assert!(p.dropped_headers);
    // No other header is dropped: the flag stays off; browser noise is not counted.
    let p = ok(&format!("curl https://api.example.com/v1 -H 'Accept: application/json' -H 'User-Agent: x' -H 'Authorization: Bearer {BEARER}'"));
    assert!(!p.dropped_headers);
    // An allow-listed name with a value that trips the piece rule: not kept.
    let p = ok(&format!("curl https://api.example.com/v1 -H 'X-Api-Version: {SHORT_SECRET}abc' -H 'Authorization: Bearer {BEARER}'"));
    assert!(p.fixed_headers.is_empty());
    assert_clean(&p);
    // A value that starts with a scheme word is a credential, whatever the name.
    let p = ok(&format!("curl https://api.example.com/v1 -H 'X-Upstream: Bearer {SHORT_SECRET}'"));
    assert_eq!(p.auth, header("X-Upstream", Some("Bearer ")));
    assert_eq!(secret(&p, "value").as_deref(), Some(SHORT_SECRET));
    assert_clean(&p);
    let p = ok(&format!("curl https://api.example.com/v1 -H 'X-Api-Version: Bearer {SHORT_SECRET}' -H 'Authorization: Bearer {BEARER}'"));
    assert!(p.fixed_headers.is_empty() && p.more_keys);
    // The new name parts.
    for name in ["X-Api-Pwd", "X-Creds", "X-Pass", "X-Bearer", "X-Jwt", "X-Cookie-Thing", "X-Otp", "X-Pin"] {
        let p = ok(&format!("curl https://api.example.com/v1 -H 'Authorization: Bearer {BEARER}' -H '{name}: {SHORT_SECRET}'"));
        assert!(p.fixed_headers.is_empty() && p.more_keys);
        assert_clean(&p);
    }
    // `--proxy-header` with a credential's name is a further key.
    assert!(ok(&format!("curl --proxy-header 'X-Token: {SHORT_SECRET}' https://api.example.com/v1")).more_keys);
    // `""` next to a double-quoted word.
    assert_eq!(refused("curl -H \"X-Api-Version: a\"\"b\" https://api.example.com/v1"), CurlError::Unreadable);
}

#[test]
fn hosts_and_prefix_words_are_judged_piece_by_piece() {
    for host in ["exampleapp-stage-web-api.central.cloudapp.azure.com", "api.example-service1.com"] {
        assert_eq!(ok(&format!("curl https://{host}/v1")).base_url, format!("https://{host}"));
    }
    for host in [format!("{SHORT_SECRET}1x.ngrok.example"), "app-ab12cd34ef56.example.com".to_string(), "abcdefghijklmnopqrstuv.example.com".to_string()] {
        assert_eq!(refused(&format!("curl https://{host}/v1")), CurlError::Unreadable);
    }
    // The prefix word: letters and `-`, at most 16.
    assert_eq!(ok(&format!("curl -H 'Authorization: Klaviyo-API-Key {HEADER_KEY}' https://api.example.com/v1")).auth, header("Authorization", Some("Klaviyo-API-Key ")));
    for word in [SHORT_SECRET.to_string(), "Abc1".to_string(), "AbcdefghijklmnopQ".to_string()] {
        assert_eq!(refused(&format!("curl -H 'Authorization: {word} {HEADER_KEY}' https://api.example.com/v1")), CurlError::Unreadable);
    }
}

#[test]
fn a_command_behind_a_prompt_or_leading_words_is_read() {
    for text in [
        format!("sudo curl -H 'Authorization: Bearer {BEARER}' https://api.example.com/v1"),
        format!("time curl -H 'Authorization: Bearer {BEARER}' https://api.example.com/v1"),
        format!("env A=1 curl -H 'Authorization: Bearer {BEARER}' https://api.example.com/v1"),
        format!("X=1 Y=2 curl -H 'Authorization: Bearer {BEARER}' https://api.example.com/v1"),
        format!("PS C:\\Users\\me> curl.exe -H 'Authorization: Bearer {BEARER}' https://api.example.com/v1"),
        format!("C:\\Users\\me>curl.exe -H \"Authorization: Bearer {BEARER}\" https://api.example.com/v1"),
        format!("% curl -H 'Authorization: Bearer {BEARER}' https://api.example.com/v1"),
        format!("# curl -H 'Authorization: Bearer {BEARER}' https://api.example.com/v1"),
        format!("/usr/bin/curl -H 'Authorization: Bearer {BEARER}' https://api.example.com/v1"),
        format!("C:\\Windows\\System32\\curl.exe -H \"Authorization: Bearer {BEARER}\" https://api.example.com/v1"),
    ] {
        assert!(curl::looks_like_curl(&text));
        let p = ok(&text);
        assert_eq!(p.auth, bearer());
        assert_eq!(p.base_url, "https://api.example.com");
        assert_clean(&p);
    }
    // Other text before the command word: it goes to the parser, which refuses it.
    for text in [
        format!("sudo -E curl -H 'Authorization: Bearer {BEARER}' https://api.example.com/v1"),
        format!("command curl -H 'Authorization: Bearer {BEARER}' https://api.example.com/v1"),
        format!("TOKEN=\"{BEARER}\" curl https://api.example.com/v1"),
        format!("watch -n1 curl -H 'Authorization: Bearer {BEARER}' https://api.example.com/v1"),
    ] {
        assert!(curl::looks_like_curl(&text));
        assert_eq!(refused(&text), CurlError::Unreadable);
    }
    // An address is never taken for a command.
    assert!(!curl::looks_like_curl("https://example.com/tools/curl"));
    assert!(!curl::looks_like_curl("https://api.example.com/v1"));
}

// ---------------------------------------------------------------------------------------
// a grouped token is judged whole; a version header's value is a date
// or a version; a stray quote on the command word.

#[test]
fn a_grouped_token_is_judged_whole() {
    for text in [
        format!("curl https://api.example.com/v1/{NEEDLE}-ab12-cdef"),
        format!("curl https://api.example.com/v1/{NEEDLE}-ABCD-EFGH-1234-WXYZ"),
        "curl https://api.example.com/v1/ABCD-EFGH-1234-WXYZ".to_string(),
        format!("curl -G https://api.example.com/v1/s -d '{NEEDLE}-ab12-cd=1'"),
        format!("curl 'https://api.example.com/v1/x;k={NEEDLE}-ab12-cd'"),
    ] {
        let p = ok(&text);
        assert!(p.path_key);
        assert_eq!(p.example, None);
        assert_eq!(p.test, None);
        assert_clean(&p);
        assert!(!plain_text(&p).contains("ABCD-EFGH"));
    }
    // A grouped user name given with a password is a secret.
    let p = ok(&format!("curl -u {NEEDLE}-ab12-cd:{PASSWORD} https://api.example.com/v1"));
    assert!(p.plain.is_empty());
    assert_clean(&p);
    // A `%` in a query name.
    let p = ok("curl 'https://api.example.com/v1?zq%37canary=1'");
    assert!(p.path_key && p.example.is_none());
    assert!(!plain_text(&p).contains("zq%37"));
    // The line keeps its example; host labels keep the piece-only rule.
    let p = ok(&format!(
        "curl 'https://exampleapp-stage-web-api.central.cloudapp.azure.com/public/v1/jobs/runs?changed_since=2026-11-01&limit=10' -H 'Authorization: Bearer {BEARER}'"
    ));
    assert_eq!(p.base_url, "https://exampleapp-stage-web-api.central.cloudapp.azure.com");
    assert_eq!(p.example.as_deref(), Some("GET /public/v1/jobs/runs?changed_since=…&limit=…"));
}

#[test]
fn a_version_header_keeps_only_a_date_or_a_version() {
    let p = ok(&format!(
        "curl https://api.example.com/v1 -H 'anthropic-version: 2023-06-01' -H 'X-GitHub-Api-Version: 2022-11-28' -H 'Notion-Version: 2022-06-28' -H 'api-version: 2024-02-15-preview' -H 'OpenAI-Beta: assistants=v2' -H 'X-Api-Version: v1.2.3' -H 'Authorization: Bearer {BEARER}'"
    ));
    let kept: Vec<&str> = p.fixed_headers.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(kept, ["anthropic-version", "X-GitHub-Api-Version", "Notion-Version", "api-version", "OpenAI-Beta", "X-Api-Version"]);
    assert!(!p.dropped_headers);
    for (name, value) in [
        ("X-Api-Version", NEEDLE),
        ("OpenAI-Beta", NEEDLE),
        ("X-Api-Version", "zqcanaryab"),
        ("X-Api-Version", "2023-06-01-zq7canary"),
        ("X-Api-Version", "1.2.3.4.5.6.7.8.9.10"),
        ("OpenAI-Beta", "assistants=zq7canary"),
        ("api-version", "2024-02-15-preview1"),
    ] {
        let p = ok(&format!("curl https://api.example.com/v1 -H '{name}: {value}' -H 'Authorization: Bearer {BEARER}'"));
        assert!(p.fixed_headers.is_empty());
        // Dropped and said, or (a key's shape) counted as a further key: never kept plain.
        assert!(p.dropped_headers || p.more_keys);
        assert_clean(&p);
    }
}

#[test]
fn a_stray_quote_on_the_command_word_is_refused() {
    for text in [
        format!("curl\" -H \"X-Api-Key: {HEADER_KEY}\" https://api.example.com/v1"),
        format!("\"curl -H 'X-Api-Key: {HEADER_KEY}' https://api.example.com/v1"),
        format!("'curl\" -H 'X-Api-Key: {HEADER_KEY}' https://api.example.com/v1"),
    ] {
        assert!(curl::looks_like_curl(&text));
        assert_eq!(refused(&text), CurlError::Unreadable);
    }
    for text in [format!("\"curl\" -H 'X-Api-Key: {HEADER_KEY}' https://api.example.com/v1"), format!("'curl.exe' -H 'X-Api-Key: {HEADER_KEY}' https://api.example.com/v1")] {
        assert_eq!(ok(&text).auth, header("X-Api-Key", None));
    }
}

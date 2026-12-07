//! A pasted `curl` command, read for its address, its scheme and its key
//!
//! **The rule: nothing of the pasted text leaves [`parse`] as plain text unless the parser
//! is sure it is not a secret; when in doubt the whole paste is refused
//! ([`CurlError::Unreadable`]) and nothing of it is kept.** The plain text of a [`Parsed`]
//! (which an agent can later read) is exactly `base_url`, `fixed_headers`, `example`, `test`,
//! `plain` and the names in `auth`; every value that may be a key is a [`SecretValue`] or
//! dropped. No error carries any of the text, and `Parsed`'s `Debug` prints no secret, no
//! fixed header's value, no example and no test.
//!
//! Pure: no IO, no shell, no expansion, linear in the length of the text (bounded by
//! [`MAX_PASTE`]). The lexer reads POSIX quotes (`'…'`, `"…"` with `\"` and `\\`, `$'…'`),
//! `\`, `^` and backtick line continuations; whatever reads differently in two shells
//! (`''` inside a word, a backtick or `^` elsewhere, a line break with no continuation,
//! a byte outside visible ASCII outside quotes) is refused. Every option is looked up in
//! [`OPTIONS`], curl's own table (curl 8.21 `--help all`): one the table does not hold is
//! refused, since its argument could be a secret.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::arithmetic_side_effects)]

use std::collections::BTreeMap;
use std::fmt;

use zeroize::Zeroizing;

use crate::engine::url;
use crate::model::{self, Auth};
use crate::secret::SecretValue;

/// The most text the Address box takes as a paste; longer is [`CurlError::TooLong`], unread.
pub const MAX_PASTE: usize = 64 * 1024;

/// A header whose name holds one of these (ASCII case ignored) is never a fixed header,
/// whatever its value looks like: it is the key or a further key.
pub const CREDENTIAL_NAME_PARTS: [&str; 18] = [
    "auth", "token", "secret", "key", "session", "password", "passwd", "signature", "sig", "credential", "pass", "pwd", "cred", "bearer", "jwt",
    "cookie", "otp", "pin",
];

/// At most this many fixed headers, and this many bytes a value; over either the paste is
/// refused.
pub const MAX_FIXED_HEADERS: usize = 8;
pub const MAX_FIXED_VALUE: usize = 256;

/// What a pasted command gave. See the module docs for what is plain.
pub struct Parsed {
    /// Scheme, host and port (`https://api.example.com`, `https://h:8443`).
    pub base_url: String,
    /// How the key is sent. Its names (a header's, a query parameter's, a prefix word) are
    /// plain; its values are the `secrets`.
    pub auth: Auth,
    /// The key, by the scheme's field name (`token`, `password`, `username`, `value`).
    pub secrets: Vec<(String, SecretValue)>,
    /// Plain per-instance values: `username` for Basic when the user name is not key-shaped.
    pub plain: BTreeMap<String, String>,
    /// Headers sent with every request; agents can see them.
    pub fixed_headers: Vec<(String, String)>,
    /// Headers of the command were left out (only allow-listed ones are kept): the form says
    /// to add them in Advanced.
    pub dropped_headers: bool,
    /// A path segment (or a `name=value` part of one) had a key's shape: no example, no test.
    pub path_key: bool,
    /// `GET /v1/items?limit=…`: the method, the path and the query names, every value `…`,
    /// the credential's parameter left out.
    pub example: Option<String>,
    /// For a `GET`: the method and the path (no query) of a test request.
    pub test: Option<(String, String)>,
    /// The command holds more than one key (the first was taken).
    pub more_keys: bool,
}

impl fmt::Debug for Parsed {
    /// Names, flags and the base only: no secret, no plain value, no fixed header's value,
    /// no example, no test.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let secrets: Vec<&str> = self.secrets.iter().map(|(n, _)| n.as_str()).collect();
        let plain: Vec<&str> = self.plain.keys().map(String::as_str).collect();
        let headers: Vec<&str> = self.fixed_headers.iter().map(|(n, _)| n.as_str()).collect();
        f.debug_struct("Parsed")
            .field("base_url", &self.base_url)
            .field("auth", &self.auth)
            .field("secrets", &secrets)
            .field("plain", &plain)
            .field("fixed_headers", &headers)
            .field("dropped_headers", &self.dropped_headers)
            .field("path_key", &self.path_key)
            .field("example", &self.example.as_ref().map(|_| ".."))
            .field("test", &self.test.as_ref().map(|_| ".."))
            .field("more_keys", &self.more_keys)
            .finish()
    }
}

/// Why a paste was not read. Each has a fixed sentence; none carries any of the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CurlError {
    NotCurl,
    NoUrl,
    NotHttps,
    TooLong,
    Unreadable,
    VariableKey,
}

impl CurlError {
    pub fn sentence(&self) -> &'static str {
        match self {
            CurlError::NotCurl => "That is not a curl command.",
            CurlError::NoUrl => "That command has no address. Type the address and the key.",
            CurlError::NotHttps => "Keys are sent over https only. Type an https address and the key.",
            CurlError::TooLong => "That text is too long to read (at most 64 KiB). Type the address and the key.",
            CurlError::Unreadable => "Ferrum could not read that command safely. Type the address and the key.",
            CurlError::VariableKey => "The key in that command is a variable, not a key. Type the address, and the key in the Key box.",
        }
    }
}

impl fmt::Display for CurlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.sentence())
    }
}

impl std::error::Error for CurlError {}

/// curl's options (curl 8.21 `curl --help all`, plus the alias `--include`): long name,
/// short letter (`' '` for none), and whether it takes a value. `--help` is left out (its
/// value is optional). A known option that [`parse`] does not read is skipped with its value.
pub const OPTIONS: &[(&str, char, bool)] = &[
    ("abstract-unix-socket", ' ', true),
    ("alt-svc", ' ', true),
    ("anyauth", ' ', false),
    ("append", 'a', false),
    ("aws-sigv4", ' ', true),
    ("basic", ' ', false),
    ("ca-native", ' ', false),
    ("cacert", ' ', true),
    ("capath", ' ', true),
    ("cert", 'E', true),
    ("cert-status", ' ', false),
    ("cert-type", ' ', true),
    ("ciphers", ' ', true),
    ("compressed", ' ', false),
    ("compressed-ssh", ' ', false),
    ("config", 'K', true),
    ("connect-timeout", ' ', true),
    ("connect-to", ' ', true),
    ("continue-at", 'C', true),
    ("cookie", 'b', true),
    ("cookie-jar", 'c', true),
    ("create-dirs", ' ', false),
    ("create-file-mode", ' ', true),
    ("crlf", ' ', false),
    ("crlfile", ' ', true),
    ("curves", ' ', true),
    ("data", 'd', true),
    ("data-ascii", ' ', true),
    ("data-binary", ' ', true),
    ("data-raw", ' ', true),
    ("data-urlencode", ' ', true),
    ("delegation", ' ', true),
    ("digest", ' ', false),
    ("disable", 'q', false),
    ("disable-eprt", ' ', false),
    ("disable-epsv", ' ', false),
    ("disallow-username-in-url", ' ', false),
    ("dns-interface", ' ', true),
    ("dns-ipv4-addr", ' ', true),
    ("dns-ipv6-addr", ' ', true),
    ("dns-servers", ' ', true),
    ("doh-cert-status", ' ', false),
    ("doh-insecure", ' ', false),
    ("doh-url", ' ', true),
    ("dump-ca-embed", ' ', false),
    ("dump-header", 'D', true),
    ("ech", ' ', true),
    ("egd-file", ' ', true),
    ("engine", ' ', true),
    ("etag-compare", ' ', true),
    ("etag-save", ' ', true),
    ("expect100-timeout", ' ', true),
    ("fail", 'f', false),
    ("fail-early", ' ', false),
    ("fail-with-body", ' ', false),
    ("false-start", ' ', false),
    ("follow", ' ', false),
    ("form", 'F', true),
    ("form-escape", ' ', false),
    ("form-string", ' ', true),
    ("ftp-account", ' ', true),
    ("ftp-alternative-to-user", ' ', true),
    ("ftp-create-dirs", ' ', false),
    ("ftp-method", ' ', true),
    ("ftp-pasv", ' ', false),
    ("ftp-port", 'P', true),
    ("ftp-pret", ' ', false),
    ("ftp-skip-pasv-ip", ' ', false),
    ("ftp-ssl-ccc", ' ', false),
    ("ftp-ssl-ccc-mode", ' ', true),
    ("ftp-ssl-control", ' ', false),
    ("get", 'G', false),
    ("globoff", 'g', false),
    ("happy-eyeballs-timeout-ms", ' ', true),
    ("haproxy-clientip", ' ', true),
    ("haproxy-protocol", ' ', false),
    ("head", 'I', false),
    ("header", 'H', true),
    ("hostpubmd5", ' ', true),
    ("hostpubsha256", ' ', true),
    ("hsts", ' ', true),
    ("http0.9", ' ', false),
    ("http1.0", '0', false),
    ("http1.1", ' ', false),
    ("http2", ' ', false),
    ("http2-prior-knowledge", ' ', false),
    ("http3", ' ', false),
    ("http3-only", ' ', false),
    ("ignore-content-length", ' ', false),
    ("include", ' ', false),
    ("insecure", 'k', false),
    ("interface", ' ', true),
    ("ip-tos", ' ', true),
    ("ipfs-gateway", ' ', true),
    ("ipv4", '4', false),
    ("ipv6", '6', false),
    ("json", ' ', true),
    ("junk-session-cookies", 'j', false),
    ("keepalive-cnt", ' ', true),
    ("keepalive-time", ' ', true),
    ("key", ' ', true),
    ("key-type", ' ', true),
    ("knownhosts", ' ', true),
    ("krb", ' ', true),
    ("libcurl", ' ', true),
    ("limit-rate", ' ', true),
    ("list-only", 'l', false),
    ("local-port", ' ', true),
    ("location", 'L', false),
    ("location-trusted", ' ', false),
    ("login-options", ' ', true),
    ("mail-auth", ' ', true),
    ("mail-from", ' ', true),
    ("mail-rcpt", ' ', true),
    ("mail-rcpt-allowfails", ' ', false),
    ("manual", 'M', false),
    ("max-filesize", ' ', true),
    ("max-redirs", ' ', true),
    ("max-time", 'm', true),
    ("metalink", ' ', false),
    ("mptcp", ' ', false),
    ("negotiate", ' ', false),
    ("netrc", 'n', false),
    ("netrc-file", ' ', true),
    ("netrc-optional", ' ', false),
    ("next", ':', false),
    ("no-alpn", ' ', false),
    ("no-buffer", 'N', false),
    ("no-clobber", ' ', false),
    ("no-keepalive", ' ', false),
    ("no-npn", ' ', false),
    ("no-progress-meter", ' ', false),
    ("no-sessionid", ' ', false),
    ("noproxy", ' ', true),
    ("ntlm", ' ', false),
    ("ntlm-wb", ' ', false),
    ("oauth2-bearer", ' ', true),
    ("out-null", ' ', false),
    ("output", 'o', true),
    ("output-dir", ' ', true),
    ("parallel", 'Z', false),
    ("parallel-immediate", ' ', false),
    ("parallel-max", ' ', true),
    ("parallel-max-host", ' ', true),
    ("pass", ' ', true),
    ("path-as-is", ' ', false),
    ("pinnedpubkey", ' ', true),
    ("post301", ' ', false),
    ("post302", ' ', false),
    ("post303", ' ', false),
    ("preproxy", ' ', true),
    ("progress-bar", '#', false),
    ("proto", ' ', true),
    ("proto-default", ' ', true),
    ("proto-redir", ' ', true),
    ("proxy", 'x', true),
    ("proxy-anyauth", ' ', false),
    ("proxy-basic", ' ', false),
    ("proxy-ca-native", ' ', false),
    ("proxy-cacert", ' ', true),
    ("proxy-capath", ' ', true),
    ("proxy-cert", ' ', true),
    ("proxy-cert-type", ' ', true),
    ("proxy-ciphers", ' ', true),
    ("proxy-crlfile", ' ', true),
    ("proxy-digest", ' ', false),
    ("proxy-header", ' ', true),
    ("proxy-http2", ' ', false),
    ("proxy-http3", ' ', false),
    ("proxy-insecure", ' ', false),
    ("proxy-key", ' ', true),
    ("proxy-key-type", ' ', true),
    ("proxy-negotiate", ' ', false),
    ("proxy-ntlm", ' ', false),
    ("proxy-pass", ' ', true),
    ("proxy-pinnedpubkey", ' ', true),
    ("proxy-service-name", ' ', true),
    ("proxy-ssl-allow-beast", ' ', false),
    ("proxy-ssl-auto-client-cert", ' ', false),
    ("proxy-tls13-ciphers", ' ', true),
    ("proxy-tlsauthtype", ' ', true),
    ("proxy-tlspassword", ' ', true),
    ("proxy-tlsuser", ' ', true),
    ("proxy-tlsv1", ' ', false),
    ("proxy-user", 'U', true),
    ("proxy1.0", ' ', true),
    ("proxytunnel", 'p', false),
    ("pubkey", ' ', true),
    ("quote", 'Q', true),
    ("random-file", ' ', true),
    ("range", 'r', true),
    ("rate", ' ', true),
    ("raw", ' ', false),
    ("referer", 'e', true),
    ("remote-header-name", 'J', false),
    ("remote-name", 'O', false),
    ("remote-name-all", ' ', false),
    ("remote-time", 'R', false),
    ("remove-on-error", ' ', false),
    ("request", 'X', true),
    ("request-target", ' ', true),
    ("resolve", ' ', true),
    ("retry", ' ', true),
    ("retry-all-errors", ' ', false),
    ("retry-connrefused", ' ', false),
    ("retry-delay", ' ', true),
    ("retry-max-time", ' ', true),
    ("sasl-authzid", ' ', true),
    ("sasl-ir", ' ', false),
    ("service-name", ' ', true),
    ("show-error", 'S', false),
    ("show-headers", 'i', false),
    ("sigalgs", ' ', true),
    ("silent", 's', false),
    ("skip-existing", ' ', false),
    ("socks4", ' ', true),
    ("socks4a", ' ', true),
    ("socks5", ' ', true),
    ("socks5-basic", ' ', false),
    ("socks5-gssapi", ' ', false),
    ("socks5-gssapi-nec", ' ', false),
    ("socks5-gssapi-service", ' ', true),
    ("socks5-hostname", ' ', true),
    ("speed-limit", 'Y', true),
    ("speed-time", 'y', true),
    ("ssl", ' ', false),
    ("ssl-allow-beast", ' ', false),
    ("ssl-auto-client-cert", ' ', false),
    ("ssl-no-revoke", ' ', false),
    ("ssl-reqd", ' ', false),
    ("ssl-revoke-best-effort", ' ', false),
    ("ssl-sessions", ' ', true),
    ("sslv2", '2', false),
    ("sslv3", '3', false),
    ("stderr", ' ', true),
    ("styled-output", ' ', false),
    ("suppress-connect-headers", ' ', false),
    ("tcp-fastopen", ' ', false),
    ("tcp-nodelay", ' ', false),
    ("telnet-option", 't', true),
    ("tftp-blksize", ' ', true),
    ("tftp-no-options", ' ', false),
    ("time-cond", 'z', true),
    ("tls-earlydata", ' ', false),
    ("tls-max", ' ', true),
    ("tls13-ciphers", ' ', true),
    ("tlsauthtype", ' ', true),
    ("tlspassword", ' ', true),
    ("tlsuser", ' ', true),
    ("tlsv1", '1', false),
    ("tlsv1.0", ' ', false),
    ("tlsv1.1", ' ', false),
    ("tlsv1.2", ' ', false),
    ("tlsv1.3", ' ', false),
    ("tr-encoding", ' ', false),
    ("trace", ' ', true),
    ("trace-ascii", ' ', true),
    ("trace-config", ' ', true),
    ("trace-ids", ' ', false),
    ("trace-time", ' ', false),
    ("unix-socket", ' ', true),
    ("upload-file", 'T', true),
    ("upload-flags", ' ', true),
    ("url", ' ', true),
    ("url-query", ' ', true),
    ("use-ascii", 'B', false),
    ("user", 'u', true),
    ("user-agent", 'A', true),
    ("variable", ' ', true),
    ("verbose", 'v', false),
    ("version", 'V', false),
    ("vlan-priority", ' ', true),
    ("write-out", 'w', true),
    ("xattr", ' ', false),
];

/// Text that holds a curl command anywhere: a word (split at white space and `>`, quotes
/// around it ignored) that is `curl`, `curl.exe` or a path ending in `/curl`, `\curl`,
/// `/curl.exe` or `\curl.exe` (ASCII case ignored; never a URL). Wider than "starts with
/// curl" on purpose: every such paste goes to [`parse`], which reads it or refuses it, so a
/// form never keeps one as an address.
pub fn looks_like_curl(text: &str) -> bool {
    text.split(|c: char| c.is_ascii_whitespace() || c == '>').any(is_curl_word)
}

fn is_curl_word(w: &str) -> bool {
    curl_name(w.trim_matches(['"', '\'']))
}

/// The command word as written: bare, or wrapped in one pair of the same quote (a stray or
/// unbalanced quote reads differently in two shells: refused).
fn is_exact_curl_word(w: &str) -> bool {
    let inner = ['"', '\''].iter().find_map(|q| w.strip_prefix(*q).and_then(|r| r.strip_suffix(*q))).unwrap_or(w);
    !inner.contains(['"', '\'']) && curl_name(inner)
}

fn curl_name(w: &str) -> bool {
    let w = w.to_ascii_lowercase();
    w == "curl" || w == "curl.exe" || (!w.contains("://") && ["/curl", "/curl.exe", "\\curl", "\\curl.exe"].iter().any(|s| w.ends_with(s)))
}

/// The known forms before the command word, removed: white space; a prompt (`$ `, `> `,
/// `% `, `# `, `PS <path>> `, `C:\<path>>`); the words `sudo`, `time`, `env` and `NAME=value`
/// assignments (no quotes, no `$`). The text then starts with the command word; anything
/// else before it is refused.
fn strip_leading(text: &str) -> Result<&str, CurlError> {
    let mut t = text.trim_start();
    if let Some(r) = ["$ ", "> ", "% ", "# "].iter().find_map(|p| t.strip_prefix(p)) {
        t = r.trim_start_matches([' ', '\t']);
    }
    let line = t.split(['\n', '\r']).next().unwrap_or("");
    let first_word = line.split(|c: char| c.is_ascii_whitespace()).next().unwrap_or("");
    // `C:\…>` is a prompt only when its `>` is in the first word (never one in an argument).
    let drive = matches!(line.as_bytes(), [d, b':', b'\\', ..] if d.is_ascii_alphabetic()) && first_word.contains('>');
    if (line.starts_with("PS ") || drive)
        && let Some((_, r)) = t.split_once('>')
    {
        t = r.trim_start_matches([' ', '\t']);
    }
    loop {
        let end = t.find(|c: char| c.is_ascii_whitespace()).unwrap_or(t.len());
        let (w, rest) = (t.get(..end).unwrap_or(""), t.get(end..).unwrap_or(""));
        if is_curl_word(w) {
            return if is_exact_curl_word(w) { Ok(t) } else { Err(CurlError::Unreadable) };
        }
        if w.is_empty() || !(matches!(w, "sudo" | "time" | "env") || is_assignment(w)) {
            return Err(CurlError::Unreadable);
        }
        t = rest.trim_start_matches([' ', '\t']);
    }
}

/// `NAME=value` with no quote, `$`, backtick or backslash in it.
fn is_assignment(w: &str) -> bool {
    let Some((name, value)) = w.split_once('=') else { return false };
    let mut nb = name.bytes();
    nb.next().is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && nb.all(|c| c.is_ascii_alphanumeric() || c == b'_')
        && !value.contains(['\'', '"', '$', '`', '\\'])
}

type Word = Zeroizing<String>;

/// Read a pasted command (see the module docs).
pub fn parse(text: &str) -> Result<Parsed, CurlError> {
    if text.len() > MAX_PASTE {
        return Err(CurlError::TooLong);
    }
    if !looks_like_curl(text) {
        return Err(CurlError::NotCurl);
    }
    // The command word is skipped as written (a Windows path is not lexed with POSIX rules);
    // the rest is lexed.
    let t = strip_leading(text)?;
    let end = t.find(|c: char| c.is_ascii_whitespace()).unwrap_or(t.len());
    let words = lex(t.get(end..).unwrap_or(""))?;
    let opts = read_options(words.iter())?;
    build(opts)
}

// ---------------------------------------------------------------------------------------
// The lexer.

/// Split the command into words. Stops at an unquoted `|`, `;`, `&`, `<`, `>`, `(`, `)` (the
/// rest is another command and is not read); a line break with no continuation must end the
/// text.
fn lex(text: &str) -> Result<Vec<Word>, CurlError> {
    let mut words: Vec<Word> = Vec::new();
    let mut cur: Option<Word> = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' => finish(&mut words, &mut cur),
            '\n' | '\r' => {
                finish(&mut words, &mut cur);
                return if chars.all(|r| r.is_ascii_whitespace()) { Ok(words) } else { Err(CurlError::Unreadable) };
            }
            '\\' => match chars.next() {
                None => return Err(CurlError::Unreadable),
                Some('\n') => {}
                Some('\r') => {
                    chars.next_if_eq(&'\n');
                }
                Some(e) if e.is_ascii_graphic() || e == ' ' => word(&mut cur).push(e),
                Some(_) => return Err(CurlError::Unreadable),
            },
            '^' | '`' => match chars.next() {
                Some('\n') => {}
                Some('\r') => {
                    chars.next_if_eq(&'\n');
                }
                _ => return Err(CurlError::Unreadable),
            },
            '\'' => {
                let w = word(&mut cur);
                loop {
                    match chars.next() {
                        None => return Err(CurlError::Unreadable),
                        Some('\'') => break,
                        Some(q) => w.push(q),
                    }
                }
                if chars.peek() == Some(&'\'') {
                    return Err(CurlError::Unreadable);
                }
            }
            '"' => {
                let w = word(&mut cur);
                loop {
                    match chars.next() {
                        None | Some('`') => return Err(CurlError::Unreadable),
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            None => return Err(CurlError::Unreadable),
                            Some(e @ ('"' | '\\' | '$')) => w.push(e),
                            Some('`') => return Err(CurlError::Unreadable),
                            Some('\n') => {}
                            Some('\r') => {
                                chars.next_if_eq(&'\n');
                            }
                            Some(e) => {
                                w.push('\\');
                                w.push(e);
                            }
                        },
                        Some(q) => w.push(q),
                    }
                }
                if chars.peek() == Some(&'"') {
                    return Err(CurlError::Unreadable);
                }
            }
            '$' if chars.peek() == Some(&'\'') => {
                chars.next();
                let w = word(&mut cur);
                loop {
                    match chars.next() {
                        None => return Err(CurlError::Unreadable),
                        Some('\'') => break,
                        Some('\\') => match chars.next() {
                            Some(e @ ('\\' | '\'' | '"')) => w.push(e),
                            Some('n') => w.push('\n'),
                            Some('t') => w.push('\t'),
                            Some('r') => w.push('\r'),
                            _ => return Err(CurlError::Unreadable),
                        },
                        Some(q) => w.push(q),
                    }
                }
                if chars.peek() == Some(&'\'') {
                    return Err(CurlError::Unreadable);
                }
            }
            '|' | ';' | '&' | '(' | ')' => {
                finish(&mut words, &mut cur);
                return Ok(words);
            }
            '<' | '>' => {
                // `2>/dev/null`: the digits are the redirection's, not a word.
                if cur.as_ref().is_some_and(|w| !w.is_empty() && w.bytes().all(|b| b.is_ascii_digit())) {
                    cur = None;
                }
                finish(&mut words, &mut cur);
                return Ok(words);
            }
            '#' if cur.is_none() => {
                finish(&mut words, &mut cur);
                // A comment runs to the line's end; after it, as after any line break, only
                // white space.
                for r in chars.by_ref() {
                    if r == '\n' || r == '\r' {
                        break;
                    }
                }
                return if chars.all(|r| r.is_ascii_whitespace()) { Ok(words) } else { Err(CurlError::Unreadable) };
            }
            c if c.is_ascii_graphic() => word(&mut cur).push(c),
            // Control bytes, NUL, non-breaking spaces, typographic quotes and any other byte
            // outside visible ASCII, outside quotes: shells disagree on them.
            _ => return Err(CurlError::Unreadable),
        }
    }
    finish(&mut words, &mut cur);
    Ok(words)
}

fn word(cur: &mut Option<Word>) -> &mut Word {
    cur.get_or_insert_with(|| Zeroizing::new(String::new()))
}

fn finish(words: &mut Vec<Word>, cur: &mut Option<Word>) {
    if let Some(w) = cur.take() {
        words.push(w);
    }
}

// ---------------------------------------------------------------------------------------
// The options.

#[derive(Default)]
struct Options {
    url: Option<Word>,
    method: Option<Word>,
    head: bool,
    get: bool,
    body: bool,
    upload: bool,
    headers: Vec<Word>,
    user: Option<Word>,
    bearer: Option<Word>,
    /// `-d` and friends: `(text, percent-encoded)`; a query only with `-G`.
    data: Vec<(Word, bool)>,
    more_keys: bool,
    /// An option that makes `-u` something other than Basic.
    other_auth: bool,
}

fn lookup_long(name: &str) -> Option<(&'static str, bool)> {
    if let Some(&(n, _, v)) = OPTIONS.iter().find(|(n, _, _)| *n == name) {
        return Some((n, v));
    }
    // `--no-<flag>` turns a flag off; it is never a value option.
    let flag = name.strip_prefix("no-")?;
    OPTIONS.iter().find(|(n, _, v)| *n == flag && !*v).map(|_| ("", false))
}

fn lookup_short(c: char) -> Option<(&'static str, bool)> {
    if c == ' ' {
        return None;
    }
    OPTIONS.iter().find(|(_, s, _)| *s == c).map(|&(n, _, v)| (n, v))
}

fn read_options<'a>(mut it: std::slice::Iter<'a, Word>) -> Result<Options, CurlError> {
    let mut o = Options::default();
    while let Some(w) = it.next() {
        if let Some(long) = w.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            };
            let (name, takes) = lookup_long(name).ok_or(CurlError::Unreadable)?;
            if takes {
                let value: Word = match inline {
                    Some(v) => Zeroizing::new(v.to_string()),
                    None => it.next().ok_or(CurlError::Unreadable)?.clone(),
                };
                option(&mut o, name, Some(value))?;
            } else if inline.is_some() {
                return Err(CurlError::Unreadable);
            } else {
                option(&mut o, name, None)?;
            }
        } else if let Some(cluster) = w.strip_prefix('-').filter(|c| !c.is_empty()) {
            for (i, c) in cluster.char_indices() {
                let (name, takes) = lookup_short(c).ok_or(CurlError::Unreadable)?;
                if !takes {
                    option(&mut o, name, None)?;
                    continue;
                }
                let rest = cluster.get(i..).and_then(|r| r.get(c.len_utf8()..)).unwrap_or("");
                let value: Word = if rest.is_empty() { it.next().ok_or(CurlError::Unreadable)?.clone() } else { Zeroizing::new(rest.to_string()) };
                option(&mut o, name, Some(value))?;
                break;
            }
        } else if w.as_str() == "-" {
            return Err(CurlError::Unreadable);
        } else {
            set_url(&mut o, w.clone())?;
        }
    }
    Ok(o)
}

fn set_url(o: &mut Options, w: Word) -> Result<(), CurlError> {
    if o.url.is_some() {
        // A second address: curl would make two requests.
        return Err(CurlError::Unreadable);
    }
    o.url = Some(w);
    Ok(())
}

/// One option the table knows. `value` is `Some` exactly for an option that takes one.
fn option(o: &mut Options, name: &str, value: Option<Word>) -> Result<(), CurlError> {
    let v = value.unwrap_or_default();
    let starts_at = v.starts_with('@');
    match name {
        // The secret is elsewhere (a file, another request): type the address and the key.
        "config" | "netrc" | "netrc-file" | "netrc-optional" | "next" | "variable" | "url-query" => return Err(CurlError::Unreadable),
        "url" => set_url(o, v)?,
        "header" => {
            if starts_at {
                return Err(CurlError::Unreadable);
            }
            o.headers.push(v);
        }
        "user" => {
            o.more_keys |= o.user.is_some();
            o.user = Some(v);
        }
        "oauth2-bearer" => {
            o.more_keys |= o.bearer.is_some();
            o.bearer = Some(v);
        }
        "request" => o.method = Some(v),
        "head" => o.head = true,
        "get" => o.get = true,
        "data" | "data-ascii" | "data-binary" => {
            if starts_at {
                return Err(CurlError::Unreadable);
            }
            o.body = true;
            o.data.push((v, true));
        }
        "data-raw" => {
            o.body = true;
            o.data.push((v, true));
        }
        "data-urlencode" => {
            // `@file` and `name@file` read a file.
            let name_part = v.split_once('=').map_or(v.as_str(), |(n, _)| n);
            if name_part.contains('@') {
                return Err(CurlError::Unreadable);
            }
            o.body = true;
            o.data.push((v, false));
        }
        "json" => {
            if starts_at {
                return Err(CurlError::Unreadable);
            }
            o.body = true;
        }
        "form" => {
            let content = v.split_once('=').map_or("", |(_, c)| c);
            if content.starts_with(['@', '<']) || !v.contains('=') {
                return Err(CurlError::Unreadable);
            }
            o.body = true;
        }
        "form-string" => o.body = true,
        "upload-file" => o.upload = true,
        // Options that carry a credential Ferrum cannot store from a paste: a further key,
        // their argument dropped.
        "cookie" | "proxy-user" | "cert" | "key" | "pass" | "proxy-cert" | "proxy-key" | "proxy-pass" | "tlsuser" | "tlspassword"
        | "proxy-tlsuser" | "proxy-tlspassword" | "ftp-account" | "ftp-alternative-to-user" => o.more_keys = true,
        // A proxy address with a user name and password.
        "proxy" | "preproxy" | "proxy1.0" | "socks4" | "socks4a" | "socks5" | "socks5-hostname" => o.more_keys |= v.contains('@'),
        "proxy-header" => {
            if starts_at {
                return Err(CurlError::Unreadable);
            }
            let name = v.split_once([':', ';']).map_or(v.as_str(), |(n, _)| n).trim().to_ascii_lowercase();
            o.more_keys |= name == "cookie" || CREDENTIAL_NAME_PARTS.iter().any(|p| name.contains(p));
        }
        // `-u` would be sent another way than Basic.
        "digest" | "ntlm" | "ntlm-wb" | "negotiate" | "anyauth" | "aws-sigv4" | "krb" => o.other_auth = true,
        _ => {}
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// The result.

/// A credential found in the command, before one is chosen.
enum Cand {
    Bearer(Word),
    Basic(Word),
    Header { name: String, prefix: Option<String>, value: Word },
    Query { name: String, value: Word, encoded: bool },
}

/// The credential is the first of the lowest rank.
const RANK_BEARER: u8 = 0;
const RANK_BASIC: u8 = 1;
const RANK_AUTHORIZATION: u8 = 2;
const RANK_NAMED: u8 = 3;
const RANK_HEADER: u8 = 4;
const RANK_QUERY: u8 = 5;

/// Header names that are the key's.
const KEY_HEADERS: [&str; 5] = ["x-api-key", "api-key", "apikey", "ocp-apim-subscription-key", "x-auth-token"];

/// The methods `-X` may name.
const METHODS: [&str; 7] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];

/// A query that carries one of these names (ASCII case ignored) is a signed, expiring URL
/// (SAS, presigned): not a stored key, refused whole.
const SIGNATURE_PARAMS: [&str; 5] = ["sig", "signature", "x-amz-signature", "x-goog-signature", "x-amz-security-token"];
/// A token next to an expiry is a signed URL too.
const TOKEN_PARAMS: [&str; 4] = ["token", "access_token", "hmac", "hash"];
const EXPIRY_PARAMS: [&str; 8] = ["expires", "se", "x-amz-expires", "x-goog-expires", "exp", "expiry", "expires_at", "expires_in"];

/// Hosts whose paths carry the secret (suffix on a label boundary, path prefix): any path
/// under them is `path_key`.
const WEBHOOK_HOSTS: [(&str, &str); 8] = [
    ("hooks.slack.com", ""),
    ("discord.com", "/api/webhooks"),
    ("discordapp.com", "/api/webhooks"),
    ("api.telegram.org", ""),
    ("hooks.zapier.com", ""),
    ("webhook.office.com", ""),
    ("maker.ifttt.com", ""),
    ("outlook.office.com", "/webhook"),
];

pub(crate) fn webhook(host: &str, path: &str) -> bool {
    WEBHOOK_HOSTS.iter().any(|(h, p)| {
        let on_host = host == *h || host.strip_suffix(h).is_some_and(|r| r.ends_with('.'));
        let under = p.is_empty() || path == *p || path.strip_prefix(p).is_some_and(|r| r.starts_with('/'));
        on_host && under
    })
}

/// Headers kept as fixed headers (plain, agents see them): names ending in `-version`, and
/// `openai-beta`. Every other header that is no credential is dropped and said
/// (`dropped_headers`).
pub(crate) fn allow_listed(lower: &str) -> bool {
    lower.ends_with("-version") || lower == "openai-beta"
}

/// An allow-listed header's value: a date (`YYYY-MM-DD`, optionally `-preview` / `.preview`:
/// a `-` or `.` and 1 to 10 letters) or a version (`v`, digits and dots, at most 16); for
/// `openai-beta`, `word=v<digits>` items joined by `,`.
pub(crate) fn version_value(lower: &str, value: &str) -> bool {
    if lower == "openai-beta" {
        return value.split(',').all(|item| {
            item.trim().split_once('=').is_some_and(|(w, v)| {
                !w.is_empty() && w.len() <= 32 && w.bytes().all(|b| b.is_ascii_alphabetic() || matches!(b, b'-' | b'_'))
                    && v.strip_prefix('v').is_some_and(|d| !d.is_empty() && d.len() <= 4 && d.bytes().all(|b| b.is_ascii_digit()))
            })
        });
    }
    let date = |d: &str| {
        let b = d.as_bytes();
        b.len() == 10
            && b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
    };
    let (head, tail) = match value.get(..10) {
        Some(h) => (h, value.get(10..).unwrap_or("")),
        None => (value, ""),
    };
    if date(head) {
        return tail.is_empty()
            || tail.strip_prefix(['-', '.']).is_some_and(|w| !w.is_empty() && w.len() <= 10 && w.bytes().all(|b| b.is_ascii_alphabetic()));
    }
    let v = value.strip_prefix(['v', 'V']).unwrap_or(value);
    value.len() <= 16
        && !v.is_empty()
        && v.split('.').all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// First words of a header value that make it a credential, whatever the header's name.
const VALUE_SCHEME_WORDS: [&str; 18] = [
    "bearer", "basic", "token", "apikey", "api-key", "key", "digest", "negotiate", "ntlm", "hoba", "aws4-hmac-sha256", "bot", "ssws", "oauth", "jwt",
    "mac", "sharedkey", "sharedaccesssignature",
];

/// `<scheme word> <rest>`: the word and the rest (trimmed).
fn scheme_split(value: &str) -> Option<(&str, &str)> {
    let (w, r) = value.split_once([' ', '\t'])?;
    VALUE_SCHEME_WORDS.iter().any(|k| w.eq_ignore_ascii_case(k)).then(|| (w, r.trim_matches([' ', '\t'])))
}

/// A prefix word that is plain in the scheme: letters and `-`, 1 to 16.
pub(crate) fn prefix_word_ok(w: &str) -> bool {
    !w.is_empty() && w.len() <= 16 && w.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-')
}

/// The piece rule: 12 or more bytes with a letter and a digit, or 20 or more
/// bytes of any kind, may be a key.
/// Stricter than the ruling where the ruling's 12 lets a short token through: 8 or more bytes
/// with a letter and two separate runs of digits (`ab7cdef1x`; `service1` and `ord123abc` pass).
pub(crate) fn piece_suspicious(p: &str) -> bool {
    let letter = p.bytes().any(|b| b.is_ascii_alphabetic());
    let digit_runs = p.as_bytes().windows(2).filter(|w| matches!(w, [a, b] if !a.is_ascii_digit() && b.is_ascii_digit())).count()
        .saturating_add(usize::from(p.bytes().next().is_some_and(|b| b.is_ascii_digit())));
    p.len() >= 20 || (p.len() >= 12 && letter && digit_runs >= 1) || (p.len() >= 8 && letter && digit_runs >= 2)
}

/// Text judged piece by piece: split at `; , = : & @ /` and white space; each part is judged
/// whole (a grouped token, `ABCD-EFGH-1234-WXYZ`) and again cut at `- _ . ~`. Host labels use
/// the cut pieces only ([`split_url`]).
pub fn pieces_suspicious(s: &str) -> bool {
    s.split(|c: char| matches!(c, ';' | ',' | '=' | ':' | '&' | '@' | '/') || c.is_ascii_whitespace())
        .any(|part| piece_suspicious(part) || part.split(['-', '_', '.', '~']).any(piece_suspicious))
}

/// A header credential: the key if storable (a scheme word's value as its prefix), else a
/// further key.
fn header_cand(name: &str, value: &str, rank: u8, cands: &mut Vec<(u8, Cand)>, more_keys: &mut bool) {
    if !storable_header(name) {
        *more_keys = true;
        return;
    }
    let (prefix, v) = match scheme_split(value) {
        Some((w, r)) => {
            if !prefix_word_ok(w) || r.is_empty() || r.contains([' ', '\t']) {
                *more_keys = true;
                return;
            }
            (Some(format!("{w} ")), r)
        }
        None => (None, value),
    };
    cands.push((rank, Cand::Header { name: name.to_string(), prefix, value: Zeroizing::new(v.to_string()) }));
}

/// Query parameter names that are the key's.
const KEY_PARAMS: [&str; 8] = ["api_key", "apikey", "key", "token", "access_token", "code", "sig", "subscription-key"];

/// Headers that are never kept: curl or a browser sets them, or they say nothing about the
/// API (dropped, not counted).
fn dropped_header(lower: &str) -> bool {
    matches!(
        lower,
        "accept" | "content-type" | "user-agent" | "host" | "content-length" | "connection" | "transfer-encoding" | "te" | "expect" | "upgrade"
            | "keep-alive" | "origin" | "referer" | "priority" | "dnt" | "cache-control" | "pragma" | "if-none-match" | "if-modified-since"
            | "if-match" | "if-unmodified-since" | "upgrade-insecure-requests" | "range"
    ) || lower.starts_with("accept-")
        || lower.starts_with("sec-")
        || lower.starts_with("proxy-")
}

/// A header Ferrum can send a key in (the template's rule).
pub(crate) fn storable_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    model::check_header_name(name).is_ok()
        && !matches!(lower.as_str(), "host" | "content-length" | "transfer-encoding" | "connection" | "cookie")
        && !lower.starts_with("proxy-")
}

/// Random-looking: 16 or more letters and digits with upper case, lower case and a digit
/// (webhook secrets, short tokens with no prefix).
fn random_looking(s: &str) -> bool {
    s.len() >= 16
        && s.bytes().all(|b| b.is_ascii_alphanumeric())
        && s.bytes().any(|b| b.is_ascii_uppercase())
        && s.bytes().any(|b| b.is_ascii_lowercase())
        && s.bytes().any(|b| b.is_ascii_digit())
}

fn unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

/// A piece of text that may be a key, for text that would be plain: a key's shape
/// ([`model::looks_like_a_key`] with `max` and `alphabet`) or random-looking.
fn secretish(s: &str, max: usize, alphabet: fn(u8) -> bool) -> bool {
    model::looks_like_a_key(s, max, alphabet) || s.split_whitespace().any(|w| random_looking(w) || model::looks_like_key(w))
}

/// A credential value that is a shell or cmd variable or a command's output, not a key:
/// `$NAME`, `${NAME}`, `$(…)`, `$env:NAME`, `%NAME%`.
fn is_variable(s: &str) -> bool {
    let b = s.as_bytes();
    let dollar = b.windows(2).any(|p| matches!(p, [b'$', n] if n.is_ascii_alphabetic() || matches!(n, b'_' | b'{' | b'(')));
    let mut percent = false;
    let mut open: Option<bool> = None; // Some(true): inside `%NAME` with a valid first byte so far
    for &c in b {
        open = match (open, c) {
            (Some(true), b'%') => {
                percent = true;
                None
            }
            (_, b'%') => Some(false),
            (Some(false), c) if c.is_ascii_alphabetic() || c == b'_' => Some(true),
            (Some(true), c) if c.is_ascii_alphanumeric() || c == b'_' => Some(true),
            _ => None,
        };
        if percent {
            break;
        }
    }
    dollar || percent
}

fn visible(s: &str) -> bool {
    s.bytes().all(|b| (b' '..=b'~').contains(&b))
}

fn build(o: Options) -> Result<Parsed, CurlError> {
    let url_text = o.url.as_ref().ok_or(CurlError::NoUrl)?;
    if o.user.is_some() && o.other_auth {
        return Err(CurlError::Unreadable);
    }
    let u = split_url(url_text)?;

    let mut cands: Vec<(u8, Cand)> = Vec::new();
    let mut more_keys = o.more_keys;
    if let Some(b) = o.bearer {
        cands.push((RANK_BEARER, Cand::Bearer(b)));
    }

    // Headers.
    let mut fixed: Vec<(String, String)> = Vec::new();
    let mut dropped_headers = false;
    for h in &o.headers {
        let (name, value) = match h.split_once(':') {
            Some((n, v)) => (n, v),
            // `Name;` sends the header empty.
            None => (h.strip_suffix(';').ok_or(CurlError::Unreadable)?, ""),
        };
        let value = value.trim_matches([' ', '\t']);
        if name.is_empty() || name.len() > 64 || !name.bytes().all(model::header_name_byte) || secretish(name, 64, model::header_name_byte) {
            return Err(CurlError::Unreadable);
        }
        if !visible(value) {
            return Err(CurlError::Unreadable);
        }
        let lower = name.to_ascii_lowercase();
        let credential_name = lower == "cookie" || lower == "authorization" || CREDENTIAL_NAME_PARTS.iter().any(|p| lower.contains(p));
        if credential_name && value.is_empty() {
            return Err(CurlError::Unreadable);
        }
        if lower == "authorization" {
            cands.push(authorization(value)?);
        } else if KEY_HEADERS.contains(&lower.as_str()) {
            header_cand(name, value, RANK_NAMED, &mut cands, &mut more_keys);
        } else if credential_name || scheme_split(value).is_some_and(|(_, r)| !r.is_empty()) {
            header_cand(name, value, RANK_HEADER, &mut cands, &mut more_keys);
        } else if allow_listed(&lower) && value.len() > MAX_FIXED_VALUE {
            // The bound holds for an allow-listed header whatever its value's shape.
            return Err(CurlError::Unreadable);
        } else if dropped_header(&lower) || value.is_empty() {
            // Not kept, not counted.
        } else if secretish(value, MAX_FIXED_VALUE, |b| unreserved(b) || b == b'/') {
            header_cand(name, value, RANK_HEADER, &mut cands, &mut more_keys);
        } else if allow_listed(&lower) && version_value(&lower, value) {
            if value.len() > MAX_FIXED_VALUE || fixed.len() >= MAX_FIXED_HEADERS {
                return Err(CurlError::Unreadable);
            }
            fixed.push((name.to_string(), value.to_string()));
        } else {
            dropped_headers = true;
        }
    }

    if let Some(user) = o.user {
        cands.push((RANK_BASIC, Cand::Basic(user)));
    }

    // The query: the URL's, then `-d` with `-G`.
    let mut parts: Vec<(&str, bool)> = Vec::new();
    if let Some(q) = u.query {
        parts.extend(q.split('&').map(|p| (p, true)));
    }
    if o.get {
        for (d, encoded) in &o.data {
            if *encoded {
                parts.extend(d.split('&').map(|p| (p, true)));
            } else {
                parts.push((d.as_str(), false));
            }
        }
    }
    // (index in `parts`, rendered piece): the example's query.
    let mut shown: Vec<(usize, String)> = Vec::new();
    // A name that trips the piece rule: no example, and the name is nowhere.
    let mut name_key = false;
    let (mut signature, mut token, mut expiry) = (false, false, false);
    for (i, &(part, encoded)) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if !visible(part) {
            return Err(CurlError::Unreadable);
        }
        let Some((name, value)) = part.split_once('=').filter(|(n, _)| !n.is_empty()) else {
            // A value with no name: `…` alone.
            shown.push((i, "…".to_string()));
            continue;
        };
        if name.len() > 64 || !name.bytes().all(|b| unreserved(b) || matches!(b, b'%' | b'[' | b']')) || secretish(name, 64, unreserved) {
            return Err(CurlError::Unreadable);
        }
        let lower = name.to_ascii_lowercase();
        signature |= SIGNATURE_PARAMS.contains(&lower.as_str());
        token |= TOKEN_PARAMS.contains(&lower.as_str());
        expiry |= EXPIRY_PARAMS.contains(&lower.as_str());
        if pieces_suspicious(name) || name.contains('%') {
            name_key = true;
            more_keys |= model::looks_like_key(value);
            continue;
        }
        if KEY_PARAMS.contains(&lower.as_str()) || model::looks_like_key(value) {
            if !value.is_empty() && name.len() <= 64 && name.bytes().all(model::query_param_byte) {
                cands.push((RANK_QUERY, Cand::Query { name: name.to_string(), value: Zeroizing::new(value.to_string()), encoded }));
            } else if !value.is_empty() {
                more_keys = true;
            }
        }
        shown.push((i, format!("{name}=…")));
    }

    if signature || (token && expiry) {
        return Err(CurlError::Unreadable);
    }

    // Choose the credential: the first of the lowest rank; the others are further keys.
    let mut chosen: Option<(u8, Cand)> = None;
    for (rank, c) in cands {
        match &chosen {
            Some((r, _)) if *r <= rank => more_keys = true,
            Some(_) => {
                more_keys = true;
                chosen = Some((rank, c));
            }
            None => chosen = Some((rank, c)),
        }
    }

    let mut secrets: Vec<(String, SecretValue)> = Vec::new();
    let mut plain = BTreeMap::new();
    let mut query_param: Option<String> = None;
    let auth = match chosen.map(|(_, c)| c) {
        None => Auth::None,
        Some(Cand::Bearer(v)) => {
            key_value(&v)?;
            secrets.push(("token".into(), SecretValue::from_str_copy(&v)));
            Auth::Bearer { token: "token".into() }
        }
        Some(Cand::Basic(v)) => {
            let (user, pass) = v.split_once(':').unwrap_or((v.as_str(), ""));
            if user.is_empty() && pass.is_empty() {
                return Err(CurlError::Unreadable);
            }
            if is_variable(user) || is_variable(pass) {
                return Err(CurlError::VariableKey);
            }
            if !visible(user) || !visible(pass) {
                return Err(CurlError::Unreadable);
            }
            // With no password the user name is the key (`-u <key>:`), whatever its shape;
            // with one, a user name that may be a key is kept secret too.
            let user_secret = pass.is_empty() || secretish(user, 64, |b| unreserved(b) || matches!(b, b'@' | b'+')) || pieces_suspicious(user);
            if user_secret {
                secrets.push(("username".into(), SecretValue::from_str_copy(user)));
            } else {
                plain.insert("username".to_string(), user.to_string());
            }
            if !pass.is_empty() {
                secrets.push(("password".into(), SecretValue::from_str_copy(pass)));
            }
            Auth::Basic { username: "username".into(), password: "password".into(), username_is_secret: user_secret }
        }
        Some(Cand::Header { name, prefix, value }) => {
            key_value(&value)?;
            secrets.push(("value".into(), SecretValue::from_str_copy(&value)));
            Auth::Header { header: name, prefix, value: "value".into() }
        }
        Some(Cand::Query { name, value, encoded }) => {
            let decoded: Word = if encoded {
                let d = percent_encoding::percent_decode_str(&value).decode_utf8().map_err(|_| CurlError::Unreadable)?;
                Zeroizing::new(d.into_owned())
            } else {
                value
            };
            key_value(&decoded)?;
            secrets.push(("value".into(), SecretValue::from_str_copy(&decoded)));
            query_param = Some(name.clone());
            Auth::Query { param: name, value: "value".into() }
        }
    };

    // The method, the example and the test.
    let method = match &o.method {
        // A known method only: the word is plain in the example.
        Some(m) => METHODS.iter().find(|k| m.eq_ignore_ascii_case(k)).ok_or(CurlError::Unreadable)?.to_string(),
        None if o.head => "HEAD".into(),
        None if o.get => "GET".into(),
        None if o.body => "POST".into(),
        None if o.upload => "PUT".into(),
        None => "GET".into(),
    };
    let path_key = name_key
        || webhook(&u.host, &u.path)
        || u.path.split('/').any(|seg| {
            let part = |p: &str| secretish(p, 64, unreserved);
            part(seg) || seg.split([';', ',', '=', ':', '&', '@']).any(part) || seg.contains(['%', '+']) || pieces_suspicious(seg)
        });
    let (example, test) = if path_key {
        (None, None)
    } else {
        let query: Vec<&str> = shown
            .iter()
            .filter(|(i, _)| {
                let name = parts.get(*i).and_then(|(p, _)| p.split_once('=')).map(|(n, _)| n);
                query_param.as_deref().is_none_or(|q| name != Some(q))
            })
            .map(|(_, s)| s.as_str())
            .collect();
        let mut ex = format!("{method} {}", u.path);
        if !query.is_empty() {
            ex.push('?');
            ex.push_str(&query.join("&"));
        }
        let test = (method == "GET" && url::check_path(&u.path, false).is_ok()).then(|| (method.clone(), u.path.clone()));
        (Some(ex), test)
    };

    Ok(Parsed { base_url: u.base_url, auth, secrets, plain, fixed_headers: fixed, dropped_headers, path_key, example, test, more_keys })
}

/// Words that name a scheme in `Authorization`, never a key alone.
const SCHEME_WORDS: [&str; 7] = ["bearer", "basic", "token", "digest", "negotiate", "ntlm", "hoba"];

/// The `Authorization` header's value as a candidate.
fn authorization(value: &str) -> Result<(u8, Cand), CurlError> {
    let Some((word, rest)) = value.split_once([' ', '\t']) else {
        // A scheme's word with no value after it: doubt.
        if SCHEME_WORDS.iter().any(|w| value.eq_ignore_ascii_case(w)) {
            return Err(CurlError::Unreadable);
        }
        return Ok((RANK_AUTHORIZATION, Cand::Header { name: "Authorization".into(), prefix: None, value: Zeroizing::new(value.to_string()) }));
    };
    let rest = rest.trim_matches([' ', '\t']);
    if rest.is_empty() || rest.contains([' ', '\t']) {
        return Err(CurlError::Unreadable);
    }
    if word.eq_ignore_ascii_case("bearer") {
        return Ok((RANK_BEARER, Cand::Bearer(Zeroizing::new(rest.to_string()))));
    }
    if word.eq_ignore_ascii_case("basic") {
        use base64::Engine as _;
        let raw = Zeroizing::new(base64::engine::general_purpose::STANDARD.decode(rest).map_err(|_| CurlError::Unreadable)?);
        // `<user>:<password>`, `<user>:` or `<user>` alone (then the user name is the key).
        let text = std::str::from_utf8(&raw).map_err(|_| CurlError::Unreadable)?;
        return Ok((RANK_BASIC, Cand::Basic(Zeroizing::new(text.to_string()))));
    }
    // `<word> <v>`: the word is plain (the scheme's prefix): letters and `-`, at most 16.
    if !prefix_word_ok(word) {
        return Err(CurlError::Unreadable);
    }
    Ok((RANK_AUTHORIZATION, Cand::Header { name: "Authorization".into(), prefix: Some(format!("{word} ")), value: Zeroizing::new(rest.to_string()) }))
}

/// The chosen key's value: not empty, not a variable, visible ASCII with no space.
fn key_value(v: &str) -> Result<(), CurlError> {
    if is_variable(v) {
        return Err(CurlError::VariableKey);
    }
    if v.is_empty() || !v.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(CurlError::Unreadable);
    }
    Ok(())
}

struct SplitUrl<'a> {
    base_url: String,
    host: String,
    /// `/` when the URL has none.
    path: String,
    query: Option<&'a str>,
}

/// The URL: the base (scheme, host, port; the base URL rule applied to it), the path and
/// the query. A fragment is dropped.
fn split_url(text: &str) -> Result<SplitUrl<'_>, CurlError> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_graphic()) || text.contains('\\') {
        return Err(CurlError::Unreadable);
    }
    let Some((scheme, rest)) = text.split_once("://") else {
        // curl's default scheme is http.
        return Err(CurlError::NotHttps);
    };
    let https = if scheme.eq_ignore_ascii_case("https") {
        true
    } else if scheme.eq_ignore_ascii_case("http") {
        false
    } else {
        return Err(CurlError::Unreadable);
    };
    let (authority, after) = match rest.find(['/', '?', '#']) {
        Some(i) => (rest.get(..i).unwrap_or(""), rest.get(i..).unwrap_or("")),
        None => (rest, ""),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err(CurlError::Unreadable);
    }
    let origin = format!("{}://{authority}", if https { "https" } else { "http" });
    let base = url::parse_base(&origin, true).map_err(|_| CurlError::Unreadable)?;
    // A label, or a `-` piece of one, that may be a key.
    if base.host().split('.').any(|l| model::looks_like_key(l) || l.split('-').any(piece_suspicious)) {
        return Err(CurlError::Unreadable);
    }
    if !https && url::parse_base(&origin, false).is_err() {
        return Err(CurlError::NotHttps);
    }
    let after = after.split_once('#').map_or(after, |(a, _)| a);
    let (path, query) = match after.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (after, None),
    };
    let path_byte = |b: u8| b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/%".contains(&b);
    if !path.bytes().all(path_byte) || query.is_some_and(|q| !q.bytes().all(|b| path_byte(b) || b == b'?')) {
        return Err(CurlError::Unreadable);
    }
    let path = if path.is_empty() { "/".to_string() } else { path.to_string() };
    Ok(SplitUrl { base_url: base.origin(), host: base.host().to_string(), path, query })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_has_each_name_and_letter_once() {
        for (i, (n, s, _)) in OPTIONS.iter().enumerate() {
            assert!(!OPTIONS.iter().skip(i).skip(1).any(|(m, _, _)| m == n), "a long name twice");
            assert!(*s == ' ' || !OPTIONS.iter().skip(i).skip(1).any(|(_, t, _)| t == s), "a letter twice");
        }
        assert!(OPTIONS.len() > 250);
        assert!(!OPTIONS.iter().any(|(n, _, _)| *n == "help"));
    }

    #[test]
    fn variables() {
        for v in ["$T", "${T}", "$(cat t)", "$env:T", "%T%", "a%TOKEN_1%b", "x$y"] {
            assert!(is_variable(v));
        }
        for v in ["abc", "a%2Bb%3D", "100%", "%", "$", "$1", "%%"] {
            assert!(!is_variable(v));
        }
    }
}

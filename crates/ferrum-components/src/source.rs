//! Where components come from: the release, a mirror (a URL) or a folder (an air-gapped share).

use crate::manifest::Entry;
use crate::rules::LSP_RELEASE_TAG;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// The release base compiled into the executable.
    Release(String),
    /// A user-chosen https URL (or `http://127.0.0.1`), no trailing slash.
    Mirror(String),
    /// A user-chosen absolute folder holding one version's files, as extracted from the zip.
    Folder(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Location {
    Url(String),
    Path(PathBuf),
}

const HTTP_REFUSED: &str = "A components source must use https (plain http is allowed only for 127.0.0.1 and [::1]).";

/// Parse the `ferrum.components.source` setting. Empty means the release.
pub fn parse_source(setting: &str, release_base: &str) -> Result<Source, String> {
    let s = setting.trim();
    if s.is_empty() {
        return Ok(Source::Release(release_base.trim_end_matches('/').to_string()));
    }
    if s.contains("://") {
        return parse_url(s).map(Source::Mirror);
    }
    let p = Path::new(s);
    if p.is_absolute() {
        Ok(Source::Folder(p.to_path_buf()))
    } else {
        Err("A components source must be an https URL or an absolute folder path.".into())
    }
}

fn parse_url(s: &str) -> Result<String, String> {
    let u = url::Url::parse(s).map_err(|e| format!("The components source is not a valid URL: {e}."))?;
    match u.scheme() {
        "https" => {}
        "http" if is_loopback(u.host()) => {}
        _ => return Err(HTTP_REFUSED.into()),
    }
    if u.host_str().is_none_or(str::is_empty) {
        return Err("The components source has no host name.".into());
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err("A components source URL must not contain a user name or password.".into());
    }
    if u.query().is_some() || u.fragment().is_some() {
        return Err("A components source URL must not contain a query or a fragment.".into());
    }
    // The normalised form (lower-case scheme and host, IDN as punycode), so what is stored
    // and compared later is canonical.
    Ok(u.as_str().trim_end_matches('/').to_string())
}

/// Exactly the IPv4 loopback address 127.0.0.1 or the IPv6 loopback ::1; never a name.
fn is_loopback(host: Option<url::Host<&str>>) -> bool {
    match host {
        Some(url::Host::Ipv4(a)) => a == std::net::Ipv4Addr::new(127, 0, 0, 1),
        Some(url::Host::Ipv6(a)) => a == std::net::Ipv6Addr::LOCALHOST,
        _ => false,
    }
}

impl Source {
    /// Where the file of `e` lives. Release and mirror: `<base>/v<version>/<file>`, and for a
    /// language server `<base>/language-servers/<file>`: its file is named for the server's own
    /// version and published once, under one tag for every version of Ferrum. A mirror has the
    /// same two kinds of directory under its URL. A folder holds the files directly, the
    /// language servers next to the rest.
    pub fn locate(&self, version: &str, e: &Entry) -> Location {
        match self {
            Source::Release(base) | Source::Mirror(base) if e.server_version().is_some() => Location::Url(format!("{base}/{LSP_RELEASE_TAG}/{}", e.file)),
            Source::Release(base) | Source::Mirror(base) => Location::Url(format!("{base}/v{version}/{}", e.file)),
            Source::Folder(dir) => Location::Path(dir.join(&e.file)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "https://github.com/ssc197/ferrum/releases/download";

    fn entry(id: &str, file: &str) -> Entry {
        Entry { id: id.into(), file: file.into(), size: 1, sha256: [0; 32], tree: None }
    }

    fn f() -> Entry {
        entry("symbols-font", "f")
    }

    const TY: &str = "ferrum-lsp-ty-1.5.0-linux-x86_64";

    fn ty() -> Entry {
        entry("lsp-ty-linux-x86_64", TY)
    }

    #[test]
    fn sources() {
        let base = BASE;
        assert_eq!(parse_source("", base), Ok(Source::Release(base.into())));
        assert_eq!(parse_source("https://mirror.example/ferrum/", base), Ok(Source::Mirror("https://mirror.example/ferrum".into())));
        assert_eq!(parse_source("http://127.0.0.1:8123", base), Ok(Source::Mirror("http://127.0.0.1:8123".into())));
        assert_eq!(parse_source("http://mirror.example", base).unwrap_err(), HTTP_REFUSED);
        assert!(parse_source("relative/dir", base).is_err());
        assert_eq!(Source::Release(base.into()).locate("0.1.0", &f()), Location::Url(format!("{base}/v0.1.0/f")));
    }

    #[cfg(unix)]
    #[test]
    fn unix_folders() {
        assert!(matches!(parse_source("/srv/ferrum", BASE), Ok(Source::Folder(_))));
        assert_eq!(Source::Folder("/srv/ferrum".into()).locate("0.1.0", &f()), Location::Path("/srv/ferrum/f".into()));
        assert_eq!(Source::Folder("/srv/ferrum".into()).locate("0.1.0", &ty()), Location::Path(format!("/srv/ferrum/{TY}").into()));
        assert!(parse_source("./x", BASE).is_err());
        assert!(parse_source("~/x", BASE).is_err());
        assert!(parse_source("C:\\share", BASE).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_folders() {
        assert!(matches!(parse_source("C:\\share\\ferrum", BASE), Ok(Source::Folder(_))));
        assert!(matches!(parse_source("\\\\server\\share", BASE), Ok(Source::Folder(_))));
        assert!(parse_source("share\\ferrum", BASE).is_err());
    }

    #[test]
    fn trims_whitespace_and_trailing_slashes() {
        assert_eq!(parse_source("  ", BASE), Ok(Source::Release(BASE.into())));
        assert_eq!(parse_source(&format!("{BASE}/"), BASE), Ok(Source::Mirror(BASE.into())));
        assert_eq!(parse_source("", &format!("{BASE}/")), Ok(Source::Release(BASE.into())));
        assert_eq!(parse_source(" https://m.example// ", BASE), Ok(Source::Mirror("https://m.example".into())));
    }

    #[test]
    fn refuses_other_schemes_and_non_loopback_http() {
        for s in [
            "http://localhost:1", "http://127.0.0.2", "http://[::2]:1", "http://[::ffff:127.0.0.1]:1", "http://[::1].evil.example", "http://127.0.0.1.evil.example",
            "http://user@127.0.0.1", "ftp://x.example", "file:///srv/ferrum", "HTTP://mirror.example", "HTTP://localhost",
            "http://", "https://",
        ] {
            assert!(parse_source(s, BASE).is_err(), "{s}");
        }
    }

    #[test]
    fn refuses_credentials_query_and_fragment() {
        for s in ["https://u:p@m.example", "https://u@m.example", "https://m.example/?a=1", "https://m.example/#x"] {
            assert!(parse_source(s, BASE).is_err(), "{s}");
        }
    }

    #[test]
    fn loopback_http_accepts_127_0_0_1_and_ipv6_loopback() {
        for s in ["http://[::1]:8123", "http://[::1]", "http://[::1]/"] {
            assert!(matches!(parse_source(s, BASE), Ok(Source::Mirror(_))), "{s}");
        }
        assert_eq!(parse_source("http://[::1]:8123/", BASE), Ok(Source::Mirror("http://[::1]:8123".into())));
        assert_eq!(parse_source("http://127.0.0.1", BASE), Ok(Source::Mirror("http://127.0.0.1".into())));
    }

    #[test]
    fn mirror_is_stored_normalised() {
        assert_eq!(parse_source("HTTPS://Mirror.Example/ferrum/", BASE), Ok(Source::Mirror("https://mirror.example/ferrum".into())));
        assert_eq!(parse_source("https://b\u{fc}cher.example/x", BASE), Ok(Source::Mirror("https://xn--bcher-kva.example/x".into())));
    }

    #[test]
    fn mirror_locates_like_the_release() {
        let m = parse_source("https://m.example/ferrum/", BASE).unwrap();
        assert_eq!(m.locate("1.2.3", &entry("grammars-web", "f.so")), Location::Url("https://m.example/ferrum/v1.2.3/f.so".into()));
    }

    /// A language server comes from the one release all versions of Ferrum share; everything
    /// else from the release of this version. A mirror has the same layout.
    #[test]
    fn a_language_server_is_located_under_the_shared_tag() {
        for version in ["0.1.0", "9.9.9"] {
            assert_eq!(Source::Release(BASE.into()).locate(version, &ty()), Location::Url(format!("{BASE}/language-servers/{TY}")));
            assert_eq!(Source::Release(BASE.into()).locate(version, &f()), Location::Url(format!("{BASE}/v{version}/f")));
        }
        let m = parse_source("https://m.example/ferrum/", BASE).unwrap();
        assert_eq!(m.locate("1.2.3", &ty()), Location::Url(format!("https://m.example/ferrum/language-servers/{TY}")));
        assert_eq!(m.locate("1.2.3", &f()), Location::Url("https://m.example/ferrum/v1.2.3/f".into()));
        let exe = entry("lsp-ty-windows-x86_64", "ferrum-lsp-ty-1.5.0-windows-x86_64.exe");
        assert_eq!(Source::Release(BASE.into()).locate("0.1.0", &exe), Location::Url(format!("{BASE}/language-servers/ferrum-lsp-ty-1.5.0-windows-x86_64.exe")));
    }
}

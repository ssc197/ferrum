//! The jail: hostile virtual paths per platform rule, the exclusions,
//! the link check behind a trait, the rewriting, and the property that every accepted path
//! maps under the root.

use ferrum_collab::jail::{DEFAULT_EXCLUDES, Jail, Refusal, Resolve, Rules};
use ferrum_remote_proto::RemotePath;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const LINUX: Rules = Rules { windows: false };
const WINDOWS: Rules = Rules { windows: true };

fn root() -> PathBuf {
    PathBuf::from("/home/me/proj")
}

fn jail(rules: Rules) -> Jail {
    let ex: Vec<String> = DEFAULT_EXCLUDES.iter().map(|s| s.to_string()).collect();
    Jail::new(root(), "proj", &ex, rules).unwrap()
}

fn vp(s: &str) -> RemotePath {
    RemotePath::parse(s).unwrap()
}

#[test]
fn ordinary_paths_map_under_the_root() {
    for rules in [LINUX, WINDOWS] {
        let j = jail(rules);
        assert_eq!(j.virtual_root(), vp("/proj"));
        let a = j.admit(&vp("/proj")).unwrap();
        assert_eq!(a.real, root());
        assert_eq!(a.rel, "");
        let a = j.admit(&vp("/proj/src/main.rs")).unwrap();
        assert_eq!(a.real, root().join("src").join("main.rs"));
        assert_eq!(a.rel, "src/main.rs");
        assert_eq!(j.to_virtual(&a.real), Some(vp("/proj/src/main.rs")));
        assert!(j.admit(&vp("/proj/a b/ü.txt")).is_ok());
        assert!(j.admit(&vp("/proj/.gitignore")).is_ok());
        assert!(j.admit(&vp("/proj/...x")).is_ok(), "a name that only starts with dots");
    }
}

#[test]
fn hostile_paths_per_platform_rule() {
    // Refused on every host.
    let both: &[&[u8]] = &[
        b"",
        b"proj/a",
        b"/",
        b"/other",
        b"/projx",
        b"/proj/",
        b"/proj//a",
        b"/proj/.",
        b"/proj/..",
        b"/proj/../x",
        b"/proj/a/../../etc/passwd",
        b"/proj/a/./b",
        b"/proj/a\\..\\..\\x",
        b"/proj/a\\b",
        b"/proj/\xff\xfe",
        b"/proj/a/\xc3",
        b"//proj/a",
        b"/proj/a/",
    ];
    // Refused only on a Windows host.
    let windows_only: &[&[u8]] = &[
        b"/proj/C:",
        b"/proj/a:stream",
        b"/proj/file.txt::$DATA",
        b"/proj/x.",
        b"/proj/x ",
        b"/proj/dir./x",
        b"/proj/CON",
        b"/proj/con.txt",
        b"/proj/sub/NUL",
        b"/proj/COM1.log",
        b"/proj/lpt9",
        b"/proj/AUX.",
        b"/proj/CONIN$",
    ];
    for rules in [LINUX, WINDOWS] {
        let j = jail(rules);
        for p in both {
            let Ok(v) = RemotePath::from_bytes(p.to_vec()) else { continue };
            assert!(j.admit(&v).is_err(), "{:?} accepted (windows: {})", String::from_utf8_lossy(p), rules.windows);
        }
        for p in windows_only {
            let v = RemotePath::from_bytes(p.to_vec()).unwrap();
            assert_eq!(j.admit(&v).is_err(), rules.windows, "{:?} (windows: {})", String::from_utf8_lossy(p), rules.windows);
        }
    }
    // NUL never even becomes a RemotePath.
    assert!(RemotePath::from_bytes(b"/proj/a\0b".to_vec()).is_err());
}

#[test]
fn default_exclusions() {
    for rules in [LINUX, WINDOWS] {
        let j = jail(rules);
        for p in [
            "/proj/.git",
            "/proj/.git/config",
            "/proj/sub/.git/HEAD",
            "/proj/.env",
            "/proj/app/.env",
            "/proj/.env.local",
            "/proj/certs/server.pem",
            "/proj/k.key",
            "/proj/x.pfx",
            "/proj/x.p12",
            "/proj/id_rsa",
            "/proj/keys/id_rsa.pub",
            "/proj/id_ed25519",
            "/proj/.ssh",
            "/proj/.ssh/known_hosts",
            "/proj/.aws/credentials",
            "/proj/.npmrc",
            "/proj/.netrc",
            "/proj/.docker/config.json",
            "/proj/secrets.yaml",
            "/proj/conf/secrets.json",
            "/proj/db.kdbx",
        ] {
            assert_eq!(j.admit(&vp(p)), Err(Refusal::Excluded), "{p}");
            assert_eq!(j.to_virtual(&root().join(&p[6..])), None, "{p} rewritten");
        }
        for p in ["/proj/.gitignore", "/proj/env", "/proj/.environment", "/proj/key.rs", "/proj/docker/config.json", "/proj/secret.txt", "/proj/my.env"] {
            assert!(j.admit(&vp(p)).is_ok(), "{p}");
        }
    }
    // Case: a Windows host's file system ignores case, so do its exclusions.
    assert_eq!(jail(WINDOWS).admit(&vp("/proj/.GIT/config")), Err(Refusal::Excluded));
    assert_eq!(jail(WINDOWS).admit(&vp("/proj/.Env")), Err(Refusal::Excluded));
    // A Linux host's folder may sit on a case-insensitive mount (WSL's
    // /mnt/c, ext4 casefold, vfat, CIFS) where `.ENV` opens `.env` and `realpath` keeps the
    // caller's spelling: exclusions ignore case on every host.
    for p in ["/proj/.GIT/config", "/proj/.ENV", "/proj/ID_RSA", "/proj/server.PEM", "/proj/.SSH/known_hosts", "/proj/Secrets.yaml"] {
        assert_eq!(jail(LINUX).admit(&vp(p)), Err(Refusal::Excluded), "{p}");
    }
    // A user's own list replaces the default.
    let j = Jail::new(root(), "proj", &["**/build/**".into(), "*.log".into()], LINUX).unwrap();
    assert_eq!(j.admit(&vp("/proj/build")), Err(Refusal::Excluded));
    assert_eq!(j.admit(&vp("/proj/a/build/x.o")), Err(Refusal::Excluded));
    assert_eq!(j.admit(&vp("/proj/x.log")), Err(Refusal::Excluded));
    assert!(j.admit(&vp("/proj/a/x.log")).is_ok(), "`*` does not cross `/`");
    assert!(j.admit(&vp("/proj/.env")).is_ok());
    assert!(Jail::new(root(), "proj", &["a/[".into()], LINUX).is_err(), "a broken glob is an error, not an empty list");
}

/// A fake file system: `links` maps a real path to the path it resolves to; `missing`
/// paths do not exist.
struct Fake {
    links: HashMap<PathBuf, PathBuf>,
    missing: Vec<PathBuf>,
}

impl Resolve for Fake {
    fn canonicalize(&self, p: &Path) -> std::io::Result<PathBuf> {
        if self.missing.iter().any(|m| p.starts_with(m)) {
            return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
        }
        // Resolve the longest linked prefix.
        let mut best: Option<(&PathBuf, &PathBuf)> = None;
        for (from, to) in &self.links {
            if p.starts_with(from) && best.is_none_or(|(b, _)| from.as_os_str().len() > b.as_os_str().len()) {
                best = Some((from, to));
            }
        }
        Ok(match best {
            Some((from, to)) => to.join(p.strip_prefix(from).unwrap()),
            None => p.to_path_buf(),
        })
    }
}

#[test]
fn links_are_checked_through_the_resolver() {
    let fake = Fake {
        links: HashMap::from([
            (root().join("out"), PathBuf::from("/etc")),
            (root().join("inner"), root().join("src")),
            (root().join("sneaky"), root().join(".git")),
            (root().join("env-link"), root().join(".env")),
            (root().join("prefix"), PathBuf::from("/home/me/projX/secret")),
        ]),
        missing: vec![root().join("new"), PathBuf::from("/etc/nothing")],
    };
    let j = jail(LINUX);
    let ok = |p: &str| j.check(&vp(p), &fake);
    assert_eq!(ok("/proj/src/a.rs").unwrap(), root().join("src/a.rs"));
    assert_eq!(ok("/proj/inner/a.rs").unwrap(), root().join("inner/a.rs"), "a link inside the root is fine");
    assert_eq!(ok("/proj/out/passwd"), Err(Refusal::Outside));
    assert_eq!(ok("/proj/out"), Err(Refusal::Outside));
    assert_eq!(ok("/proj/prefix/x"), Err(Refusal::Outside), "compared by component, not by string prefix");
    assert_eq!(ok("/proj/sneaky/config"), Err(Refusal::Excluded), "a link to an excluded path is excluded");
    assert_eq!(ok("/proj/env-link"), Err(Refusal::Excluded));
    // A path that does not exist yet is checked through its deepest existing ancestor.
    assert_eq!(ok("/proj/new/file.rs").unwrap(), root().join("new/file.rs"));
    assert_eq!(ok("/proj/out/nothing/x"), Err(Refusal::Outside));
    // Every refusal is answered "not found".
    for r in [Refusal::Outside, Refusal::Excluded, Refusal::Invalid("x")] {
        assert_eq!(r.message(), "not found");
    }
    // Windows: the case rule.
    let wroot = PathBuf::from("/home/me/proj");
    let wfake = Fake { links: HashMap::from([(wroot.join("up"), PathBuf::from("/HOME/ME/PROJ/src"))]), missing: vec![] };
    assert!(jail(WINDOWS).check(&vp("/proj/up/x"), &wfake).is_ok());
    assert_eq!(jail(LINUX).check(&vp("/proj/up/x"), &wfake), Err(Refusal::Outside));
}

#[test]
fn rewriting_filters_what_a_guest_must_not_see() {
    let j = jail(LINUX);
    assert_eq!(j.to_virtual(&root()), Some(vp("/proj")));
    assert_eq!(j.to_virtual(&root().join("a/b.rs")), Some(vp("/proj/a/b.rs")));
    assert_eq!(j.to_virtual(Path::new("/home/me/projX/a")), None);
    assert_eq!(j.to_virtual(Path::new("/home/me")), None);
    assert_eq!(j.to_virtual(&root().join(".env")), None);
    // (A `\` is a name character only where the platform path keeps it: not on Windows.)
    if cfg!(unix) {
        assert_eq!(j.to_virtual(&root().join("a\\b")), None, "a name a guest could not send back");
    }
    // Listing entries.
    assert!(j.visible("src", "main.rs"));
    assert!(!j.visible("src", ".git"));
    assert!(!j.visible("", ".env"));
    assert!(!j.visible("", ".."));
    assert!(!jail(WINDOWS).visible("", "nul.txt"));
}

#[test]
fn every_accepted_path_maps_under_the_root() {
    let alphabet: &[&[u8]] = &[b"/", b"a", b"..", b".", b"\\", b":", b" ", b"proj", b"CON", b".git", b"\xc3\xa9", b"\xff", b"~", b"$", b"%2e", b"x.", b"\x01"];
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let mut accepted = 0;
    // (On a Windows host the Linux rules serve only remote folders, whose paths are never
    // `PathBuf`s: the real-path checks below are for the host's own rules there.)
    let all: &[Rules] = if cfg!(windows) { &[WINDOWS] } else { &[LINUX, WINDOWS] };
    for &rules in all {
        let j = jail(rules);
        for _ in 0..100_000 {
            let mut b = b"/proj".to_vec();
            for _ in 0..next() % 8 {
                b.extend_from_slice(alphabet[(next() % alphabet.len() as u64) as usize]);
            }
            let Ok(v) = RemotePath::from_bytes(b) else { continue };
            if let Ok(a) = j.admit(&v) {
                accepted += 1;
                assert!(a.real.starts_with(root()), "{v:?} -> {:?}", a.real);
                assert!(a.real.components().all(|c| matches!(c, std::path::Component::RootDir | std::path::Component::Normal(_))), "{:?}", a.real);
                assert_eq!(j.to_virtual(&a.real).as_ref(), Some(&v), "the rewriting is the inverse");
            }
        }
    }
    assert!(accepted > 1000, "{accepted}");
}

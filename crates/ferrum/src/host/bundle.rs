//! The Linux `ferrum-server` binary the Windows build installs into a distribution or sends to a
//! remote host.
//!
//! With an entry for the server in the component list built into the executable, every source is
//! checked against that entry's size and SHA-256 (`read_verified`) and the bytes returned are the
//! bytes that were checked; a copy that does not match is skipped and logged, never returned.
//! Order: `FERRUM_SERVER_BIN` (`FERRUM_SERVER_BIN_AARCH64`), `ferrum-server[-aarch64]` in the
//! install directory, `components/<id>/<file>` in the install directory, the component store;
//! then [`ServerBin::Missing`] (the caller offers the download). The embedded copy is not used.
//!
//! Without an entry (a development build): `FERRUM_SERVER_BIN*`, `ferrum-server[-aarch64]` next
//! to the executable (both unverified, as before), then the copy embedded at build time (cargo
//! feature `embed-server`; `build.rs` takes it from `FERRUM_EMBED_SERVER` or the default musl
//! build path). The store is never used then.
//!
//! The installer keys the install directory by the binary's hash, so whichever source is used,
//! the host runs exactly that binary. Everything here reads and hashes a file of about 10 MB:
//! call it from a bootstrap thread, never the UI thread.

use crate::components;
use ferrum_components::manifest::Entry;
use ferrum_components::store::{VerifyError, read_verified};
use std::borrow::Cow;
use std::path::{Path, PathBuf};

include!(concat!(env!("OUT_DIR"), "/server_embed.rs"));

/// What was on this computer when no copy could be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// No copy anywhere: "not installed".
    Nothing,
    /// A copy whose size or checksum did not match this build's list (logged, never used).
    Refused,
    /// A copy that could not be read or is not a file (logged): not a mismatch.
    Unusable,
}

/// What [`server_for`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum ServerBin {
    /// The server, verified when the build has an entry for it.
    Bytes(Cow<'static, [u8]>),
    /// The build has an entry but no source holds a matching copy: it can be downloaded.
    /// `found` says why the user is asked, so the message is true.
    Missing { id: &'static str, size: u64, sha256: [u8; 32], found: Found },
}

/// The component id of the server for `uname -m` output `arch`.
pub fn server_id(arch: &str) -> Option<&'static str> {
    match arch {
        "x86_64" | "amd64" => Some("server-x86_64"),
        "aarch64" | "arm64" => Some("server-aarch64"),
        _ => None,
    }
}

const NO_SERVER: &str = "this build does not contain the Linux server (build with --features embed-server, or set FERRUM_SERVER_BIN)";
const ENV_PLACE: &str = "environment variable";
const BESIDE_PLACE: &str = "directory of the executable";

/// Why [`choose_logged`] found no server: this build carries none, or a source could not be read.
#[derive(Debug, PartialEq, Eq)]
enum Fail {
    /// A development build with no server beside it and none embedded.
    NotBuilt,
    Msg(String),
}

impl Fail {
    fn text(self) -> String {
        match self {
            Fail::NotBuilt => NO_SERVER.into(),
            Fail::Msg(m) => m,
        }
    }
}

/// The search, pure over what it is given. `candidates` are `(where it lies, path)`; `log`
/// receives one line for every verified source that was refused (never a file's contents).
fn choose_logged(
    env: Option<PathBuf>,
    candidates: &[(&'static str, PathBuf)],
    entry: Option<&Entry>,
    embedded: Option<&'static [u8]>,
    log: &mut dyn FnMut(String),
) -> Result<ServerBin, Fail> {
    let Some(e) = entry else {
        // A development build: as before, nothing is checked, the store is never looked at.
        if let Some(p) = env {
            return std::fs::read(&p).map(|b| ServerBin::Bytes(Cow::Owned(b))).map_err(|er| Fail::Msg(format!("cannot read the server binary {} (FERRUM_SERVER_BIN): {er}", p.display())));
        }
        for (_, p) in candidates {
            if p.is_file() {
                return std::fs::read(p).map(|b| ServerBin::Bytes(Cow::Owned(b))).map_err(|er| Fail::Msg(format!("cannot read {}: {er}", p.display())));
            }
        }
        return match embedded {
            Some(b) if !b.is_empty() => Ok(ServerBin::Bytes(Cow::Borrowed(b))),
            _ => Err(Fail::NotBuilt),
        };
    };
    let named = env.map(|p| (ENV_PLACE, p));
    let mut found = Found::Nothing;
    for (place, path) in named.iter().chain(candidates.iter()) {
        match read_verified(path, e) {
            Ok(bytes) => return Ok(ServerBin::Bytes(Cow::Owned(bytes))),
            // A file that is not there is the normal case for the store and the install
            // directory; an environment variable naming nothing is worth a line.
            Err(VerifyError::Missing) if *place != ENV_PLACE => {}
            Err(err) => {
                // Only a copy that was there and did not match is "refused"; an environment
                // variable naming nothing is logged but nothing was found.
                match err {
                    VerifyError::Missing => {}
                    VerifyError::Size { .. } | VerifyError::Mismatch | VerifyError::Tree(_) => found = Found::Refused,
                    VerifyError::NotAFile | VerifyError::Denied | VerifyError::Io(_) => {
                        if found == Found::Nothing {
                            found = Found::Unusable;
                        }
                    }
                }
                log(format!("{}: the copy in the {place} ({}) was not used: {}", e.id, path.display(), err.message()));
            }
        }
    }
    Ok(ServerBin::Missing { id: static_id(&e.id), size: e.size, sha256: e.sha256, found })
}

fn choose(env: Option<PathBuf>, candidates: &[(&'static str, PathBuf)], entry: Option<&Entry>, embedded: Option<&'static [u8]>) -> Result<ServerBin, Fail> {
    choose_logged(env, candidates, entry, embedded, &mut |m| log::warn!("{m}"))
}

/// The `'static` spelling of a server entry's id. The manifest parser refuses any id outside
/// `manifest::IDS`, so an id that is not a server id here is a bug, not a state to carry on from.
fn static_id(id: &str) -> &'static str {
    ["server-x86_64", "server-aarch64"].into_iter().find(|s| *s == id).unwrap_or_else(|| panic!("{id} is not a server component id"))
}

fn arch_check(bin: &[u8], want: &str) -> bool {
    !matches!(ferrum_remote::bootstrap::elf_info(bin), Some((a, _)) if a != want)
}

/// Where to look after the environment variable. With an entry: `<file>` in the install
/// directory, then the install directory's component directory and the store (`located`). Without
/// one: `<file>` next to the executable only, and never the store.
fn search_paths(has_entry: bool, install: Option<&Path>, located: Vec<(&'static str, PathBuf)>, exe_dir: Option<&Path>, file: &str) -> Vec<(&'static str, PathBuf)> {
    let mut v = Vec::new();
    if has_entry {
        if let Some(dir) = install {
            v.push((components::INSTALL_DIR, dir.join(file)));
        }
        v.extend(located);
    } else if let Some(dir) = exe_dir {
        v.push((BESIDE_PLACE, dir.join(file)));
    }
    v
}

/// The server for a remote host whose `uname -m` is `arch`. aarch64 comes from
/// `FERRUM_SERVER_BIN_AARCH64`, `ferrum-server-aarch64` or the component store (built by
/// `scripts/build-server.sh --target aarch64-unknown-linux-musl`); anything else is "not
/// supported yet". The binary's ELF architecture must match.
pub fn server_for(arch: &str) -> Result<ServerBin, String> {
    let unsupported = || format!("this server's architecture is not supported yet: {arch}");
    let id = server_id(arch).ok_or_else(unsupported)?;
    let (want, var, file, embedded) = if id == "server-x86_64" {
        ("x86_64", "FERRUM_SERVER_BIN", "ferrum-server", EMBEDDED_SERVER)
    } else {
        ("aarch64", "FERRUM_SERVER_BIN_AARCH64", "ferrum-server-aarch64", None)
    };
    let env = std::env::var_os(var).filter(|p| !p.is_empty()).map(PathBuf::from);
    let entry = components::entry(id);
    let exe_dir = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf));
    let located = if entry.is_some() { components::located(id) } else { Vec::new() };
    let candidates = search_paths(entry.is_some(), components::install_dir().as_deref(), located, exe_dir.as_deref(), file);
    let found = match choose(env, &candidates, entry, embedded) {
        Err(Fail::NotBuilt) if want == "aarch64" => return Err(unsupported()),
        r => r.map_err(Fail::text)?,
    };
    match found {
        ServerBin::Bytes(b) if !arch_check(&b, want) => Err(unsupported()),
        f => Ok(f),
    }
}

/// Whether this build carries the server itself.
pub fn embedded() -> bool {
    EMBEDDED_SERVER.is_some_and(|b| !b.is_empty())
}

/// Scripted tests (`--remote test+direct`): the server binary started as a child process.
/// `FERRUM_TEST_SERVER`, else `ferrum-server` next to this executable (cargo puts both in
/// `target/<profile>/`).
pub fn test_server_path() -> PathBuf {
    if let Some(p) = std::env::var_os("FERRUM_TEST_SERVER").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let dir = exe.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    // Integration tests run from target/<profile>/deps.
    for d in [dir.clone(), dir.parent().map(|p| p.to_path_buf()).unwrap_or_default()] {
        let p = d.join("ferrum-server");
        if p.is_file() {
            return p;
        }
    }
    dir.join("ferrum-server")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_components::hash::Sha256;

    fn entry_of(bytes: &[u8]) -> Entry {
        let mut h = Sha256::new();
        h.update(bytes);
        Entry { id: "server-x86_64".into(), file: "ferrum-server".into(), size: bytes.len() as u64, sha256: h.finish(), tree: None }
    }

    fn file(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> PathBuf {
        let p = dir.path().join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    fn run(env: Option<PathBuf>, c: &[(&'static str, PathBuf)], e: Option<&Entry>, emb: Option<&'static [u8]>) -> (Result<ServerBin, Fail>, Vec<String>) {
        let mut logs = Vec::new();
        let r = choose_logged(env, c, e, emb, &mut |m| logs.push(m));
        (r, logs)
    }

    fn bytes(b: &[u8]) -> Result<ServerBin, Fail> {
        Ok(ServerBin::Bytes(Cow::Owned(b.to_vec())))
    }

    #[test]
    fn env_without_an_entry_is_used_unverified() {
        let d = tempfile::tempdir().unwrap();
        let p = file(&d, "x", b"anything");
        assert_eq!(run(Some(p), &[], None, Some(b"emb")).0, bytes(b"anything"));
    }

    #[test]
    fn env_with_an_entry_is_verified() {
        let d = tempfile::tempdir().unwrap();
        let good = file(&d, "good", b"the server");
        let bad = file(&d, "bad", b"the sErver");
        let e = entry_of(b"the server");
        assert_eq!(run(Some(good), &[], Some(&e), None).0, bytes(b"the server"));
        let (r, logs) = run(Some(bad), &[], Some(&e), None);
        assert!(matches!(r, Ok(ServerBin::Missing { found: Found::Refused, .. })), "a refused copy is said to be refused: {r:?}");
        assert_eq!(logs.len(), 1);
        assert!(logs[0].contains("environment variable"), "{logs:?}");
    }

    #[test]
    fn tampered_env_falls_through_to_a_good_candidate() {
        let d = tempfile::tempdir().unwrap();
        let bad = file(&d, "bad", b"the sErver");
        let good = file(&d, "good", b"the server");
        let e = entry_of(b"the server");
        assert_eq!(run(Some(bad), &[("store", good)], Some(&e), None).0, bytes(b"the server"));
    }

    #[test]
    fn verified_candidate_wins() {
        let d = tempfile::tempdir().unwrap();
        let missing = d.path().join("none");
        let good = file(&d, "good", b"the server");
        let e = entry_of(b"the server");
        let (r, logs) = run(None, &[("install directory", missing), ("store", good)], Some(&e), Some(b"emb"));
        assert_eq!(r, bytes(b"the server"));
        assert!(logs.is_empty(), "a missing file is not logged: {logs:?}");
    }

    #[test]
    fn tampered_candidate_is_skipped_and_logged() {
        let d = tempfile::tempdir().unwrap();
        let bad = file(&d, "bad", b"evil bytes!");
        let good = file(&d, "good", b"the server");
        let e = entry_of(b"the server");
        let (r, logs) = run(None, &[("install directory", bad), ("store", good)], Some(&e), None);
        assert_eq!(r, bytes(b"the server"));
        assert_eq!(logs.len(), 1);
        assert!(logs[0].contains("install directory") && !logs[0].contains("evil"), "{logs:?}");
    }

    #[test]
    fn only_a_mismatch_is_refused_other_trouble_is_unusable() {
        let d = tempfile::tempdir().unwrap();
        let e = entry_of(b"the server");
        let say = |p: PathBuf| match run(None, &[("store", p)], Some(&e), None).0 {
            Ok(ServerBin::Missing { found, .. }) => found,
            other => panic!("{other:?}"),
        };
        assert_eq!(say(file(&d, "same-size", b"the sErver")), Found::Refused);
        assert_eq!(say(file(&d, "short", b"the")), Found::Refused);
        assert_eq!(say(d.path().to_path_buf()), Found::Unusable, "a directory is not a copy");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let locked = file(&d, "locked", b"the server");
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o0)).unwrap();
            if std::fs::read(&locked).is_err() {
                assert_eq!(say(locked), Found::Unusable, "a read error is not a mismatch");
            }
        }
    }

    #[test]
    fn refused_is_only_for_a_copy_that_was_there() {
        let d = tempfile::tempdir().unwrap();
        let e = entry_of(b"the server");
        // An environment variable naming nothing: logged, but nothing was found and refused.
        let (r, logs) = run(Some(d.path().join("none")), &[], Some(&e), None);
        assert!(matches!(r, Ok(ServerBin::Missing { found: Found::Nothing, .. })), "{r:?}");
        assert_eq!(logs.len(), 1);
    }

    #[test]
    fn good_copy_first_logs_nothing_even_with_a_bad_one_after_it() {
        let d = tempfile::tempdir().unwrap();
        let good = file(&d, "good", b"the server");
        let bad = file(&d, "bad", b"evil bytes!");
        let e = entry_of(b"the server");
        let (r, logs) = run(None, &[("install directory", good), ("store", bad)], Some(&e), None);
        assert_eq!(r, bytes(b"the server"));
        assert!(logs.is_empty(), "the bad copy was never looked at: {logs:?}");
    }

    #[test]
    fn missing_with_an_entry_is_missing() {
        let d = tempfile::tempdir().unwrap();
        let e = entry_of(b"the server");
        let (r, logs) = run(None, &[("store", d.path().join("none"))], Some(&e), Some(b"emb"));
        assert_eq!(r, Ok(ServerBin::Missing { id: "server-x86_64", size: e.size, sha256: e.sha256, found: Found::Nothing }));
        assert!(logs.is_empty());
    }

    #[test]
    fn store_is_ignored_without_an_entry() {
        let store = vec![("store", PathBuf::from("/s/server")), ("install directory", PathBuf::from("/i/components/server"))];
        let p = search_paths(false, Some(Path::new("/i")), store.clone(), Some(Path::new("/exe")), "ferrum-server");
        assert_eq!(p, vec![(BESIDE_PLACE, PathBuf::from("/exe/ferrum-server"))]);
        let p = search_paths(true, Some(Path::new("/i")), store.clone(), Some(Path::new("/exe")), "ferrum-server");
        assert_eq!(p.len(), 3);
        assert_eq!(p[0], (components::INSTALL_DIR, PathBuf::from("/i/ferrum-server")));
        // a copy in a store is never read by the search without an entry, even if one is given
        let d = tempfile::tempdir().unwrap();
        let copy = file(&d, "c", b"unverified");
        assert_eq!(run(None, &search_paths(false, None, vec![("store", copy)], None, "f"), None, None).0, Err(Fail::NotBuilt));
    }

    #[test]
    fn missing_without_an_entry_is_the_old_error() {
        let r = run(None, &[("directory of the executable", PathBuf::from("/nonexistent/ferrum-server"))], None, None).0;
        assert_eq!(r, Err(Fail::NotBuilt));
    }

    #[test]
    fn wrong_elf_arch_is_unsupported() {
        let mut elf = vec![0u8; 64];
        elf[..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2;
        elf[5] = 1;
        elf[18] = 0xB7; // aarch64
        assert!(!arch_check(&elf, "x86_64"));
        assert!(arch_check(&elf, "aarch64"));
        assert!(arch_check(b"not an elf", "x86_64"));
    }

    #[test]
    fn ids_follow_the_architecture() {
        assert_eq!(server_id("amd64"), Some("server-x86_64"));
        assert_eq!(server_id("arm64"), Some("server-aarch64"));
        assert_eq!(server_id("riscv64"), None);
    }
}

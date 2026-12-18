use ferrum_components::hash::Sha256;
use ferrum_components::manifest::Entry;
use ferrum_components::store::{Store, StoreError, VerifyError, open_verified, read_verified};
use std::io::Read;

fn entry(id: &str, bytes: &[u8]) -> Entry {
    let mut h = Sha256::new();
    h.update(bytes);
    Entry { id: id.into(), file: format!("{id}.bin"), size: bytes.len() as u64, sha256: h.finish(), tree: None }
}

fn partial_with(s: &Store, bytes: &[u8]) -> ferrum_components::store::Partial {
    let mut p = s.begin().unwrap();
    p.write(bytes).unwrap();
    p
}

fn partial_count(s: &Store) -> usize {
    std::fs::read_dir(s.root().join(".partial")).unwrap().count()
}

const GOOD: &[u8] = b"hello components";

/// A language server is run from the store: its file is committed as a program its owner may run
/// and nobody may write. A copy stored before without that right gets it on the next commit.
#[cfg(unix)]
#[test]
fn a_language_server_is_committed_as_a_program() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let d = tempfile::tempdir().unwrap();
    let s = Store::new(d.path().join("c"));
    let e = entry("lsp-taplo-linux-x86_64", GOOD);
    let path = s.commit(partial_with(&s, GOOD), &e, "1.0.0").unwrap();
    assert_eq!(mode(&path), 0o500);
    assert_eq!(mode(path.parent().unwrap()), 0o700);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
    assert_eq!(s.commit(partial_with(&s, GOOD), &e, "1.0.0").unwrap(), path);
    assert_eq!(mode(&path), 0o500);
    assert_eq!(partial_count(&s), 0);
    // A file whose name carries no server version is kept under Ferrum's, like any component.
    assert_eq!(path, s.root().join("lsp-taplo-linux-x86_64").join("1.0.0").join(&e.file));
    assert_eq!(s.other_versions("2.0.0", std::slice::from_ref(&e)).len(), 1);
}

/// A language server's entry as a release names it: the file carries the server's own version.
fn server(version: &str, bytes: &[u8]) -> Entry {
    let mut e = entry("lsp-taplo-linux-x86_64", bytes);
    e.file = format!("ferrum-lsp-taplo-{version}-linux-x86_64");
    e
}

fn dirs(p: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(p).map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    v.sort();
    v
}

/// A language server is kept under its own version: another version of Ferrum finds the same
/// file, and it is not one of the "other versions" that Ferrum may remove.
#[test]
fn a_language_server_is_stored_under_its_own_version() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::new(d.path().join("c"));
    let e = server("0.10.0", GOOD);
    let path = s.commit(partial_with(&s, GOOD), &e, "1.0.0").unwrap();
    assert_eq!(path, s.root().join("lsp-taplo-linux-x86_64").join("0.10.0").join("ferrum-lsp-taplo-0.10.0-linux-x86_64"));
    for ferrum in ["1.0.0", "1.0.1", "2.0.0-rc.1"] {
        assert_eq!(s.path_of(&e, ferrum), path, "{ferrum}");
        assert!(open_verified(&s.path_of(&e, ferrum), &e).is_ok(), "{ferrum}");
        assert!(s.other_versions(ferrum, std::slice::from_ref(&e)).is_empty(), "{ferrum}");
    }
    // Every other component stays under the version of Ferrum.
    let font = entry("symbols-font", b"abc");
    s.commit(partial_with(&s, b"abc"), &font, "1.0.0").unwrap();
    assert_eq!(s.path_of(&font, "1.0.0"), s.root().join("symbols-font").join("1.0.0").join("symbols-font.bin"));
    let list = [e.clone(), font.clone()];
    assert!(s.other_versions("1.0.0", &list).is_empty());
    assert_eq!(s.other_versions("1.0.1", &list), vec![("symbols-font".to_string(), "1.0.0".to_string(), 3)]);
    // A list that names another version of the server, or none: the stored one is an old copy.
    let newer = server("0.11.0", b"newer bytes");
    assert_eq!(s.other_versions("1.0.0", &[newer, font.clone()]), vec![("lsp-taplo-linux-x86_64".to_string(), "0.10.0".to_string(), GOOD.len() as u64)]);
    assert_eq!(s.other_versions("1.0.0", &[font]).len(), 1);
}

/// With a newer file of the server checked and in place, its older copies go: other versions of
/// the server and a copy kept under a version of Ferrum. Other components are not touched.
#[test]
fn a_committed_language_server_replaces_its_older_copies() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::new(d.path().join("c"));
    const NEWER: &[u8] = b"hello components, newer";
    let (old, new) = (server("0.10.0", GOOD), server("0.11.0", NEWER));
    let idir = s.root().join("lsp-taplo-linux-x86_64");
    let old_at = s.commit(partial_with(&s, GOOD), &old, "1.0.0").unwrap();
    // A copy as a build that kept servers under Ferrum's version left it, and what is not a version.
    std::fs::create_dir_all(idir.join("0.9.0")).unwrap();
    std::fs::write(idir.join("0.9.0").join("ferrum-lsp-taplo-0.9-linux-x86_64"), b"older").unwrap();
    std::fs::create_dir_all(idir.join(".keep")).unwrap();
    let ty = entry("lsp-ty-linux-x86_64", GOOD);
    let ty_at = s.commit(partial_with(&s, GOOD), &ty, "1.0.0").unwrap();
    let font = entry("symbols-font", b"abc");
    s.commit(partial_with(&s, b"abc"), &font, "0.9.0").unwrap();
    assert_eq!(dirs(&idir), [".keep", "0.10.0", "0.9.0"]);

    // A download that does not pass its check removes nothing.
    assert_eq!(s.commit(partial_with(&s, b"hello components, never"), &new, "1.1.0").unwrap_err(), StoreError::Mismatch);
    assert_eq!(s.commit(partial_with(&s, &NEWER[..5]), &new, "1.1.0").unwrap_err(), StoreError::Size { found: 5, expected: NEWER.len() as u64 });
    assert_eq!(dirs(&idir), [".keep", "0.10.0", "0.9.0"]);
    assert!(open_verified(&old_at, &old).is_ok(), "the older copy is whole");

    let new_at = s.commit(partial_with(&s, NEWER), &new, "1.1.0").unwrap();
    assert_eq!(dirs(&idir), [".keep", "0.11.0"]);
    assert!(open_verified(&new_at, &new).is_ok());
    assert!(!old_at.exists());
    assert!(ty_at.is_file(), "another server's copy stays");
    assert!(s.path_of(&font, "0.9.0").is_file(), "another component's older version stays");
    // The same file again: nothing more to remove, and the copy is kept.
    assert_eq!(s.commit(partial_with(&s, NEWER), &new, "1.2.0").unwrap(), new_at);
    assert_eq!(s.remove_other_copies(&new, "1.2.0"), 0);
    assert_eq!(s.remove_other_copies(&font, "1.2.0"), 0, "only a language server has one copy");
    assert!(s.path_of(&font, "0.9.0").is_file());
}

/// A link in the place of an older copy's directory is not a copy: nothing behind it is removed.
#[cfg(unix)]
#[test]
fn removing_older_copies_never_follows_a_link() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::new(d.path().join("c"));
    let e = server("0.11.0", GOOD);
    let outside = d.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("keep"), b"the user's").unwrap();
    let idir = s.root().join("lsp-taplo-linux-x86_64");
    std::fs::create_dir_all(&idir).unwrap();
    std::os::unix::fs::symlink(&outside, idir.join("0.10.0")).unwrap();
    s.commit(partial_with(&s, GOOD), &e, "1.0.0").unwrap();
    assert_eq!(std::fs::read(outside.join("keep")).unwrap(), b"the user's");
    assert_eq!(s.versions_of("lsp-taplo-linux-x86_64"), ["0.11.0"]);
}

#[test]
fn commit_moves_a_matching_partial_into_place() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::new(d.path().join("c"));
    let e = entry("server", GOOD);
    let p = partial_with(&s, GOOD);
    assert_eq!(p.written(), GOOD.len() as u64);
    let path = s.commit(p, &e, "1.0.0").unwrap();
    assert_eq!(path, s.path_of(&e, "1.0.0"));
    assert_eq!(std::fs::read(&path).unwrap(), GOOD);
    assert_eq!(partial_count(&s), 0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o400);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        assert_eq!(mode(path.parent().unwrap().parent().unwrap()), 0o700);
        assert_eq!(mode(s.root()), 0o700);
    }
}

#[test]
fn commit_refuses_a_wrong_hash_and_deletes_the_partial() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::new(d.path().join("c"));
    let e = entry("server", GOOD);
    let mut bad = GOOD.to_vec();
    bad[0] ^= 1;
    let err = s.commit(partial_with(&s, &bad), &e, "1.0.0").unwrap_err();
    assert_eq!(err, StoreError::Mismatch);
    assert_eq!(err.message(), "The download did not match the expected checksum. Nothing was installed.");
    assert!(!s.root().join("server").exists());
    assert_eq!(partial_count(&s), 0);
}

#[test]
fn commit_refuses_a_wrong_size() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::new(d.path().join("c"));
    let e = entry("server", GOOD);
    let err = s.commit(partial_with(&s, &GOOD[..GOOD.len() - 1]), &e, "1.0.0").unwrap_err();
    assert_eq!(err, StoreError::Size { found: GOOD.len() as u64 - 1, expected: GOOD.len() as u64 });
    assert!(!s.root().join("server").exists());
    assert_eq!(partial_count(&s), 0);
}

#[test]
fn commit_over_a_verified_file_keeps_it() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::new(d.path().join("c"));
    let e = entry("server", GOOD);
    let a = s.commit(partial_with(&s, GOOD), &e, "1.0.0").unwrap();
    let b = s.commit(partial_with(&s, GOOD), &e, "1.0.0").unwrap();
    assert_eq!(a, b);
    assert_eq!(std::fs::read(&b).unwrap(), GOOD);
    assert_eq!(partial_count(&s), 0);

    // A target holding other bytes is replaced by the verified commit.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&a, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    #[cfg(windows)]
    {
        let mut perm = std::fs::metadata(&a).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        std::fs::set_permissions(&a, perm).unwrap();
    }
    std::fs::write(&a, b"tampered").unwrap();
    let c = s.commit(partial_with(&s, GOOD), &e, "1.0.0").unwrap();
    assert_eq!(std::fs::read(&c).unwrap(), GOOD);
    assert_eq!(partial_count(&s), 0);
}

#[test]
fn dropped_partial_is_deleted() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::new(d.path().join("c"));
    let p = partial_with(&s, GOOD);
    assert_eq!(partial_count(&s), 1);
    let name = std::fs::read_dir(s.root().join(".partial")).unwrap().next().unwrap().unwrap().file_name();
    assert_eq!(name.to_str().unwrap().len(), 16);
    drop(p);
    assert_eq!(partial_count(&s), 0);
}

#[test]
fn read_verified_refuses_tampered_short_long_and_symlink() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::new(d.path().join("c"));
    let e = entry("server", GOOD);
    let path = s.commit(partial_with(&s, GOOD), &e, "1.0.0").unwrap();
    assert_eq!(read_verified(&path, &e).unwrap(), GOOD);

    let t = d.path().join("t");
    let mut flipped = GOOD.to_vec();
    flipped[3] ^= 1;
    std::fs::write(&t, &flipped).unwrap();
    assert_eq!(read_verified(&t, &e).unwrap_err(), VerifyError::Mismatch);
    assert_eq!(
        VerifyError::Mismatch.message(),
        "The download did not match the expected checksum. Nothing was installed."
    );
    std::fs::write(&t, &GOOD[..5]).unwrap();
    assert_eq!(read_verified(&t, &e).unwrap_err(), VerifyError::Size { found: 5, expected: GOOD.len() as u64 });
    let mut long = GOOD.to_vec();
    long.push(0);
    std::fs::write(&t, &long).unwrap();
    assert!(matches!(read_verified(&t, &e).unwrap_err(), VerifyError::Size { .. }));
    assert_eq!(read_verified(&d.path().join("c"), &e).unwrap_err(), VerifyError::NotAFile);
    assert_eq!(read_verified(&d.path().join("nope"), &e).unwrap_err(), VerifyError::Missing);
    #[cfg(unix)]
    {
        let l = d.path().join("link");
        std::os::unix::fs::symlink(&path, &l).unwrap();
        // a link is a refusal like a folder, never an error that may pass
        assert_eq!(read_verified(&l, &e).unwrap_err(), VerifyError::NotAFile);
        assert_eq!(open_verified(&l, &e).unwrap_err(), VerifyError::NotAFile);
    }
}

/// A file this user may not read is told apart from a read error that may pass.
#[cfg(unix)]
#[test]
fn an_unreadable_file_is_denied() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    let e = entry("server", GOOD);
    let t = d.path().join("t");
    std::fs::write(&t, GOOD).unwrap();
    std::fs::set_permissions(&t, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&t).is_ok() {
        // Root reads any file: nothing to check.
        return;
    }
    let err = read_verified(&t, &e).unwrap_err();
    assert!(matches!(err, VerifyError::Denied), "{err:?}");
    assert_eq!(err.message(), "The file cannot be read: permission denied.");
}

/// A folder this user may not search is a refusal like an unreadable file, not a read error that
/// may pass.
#[cfg(unix)]
#[test]
fn an_unsearchable_folder_is_denied() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    let e = entry("server", GOOD);
    let dir = d.path().join("dir");
    std::fs::create_dir(&dir).unwrap();
    let t = dir.join("t");
    std::fs::write(&t, GOOD).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
    let err = if std::fs::symlink_metadata(&t).is_ok() { None } else { Some(read_verified(&t, &e).unwrap_err()) };
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    match err {
        Some(err) => assert!(matches!(err, VerifyError::Denied), "{err:?}"),
        // Root searches any folder: nothing to check, said out loud.
        None => eprintln!("an_unsearchable_folder_is_denied: the folder is searchable (running as root); not checked"),
    }
}

#[test]
fn open_verified_returns_a_handle_at_offset_zero() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::new(d.path().join("c"));
    let e = entry("server", GOOD);
    let path = s.commit(partial_with(&s, GOOD), &e, "1.0.0").unwrap();
    let mut f = open_verified(&path, &e).unwrap();
    let mut got = Vec::new();
    f.read_to_end(&mut got).unwrap();
    assert_eq!(got, GOOD);
}

#[test]
fn other_versions_lists_only_other_versions() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::new(d.path().join("c"));
    let e = entry("server-x86_64", GOOD);
    let f = entry("symbols-font", b"abc");
    s.commit(partial_with(&s, GOOD), &e, "1.0.0").unwrap();
    s.commit(partial_with(&s, GOOD), &e, "0.9.0").unwrap();
    s.commit(partial_with(&s, b"abc"), &f, "0.9.0").unwrap();
    let mut o = s.other_versions("1.0.0", &[]);
    o.sort();
    assert_eq!(
        o,
        vec![
            ("server-x86_64".to_string(), "0.9.0".to_string(), GOOD.len() as u64),
            ("symbols-font".to_string(), "0.9.0".to_string(), 3)
        ]
    );
    s.remove("server-x86_64", "0.9.0").unwrap();
    assert!(!s.root().join("server-x86_64").join("0.9.0").exists());
    assert!(s.path_of(&e, "1.0.0").exists());
    s.remove("server-x86_64", "0.9.0").unwrap();
}

#[test]
fn other_versions_ignores_what_is_not_a_component() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::new(d.path().join("c"));
    let e = entry("server-x86_64", GOOD);
    s.commit(partial_with(&s, GOOD), &e, "0.9.0").unwrap();
    s.commit(partial_with(&s, GOOD), &e, "0.9.0-rc.1").unwrap();
    for dir in ["notes/2024", "server-x86_64/not-a-version", "server-x86_64/1.0.0.", "symbols-font/v0.9.0"] {
        let p = s.root().join(dir);
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("file.txt"), b"mine").unwrap();
    }
    let mut o: Vec<_> = s.other_versions("1.0.0", &[]).into_iter().map(|(i, v, _)| format!("{i}/{v}")).collect();
    o.sort();
    assert_eq!(o, vec!["server-x86_64/0.9.0", "server-x86_64/0.9.0-rc.1"]);
}

#[test]
fn version_shape() {
    use ferrum_components::store::is_version;
    for ok in ["0.1.0", "10.20.30", "1", "0.2.0-rc.1", "1.0.0-beta-2"] {
        assert!(is_version(ok), "{ok}");
    }
    for bad in ["", ".", "1.", ".1", "1..2", "v1.0.0", "1.0.0-", "not-a-version", "1.0/..", "1.0.0-a b", "..", "0.1.0+x"] {
        assert!(!is_version(bad), "{bad}");
    }
}

#[cfg(unix)]
#[test]
fn remove_never_follows_a_link() {
    let d = tempfile::tempdir().unwrap();
    let outside = d.path().join("outside");
    std::fs::create_dir_all(outside.join("1.0.0")).unwrap();
    std::fs::write(outside.join("1.0.0/keep.txt"), b"keep").unwrap();
    let s = Store::new(d.path().join("c"));
    std::fs::create_dir_all(s.root()).unwrap();
    std::os::unix::fs::symlink(&outside, s.root().join("symbols-font")).unwrap();
    assert!(s.remove("symbols-font", "1.0.0").is_err());
    assert!(outside.join("1.0.0/keep.txt").exists(), "the id link was followed");
    // A version directory that is a link.
    std::fs::remove_file(s.root().join("symbols-font")).unwrap();
    std::fs::create_dir_all(s.root().join("symbols-font")).unwrap();
    std::os::unix::fs::symlink(outside.join("1.0.0"), s.root().join("symbols-font/1.0.0")).unwrap();
    assert!(s.remove("symbols-font", "1.0.0").is_err());
    assert!(outside.join("1.0.0/keep.txt").exists(), "the version link was followed");
}

#[cfg(unix)]
#[test]
fn a_symlinked_root_is_neither_listed_nor_removed_from() {
    let d = tempfile::tempdir().unwrap();
    let outside = d.path().join("outside");
    std::fs::create_dir_all(outside.join("symbols-font/0.9.0")).unwrap();
    std::fs::write(outside.join("symbols-font/0.9.0/f"), b"keep").unwrap();
    let link = d.path().join("c");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let s = Store::new(link);
    assert!(s.other_versions("1.0.0", &[]).is_empty(), "listed through the link");
    assert!(s.remove("symbols-font", "0.9.0").is_err());
    assert!(outside.join("symbols-font/0.9.0/f").exists(), "the root link was followed");
    // A missing root is nothing to remove.
    assert!(Store::new(d.path().join("none")).remove("symbols-font", "0.9.0").is_ok());
}

#[test]
fn commit_and_remove_refuse_hostile_components() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("c");
    let s = Store::new(root.clone());
    let before = |d: &std::path::Path| std::fs::read_dir(d).unwrap().count();
    let hostile = ["..", "a/b", "a\\b", ""];
    for h in hostile {
        let mut e = entry("server", GOOD);
        e.id = h.into();
        assert!(s.commit(partial_with(&s, GOOD), &e, "1.0.0").is_err(), "id {h:?}");
        let mut e = entry("server", GOOD);
        e.file = h.into();
        assert!(s.commit(partial_with(&s, GOOD), &e, "1.0.0").is_err(), "file {h:?}");
        let e = entry("server", GOOD);
        assert!(s.commit(partial_with(&s, GOOD), &e, h).is_err(), "version {h:?}");
        assert!(s.remove(h, "1.0.0").is_err(), "remove id {h:?}");
        assert!(s.remove("server", h).is_err(), "remove version {h:?}");
    }
    assert_eq!(before(d.path()), 1, "nothing outside the root");
    assert_eq!(before(&root), 1, "only .partial under the root");
    assert_eq!(partial_count(&s), 0);
}

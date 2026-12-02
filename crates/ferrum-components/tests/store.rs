use ferrum_components::hash::Sha256;
use ferrum_components::manifest::Entry;
use ferrum_components::store::{Store, StoreError, VerifyError, open_verified, read_verified};
use std::io::Read;

fn entry(id: &str, bytes: &[u8]) -> Entry {
    let mut h = Sha256::new();
    h.update(bytes);
    Entry { id: id.into(), file: format!("{id}.bin"), size: bytes.len() as u64, sha256: h.finish() }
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
        assert!(matches!(read_verified(&l, &e).unwrap_err(), VerifyError::Io(_)));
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
    let e = entry("server", GOOD);
    let f = entry("font", b"abc");
    s.commit(partial_with(&s, GOOD), &e, "1.0.0").unwrap();
    s.commit(partial_with(&s, GOOD), &e, "0.9.0").unwrap();
    s.commit(partial_with(&s, b"abc"), &f, "0.9.0").unwrap();
    let mut o = s.other_versions("1.0.0");
    o.sort();
    assert_eq!(
        o,
        vec![
            ("font".to_string(), "0.9.0".to_string(), 3),
            ("server".to_string(), "0.9.0".to_string(), GOOD.len() as u64)
        ]
    );
    s.remove("server", "0.9.0").unwrap();
    assert!(!s.root().join("server").join("0.9.0").exists());
    assert!(s.path_of(&e, "1.0.0").exists());
    s.remove("server", "0.9.0").unwrap();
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

//! The unpacker: a good archive becomes the tree with its modes and its listing; every hostile
//! archive is refused with nothing written and nothing left; a tree that was touched no
//! longer verifies.

use ferrum_unpack::fixture::{self, Entry, dir, file, special};
use ferrum_unpack::{Digest, Error, LIMITS, Limits, STAMP, TreeError, unpack, verify};
use std::path::Path;

struct Sha(sha2::Sha256);

impl Digest for Sha {
    fn new() -> Self {
        Sha(<sha2::Sha256 as sha2::Digest>::new())
    }
    fn update(&mut self, data: &[u8]) {
        sha2::Digest::update(&mut self.0, data);
    }
    fn finish(self) -> [u8; 32] {
        sha2::Digest::finalize(self.0).into()
    }
}

fn sha(data: &[u8]) -> [u8; 32] {
    let mut d = Sha::new();
    d.update(data);
    d.finish()
}

/// Small bounds, so the table's archives stay small.
const SMALL: Limits = Limits { max_entries: 8, max_total: 4096, max_file: 2048, max_depth: 4, max_name: 16, max_path: 48, max_ratio: 64 };

fn good() -> Vec<Entry> {
    vec![dir("bin"), file("bin/server", b"#!/bin/sh\nexit 0\n"), file("lib/include/a.h", b"int a;\n"), file("LICENSE.txt", b"text\n")]
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

#[cfg(unix)]
fn mode(p: &Path) -> u32 {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(p).unwrap().mode() & 0o7777
}

#[test]
fn a_good_archive_becomes_the_tree_with_its_modes_and_its_listing() {
    let d = tempfile::tempdir().unwrap();
    let dest = d.path().join("tree");
    let archive = fixture::tar_gz(&good());
    let text = fixture::listing_text(&good(), &sha);
    let digest = sha(text.as_bytes());
    let listing = unpack::<Sha>(&archive[..], &dest, &["bin/server"], Some(&digest), &LIMITS).unwrap();
    assert_eq!(listing.text(), text);
    assert_eq!(text, format!("LICENSE.txt\t5\t{}\nbin/\nbin/server\t17\t{}\nlib/\nlib/include/\nlib/include/a.h\t7\t{}\n", hex(&sha(b"text\n")), hex(&sha(b"#!/bin/sh\nexit 0\n")), hex(&sha(b"int a;\n"))));
    assert_eq!((listing.bytes(), listing.files()), (29, 3));
    assert_eq!(names(d.path()), ["tree"], "nothing is left next to the tree");
    assert_eq!(names(&dest), [STAMP, "LICENSE.txt", "bin", "lib"]);
    assert_eq!(std::fs::read(dest.join("lib/include/a.h")).unwrap(), b"int a;\n");
    assert_eq!(std::fs::read_to_string(dest.join(STAMP)).unwrap(), text);
    assert_eq!(ferrum_unpack::listed_bytes(&dest), Some(29));
    #[cfg(unix)]
    {
        assert_eq!(mode(&dest.join("bin/server")), 0o500, "the program");
        assert_eq!(mode(&dest.join("lib/include/a.h")), 0o400);
        assert_eq!(mode(&dest.join("LICENSE.txt")), 0o400);
        assert_eq!(mode(&dest.join(STAMP)), 0o400);
        for p in [dest.clone(), dest.join("bin"), dest.join("lib"), dest.join("lib/include")] {
            assert_eq!(mode(&p), 0o700, "{}", p.display());
        }
    }
    verify::<Sha>(&dest, &digest, &["bin/server"], &LIMITS).unwrap();
    // The same archive gives the same bytes, and the same tree again over the old one.
    assert_eq!(fixture::tar_gz(&good()), archive);
    unpack::<Sha>(&archive[..], &dest, &["bin/server"], Some(&digest), &LIMITS).unwrap();
    assert_eq!(names(d.path()), ["tree"]);
    verify::<Sha>(&dest, &digest, &["bin/server"], &LIMITS).unwrap();
}

fn hex(h: &[u8; 32]) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

/// A raw entry whose path is these bytes, whatever they are.
fn raw(path: &[u8]) -> Entry {
    Entry { path: path.to_vec(), kind: b'0', data: b"x".to_vec(), claimed: None, link: Vec::new() }
}

#[test]
fn every_hostile_archive_is_refused_and_leaves_nothing() {
    let tar_of = |entries: &[Entry]| fixture::tar(entries);
    let gz = |entries: &[Entry]| fixture::tar_gz(entries);
    let mut truncated = gz(&good());
    truncated.truncate(truncated.len() - 12);
    let mut cut_tar = tar_of(&good());
    cut_tar.truncate(512 + 100);
    let mut no_end = tar_of(&good());
    no_end.truncate(no_end.len() - 1024);
    let mut garbage_after_gzip = gz(&good());
    garbage_after_gzip.extend_from_slice(b"more");
    let mut second_member = gz(&good());
    second_member.extend_from_slice(&gz(&[file("late", b"x")]));
    let mut data_after_end = tar_of(&good());
    data_after_end.extend_from_slice(&fixture::entry_bytes(&file("late", b"x")));
    let mut bad_checksum = tar_of(&good());
    bad_checksum[0] ^= 1;
    let mut not_ustar = tar_of(&[file("a", b"x")]);
    not_ustar[257..265].copy_from_slice(b"ustar  \0");
    let sum: u32 = not_ustar[..512].iter().enumerate().map(|(i, b)| if (148..156).contains(&i) { 32 } else { u32::from(*b) }).sum();
    not_ustar[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    let many: Vec<Entry> = (0..9).map(|i| file(&format!("f{i}"), b"x")).collect();
    let many_dirs = vec![file("a/b/c/d", b"x"), file("e/f/g/h", b"x"), file("i/j/k/l", b"x")];
    let big_claim = Entry { claimed: Some(1 << 32), ..file("big", b"x") };
    let table: Vec<(&str, Vec<u8>, &str)> = vec![
        ("a parent directory", gz(&[file("ok", b"x"), raw(b"../evil")]), "dot"),
        ("a parent directory inside", gz(&[raw(b"a/../../evil")]), "dot"),
        ("an absolute path", gz(&[raw(b"/etc/evil")]), "empty name"),
        ("a backslash", gz(&[raw(b"a\\evil")]), "only letters"),
        ("a drive letter", gz(&[raw(b"C:/evil")]), "only letters"),
        ("a drive letter alone", gz(&[raw(b"C:evil")]), "only letters"),
        ("a NUL in the name", gz(&[raw(b"a\0b")]), "plain text"),
        ("a control character", gz(&[raw(b"a\nb")]), "only letters"),
        ("a name that is not ASCII", gz(&[raw("caf\u{e9}".as_bytes())]), "only letters"),
        ("a dot file", gz(&[raw(b".ferrum-tree")]), "dot"),
        ("a name ending in a dot", gz(&[raw(b"a.")]), "dot"),
        ("a doubled slash", gz(&[raw(b"a//b")]), "empty name"),
        ("a trailing slash on a file", gz(&[raw(b"a/")]), "empty name"),
        ("a name Windows reserves", gz(&[raw(b"lib/NUL.h")]), "reserves"),
        ("a symbolic link", gz(&[file("ok", b"x"), special("link", b'2', "/etc/passwd")]), "symbolic link"),
        ("a hard link", gz(&[file("ok", b"x"), special("link", b'1', "ok")]), "hard link"),
        ("a character device", gz(&[special("dev", b'3', "")]), "device"),
        ("a block device", gz(&[special("dev", b'4', "")]), "device"),
        ("a FIFO", gz(&[special("pipe", b'6', "")]), "FIFO"),
        ("a sparse file", gz(&[special("sparse", b'S', "")]), "kind"),
        ("a GNU long name", gz(&[special("long", b'L', "")]), "kind"),
        ("a pax header", gz(&[special("pax", b'x', "")]), "kind"),
        ("a global pax header", gz(&[special("pax", b'g', "")]), "kind"),
        ("too many entries", gz(&many), "more than 8 entries"),
        ("too many entries, directories counted", gz(&many_dirs), "more than 8 entries"),
        ("too large in total", gz(&[file("a", &[7; 2000]), file("b", &[7; 2000]), file("c", &[7; 200])]), "more than 4096 bytes"),
        ("one file too large", gz(&[file("a", &[7; 2049])]), "more than 2048"),
        ("a size that is a lie", gz(&[big_claim]), "more than 2048"),
        ("the same path twice", gz(&[file("a/b", b"x"), file("a/b", b"y")]), "twice"),
        ("the same directory twice", gz(&[dir("a"), dir("a")]), "twice"),
        ("a file where a directory is", gz(&[file("a/b", b"x"), file("a", b"y")]), "twice"),
        ("a file below a file", gz(&[file("a", b"x"), file("a/b", b"y")]), "below the file"),
        ("a case collision", gz(&[file("lib/Readme", b"x"), file("lib/README", b"y")]), "differ only in case"),
        ("a case collision of directories", gz(&[file("Lib/a", b"x"), file("lib/b", b"y")]), "differ only in case"),
        ("deep nesting", gz(&[file("a/b/c/d/e", b"x")]), "directories deep"),
        ("a long name", gz(&[file("abcdefghijklmnopq", b"x")]), "more than 16 bytes"),
        ("a long path", gz(&[file("abcdefghijklmnop/abcdefghijklmnop/abcdefghijklmnop", b"x")]), "more than 48 bytes"),
        ("a truncated gzip stream", truncated, "damaged"),
        ("a truncated archive", fixture::gzip(&cut_tar), "middle"),
        ("an archive without its end", fixture::gzip(&no_end), "no end"),
        ("garbage after the gzip stream", garbage_after_gzip, "after its end"),
        ("a second gzip member", second_member, "after its end"),
        ("an entry after the end", fixture::gzip(&data_after_end), "after its end"),
        ("a wrong header checksum", fixture::gzip(&bad_checksum), "checksum"),
        ("a GNU archive", fixture::gzip(&not_ustar), "not a ustar"),
        ("no gzip at all", tar_of(&good()), "damaged"),
        ("nothing", Vec::new(), ""),
        ("no executable", gz(&[file("lib/a.h", b"x")]), "no bin/server"),
    ];
    for (what, archive, why) in table {
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("tree");
        match unpack::<Sha>(&archive[..], &dest, &["bin/server"], None, &SMALL) {
            Err(Error::Refused(said)) => assert!(said.contains(why), "{what}: {said}"),
            other => panic!("{what}: {other:?}"),
        }
        assert_eq!(names(d.path()), Vec::<String>::new(), "{what}: nothing is left");
        assert!(!Path::new("/etc/evil").exists() && !d.path().parent().unwrap().join("evil").exists(), "{what}");
    }
}

/// Far more unpacked bytes than packed ones: refused while reading, long before the total.
#[test]
fn an_archive_that_unpacks_to_far_more_than_its_size_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let dest = d.path().join("tree");
    let bomb = fixture::tar_gz(&[file("bin/server", b"x"), file("zeros", &vec![0u8; 96 * 1024 * 1024])]);
    assert!(bomb.len() < 200 * 1024, "{} bytes", bomb.len());
    match unpack::<Sha>(&bomb[..], &dest, &["bin/server"], None, &LIMITS) {
        Err(Error::Refused(said)) => assert!(said.contains("far more than its size"), "{said}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(names(d.path()), Vec::<String>::new());
}

/// A wrong digest, and a failure with an older tree in place: that tree stays as it was.
#[test]
fn a_refused_archive_leaves_the_tree_that_was_there() {
    let d = tempfile::tempdir().unwrap();
    let dest = d.path().join("tree");
    let text = fixture::listing_text(&good(), &sha);
    let digest = sha(text.as_bytes());
    match unpack::<Sha>(&fixture::tar_gz(&good())[..], &dest, &["bin/server"], Some(&[9; 32]), &LIMITS) {
        Err(Error::Refused(said)) => assert!(said.contains("did not match"), "{said}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(names(d.path()), Vec::<String>::new());
    unpack::<Sha>(&fixture::tar_gz(&good())[..], &dest, &["bin/server"], Some(&digest), &LIMITS).unwrap();
    for bad in [fixture::tar_gz(&[file("bin/server", b"other"), special("l", b'2', "x")]), fixture::tar_gz(&[file("bin/server", b"other")])] {
        assert!(unpack::<Sha>(&bad[..], &dest, &["bin/server"], Some(&digest), &LIMITS).is_err());
        assert_eq!(names(d.path()), ["tree"]);
        verify::<Sha>(&dest, &digest, &["bin/server"], &LIMITS).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn a_tree_that_was_touched_does_not_verify() {
    use std::os::unix::fs::PermissionsExt;
    let chmod = |p: &Path, m: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    let text = fixture::listing_text(&good(), &sha);
    let digest = sha(text.as_bytes());
    let exes = ["bin/server"];
    let fresh = || {
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("tree");
        unpack::<Sha>(&fixture::tar_gz(&good())[..], &dest, &exes, Some(&digest), &LIMITS).unwrap();
        (d, dest)
    };
    let mismatch = |dest: &Path, why: &str| match verify::<Sha>(dest, &digest, &exes, &LIMITS) {
        Err(TreeError::Mismatch(said)) => assert!(said.contains(why), "{why}: {said}"),
        other => panic!("{why}: {other:?}"),
    };
    let (d, dest) = fresh();
    assert_eq!(verify::<Sha>(&d.path().join("none"), &digest, &exes, &LIMITS), Err(TreeError::Missing));
    let before = ferrum_unpack::stamp(&dest, &LIMITS).unwrap();
    assert_eq!(verify::<Sha>(&dest, &digest, &exes, &LIMITS).unwrap(), before);
    // Another digest is another tree.
    assert!(matches!(verify::<Sha>(&dest, &[1; 32], &exes, &LIMITS), Err(TreeError::Mismatch(_))));

    // A file changed, with the same size.
    let (_d, dest) = fresh();
    let h = dest.join("lib/include/a.h");
    chmod(&h, 0o600);
    std::fs::write(&h, b"int b;\n").unwrap();
    chmod(&h, 0o400);
    mismatch(&dest, "changed, added or removed");
    assert_ne!(ferrum_unpack::stamp(&dest, &LIMITS).unwrap(), before);

    // A file added, a file removed, a directory added.
    let (_d, dest) = fresh();
    std::fs::write(dest.join("lib/include/b.h"), b"x").unwrap();
    chmod(&dest.join("lib/include/b.h"), 0o400);
    mismatch(&dest, "changed, added or removed");
    let (_d, dest) = fresh();
    std::fs::remove_file(dest.join("LICENSE.txt")).unwrap();
    mismatch(&dest, "changed, added or removed");
    let (_d, dest) = fresh();
    std::fs::create_dir(dest.join("lib/more")).unwrap();
    chmod(&dest.join("lib/more"), 0o700);
    mismatch(&dest, "changed, added or removed");

    // The program replaced by a link, a link added, the listing rewritten or removed.
    let (d, dest) = fresh();
    std::fs::write(d.path().join("other"), b"#!/bin/sh\nexit 0\n").unwrap();
    std::fs::remove_file(dest.join("bin/server")).unwrap();
    std::os::unix::fs::symlink(d.path().join("other"), dest.join("bin/server")).unwrap();
    mismatch(&dest, "no regular file");
    assert!(ferrum_unpack::stamp(&dest, &LIMITS).is_none());
    let (_d, dest) = fresh();
    std::os::unix::fs::symlink("/etc", dest.join("lib/etc")).unwrap();
    mismatch(&dest, "no regular file");
    let (_d, dest) = fresh();
    chmod(&dest.join(STAMP), 0o600);
    std::fs::write(dest.join(STAMP), b"bin/server\t1\tff\n").unwrap();
    mismatch(&dest, "listing");
    let (_d, dest) = fresh();
    std::fs::remove_file(dest.join(STAMP)).unwrap();
    mismatch(&dest, "no listing");

    // Modes: a file or a directory others may write, a program that is not one.
    let (_d, dest) = fresh();
    chmod(&dest.join("lib/include/a.h"), 0o420);
    mismatch(&dest, "writable by other users");
    let (_d, dest) = fresh();
    chmod(&dest.join("lib"), 0o702);
    mismatch(&dest, "writable by other users");
    let (_d, dest) = fresh();
    chmod(&dest.join("bin/server"), 0o400);
    mismatch(&dest, "not executable");

    // A tree that is a link to a good tree is not one.
    let (d, dest) = fresh();
    std::os::unix::fs::symlink(&dest, d.path().join("link")).unwrap();
    mismatch(&d.path().join("link"), "not a directory");
}

#[test]
fn leftovers_of_an_unpacking_that_never_ended_are_removed_when_old() {
    let d = tempfile::tempdir().unwrap();
    let dest = d.path().join("tree");
    for name in [".unpack-1-0-00000000", ".old-1-0-00000000", "keep"] {
        std::fs::create_dir(d.path().join(name)).unwrap();
        std::fs::write(d.path().join(name).join("f"), b"x").unwrap();
    }
    ferrum_unpack::remove_stale(&dest, std::time::Duration::from_secs(3600));
    assert_eq!(names(d.path()).len(), 3, "young ones stay");
    ferrum_unpack::remove_stale(&dest, std::time::Duration::ZERO);
    assert_eq!(names(d.path()), ["keep"]);
}

#[test]
fn only_plain_relative_paths_pass() {
    for ok in ["bin/clangd", "lib/clang/23/include/__stddef_max_align_t.h", "lib/lib.es2015.core.d.ts", "a+b/c-d_e.f"] {
        assert_eq!(ferrum_unpack::check_path(ok, &LIMITS), Ok(()), "{ok}");
    }
    for bad in ["", "/a", "a/", "a//b", "..", "a/../b", "./a", "a/.", "a\\b", "C:a", "a:b", "a b", "a\tb", "COM1", "lib/aux.h", "a/.hidden"] {
        assert!(ferrum_unpack::check_path(bad, &LIMITS).is_err(), "{bad:?}");
    }
}

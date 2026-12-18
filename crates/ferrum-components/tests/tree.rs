//! A language server of several files in the store: its archive is checked, unpacked and not
//! kept; the tree is what is verified later; an older tree goes only when a newer one is in
//! place; an archive that is to be sent elsewhere is kept as a file.

use ferrum_components::fake_release::{FakeRelease, Fault, tree_server};
use ferrum_components::fetch::{self, Event, FetchError, Request};
use ferrum_components::manifest::Entry;
use ferrum_components::source::Source;
use ferrum_components::store::{Store, StoreError, TREE_DIR, VerifyError, open_verified, verify_tree};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn here() -> &'static str {
    ferrum_components::lsp::this_platform().expect("a platform with language servers")
}

fn other() -> &'static str {
    if here() == "linux-aarch64" { "linux-x86_64" } else { "linux-aarch64" }
}

/// clangd's program in the tree, for this platform.
fn program() -> &'static str {
    ferrum_components::lsp::server("clangd").unwrap().program_in_tree(here()).unwrap()
}

fn clangd(version: &str, body: &[u8]) -> (Entry, Vec<u8>) {
    tree_server("clangd", here(), version, &[(program(), body), ("lib/clang/23/include/stddef.h", b"typedef unsigned long size_t;\n"), ("lib/clang/23/include/module.modulemap", b"module m {}\n")])
}

fn partial_with(s: &Store, bytes: &[u8]) -> ferrum_components::store::Partial {
    let mut p = s.begin().unwrap();
    p.write(bytes).unwrap();
    p
}

fn names(p: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(p).map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    v.sort();
    v
}

#[test]
fn the_archive_is_checked_unpacked_and_not_kept() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::new(d.path().join("c"));
    let (e, archive) = clangd("23.1.0", b"#!/bin/sh\nexit 0\n");
    let id = s.root().join(&e.id);
    let tree = s.commit(partial_with(&s, &archive), &e, "0.1.0").unwrap();
    assert_eq!(tree, id.join("23.1.0").join(TREE_DIR));
    assert_eq!(tree, s.tree_of(&e, "0.9.0"), "kept under the server's own version, whatever Ferrum's is");
    assert_eq!(names(&id.join("23.1.0")), [TREE_DIR], "no archive, nothing left of the unpacking");
    assert_eq!(names(&s.root().join(".partial")), Vec::<String>::new());
    assert_eq!(std::fs::read(tree.join(program())).unwrap(), b"#!/bin/sh\nexit 0\n");
    assert_eq!(ferrum_unpack::listed_bytes(&tree), Some(17 + 30 + 12));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&tree.join(program())), 0o500);
        assert_eq!(mode(&tree.join("lib/clang/23/include/stddef.h")), 0o400);
        assert_eq!(mode(&tree.join("lib/clang/23/include")), 0o700);
        assert_eq!(mode(&tree), 0o700);
    }
    verify_tree(&tree, &e).unwrap();
    // The archive's own path holds nothing: the single-file check finds no file there.
    assert_eq!(open_verified(&s.path_of(&e, "0.1.0"), &e).err(), Some(VerifyError::Missing));
    // Committed again: the tree that verifies is kept as it is.
    let before = ferrum_unpack::stamp(&tree, &ferrum_unpack::LIMITS).unwrap();
    assert_eq!(s.commit(partial_with(&s, &archive), &e, "0.2.0").unwrap(), tree);
    assert_eq!(ferrum_unpack::stamp(&tree, &ferrum_unpack::LIMITS).unwrap(), before);
    assert_eq!(names(&s.root().join(".partial")), Vec::<String>::new());
    // Removed like every component: the whole version directory.
    s.remove(&e.id, "23.1.0").unwrap();
    assert!(!id.exists());
}

#[test]
fn an_archive_that_fails_a_check_leaves_no_tree() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::new(d.path().join("c"));
    let (e, archive) = clangd("23.1.0", b"#!/bin/sh\nexit 0\n");
    let version = s.root().join(&e.id).join("23.1.0");
    // Other bytes of the same size, a short file: refused before anything is unpacked.
    let mut tampered = archive.clone();
    *tampered.last_mut().unwrap() ^= 1;
    assert_eq!(s.commit(partial_with(&s, &tampered), &e, "0.1.0"), Err(StoreError::Mismatch));
    assert_eq!(s.commit(partial_with(&s, &archive[..archive.len() - 1]), &e, "0.1.0"), Err(StoreError::Size { found: archive.len() as u64 - 1, expected: archive.len() as u64 }));
    assert!(!version.exists());
    // The archive is the entry's, but its files are not the ones the entry's digest names.
    let wrong = Entry { tree: Some([7; 32]), ..e.clone() };
    assert!(matches!(s.commit(partial_with(&s, &archive), &wrong, "0.1.0"), Err(StoreError::Unpack(why)) if why.contains("did not match")));
    assert_eq!(names(&version), Vec::<String>::new(), "nothing of the unpacking is left");
    // An archive that holds a link, named by an entry with its true size and SHA-256.
    let link = ferrum_unpack::fixture::tar_gz(&[ferrum_unpack::fixture::file(program(), b"x"), ferrum_unpack::fixture::special("lib/evil", b'2', "/etc")]);
    let mut h = ferrum_components::hash::Sha256::new();
    h.update(&link);
    let hostile = Entry { size: link.len() as u64, sha256: h.finish(), ..e.clone() };
    assert!(matches!(s.commit(partial_with(&s, &link), &hostile, "0.1.0"), Err(StoreError::Unpack(why)) if why.contains("symbolic link")));
    assert_eq!(names(&version), Vec::<String>::new());
    assert_eq!(names(&s.root().join(".partial")), Vec::<String>::new());
    // An archive without the server's program is no server.
    let (mut no_program, bytes) = tree_server("clangd", here(), "23.1.0", &[("lib/a.h", b"x")]);
    no_program.id = e.id.clone();
    assert!(matches!(s.commit(partial_with(&s, &bytes), &no_program, "0.1.0"), Err(StoreError::Unpack(why)) if why.contains("has no")));
}

#[cfg(unix)]
#[test]
fn a_file_changed_added_or_removed_in_the_tree_is_seen_by_the_check() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    let s = Store::new(d.path().join("c"));
    let (e, archive) = clangd("23.1.0", b"#!/bin/sh\nexit 0\n");
    let install = || s.commit(partial_with(&s, &archive), &e, "0.1.0").unwrap();
    let tree = install();
    let refused = |what: &str| assert!(matches!(verify_tree(&tree, &e), Err(VerifyError::Tree(_))), "{what}");
    let header = tree.join("lib/clang/23/include/stddef.h");

    std::fs::set_permissions(&header, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(&header, b"typedef unsigned long size_x;\n").unwrap();
    std::fs::set_permissions(&header, std::fs::Permissions::from_mode(0o400)).unwrap();
    refused("a changed file");
    // The next install puts the whole tree back.
    assert_eq!(install(), tree);
    verify_tree(&tree, &e).unwrap();

    std::fs::write(tree.join("lib/clang/23/include/extra.h"), b"x").unwrap();
    refused("an added file");
    install();
    std::fs::remove_file(tree.join("lib/clang/23/include/module.modulemap")).unwrap();
    refused("a removed file");
    install();
    std::fs::remove_file(tree.join(program())).unwrap();
    std::fs::write(tree.join(program()), b"#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(tree.join(program()), std::fs::Permissions::from_mode(0o500)).unwrap();
    refused("another program of the same size");
    install();
    verify_tree(&tree, &e).unwrap();
    assert_eq!(verify_tree(&s.root().join("none"), &e), Err(VerifyError::Missing));
}

/// An archive for another platform cannot run here: it is kept as the file it is, and so is one
/// that was asked for to be sent to another computer.
#[test]
fn an_archive_for_elsewhere_is_kept_as_a_file() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::new(d.path().join("c"));
    let (foreign, archive) = tree_server("clangd", other(), "23.1.0", &[("bin/clangd", b"elf"), ("lib/a.h", b"x")]);
    let at = s.commit(partial_with(&s, &archive), &foreign, "0.1.0").unwrap();
    assert_eq!(at, s.path_of(&foreign, "0.1.0"));
    assert_eq!(names(at.parent().unwrap()), std::slice::from_ref(&foreign.file));
    assert!(open_verified(&at, &foreign).is_ok());
    // For this platform, kept on request, next to an installed tree of the same version.
    let (e, archive) = clangd("23.1.0", b"#!/bin/sh\nexit 0\n");
    let tree = s.commit(partial_with(&s, &archive), &e, "0.1.0").unwrap();
    let kept = s.commit_archive(partial_with(&s, &archive), &e, "0.1.0").unwrap();
    assert_eq!(names(kept.parent().unwrap()), [e.file.clone(), TREE_DIR.to_string()]);
    assert!(open_verified(&kept, &e).is_ok());
    verify_tree(&tree, &e).unwrap();
}

fn run(req: Request) -> Event {
    let (tx, rx) = crossbeam_channel::unbounded();
    let job = fetch::start(req, tx, std::sync::Arc::new(|| {})).unwrap();
    let last = loop {
        match rx.recv_timeout(Duration::from_secs(20)).expect("an event") {
            Event::Progress { .. } => continue,
            other => break other,
        }
    };
    drop(job);
    last
}

fn request_of(server: &FakeRelease, entry: &Entry, version: &str, store: &Path, keep_archive: bool) -> Request {
    Request { entry: entry.clone(), version: version.into(), source: Source::Mirror(server.origin()), store: store.to_path_buf(), stall: Duration::from_millis(500), keep_archive }
}

/// The archive comes from the release every version of Ferrum shares; the tree is kept under
/// the server's own version, so the next version of Ferrum has it with no request.
#[test]
fn a_tree_comes_from_the_shared_release_and_outlives_a_version() {
    let (e, archive) = clangd("23.1.0", b"#!/bin/sh\nexit 0\n");
    let url = format!("/language-servers/{}", e.file);
    let server = FakeRelease::start(vec![(url.clone(), archive.clone())]).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("components");
    let store = Store::new(root.clone());
    let tree: PathBuf = root.join(&e.id).join("23.1.0").join(TREE_DIR);
    assert_eq!(run(request_of(&server, &e, "0.1.0", &root, false)), Event::Done { id: e.id.clone(), path: tree.clone() });
    assert_eq!(server.hits(&url), 1);
    assert_eq!(store.tree_of(&e, "0.2.0"), tree);
    verify_tree(&store.tree_of(&e, "0.2.0"), &e).unwrap();
    assert_eq!((server.hits(&url), server.hits(&format!("/v0.2.0/{}", e.file))), (1, 0));
    // Asked for to be sent elsewhere: the archive, as a file, and the tree is untouched.
    let kept = root.join(&e.id).join("23.1.0").join(&e.file);
    assert_eq!(run(request_of(&server, &e, "0.2.0", &root, true)), Event::Done { id: e.id.clone(), path: kept.clone() });
    assert_eq!(std::fs::read(&kept).unwrap(), archive);
    verify_tree(&tree, &e).unwrap();
}

/// A newer archive that arrives short, with other bytes, or that may not be unpacked leaves the
/// older tree where it is; once the newer tree is in place and verified, the older one is gone.
#[test]
fn an_older_tree_goes_only_when_the_newer_one_is_in_place() {
    let (old, old_archive) = clangd("22.1.6", b"#!/bin/sh\nexit 0\n");
    let (new, new_archive) = clangd("23.1.0", b"#!/bin/sh\nexit 0 # newer\n");
    let new_url = format!("/language-servers/{}", new.file);
    let server = FakeRelease::start(vec![(format!("/language-servers/{}", old.file), old_archive), (new_url.clone(), new_archive)]).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("components");
    let id = root.join(&old.id);
    let old_tree = id.join("22.1.6").join(TREE_DIR);
    assert_eq!(run(request_of(&server, &old, "0.1.0", &root, false)), Event::Done { id: old.id.clone(), path: old_tree.clone() });

    for fault in [Fault::Truncate(100), Fault::DropAfter(100), Fault::Tamper, Fault::Status(404)] {
        server.set_fault(&new_url, Some(fault.clone()));
        assert!(matches!(run(request_of(&server, &new, "0.2.0", &root, false)), Event::Failed { .. }), "{fault:?}");
        verify_tree(&old_tree, &old).unwrap();
        assert_eq!(names(&id), ["22.1.6"], "{fault:?}");
    }
    server.set_fault(&new_url, None);
    // The whole archive, but its files are not the ones the list names: not unpacked into place.
    let wrong = Entry { tree: Some([3; 32]), ..new.clone() };
    assert!(matches!(run(request_of(&server, &wrong, "0.2.0", &root, false)), Event::Failed { error: FetchError::Unpack(_), .. }));
    verify_tree(&old_tree, &old).unwrap();
    assert_eq!(names(&id.join("23.1.0")), Vec::<String>::new());

    let new_tree = id.join("23.1.0").join(TREE_DIR);
    assert_eq!(run(request_of(&server, &new, "0.2.0", &root, false)), Event::Done { id: new.id.clone(), path: new_tree.clone() });
    verify_tree(&new_tree, &new).unwrap();
    assert_eq!(names(&id), ["23.1.0"], "the older tree is gone");
    // The list of this Ferrum names the newer one: nothing of the server counts as an old version.
    assert!(Store::new(root.clone()).other_versions("0.2.0", std::slice::from_ref(&new)).is_empty());
}

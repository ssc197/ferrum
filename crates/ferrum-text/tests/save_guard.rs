//! The identity check of a document's save (`ferrum_text::save::Guard`): a
//! save never replaces a file that is not the one it was prepared for. The "other program"
//! acts inside the commit hook — exactly between "the new bytes are durable in the temp
//! file" and "they become the file".

use ferrum_text::save::{FileStamp, rename_allowed, same_file, save_check};
use ferrum_text::{Buffer, SaveError, SaveOptions, WrittenBytes};
use std::path::Path;

fn buffer(path: &Path, text: &str) -> Buffer {
    let mut b = Buffer::new();
    b.set_path(Some(path.to_path_buf()));
    b.edit(&[(0..0, text)]);
    b
}

fn stamp(p: &Path) -> Option<FileStamp> {
    std::fs::metadata(p).ok().map(|m| FileStamp::of(&m))
}

/// `Some(written)` for a "changed on disk" refusal (`written`: found after the bytes were
/// written to the temp file).
fn changed(e: &anyhow::Error) -> Option<bool> {
    match e.downcast_ref::<SaveError>() {
        Some(SaveError::Changed { written, .. }) => Some(*written),
        _ => None,
    }
}

/// The names in `dir` (a refused save leaves NOTHING next to the file).
fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

#[test]
fn the_pure_checks() {
    let t = std::time::SystemTime::UNIX_EPOCH;
    let a = FileStamp { id: Some((1, 10)), len: 5, mtime: Some(t) };
    let other_inode = FileStamp { id: Some((1, 11)), ..a };
    let touched = FileStamp { mtime: Some(t + std::time::Duration::from_secs(1)), ..a };
    let unknown_id = FileStamp { id: None, ..a };
    assert!(same_file(&a, &a) && same_file(&unknown_id, &a), "an unknown identity never contradicts");
    assert!(!same_file(&a, &other_inode) && !same_file(&a, &touched));
    assert_eq!(save_check(Some(a), Some(a), false), Ok(Some(a)));
    assert_eq!(save_check(Some(a), Some(other_inode), false), Err(()), "another file at the name");
    assert_eq!(save_check(Some(a), Some(touched), false), Err(()), "changed in place");
    assert_eq!(save_check(Some(a), Some(other_inode), true), Ok(Some(other_inode)), "Overwrite: the file as it is now");
    assert_eq!(save_check(None, Some(a), false), Err(()), "a file appeared where none was");
    assert_eq!(save_check(Some(a), None, false), Ok(None), "deleted: recreated, without replacing anything");
    assert!(rename_allowed(None, None));
    assert!(!rename_allowed(None, Some(a)), "never replaces a file that appeared");
    assert!(!rename_allowed(Some(a), Some(other_inode)), "never replaces another file");
    assert!(!rename_allowed(Some(a), None), "renamed away meanwhile: nothing is created there");
    assert!(rename_allowed(Some(a), Some(a)));
}

#[test]
fn a_file_changed_before_the_save_is_not_written() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("a.txt");
    std::fs::write(&p, "base\n").unwrap();
    let believed = stamp(&p);
    // Another program replaces the file (another inode, whatever its length and time).
    std::fs::rename(&p, d.path().join("moved.txt")).unwrap();
    std::fs::write(&p, "new!\n").unwrap();
    let snap = buffer(&p, "WORK\n").save_snapshot().unwrap();
    let e = snap.write_with_hook(&SaveOptions::new().with_guard(believed, false), &|_: &WrittenBytes| panic!("nothing is written")).unwrap_err();
    assert_eq!(changed(&e), Some(false));
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "new!\n");
    // Overwrite: the user's choice — the file as it is now is replaced.
    snap.write_with_hook(&SaveOptions::new().with_guard(believed, true), &|_: &WrittenBytes| {}).unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "WORK\n");
    // The same without a guard (configuration files): never checked.
    std::fs::write(&p, "again\n").unwrap();
    snap.write_with_hook(&SaveOptions::new(), &|_: &WrittenBytes| {}).unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "WORK\n");
}

#[test]
fn a_file_replaced_while_the_save_is_written_is_not_replaced_and_nothing_is_left_behind() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("a.txt");
    std::fs::write(&p, "base\n").unwrap();
    let believed = stamp(&p);
    let snap = buffer(&p, "WORK\n").save_snapshot().unwrap();
    let (p2, moved) = (p.clone(), d.path().join("b.txt"));
    // Renamed away and a NEW file created at the name, during the save.
    let e = snap
        .write_with_hook(&SaveOptions::new().with_guard(believed, false), &move |_: &WrittenBytes| {
            std::fs::rename(&p2, &moved).unwrap();
            std::fs::write(&p2, "the user's new file\n").unwrap();
        })
        .unwrap_err();
    assert_eq!(changed(&e), Some(true), "found after the bytes were written");
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "the user's new file\n", "the new file is untouched");
    assert_eq!(std::fs::read_to_string(d.path().join("b.txt")).unwrap(), "base\n");
    // No `.ferrum-kept`, no temp file — the text is the document's (its recovery data).
    assert_eq!(names(d.path()), ["a.txt", "b.txt"]);
    let believed = stamp(&p);
    let p3 = p.clone();
    let e = snap.write_with_hook(&SaveOptions::new().with_guard(believed, false), &move |_: &WrittenBytes| std::fs::write(&p3, "changed in place, longer\n").unwrap()).unwrap_err();
    assert_eq!(changed(&e), Some(true));
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "changed in place, longer\n");
    assert_eq!(names(d.path()), ["a.txt", "b.txt"]);
}

/// The FOLDER of the file is renamed (moved) while the save is being written:
/// the save fails, and its temp file — the user's text — is not left in the moved folder.
#[test]
fn a_parent_folder_renamed_during_the_save_keeps_no_temp_file() {
    for recreate in [false, true] {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("d");
        std::fs::create_dir(&dir).unwrap();
        let p = dir.join("a.txt");
        std::fs::write(&p, "base\n").unwrap();
        let believed = stamp(&p);
        let snap = buffer(&p, "WORK\n").save_snapshot().unwrap();
        let (from, to) = (dir.clone(), d.path().join("moved"));
        let r = snap.write_with_hook(&SaveOptions::new().with_guard(believed, false), &move |_: &WrittenBytes| {
            std::fs::rename(&from, &to).unwrap();
            if recreate {
                std::fs::create_dir(&from).unwrap();
            }
        });
        assert!(r.is_err(), "recreate {recreate}: the save does not land");
        assert_eq!(names(&d.path().join("moved")), ["a.txt"], "recreate {recreate}: no temp file in the moved folder");
        assert_eq!(std::fs::read_to_string(d.path().join("moved/a.txt")).unwrap(), "base\n");
        if recreate {
            assert!(names(&dir).is_empty(), "nothing created in the new folder of that name");
        }
    }
}

#[test]
fn a_file_renamed_away_during_the_save_is_not_recreated() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("a.txt");
    std::fs::write(&p, "base\n").unwrap();
    let believed = stamp(&p);
    let snap = buffer(&p, "WORK\n").save_snapshot().unwrap();
    let (p2, moved) = (p.clone(), d.path().join("b.txt"));
    let e = snap.write_with_hook(&SaveOptions::new().with_guard(believed, false), &move |_: &WrittenBytes| std::fs::rename(&p2, &moved).unwrap()).unwrap_err();
    assert_eq!(changed(&e), Some(true));
    assert!(!p.exists(), "nothing is created at the name the file was renamed away from");
    assert_eq!(names(d.path()), ["b.txt"]);
}

#[test]
fn a_new_file_never_replaces_one_that_appeared() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("new.txt");
    let snap = buffer(&p, "WORK\n").save_snapshot().unwrap();
    // Nothing there: created (no-replace rename).
    snap.write_with_hook(&SaveOptions::new().with_guard(None, false), &|_: &WrittenBytes| {}).unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "WORK\n");
    std::fs::remove_file(&p).unwrap();
    // A file appears there while the save is written: never replaced.
    let p2 = p.clone();
    let e = snap.write_with_hook(&SaveOptions::new().with_guard(None, false), &move |_: &WrittenBytes| std::fs::write(&p2, "someone else's\n").unwrap()).unwrap_err();
    assert_eq!(changed(&e), Some(true));
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "someone else's\n");
    assert_eq!(names(d.path()), ["new.txt"]);
}

#[cfg(unix)]
#[test]
fn an_in_place_write_checks_the_file_it_opened() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("linked.txt");
    std::fs::write(&p, "base\n").unwrap();
    std::fs::hard_link(&p, d.path().join("second-name.txt")).unwrap(); // -> written in place
    let believed = stamp(&p);
    let snap = buffer(&p, "WORK\n").save_snapshot().unwrap();
    let seen = std::cell::Cell::new(false);
    snap.write_with_hook(&SaveOptions::new().with_guard(believed, false), &|w: &WrittenBytes| seen.set(w.in_place)).unwrap();
    assert!(seen.get(), "in place");
    assert_eq!(std::fs::read_to_string(d.path().join("second-name.txt")).unwrap(), "WORK\n", "both names: the same file");
    // Replaced by another file between the hook and the open: nothing is truncated.
    let believed = stamp(&p);
    let (p2, other) = (p.clone(), d.path().join("other.txt"));
    std::fs::write(&other, "another file\n").unwrap();
    std::fs::hard_link(&other, d.path().join("other-second.txt")).unwrap();
    let e = snap.write_with_hook(&SaveOptions::new().with_guard(believed, false), &move |_: &WrittenBytes| std::fs::rename(&other, &p2).unwrap()).unwrap_err();
    assert_eq!(changed(&e), Some(false));
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "another file\n", "not truncated");
}

/// The stamp a save returns is the stamp of the file it WROTE, taken from the
/// handle before the rename (in place: after the sync) — a program that writes the path
/// right after the rename into place does not get its stamp adopted.
#[test]
fn the_stamp_of_a_save_is_the_written_handle_s_not_a_later_stat_of_the_path() {
    use ferrum_platform::vfs::mem::{MemFs, OpKind, Verdict};
    let fs = MemFs::new();
    let dir = Path::new("/w");
    fs.ext_mkdir(dir);
    let p = dir.join("a.txt");
    fs.ext_write(&p, b"base\n");
    let believed = fs.stat(&p).map(|m| FileStamp::of_meta(&m));
    let snap = buffer(&p, "WORK\n").save_snapshot().unwrap();
    // Another program writes the file the moment the rename is done (before the folder sync).
    let p2 = p.clone();
    fs.set_hook(Some(Box::new(move |fs, op| {
        if op.kind == OpKind::SyncDir {
            fs.ext_write(&p2, b"the tool's text\n");
        }
        Verdict::Go
    })));
    let got = snap.write_on(&fs, &SaveOptions::new().with_guard(believed, false), None).unwrap();
    fs.set_hook(None);
    let now = fs.stat(&p).map(|m| FileStamp::of_meta(&m)).unwrap();
    assert_eq!(fs.read(&p).as_deref(), Some(&b"the tool's text\n"[..]));
    assert_ne!(got, now, "the stamp returned is the save's own, not the tool's");
    assert_eq!(got.len, 5);
    // In place (hard-linked): the handle's stamp after the sync.
    fs.ext_write(&p, b"base\n");
    assert!(fs.ext_hard_link(&p, &dir.join("b.txt")));
    let believed = fs.stat(&p).map(|m| FileStamp::of_meta(&m));
    let got = snap.write_on(&fs, &SaveOptions::new().with_guard(believed, false), None).unwrap();
    assert_eq!(Some(got), fs.stat(&p).map(|m| FileStamp::of_meta(&m)));
    assert_eq!(fs.read(&dir.join("b.txt")).as_deref(), Some(&b"WORK\n"[..]), "the same file under both names");
    assert_eq!(fs.names().len(), 2, "no temp file left");
}

/// A gate that says no (the save was cancelled) removes the temp file and
/// never touches the target.
#[test]
fn a_gate_that_refuses_leaves_the_target_and_no_temp_file() {
    use ferrum_platform::vfs::mem::MemFs;
    let fs = MemFs::new();
    fs.ext_mkdir(Path::new("/w"));
    let p = Path::new("/w/a.txt").to_path_buf();
    fs.ext_write(&p, b"base\n");
    let believed = fs.stat(&p).map(|m| FileStamp::of_meta(&m));
    let snap = buffer(&p, "WORK\n").save_snapshot().unwrap();
    let e = snap.write_on(&fs, &SaveOptions::new().with_guard(believed, false), Some(&|_: &WrittenBytes| false)).unwrap_err();
    assert!(matches!(e.downcast_ref::<SaveError>(), Some(SaveError::Aborted { .. })));
    assert_eq!(fs.read(&p).as_deref(), Some(&b"base\n"[..]));
    assert_eq!(fs.names(), std::slice::from_ref(&p));
}

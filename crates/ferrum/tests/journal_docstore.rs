//! Each `defect_*` test
//! asserts the fixed behaviour.

use std::path::Path;

fn store() -> ferrum::docs::DocStore {
    ferrum::docs::DocStore::new(std::sync::Arc::new(|| {}))
}

fn open_file(docs: &mut ferrum::docs::DocStore, p: &Path) -> ferrum::docs::DocId {
    let id = docs.open(p);
    let t0 = std::time::Instant::now();
    while !docs.get(id).is_some_and(|d| d.is_ready()) {
        assert!(t0.elapsed() < std::time::Duration::from_secs(20), "load");
        std::thread::yield_now();
        let _ = docs.poll();
    }
    id
}

/// A save in flight while the file is renamed by something that does not go through the
/// document's lane (here: the file renamed on disk and the store rebound directly; in the
/// app a rename waits for the save). Its completion must NOT make the document —
/// now bound to the NEW path — clean: the new path does not hold that text. The save
/// the save also never recreates a file at the name its file was renamed away from: its
/// text stays the document's (unsaved, in its recovery data; nothing is left in
/// the folder) — unless the rename happened before the save's worker first looked (then it
/// wrote the old name, reported as "saved elsewhere").
#[test]
fn save_completing_after_a_rename_does_not_mark_the_new_path_clean() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    std::fs::write(&a, "base\n").unwrap();
    let mut docs = store();
    let id = open_file(&mut docs, &a);
    let big: String = "unsaved work line\n".repeat(3_000_000); // ~54 MB: the save takes a while
    docs.get_mut(id).unwrap().buffer.edit(&[(0..0, big.as_str())]);
    docs.start_save(id, None, ferrum_text::SaveOptions::new(), None).unwrap();
    // The rename lands while the save thread is writing.
    std::fs::rename(&a, &b).unwrap();
    docs.rebind(id, &b);
    let t0 = std::time::Instant::now();
    let mut saved_event = false;
    let mut elsewhere = false;
    let mut refused = false;
    loop {
        let ev = docs.poll();
        saved_event |= ev.iter().any(|e| matches!(e, ferrum::docs::StoreEvent::Saved { .. }));
        elsewhere |= ev.iter().any(|e| matches!(e, ferrum::docs::StoreEvent::SavedElsewhere { .. }));
        for e in &ev {
            if let ferrum::docs::StoreEvent::SaveFailed(_, ferrum::docs::SaveFailure::Changed { written: true, .. }) = e {
                refused = true;
            }
        }
        if docs.get(id).is_some_and(|d| d.saving.is_none()) {
            break;
        }
        assert!(t0.elapsed() < std::time::Duration::from_secs(60));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let d = docs.get(id).unwrap();
    let on_b = std::fs::read(&b).unwrap();
    eprintln!("doc path {:?} dirty {} ; b.txt {} bytes ; a.txt exists again {}", d.path(), d.is_dirty(), on_b.len(), a.exists());
    assert_eq!(d.path(), Some(b.as_path()));
    assert!(d.is_dirty(), "not clean: b.txt does not hold the text");
    assert_ne!(d.disk_text, Some(ferrum::docs::TextIdent::of(d.buffer.rope())), "never clean 'as a fact' for a path that does not hold it");
    assert_eq!(on_b, b"base\n", "its file holds the old bytes");
    assert!(!saved_event, "no Saved event for the new path");
    match refused {
        true => {
            assert!(!a.exists(), "nothing was created at the name the file was renamed away from");
            let names: Vec<String> = std::fs::read_dir(tmp.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            assert_eq!(names, ["b.txt"], "nothing is left in the folder (no kept file, no temp file)");
            assert_eq!(d.buffer.text(), format!("{big}base\n"), "the text is the document's");
        }
        false => {
            assert!(elsewhere, "the save is reported as written elsewhere");
            assert!(a.exists());
        }
    }
}

fn journal_cfg() -> ferrum::journal::Config {
    ferrum::journal::Config { enabled: true, interval: std::time::Duration::from_millis(100), max_doc_bytes: 64 << 20, max_total_bytes: 1 << 30 }
}

/// The writer answered everything sent so far; its events are handled.
fn settle(j: &mut ferrum::journal::Journal, docs: &ferrum::docs::DocStore) -> Vec<ferrum::journal::Notice> {
    assert!(j.sync(std::time::Duration::from_secs(10)));
    j.on_events(docs);
    j.take_notices()
}

fn edit(j: &mut ferrum::journal::Journal, docs: &mut ferrum::docs::DocStore, id: ferrum::docs::DocId, t: &str) {
    docs.get_mut(id).unwrap().buffer.edit(&[(0..0, t)]);
    j.note_edit(id);
    j.flush(docs, false);
}

/// A failed start (told once) schedules exactly ONE automatic retry, made by the next
/// edit of that document (no timer); an automatic retry that fails again schedules none.
#[test]
fn a_failed_start_is_retried_once_by_the_next_edit() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.txt");
    std::fs::write(&file, "base\n").unwrap();
    // 1. Still failing at the automatic attempt: not told again, no further automatic one.
    let mut docs = store();
    let mut j = ferrum::journal::Journal::with_root(journal_cfg(), tmp.path().join("journals"));
    let id = open_file(&mut docs, &file);
    j.loaded(&mut docs, id);
    ferrum::journal::faults::arm(Some("journal.startError"));
    edit(&mut j, &mut docs, id, "one ");
    let n = settle(&mut j, &docs);
    assert!(!j.protected(id));
    assert_eq!(n.iter().filter(|n| n.text.starts_with("Crash recovery is not available")).count(), 1, "told once: {n:?}");
    edit(&mut j, &mut docs, id, "two ");
    assert!(settle(&mut j, &docs).is_empty(), "the same cause is not told again");
    assert!(!j.protected(id));
    ferrum::journal::faults::arm(None);
    edit(&mut j, &mut docs, id, "three ");
    settle(&mut j, &docs);
    assert!(!j.protected(id), "one automatic retry per failure");
    j.retry(&docs);
    j.flush(&mut docs, false);
    settle(&mut j, &docs);
    assert!(j.protected(id), "Retry protects it");
    j.shutdown(&mut docs);
    // 2. The next edit retries by itself and succeeds.
    let mut docs = store();
    let mut j = ferrum::journal::Journal::with_root(journal_cfg(), tmp.path().join("journals2"));
    let id = open_file(&mut docs, &file);
    j.loaded(&mut docs, id);
    ferrum::journal::faults::arm(Some("journal.startError"));
    edit(&mut j, &mut docs, id, "x ");
    settle(&mut j, &docs);
    assert!(!j.protected(id));
    ferrum::journal::faults::arm(None);
    edit(&mut j, &mut docs, id, "y ");
    settle(&mut j, &docs);
    assert!(j.protected(id), "the next edit retried by itself and the segment is confirmed");
    j.shutdown(&mut docs);
}

/// Reference counting of an original by the copies derived from it (journal level):
/// Discard of one copy keeps it; an opened copy closed without a decision keeps it (and
/// marks it undecided: it is never removed in this session); the original goes only when
/// every copy is decided.
#[test]
fn an_original_goes_only_when_every_copy_of_it_is_decided() {
    use ferrum::journal::store::Target;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("journals");
    let dir = root.join("0123456789abcdef0123456789abcdef");
    std::fs::create_dir_all(&dir).unwrap();
    let orig = dir.join("000000000000000a-0000.fjl");
    let mut docs = store();
    let mut j = ferrum::journal::Journal::with_root(journal_cfg(), root.clone());
    // (a) two copies, both discarded: gone after the second only.
    std::fs::write(&orig, b"damaged original").unwrap();
    let g = j.share_original(vec![Target::path(&orig)]);
    let whole = j.hold_copy("whole".into(), Vec::new(), "a.txt".into(), 0, Some(g), (7, 2));
    let frag = j.hold_copy("frag".into(), Vec::new(), "a.txt".into(), 0, Some(g), (7, 3));
    j.copy_discarded(whole, Some(g), Vec::new(), (7, 2));
    settle(&mut j, &docs);
    assert!(orig.exists(), "the fragments copy is undecided: the original stays");
    j.copy_discarded(frag, Some(g), Vec::new(), (7, 3));
    settle(&mut j, &docs);
    assert!(!orig.exists(), "every copy decided (Discard): the original goes");
    // (b) one copy opened and closed without a decision, the other discarded: it stays.
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(&orig, b"damaged original").unwrap();
    let g = j.share_original(vec![Target::path(&orig)]);
    let whole = j.hold_copy("whole".into(), Vec::new(), "a.txt".into(), 0, Some(g), (8, 2));
    let frag = j.hold_copy("frag".into(), Vec::new(), "a.txt".into(), 0, Some(g), (8, 3));
    let doc = docs.new_untitled();
    docs.get_mut(doc).unwrap().buffer.edit(&[(0..0, "whole")]);
    j.copy_opened(Some(whole), Some(g), doc, (8, 2));
    assert_eq!(j.open_copy_of((8, 2), &docs), Some(doc), "recognised as the open copy of that work");
    j.copy_discarded(frag, Some(g), Vec::new(), (8, 3));
    settle(&mut j, &docs);
    assert!(orig.exists(), "the opened copy is undecided");
    j.closed(&docs, doc); // closed without "Don't Save" (a dirty document): undecided
    docs.close(doc);
    settle(&mut j, &docs);
    assert!(orig.exists(), "a copy that went undecided keeps the original");
    j.shutdown(&mut docs);
}

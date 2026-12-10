//! Recovery decisions at the unit level (no binary):
//! each `defect_*` test asserts the correct behaviour.

use ferrum::journal::restore::{CopyWhy, recover_dir};
use ferrum_text::oplog::*;
use ferrum_text::*;
use std::path::Path;

const PATH: &str = "/work/decisions/a.txt";

fn ops(b: &mut Buffer, w: &mut JournalWriter, file: &mut Vec<u8>, text: &str, at_end: bool) {
    let at = if at_end { b.len_bytes() } else { 0 };
    b.edit(&[(at..at, text)]);
    b.break_undo_group();
    for op in b.take_committed() {
        w.write_op(&op.unwrap(), file).unwrap();
    }
    let t = b.text();
    w.write_checkpoint(&b.committed_frontier(), t.chars().count() as u64, Some(text_hash(&t)), file).unwrap();
}

/// Salvage after damage: a whole later version (a SNAPSHOT record, e.g.
/// written by an in-place save) followed by more typing. The whole version is offered as a
/// copy (labelled as a later complete version), AND the fragments typed after it; the
/// damaged original goes with the copies (never with a Keep / Discard of the partial restore
/// alone).
#[test]
fn salvage_offers_the_whole_later_version_and_the_fragments_after_it() {
    let disk = b"line on disk\n".to_vec();
    let mut b = Buffer::from_loaded(decode_bytes(disk.clone()));
    let mut h = JournalHeader::new(b.document_id(), b.replica(), b.rope(), BaseSource::Disk);
    h.disk = Some(DiskIdentity::of_bytes(&disk));
    h.path = PATH.into();
    let mut file = Vec::new();
    let mut w = JournalWriter::create(&h, &mut file).unwrap();
    ops(&mut b, &mut w, &mut file, "FIRST_BATCH_", false);
    let damage_at = file.len() - 10; // inside the first batch's checkpoint
    ops(&mut b, &mut w, &mut file, "SECOND_BATCH_LONG_PARAGRAPH_THE_USER_WROTE\n", true);
    w.write_snapshot(&b.committed_frontier(), b.rope(), &mut file).unwrap();
    let whole = b.text();
    ops(&mut b, &mut w, &mut file, "tail typed later", true);
    file[damage_at] ^= 0x40;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join(ferrum::journal::dir_key_for_path(Path::new(PATH)));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("000000000000000a-0000.fjl"), &file).unwrap();
    let d2 = disk.clone();
    let r = recover_dir(&dir, Some(&disk), 1 << 30, move || Buffer::from_loaded(decode_bytes(d2))).unwrap();
    let offered: Vec<(String, CopyWhy)> = r.copies.iter().map(|c| (c.text.clone(), c.why.clone())).collect();
    assert!(offered.iter().any(|(t, w)| *t == whole && matches!(w, CopyWhy::Salvaged { whole: true, .. })), "the whole later version is offered: {offered:?}");
    assert!(offered.iter().any(|(t, w)| t.contains("tail typed later") && matches!(w, CopyWhy::Salvaged { whole: false, .. })), "and the fragments after it: {offered:?}");
    // The whole version is the first one offered (the best available version).
    assert!(matches!(offered.first(), Some((t, CopyWhy::Salvaged { whole: true, .. })) if *t == whole));
    // The damaged original: held by the copy of the text it alone holds, not by the restore.
    assert!(r.held_original.is_empty(), "a Keep / Discard of the restore alone never deletes it");
    // (shared by BOTH copies — the whole version and the fragments.)
    let o = r.copies[0].origin.expect("the whole-version copy holds the original until the user decides about it");
    assert!(r.copies.iter().filter(|c| matches!(c.why, CopyWhy::Salvaged { .. })).all(|c| c.origin == Some(o)), "every copy derived from it holds it");
    assert!(!r.originals[o].is_empty());
}

fn journal_cfg() -> ferrum::journal::Config {
    ferrum::journal::Config { enabled: true, interval: std::time::Duration::from_millis(100), max_doc_bytes: 64 << 20, max_total_bytes: 1 << 30 }
}

fn store() -> ferrum::docs::DocStore {
    ferrum::docs::DocStore::new(std::sync::Arc::new(|| {}))
}

/// The writer answered everything sent so far; its events are handled.
fn settle(j: &mut ferrum::journal::Journal, docs: &ferrum::docs::DocStore) -> Vec<ferrum::journal::Notice> {
    assert!(j.sync(std::time::Duration::from_secs(10)));
    j.on_events(docs);
    j.take_notices()
}

/// "Retry" on the result of a Delete Recovery Data acts ONLY on the
/// files that failed in that confirmed operation — never on recovery data that appeared
/// since — and only once.
#[cfg(unix)]
#[test]
fn retry_of_delete_recovery_data_acts_only_on_what_failed() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("journals");
    let stuck = root.join("0123456789abcdef0123456789abcdef");
    std::fs::create_dir_all(&stuck).unwrap();
    let a = stuck.join("000000000000000a-0000.fjl");
    std::fs::write(&a, b"leftover A").unwrap();
    std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o500)).unwrap();
    if std::fs::File::create(stuck.join("probe")).is_ok() {
        eprintln!("skipped: permissions are not enforced here (root?)");
        return;
    }
    let mut docs = store();
    let mut j = ferrum::journal::Journal::with_root(journal_cfg(), root.clone());
    j.delete_recovery_data(&mut docs);
    let n = settle(&mut j, &docs);
    let t = n.iter().find_map(|n| n.retry_delete).expect("a Retry is offered for the failure");
    assert!(n.iter().any(|n| n.text.contains("1 file could not be deleted")), "{n:?}");
    // New recovery data appears (another window's journal becomes unlocked, a later leftover).
    let later = root.join("fedcba9876543210fedcba9876543210");
    std::fs::create_dir_all(&later).unwrap();
    let b = later.join("000000000000000b-0000.fjl");
    std::fs::write(&b, b"LATER WORK").unwrap();
    std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(j.retry_delete_recovery_data(&mut docs, t));
    let n = settle(&mut j, &docs);
    assert!(!a.exists(), "what failed is retried: {n:?}");
    assert!(b.exists(), "recovery data that appeared since is never in the scope of the old confirmation");
    assert!(!j.retry_delete_recovery_data(&mut docs, t), "the press is consumed once");
    assert!(b.exists());
    j.shutdown(&mut docs);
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

fn fjl_files(root: &Path) -> Vec<std::path::PathBuf> {
    let mut v = Vec::new();
    for d in std::fs::read_dir(root).into_iter().flatten().flatten() {
        v.extend(std::fs::read_dir(d.path()).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "fjl")));
    }
    v
}

/// UserProof holes (b) and (d): a registered press is consumed once by the action it
/// authorises and never authorises a later deletion — not after the document changed, not
/// after its dialog's action is over (expired), not after a reload used it.
#[test]
fn a_stale_press_never_authorises_a_later_deletion() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.txt");
    std::fs::write(&file, "base\n").unwrap();
    let root = tmp.path().join("journals");
    for case in ["typed-after-press", "expired", "reload-used-it"] {
        let mut docs = store();
        let id = open_file(&mut docs, &file);
        let mut j = ferrum::journal::Journal::with_root(journal_cfg(), root.clone());
        j.loaded(&mut docs, id);
        docs.get_mut(id).unwrap().buffer.edit(&[(0..0, "WORK ")]);
        j.note_edit(id);
        j.flush(&mut docs, true);
        let _ = settle(&mut j, &docs);
        let before = fjl_files(&root);
        assert!(!before.is_empty(), "{case}: journaled");
        match case {
            "typed-after-press" => {
                j.dont_save_pressed(&docs, &[id]);
                docs.get_mut(id).unwrap().buffer.edit(&[(0..0, "MORE ")]);
                j.note_edit(id);
                j.flush(&mut docs, true);
            }
            "expired" => {
                j.dont_save_pressed(&docs, &[id]);
                j.expire_presses(&[id]); // its dialog's action is over (the view had vanished)
            }
            _ => {
                j.reload_pressed(&docs, id);
                j.reloaded(&mut docs, id, ferrum::journal::ReloadWhy::External); // (dirty: nothing retired)
            }
        }
        assert!(!j.has_press(id) || case == "typed-after-press", "{case}: no press outlives its action");
        // A later prompt-less close of the dirty document: its journal is KEPT.
        j.closed(&docs, id);
        let _ = settle(&mut j, &docs);
        assert!(!j.has_press(id));
        let after = fjl_files(&root);
        assert!(!after.is_empty() && before.iter().all(|p| after.contains(p) || !p.exists()) && after.iter().any(|p| std::fs::read(p).unwrap().windows(4).any(|w| w == b"WORK")), "{case}: the journal is kept: {after:?}");
        j.shutdown(&mut docs);
        for p in fjl_files(&root) {
            std::fs::remove_file(p).unwrap();
        }
    }
}

/// A moved-restore that cannot be applied because the document was edited here says
/// so (never "the file changed on disk").
#[test]
fn an_edited_document_is_not_called_changed_on_disk() {
    let m = ferrum::journal::ui::copy_message("a.txt", &CopyWhy::EditedHere, false);
    assert!(m.contains("you had already edited it here") && !m.contains("changed on disk"), "{m}");
    let m = ferrum::journal::ui::moved_note(Path::new("/old/a.txt"));
    assert_eq!(m, " This file has the same contents as the one the changes were made to (/old/a.txt).");
}

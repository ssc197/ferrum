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
    assert!(!r.copies[0].files.is_empty(), "the whole-version copy holds the original until the user decides about it");
}

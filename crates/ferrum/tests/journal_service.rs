//! The journal service in-process (real writer thread, real files): randomized crash
//! snapshots, rotation, the 80 MB paste, and the budgets (`--ignored` prints them).

use crossbeam_channel::{Receiver, unbounded};
use ferrum::docs::{DocId, DocStore, StoreEvent};
use ferrum::journal::{Config, Journal, restore};
use ferrum_text::commands::{self, EditConfig};
use ferrum_text::{Buffer, SelectionSet, decode_bytes_with_report};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn seeds(default: u64) -> u64 {
    std::env::var("FERRUM_PROPTEST_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn store() -> (DocStore, Receiver<()>) {
    let (tx, rx) = unbounded();
    (DocStore::new(Arc::new(move || {
        let _ = tx.send(());
    })), rx)
}

fn open_file(docs: &mut DocStore, rx: &Receiver<()>, p: &Path) -> DocId {
    let id = docs.open(p);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !docs.get(id).is_some_and(|d| d.is_ready()) {
        assert!(Instant::now() < deadline, "load");
        let _ = rx.recv_timeout(Duration::from_secs(5));
        for e in docs.poll() {
            assert!(!matches!(e, StoreEvent::Recovered { .. }));
        }
    }
    id
}

fn cfg(max_doc_bytes: u64) -> Config {
    Config { enabled: true, interval: Duration::from_millis(1000), max_doc_bytes, max_total_bytes: 1 << 34 }
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir).map(|r| r.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    v.sort();
    v
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for f in files(from) {
        if let Ok(b) = std::fs::read(&f) {
            std::fs::write(to.join(f.file_name().unwrap()), b).unwrap();
        }
    }
}

fn journal_dir(root: &Path) -> Option<PathBuf> {
    files(root).into_iter().find(|p| p.is_dir())
}

/// Random editing with flushes; at random points the journal directory is copied while
/// the writer may be mid-write (what a kill leaves on disk), and bytes after the last
/// durable point are cut at random. Recovery must give a state the session passed through
/// at or after the last durable flush — never anything else.
#[test]
fn randomized_kill_recovers_a_state_at_or_after_the_last_durable_flush() {
    let tmp = tempfile::tempdir().unwrap();
    let mut rng = Rng(0x00C0_FFEE);
    let ecfg = EditConfig::default();
    for seed in 0..seeds(12) {
        let base = tmp.path().join(format!("s{seed}"));
        std::fs::create_dir_all(&base).unwrap();
        let file = base.join("a.rs");
        let disk = "fn main() {\r\n    let x = 1;\r\n}\r\n".repeat(1 + rng.below(20));
        std::fs::write(&file, &disk).unwrap();
        let root = base.join("journals");
        let (mut docs, rx) = store();
        let id = open_file(&mut docs, &rx, &file);
        // Small rotation threshold: rotations happen during the session too.
        let mut j = Journal::with_root(cfg(if seed % 2 == 0 { 2048 } else { 64 << 20 }), root.clone());
        j.loaded(&mut docs, id);
        let mut states = vec![docs.get(id).unwrap().buffer.text()];
        let mut durable_idx = 0usize;
        let mut durable_len: std::collections::HashMap<PathBuf, u64> = Default::default();
        let mut sel = SelectionSet::cursor(0);
        for step in 0..300 {
            {
                let b = &mut docs.get_mut(id).unwrap().buffer;
                match rng.below(12) {
                    0 => {
                        b.undo();
                    }
                    1 => {
                        b.redo();
                    }
                    2 => {
                        let n = b.len_bytes();
                        let at = b.clip_offset(rng.below(n + 1));
                        sel = SelectionSet::from_vec(vec![ferrum_text::Selection::cursor(at), ferrum_text::Selection::cursor(b.clip_offset(n / 3))], 0);
                    }
                    3 => commands::backspace(b, &mut sel, &ecfg),
                    _ => {
                        sel.clip(b);
                        commands::insert_text(b, &mut sel, ["x", "é", "\n", "日", " word"][rng.below(5)], &ecfg);
                    }
                }
                sel.clip(b);
            }
            j.note_edit(id);
            if rng.below(4) == 0 {
                j.flush(&mut docs, false);
                states.push(docs.get(id).unwrap().buffer.text());
            }
            if rng.below(10) == 0 {
                assert!(j.sync(Duration::from_secs(10)));
                durable_idx = states.len() - 1;
                durable_len.clear();
                if let Some(d) = journal_dir(&root) {
                    for f in files(&d) {
                        durable_len.insert(f.file_name().unwrap().into(), std::fs::metadata(&f).map_or(0, |m| m.len()));
                    }
                }
            }
            if rng.below(25) == 0 || step == 299 {
                // The kill.
                let Some(d) = journal_dir(&root) else { continue };
                let snap = base.join(format!("kill{step}")).join(d.file_name().unwrap());
                copy_dir(&d, &snap);
                for f in files(&snap) {
                    let len = std::fs::metadata(&f).unwrap().len();
                    let keep = durable_len.get(Path::new(f.file_name().unwrap())).copied().unwrap_or(len).min(len);
                    let cut = keep + rng.below((len - keep) as usize + 1) as u64;
                    let b = std::fs::read(&f).unwrap();
                    std::fs::write(&f, &b[..cut as usize]).unwrap();
                }
                let raw = std::fs::read(&file).unwrap();
                let fp = file.clone();
                let raw2 = raw.clone();
                let r = restore::recover_dir(&snap, Some(&raw), 1 << 30, move || {
                    let (l, rep) = decode_bytes_with_report(raw2);
                    let mut b = Buffer::from_loaded_with_report(l, rep);
                    b.set_path(Some(fp));
                    b
                });
                let got = r.as_ref().and_then(|r| r.buffer.as_ref()).map(|b| b.text()).unwrap_or_else(|| states[0].clone());
                let ok = states[durable_idx..].contains(&got);
                assert!(
                    ok,
                    "seed {seed} step {step}: recovered a text that is not a state at/after the last durable flush ({} states, durable {durable_idx}, got state {:?}, status {:?}, lost {:?}, files {:?})",
                    states.len(),
                    states.iter().position(|s| *s == got),
                    r.as_ref().map(|r| r.status),
                    r.as_ref().and_then(|r| r.recovery.as_ref()).map(|x| (x.lost.clone(), x.base, x.ops.len(), x.ops_not_applied)),
                    files(&snap).iter().map(|f| (f.file_name().unwrap().to_string_lossy().into_owned(), std::fs::metadata(f).unwrap().len())).collect::<Vec<_>>()
                );
                let _ = std::fs::remove_dir_all(snap.parent().unwrap());
            }
        }
        j.shutdown(&mut docs);
    }
}

/// Recovered ops keep their authors and groups (attribution survives a crash).
#[test]
fn restored_buffer_keeps_attribution() {
    use ferrum_text::oplog::{AgentId, Author, EditContext, GroupId};
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.txt");
    std::fs::write(&file, "hello\n").unwrap();
    let root = tmp.path().join("journals");
    let (mut docs, rx) = store();
    let id = open_file(&mut docs, &rx, &file);
    let mut j = Journal::with_root(cfg(64 << 20), root.clone());
    j.loaded(&mut docs, id);
    let g = GroupId::fresh();
    {
        let b = &mut docs.get_mut(id).unwrap().buffer;
        b.edit(&[(0..0, "human ")]);
        b.break_undo_group();
        b.with_context(EditContext::new(Author::Agent(AgentId(7)), g), |b| b.edit(&[(6..6, "agent ")]));
        b.undo();
        b.redo();
    }
    j.note_edit(id);
    j.flush(&mut docs, true);
    let want = docs.get(id).unwrap().buffer.text();
    let want_agent = docs.get(id).unwrap().buffer.ranges_of_group(g);
    let d = journal_dir(&root).unwrap();
    let raw = std::fs::read(&file).unwrap();
    // Recover a copy (the live journal is locked by its writer).
    let snap = tmp.path().join("copy").join(d.file_name().unwrap());
    copy_dir(&d, &snap);
    let r = restore::recover_dir(&snap, Some(&raw), 1 << 30, || {
        let (l, rep) = decode_bytes_with_report(raw.clone());
        Buffer::from_loaded_with_report(l, rep)
    })
    .unwrap();
    let b = r.buffer.unwrap();
    assert_eq!(b.text(), want);
    assert!(b.is_dirty());
    assert_eq!(b.ranges_of_group(g), want_agent, "the agent's text is still the agent's group");
    assert_eq!(b.attribution_at(0).and_then(|a| a.author()), Some(Author::Human));
    assert_eq!(b.attribution_at(7).and_then(|a| a.author()), Some(Author::Agent(AgentId(7))));
    j.shutdown(&mut docs);
}

/// The live journal is locked: a scan of another "process" (here: the same one, through
/// another file handle) skips it.
#[test]
fn live_journals_are_locked() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("journals");
    let (mut docs, _rx) = store();
    let id = docs.new_untitled();
    let mut j = Journal::with_root(cfg(64 << 20), root.clone());
    j.loaded(&mut docs, id);
    docs.get_mut(id).unwrap().buffer.edit(&[(0..0, "draft")]);
    j.note_edit(id);
    j.flush(&mut docs, true);
    let d = journal_dir(&root).unwrap();
    assert!(restore::segments(&d).0.is_empty(), "a live journal is not a leftover");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&root).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(&d).unwrap().permissions().mode() & 0o777, 0o700);
        for f in files(&d) {
            assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
    j.shutdown(&mut docs);
    // After the process "ends" (writer stopped) it is a leftover.
    drop(j);
    assert_eq!(restore::segments(&d).0.len(), 1);
}

/// 80 MB pasted at once: chunked records, recovered whole; prints the costs.
#[test]
fn an_80_mb_paste_is_journaled_and_recovered() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("journals");
    let (mut docs, _rx) = store();
    let id = docs.new_untitled();
    let mut j = Journal::with_root(cfg(64 << 20), root.clone());
    j.loaded(&mut docs, id);
    let line = "    let value = compute(alpha, beta); // a comment here\n";
    let big = line.repeat((80 << 20) / line.len());
    docs.get_mut(id).unwrap().buffer.edit(&[(0..0, big.as_str())]);
    j.note_edit(id);
    let t0 = Instant::now();
    j.flush(&mut docs, false);
    let ui = t0.elapsed();
    assert!(j.sync(Duration::from_secs(120)));
    let durable = t0.elapsed();
    let d = journal_dir(&root).unwrap();
    let bytes: u64 = files(&d).iter().map(|f| std::fs::metadata(f).unwrap().len()).sum();
    j.shutdown(&mut docs);
    drop(j);
    // (Under a heavily loaded machine the writer thread may still be closing the 80 MB file —
    // its lock held — when the bounded stop returns: a live journal is never recovered, so
    // wait, bounded, until it is released.)
    let deadline = Instant::now() + Duration::from_secs(60);
    let (r, rec) = loop {
        let t1 = Instant::now();
        let r = restore::recover_dir(&d, None, 1 << 31, Buffer::new).unwrap();
        if r.buffer.is_some() || r.live_elsewhere == 0 || Instant::now() > deadline {
            break (r, t1.elapsed());
        }
        std::thread::yield_now();
    };
    let b = r.buffer.unwrap();
    assert_eq!(b.len_bytes(), big.len());
    println!(
        "80 MB paste: UI hand-over {ui:?}, durable after {durable:?}, journal {} MB, recovery {rec:?}",
        bytes >> 20
    );
}

/// Per-keystroke UI-thread cost, bytes per keystroke, fsyncs per batch, 1M-keystroke
/// recovery time. `cargo test --release -p ferrum --test journal_service -- --ignored --nocapture`.
#[test]
#[ignore]
fn budgets() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("journals");
    let (mut docs, _rx) = store();
    let id = docs.new_untitled();
    let line = "    let value = compute(alpha, beta); // a comment here\n";
    docs.get_mut(id).unwrap().buffer.edit(&[(0..0, line.repeat((64 << 10) / line.len()).as_str())]);
    let mut j = Journal::with_root(cfg(1 << 40), root.clone());
    j.loaded(&mut docs, id);
    let ecfg = EditConfig::default();
    let mut sel = SelectionSet::cursor(1000);
    let keys = 1_000_000u64;
    let mut typing = Duration::ZERO;
    let mut journaling = Duration::ZERO;
    let mut rng = Rng(5);
    for k in 0..keys {
        let t = Instant::now();
        {
            let b = &mut docs.get_mut(id).unwrap().buffer;
            match rng.below(100) {
                0 => {
                    let at = b.clip_offset(rng.below(b.len_bytes()));
                    sel = SelectionSet::cursor(at);
                }
                1..=8 => commands::backspace(b, &mut sel, &ecfg),
                _ => commands::insert_text(b, &mut sel, if k % 6 == 5 { " " } else { "x" }, &ecfg),
            }
        }
        let t2 = Instant::now();
        typing += t2 - t;
        j.note_edit(id);
        // One flush per ~7 keystrokes (a 1 s interval at a fast typist's pace).
        if k % 7 == 6 {
            j.flush(&mut docs, false);
        }
        journaling += t2.elapsed();
    }
    j.flush(&mut docs, false);
    assert!(j.sync(Duration::from_secs(120)));
    let d = journal_dir(&root).unwrap();
    let bytes: u64 = files(&d).iter().map(|f| std::fs::metadata(f).unwrap().len()).sum();
    let st = j.dump(&docs);
    println!(
        "1M keys: typing {:.0} ns/key, journaling on the UI thread {:.0} ns/key (encode {:.0} ns/key), {:.1} bytes/key on disk, {} fsyncs for {} batches, writer peak batch {} B",
        typing.as_nanos() as f64 / keys as f64,
        journaling.as_nanos() as f64 / keys as f64,
        j.ui_nanos as f64 / keys as f64,
        bytes as f64 / keys as f64,
        st["fsyncs"],
        st["batches"],
        st["peakBatch"]
    );
    j.shutdown(&mut docs);
    drop(j);
    let t = Instant::now();
    let r = restore::recover_dir(&d, None, 1 << 31, Buffer::new).unwrap();
    println!("1M-keystroke journal ({} MB, {} ops): recovery + rebuild {:?}", bytes >> 20, r.recovery.as_ref().map_or(0, |x| x.ops.len()), t.elapsed());
    assert_eq!(r.buffer.unwrap().text(), docs.get(id).unwrap().buffer.text());
}

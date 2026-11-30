//! The folder snapshot before every chat message on a large,
//! unchanged folder (reported on Windows: "sending a message is
//! slow"): one `lstat` per entry before every prompt cost 140 ms on ext4 and 97 s on a
//! Windows-backed folder for 100 000 files. `manifest::Tracker` walks the folder once and
//! then updates its last snapshot with the paths the file system reported changed; what
//! Review attributes to a turn must stay exactly what two full walks would give.

use ferrum_agent::manifest::{self, Change, Diff, Manifest, Tracker};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn w(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// About `n` files in folders of 20, spread over the usual dependency / build folders.
fn big_fixture(root: &Path, n: usize) {
    w(root, "CLAUDE.md", "# Rules\n");
    w(root, ".git/config", "[core]\n");
    w(root, ".git/hooks/pre-commit.sample", "#!/bin/sh\n");
    let parts: [(&str, usize); 6] = [("node_modules", 35), ("dist", 10), ("build", 10), (".venv", 15), ("src", 25), (".git/objects", 5)];
    for (top, pct) in parts {
        let files = n * pct / 100;
        let mut i = 0;
        while i < files {
            let d = root.join(format!("{top}/p{}/q{}", i / 400, (i / 20) % 20));
            std::fs::create_dir_all(&d).unwrap();
            for j in 0..20 {
                std::fs::write(d.join(format!("f{j}.txt")), "x").unwrap();
            }
            i += 20;
        }
    }
}

fn root_of(td: &tempfile::TempDir) -> PathBuf {
    std::fs::canonicalize(td.path()).unwrap()
}

/// The differences as (path relative to the root, change, dangerous).
fn kinds(root: &Path, d: &[Diff]) -> BTreeSet<(String, Change, bool)> {
    d.iter().map(|d| (d.path.strip_prefix(root).unwrap_or(&d.path).to_string_lossy().replace('\\', "/"), d.change, d.dangerous.is_some())).collect()
}

/// The entries without the directories' own times (they change with their entries; the
/// comparison ignores them too).
fn files_of(m: &Manifest) -> BTreeSet<(PathBuf, u64, i128, i128, u64, u32, char)> {
    m.entries.iter().map(|(p, s)| if s.kind == 'd' { (p.clone(), 0, 0, 0, s.ino, s.mode, 'd') } else { (p.clone(), s.len, s.mtime_ns, s.ctime_ns, s.ino, s.mode, s.kind) }).collect()
}

/// (a) Ten messages on an unchanged folder of 100 000 files: one walk of the folder; every
/// later snapshot reads a bounded number of paths and stays under the budget.
#[test]
fn ten_snapshots_of_an_unchanged_large_folder_walk_it_once() {
    let td = tempfile::tempdir().unwrap();
    let root = root_of(&td);
    big_fixture(&root, 100_000);
    let t0 = Instant::now();
    let reference = manifest::snapshot(&root, manifest::MAX_ENTRIES);
    let walk = t0.elapsed();
    let mut t = Tracker::new(&root, manifest::MAX_ENTRIES);
    let mut times = Vec::new();
    let mut last = None;
    for _ in 0..10 {
        let s = t.snapshot();
        times.push((t.last_us, t.last_paths));
        last = Some(s.manifest);
    }
    println!("full walk {walk:?} ({} entries); tracker snapshots (us, paths): {times:?}", reference.entries.len());
    assert!(t.watched(), "this file system reports changes");
    assert_eq!(t.walks, 1, "one walk of the folder for ten messages");
    assert_eq!(files_of(last.as_ref().unwrap()), files_of(&reference), "the same snapshot as a walk");
    for (us, paths) in &times[1..] {
        assert!(*paths < 100, "an unchanged folder reads only the control files again: {times:?}");
        // target well under 50 ms (measured below 1 ms); the bound leaves room for a
        // loaded machine
        assert!(*us < 50_000, "{times:?}");
    }
    // the turn's comparison reads only what changed
    let before = t.snapshot().manifest;
    w(&root, "src/p0/q0/f0.txt", "changed");
    let after = t.snapshot().manifest;
    let t1 = Instant::now();
    let d = t.diff(&before, &after);
    let cmp = t1.elapsed();
    println!("comparison {cmp:?}");
    assert_eq!(kinds(&root, &d), BTreeSet::from([("src/p0/q0/f0.txt".to_string(), Change::Modified, false)]));
    assert!(cmp.as_millis() < 50, "{cmp:?}");
}

/// (b) A change the user made between two turns is in the next turn's "before" snapshot,
/// even when it was made right before the snapshot (no wait for the watcher), so it is
/// never part of what the next turn changed.
#[test]
fn a_user_edit_between_turns_is_never_part_of_the_next_turn() {
    let td = tempfile::tempdir().unwrap();
    let root = root_of(&td);
    big_fixture(&root, 2_000);
    w(&root, "src/user.rs", "fn user() {}\n");
    w(&root, "src/agent.rs", "fn agent() {}\n");
    let mut t = Tracker::new(&root, manifest::MAX_ENTRIES);
    // turn 1
    let b1 = t.snapshot().manifest;
    w(&root, "src/agent.rs", "fn agent() { 1 }\n");
    let a1 = t.snapshot().manifest;
    assert_eq!(kinds(&root, &t.diff(&b1, &a1)), BTreeSet::from([("src/agent.rs".to_string(), Change::Modified, false)]));
    // between the turns the user edits, creates, deletes; the message goes at once
    for round in 0..20 {
        w(&root, "src/user.rs", &format!("fn user() {{ {round} }}\n"));
        w(&root, &format!("src/user{round}/new.rs"), "x");
        let b2 = t.snapshot().manifest;
        assert_eq!(b2.entries.get(&root.join("src/user.rs")).copied(), manifest::stamp_of(&root.join("src/user.rs")), "the before-snapshot has the user's edit");
        // turn 2: the agent writes one file
        w(&root, "src/agent.rs", &format!("fn agent() {{ {round} }}\n"));
        let a2 = t.snapshot().manifest;
        let d = t.diff(&b2, &a2);
        assert_eq!(kinds(&root, &d), BTreeSet::from([("src/agent.rs".to_string(), Change::Modified, false)]), "round {round}");
    }
    assert_eq!(t.walks, 1);
}

/// (b) Everything an agent does during a turn is in the turn's differences, exactly as two
/// walks of the folder give it: create, edit, delete, rename (files and folders with their
/// contents), new nested folders, a folder replaced by a file and back, a chmod, Git
/// control files, a hooks folder outside the folder.
#[test]
fn every_agent_change_is_in_the_turn_as_two_walks_give_it() {
    let td = tempfile::tempdir().unwrap();
    let base = root_of(&td);
    let root = base.join("ws");
    let hooks = base.join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    std::fs::write(hooks.join("pre-push"), "#!/bin/sh\n").unwrap();
    big_fixture(&root, 2_000);
    w(&root, ".git/config", &format!("[core]\n\thooksPath = {}\n", hooks.display()));
    for f in ["edit.rs", "gone.rs", "moved.rs", "mode.sh", "old/a.rs", "old/deep/b.rs", "tree/x/y.rs", "tree/z.rs", "becomes_dir", "dir_becomes_file/c.rs"] {
        w(&root, &format!("src/{f}"), "1");
    }
    let mut t = Tracker::new(&root, manifest::MAX_ENTRIES);
    t.snapshot();
    for turn in 0..3 {
        let before = t.snapshot().manifest;
        let full_before = manifest::snapshot(&root, manifest::MAX_ENTRIES);
        match turn {
            0 => {
                w(&root, "src/edit.rs", "edited");
                std::fs::remove_file(root.join("src/gone.rs")).unwrap();
                std::fs::rename(root.join("src/moved.rs"), root.join("src/renamed.rs")).unwrap();
                #[cfg(unix)]
                std::fs::set_permissions(root.join("src/mode.sh"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
                #[cfg(windows)]
                {
                    let mut p = std::fs::metadata(root.join("src/mode.sh")).unwrap().permissions();
                    p.set_readonly(true);
                    std::fs::set_permissions(root.join("src/mode.sh"), p).unwrap();
                }
                w(&root, "src/brand/new/deep/er/file.rs", "new");
                w(&root, "src/brand/new/other.rs", "new");
                std::fs::rename(root.join("src/old"), root.join("src/old2")).unwrap();
                std::fs::remove_dir_all(root.join("src/tree")).unwrap();
                std::fs::remove_file(root.join("src/becomes_dir")).unwrap();
                w(&root, "src/becomes_dir/inner.rs", "x");
                std::fs::remove_dir_all(root.join("src/dir_becomes_file")).unwrap();
                w(&root, "src/dir_becomes_file", "x");
                w(&root, ".git/hooks/post-checkout", "#!/bin/sh\n");
                w(&root, ".claude/settings.json", "{}");
            }
            1 => {
                // the new folders are watched now: changes inside them are seen
                w(&root, "src/brand/new/deep/er/file.rs", "changed");
                w(&root, "src/old2/deep/b.rs", "changed");
                w(&root, "src/becomes_dir/inner.rs", "changed");
                // a folder deleted and made again at once, with other contents
                std::fs::remove_dir_all(root.join("src/brand")).unwrap();
                w(&root, "src/brand/again.rs", "x");
                // outside the folder: the hooks folder Git configuration names
                std::fs::write(hooks.join("pre-commit"), "#!/bin/sh\n").unwrap();
                std::fs::remove_file(hooks.join("pre-push")).unwrap();
                w(&root, ".git/config", "[core]\n\tfsmonitor = x\n");
            }
            _ => {
                // a folder moved in from outside with contents
                w(&base, "outside/m/n.rs", "x");
                std::fs::rename(base.join("outside"), root.join("src/moved_in")).unwrap();
                w(&root, "src/moved_in/m/n.rs", "changed after the move");
            }
        }
        let after = t.snapshot().manifest;
        let full_after = manifest::snapshot(&root, manifest::MAX_ENTRIES);
        let got = kinds(&root, &t.diff(&before, &after));
        let want = kinds(&root, &manifest::diff(&root, &full_before, &full_after));
        assert_eq!(got, want, "turn {turn}");
        assert!(!got.is_empty());
        assert_eq!(files_of(&after), files_of(&full_after), "turn {turn}: the snapshot is what a walk gives");
    }
    assert_eq!(t.walks, 1, "no walk after the first");
}

/// (b) Changes the watcher could not keep (more than it holds between two looks) are not
/// trusted: the snapshot walks the folder, and the turn still lists everything, also an
/// edit made while the events were lost.
#[test]
fn changes_lost_by_the_watcher_fall_back_to_a_walk() {
    let td = tempfile::tempdir().unwrap();
    let root = root_of(&td);
    big_fixture(&root, 2_000);
    w(&root, "src/a.rs", "1");
    let mut t = Tracker::new(&root, manifest::MAX_ENTRIES);
    t.snapshot();
    let before = t.snapshot().manifest;
    assert_eq!(t.walks, 1);
    for i in 0..(ferrum_platform::treewatch::MAX_CHANGES + 100) {
        std::fs::write(root.join(format!("src/p0/g{i}")), "").unwrap();
    }
    w(&root, "src/a.rs", "changed while the events were lost");
    let after = t.snapshot().manifest;
    assert_eq!(t.walks, 2, "the lost changes made it walk");
    let d = kinds(&root, &t.diff(&before, &after));
    assert!(d.contains(&("src/a.rs".to_string(), Change::Modified, false)), "{} differences", d.len());
    assert!(d.contains(&("src/p0/g0".to_string(), Change::Created, false)));
    assert_eq!(d.len(), ferrum_platform::treewatch::MAX_CHANGES + 100 + 1, "every created file and the edit");
    // and the next snapshots are incremental again
    w(&root, "src/a.rs", "again");
    let next = t.snapshot().manifest;
    assert_eq!(t.walks, 2);
    assert_eq!(kinds(&root, &t.diff(&after, &next)), BTreeSet::from([("src/a.rs".to_string(), Change::Modified, false)]));
}

/// A folder larger than the bound: still one walk, the bound is kept, control files and
/// changes of what is recorded are still seen.
#[test]
fn a_folder_over_the_bound_stays_bounded_and_incremental() {
    let td = tempfile::tempdir().unwrap();
    let root = root_of(&td);
    big_fixture(&root, 3_000);
    let mut t = Tracker::new(&root, 1_000);
    let s1 = t.snapshot().manifest;
    assert!(s1.truncated);
    let known = s1.entries.keys().find(|p| p.extension().is_some_and(|e| e == "txt")).cloned().unwrap();
    std::fs::write(&known, "changed").unwrap();
    w(&root, ".claude/settings.json", "{}");
    let s2 = t.snapshot().manifest;
    assert_eq!(t.walks, 1);
    assert!(s2.truncated);
    let d = kinds(&root, &t.diff(&s1, &s2));
    let rel = known.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
    assert!(d.contains(&(rel, Change::Modified, false)), "{d:?}");
    assert!(d.contains(&(".claude/settings.json".to_string(), Change::Created, true)), "{d:?}");
}

/// Measurement (printed; `--ignored --nocapture`, `FERRUM_FIXTURE` names an existing folder):
/// the walk before this change (one `symlink_metadata` per entry), the walk now (the
/// listing's own metadata), and ten tracker snapshots holding the previous one as a turn does.
#[test]
#[ignore]
fn measure_per_message_snapshot() {
    let (_td, root) = match std::env::var_os("FERRUM_FIXTURE") {
        Some(p) => (None, PathBuf::from(p)),
        None => {
            let td = tempfile::tempdir().unwrap();
            let r = root_of(&td);
            big_fixture(&r, 100_000);
            (Some(td), r)
        }
    };
    let t0 = Instant::now();
    let mut n = 0usize;
    let mut stack = vec![root.clone()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(md) = std::fs::symlink_metadata(&p) else { continue };
            n += 1;
            if md.is_dir() {
                stack.push(p);
            }
        }
    }
    let old = t0.elapsed();
    let t0 = Instant::now();
    let m = manifest::snapshot(&root, manifest::MAX_ENTRIES);
    let new = t0.elapsed();
    let mut t = Tracker::new(&root, manifest::MAX_ENTRIES);
    let mut held = Vec::new();
    for _ in 0..10 {
        let s = t.snapshot();
        held.push((t.last_us, t.last_paths));
        let _keep = s.manifest;
    }
    println!("old walk (lstat per entry) {old:?} for {n} entries; walk now {new:?} ({} entries); tracker (us, paths) {held:?}; watched {}", m.entries.len(), t.watched());
}

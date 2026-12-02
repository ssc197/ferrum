//! Lost commits, uncommitted changes, ignored files, the row digest and cancellation
//! against real temporary repositories.
mod worktrees_fixture;

use ferrum_workspace::git::worktrees::*;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use worktrees_fixture::{Fixture, isolated, repo};

fn row<'a>(rows: &'a [Row], p: &Path) -> &'a Row {
    rows.iter()
        .find(|r| r.path == p)
        .unwrap_or_else(|| panic!("no row for {}: {:?}", p.display(), rows.iter().map(|r| &r.path).collect::<Vec<_>>()))
}

fn cx() -> Context {
    Context { trusted: false, protect: vec![], codex_home: None }
}

fn scan_with(fx: &Fixture, c: &Context) -> Vec<Row> {
    let cancel = AtomicBool::new(false);
    isolated(fx, || scan(&fx.main, c, &cancel)).expect("scan")
}

fn scan_row(fx: &Fixture, wt: &Path) -> Row {
    row(&scan_with(fx, &cx()), wt).clone()
}

fn write(p: &Path, text: &str) {
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(p, text).unwrap();
}

fn head(fx: &Fixture, wt: &Path) -> String {
    fx.git(wt, &["rev-parse", "HEAD"]).trim().to_string()
}

#[test]
fn merged_worktree_is_safe() {
    let fx = repo();
    let wt = fx.merged("a");
    let r = scan_row(&fx, &wt);
    assert_eq!(r.badge, Badge::Safe, "{r:?}");
    assert!(r.lost.is_empty());
    assert!(r.changes.is_empty());
    assert_eq!(r.changes_more, 0);
    assert_eq!(r.note, None);
}

#[test]
fn untracked_cache_dir_not_ignored_is_still_safe() {
    let fx = repo();
    let wt = fx.merged("a");
    write(&wt.join("node_modules/x.js"), "x\n");
    let r = scan_row(&fx, &wt);
    assert_eq!(r.badge, Badge::Safe, "{r:?}");
    assert!(r.changes.is_empty(), "{:?}", r.changes);
}

#[test]
fn an_untracked_file_named_like_a_cache_is_work() {
    let fx = repo();
    let wt = fx.merged("a");
    // A file (not a directory) called `build` is not a cache directory.
    write(&wt.join("build"), "#!/bin/sh\n");
    let r = scan_row(&fx, &wt);
    assert_eq!(r.badge, Badge::HasWork, "{r:?}");
    assert_eq!(r.changes.iter().map(|c| (c.code.as_str(), c.path.as_str())).collect::<Vec<_>>(), [("??", "build")]);
}

#[test]
fn unmerged_worktree_names_the_lost_commit() {
    let fx = repo();
    let wt = fx.unmerged("p");
    let oid = head(&fx, &wt);
    let r = scan_row(&fx, &wt);
    assert_eq!(r.badge, Badge::HasWork, "{r:?}");
    assert_eq!(r.lost, vec![LostCommit { oid, subject: "add parser".into(), merge: false }]);
    assert!(r.changes.is_empty());
}

#[test]
fn a_commit_picked_onto_any_base_is_not_lost() {
    // Lost = `+` for EVERY base: a commit picked onto local main but not pushed is in
    // `main`, not in `origin/main`, so it is not lost (it survives in main).
    let fx = repo();
    let wt = fx.unmerged("p");
    let oid = head(&fx, &wt);
    fx.git(&fx.main, &["cherry-pick", "-x", &oid]);
    let r = scan_row(&fx, &wt);
    assert_eq!(r.bases, vec!["main".to_string(), "origin/main".to_string()]);
    assert_eq!(r.badge, Badge::Safe, "{r:?}");
    assert!(r.lost.is_empty());
}

#[test]
fn dirty_worktree_lists_the_files() {
    let fx = repo();
    let wt = fx.dirty("d");
    let r = scan_row(&fx, &wt);
    assert_eq!(r.badge, Badge::HasWork, "{r:?}");
    assert!(r.lost.is_empty(), "{:?}", r.lost);
    let m = r.changes.iter().find(|c| c.path == "README.md").expect("README.md listed");
    assert_eq!(m.code, "M");
    assert_eq!(m.len, Some("# fixture\nedited\n".len() as u64));
    assert!(m.mtime_ms.is_some());
    let u = r.changes.iter().find(|c| c.path == "notes.txt").expect("notes.txt listed");
    assert_eq!(u.code, "??");
    assert_eq!(r.changes.len(), 2, "{:?}", r.changes);
}

#[test]
fn a_deleted_file_has_no_length() {
    let fx = repo();
    let wt = fx.merged("a");
    std::fs::remove_file(wt.join("src/lib.rs")).unwrap();
    let r = scan_row(&fx, &wt);
    assert_eq!(r.badge, Badge::HasWork);
    let c = r.changes.iter().find(|c| c.path == "src/lib.rs").expect("listed");
    assert_eq!((c.code.as_str(), c.len, c.mtime_ms), ("D", None, None));
}

#[test]
fn squash_merged_branch_has_work() {
    let fx = repo();
    let wt = fx.squashed("s");
    let r = scan_row(&fx, &wt);
    assert_eq!(r.badge, Badge::HasWork, "{r:?}");
    assert_eq!(r.lost.len(), 2, "{:?}", r.lost);
    assert!(r.lost.iter().all(|l| !l.merge));
}

#[test]
fn an_unmerged_merge_commit_is_lost() {
    let fx = repo();
    let wt = fx.add("m", "claude/m");
    fx.git(&wt, &["checkout", "-q", "-b", "side"]);
    let side = fx.commit(&wt, "src/side.rs", "pub fn side() {}\n", "side work");
    fx.git(&wt, &["checkout", "-q", "claude/m"]);
    fx.git(&wt, &["merge", "-q", "--no-ff", "-m", "merge side", "side"]);
    let merge = head(&fx, &wt);
    let r = scan_row(&fx, &wt);
    assert_eq!(r.badge, Badge::HasWork, "{r:?}");
    assert_eq!(r.lost.len(), 2, "{:?}", r.lost);
    assert!(r.lost.contains(&LostCommit { oid: side, subject: "side work".into(), merge: false }), "{:?}", r.lost);
    assert!(r.lost.contains(&LostCommit { oid: merge, subject: "merge side".into(), merge: true }), "{:?}", r.lost);
}

#[test]
fn detached_head_is_judged_by_its_commit() {
    let fx = repo();
    fx.git(&fx.main, &["worktree", "add", "-q", "--detach", ".claude/worktrees/x", "main"]);
    let wt = fx.main.join(".claude/worktrees/x");
    let r = scan_row(&fx, &wt);
    assert_eq!(r.branch, None);
    assert_eq!(r.badge, Badge::Safe, "{r:?}");
    // And a commit made on the detached HEAD is lost.
    let oid = fx.commit(&wt, "src/det.rs", "pub fn d() {}\n", "detached work");
    let r = scan_row(&fx, &wt);
    assert_eq!(r.badge, Badge::HasWork, "{r:?}");
    assert_eq!(r.lost, vec![LostCommit { oid, subject: "detached work".into(), merge: false }]);
}

#[test]
fn ignored_non_cache_files_are_listed() {
    let fx = repo();
    write(&fx.main.join(".gitignore"), "target/\n.env\n");
    fx.git(&fx.main, &["commit", "-q", "-am", "ignore .env"]);
    fx.git(&fx.main, &["push", "-q", "origin", "main"]);
    let wt = fx.merged("a");
    write(&wt.join(".env"), "SECRET=1\n");
    write(&wt.join("target/debug/x"), "bin\n");
    let r = scan_row(&fx, &wt);
    assert_eq!(r.badge, Badge::Safe, "{r:?}");
    assert_eq!(r.ignored_other, vec![".env".to_string()]);
    assert_eq!(r.ignored_other_count, 1);
}

#[test]
fn digest_changes_with_a_new_commit_or_more_edits() {
    let fx = repo();
    let wt = fx.unmerged("p");
    let d1 = scan_row(&fx, &wt).digest();
    assert_eq!(d1, scan_row(&fx, &wt).digest(), "the digest is stable");
    fx.commit(&wt, "src/more.rs", "pub fn m() {}\n", "more");
    let d2 = scan_row(&fx, &wt).digest();
    assert_ne!(d1, d2);

    let dw = fx.dirty("d");
    let d3 = scan_row(&fx, &dw).digest();
    let mut f = std::fs::OpenOptions::new().append(true).open(dw.join("README.md")).unwrap();
    std::io::Write::write_all(&mut f, b"more\n").unwrap();
    drop(f);
    let d4 = scan_row(&fx, &dw).digest();
    assert_ne!(d3, d4);
}

#[test]
fn a_cancelled_scan_still_lists_rows() {
    let fx = repo();
    let a = fx.merged("a");
    let b = fx.unmerged("b");
    let cancel = AtomicBool::new(true);
    let rows = isolated(&fx, || scan(&fx.main, &cx(), &cancel)).expect("scan");
    assert_eq!(rows.len(), 3);
    for p in [&a, &b] {
        let r = row(&rows, p);
        assert_eq!(r.badge, Badge::NotChecked, "{r:?}");
        assert_eq!(r.note.as_deref(), Some(NOTE_CANCELLED));
        assert!(r.lost.is_empty() && r.changes.is_empty());
    }
    assert!(rows.iter().all(|r| r.badge != Badge::Safe));
}

#[test]
fn a_folder_without_its_git_file_is_missing() {
    // git would walk up from the folder into the main worktree's repository and report
    // main's state: no git runs there, and the row offers Prune only.
    let fx = repo();
    let wt = fx.unmerged("g");
    std::fs::remove_file(wt.join(".git")).unwrap();
    write(&wt.join("notes.txt"), "work\n");
    let r = scan_row(&fx, &wt);
    assert_eq!(r.badge, Badge::Missing, "{r:?}");
    assert_eq!(r.note.as_deref(), Some(NOTE_NOT_A_WORKTREE));
    assert!(r.bases.is_empty() && r.lost.is_empty() && r.changes.is_empty());
    assert!(wt.is_dir());
}

#[test]
fn a_really_missing_folder_has_no_note() {
    let fx = repo();
    let wt = fx.merged("gone");
    std::fs::remove_dir_all(&wt).unwrap();
    let r = scan_row(&fx, &wt);
    assert_eq!((r.badge, r.note.as_deref()), (Badge::Missing, None));
}

#[test]
fn submodules_are_not_checked_in_restricted_mode() {
    let fx = repo();
    write(&fx.main.join(".gitmodules"), "[submodule \"lib\"]\n\tpath = lib\n\turl = ../lib.git\n");
    fx.git(&fx.main, &["add", "--", ".gitmodules"]);
    fx.git(&fx.main, &["commit", "-q", "-m", "submodules"]);
    fx.git(&fx.main, &["push", "-q", "origin", "main"]);
    let wt = fx.merged("sub");
    let r = scan_row(&fx, &wt);
    assert!(r.lost.is_empty() && r.changes.is_empty(), "{r:?}");
    assert_eq!(r.badge, Badge::NotChecked, "{r:?}");
    assert_eq!(r.note.as_deref(), Some(NOTE_SUBMODULES));
    // Trusted: status sees submodule edits, so the row is judged.
    let rows = scan_with(&fx, &Context { trusted: true, ..cx() });
    assert_eq!(row(&rows, &wt).badge, Badge::Safe);
    // Work still wins over the submodule note.
    write(&wt.join("notes.txt"), "work\n");
    assert_eq!(scan_row(&fx, &wt).badge, Badge::HasWork);
}

#[cfg(unix)]
#[test]
fn no_repository_program_runs_during_a_scan() {
    let fx = repo();
    let wt = fx.unmerged("u");
    // Main gets a commit of its own, so `git cherry` computes patch ids on both sides.
    fx.merged("other");
    let marker = fx.root().join("marker");
    let touch = format!("touch {}", marker.display());
    write(&wt.join(".gitattributes"), "* diff=evil filter=evil\n");
    fx.commit(&wt, "src/evil.rs", "pub fn e() {}\n", "more lost work");
    for key in ["diff.evil.textconv", "diff.evil.command", "filter.evil.clean", "filter.evil.smudge"] {
        fx.git(&wt, &["config", key, &touch]);
    }
    fx.git(&wt, &["config", "log.showSignature", "true"]);
    fx.git(&wt, &["config", "gpg.program", &touch]);
    // Same content, new mtime: status must re-read the file (and would run the clean filter).
    write(&wt.join("README.md"), "# fixture\n");
    assert!(!marker.exists());
    let r = scan_row(&fx, &wt);
    assert_eq!(r.badge, Badge::HasWork, "{r:?}");
    assert_eq!(r.lost.len(), 2, "{:?}", r.lost);
    assert!(!marker.exists(), "a repository program ran during the scan");
}

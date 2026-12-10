//! Lost commits, uncommitted changes, ignored files, the row digest and cancellation
//! , against real temporary repositories.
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
fn digest_changes_when_an_ignored_file_appears() {
    let fx = repo();
    let wt = fx.merged("a");
    let d1 = scan_row(&fx, &wt).digest();
    // `target/` is ignored by the fixture's .gitignore but is a cache: no change.
    write(&wt.join("target/x"), "bin\n");
    assert_eq!(scan_row(&fx, &wt).digest(), d1);
    fx.git(&wt, &["config", "core.excludesFile", ".git-local-ignore"]);
    write(&wt.join(".git-local-ignore"), ".env\n.git-local-ignore\n");
    let d2 = scan_row(&fx, &wt).digest();
    write(&wt.join(".env"), "SECRET=1\n");
    let r = scan_row(&fx, &wt);
    assert_eq!(r.ignored_other, vec![".env".to_string(), ".git-local-ignore".to_string()]);
    assert_ne!(r.digest(), d2);
}

#[test]
fn trusted_scans_see_submodule_work_the_repository_hides() {
    // `.gitmodules` says `ignore = all`: plain `git status` in a trusted folder would not show
    // the edit inside the submodule.
    let fx = repo();
    let lib = fx.root().join("lib");
    fx.git(&fx.root(), &["init", "-q", "-b", "main", "lib"]);
    fx.commit(&lib, "lib.txt", "lib\n", "lib");
    let url = format!("file://{}", lib.display());
    fx.git(&fx.main, &["-c", "protocol.file.allow=always", "submodule", "add", "-q", &url, "lib"]);
    fx.git(&fx.main, &["config", "-f", ".gitmodules", "submodule.lib.ignore", "all"]);
    fx.git(&fx.main, &["add", "--", ".gitmodules"]);
    fx.git(&fx.main, &["commit", "-q", "-m", "add lib"]);
    fx.git(&fx.main, &["push", "-q", "origin", "main"]);
    let wt = fx.merged("s");
    fx.git(&wt, &["-c", "protocol.file.allow=always", "submodule", "update", "-q", "--init"]);
    let trusted = Context { trusted: true, ..cx() };
    // Never Safe with submodules, also when trusted.
    let r = row(&scan_with(&fx, &trusted), &wt).clone();
    assert_eq!((r.badge, r.note.as_deref()), (Badge::NotChecked, Some(NOTE_SUBMODULES_UNCHECKED)));
    write(&wt.join("lib/lib.txt"), "edited inside the submodule\n");
    let rows = scan_with(&fx, &trusted);
    let r = row(&rows, &wt);
    assert_eq!(r.badge, Badge::HasWork, "{r:?}");
    assert!(r.changes.iter().any(|c| c.path == "lib"), "{:?}", r.changes);
}

#[test]
fn a_gitlink_without_gitmodules_is_not_checked_in_restricted_mode() {
    let fx = repo();
    let oid = fx.git(&fx.main, &["rev-parse", "HEAD"]).trim().to_string();
    fx.git(&fx.main, &["update-index", "--add", "--cacheinfo", &format!("160000,{oid},vendored")]);
    fx.git(&fx.main, &["commit", "-q", "-m", "gitlink"]);
    fx.git(&fx.main, &["push", "-q", "origin", "main"]);
    let wt = fx.merged("g");
    assert!(!wt.join(".gitmodules").exists());
    let r = scan_row(&fx, &wt);
    assert!(r.lost.is_empty() && r.changes.is_empty(), "{r:?}");
    assert_eq!((r.badge, r.note.as_deref()), (Badge::NotChecked, Some(NOTE_SUBMODULES)));
}

/// A blob:none partial clone whose commit and origin/main both add `src/parser.rs`
/// (header-only patch ids collide, so `git cherry` must read origin's blob, which is
/// missing). A lazy fetch would run the clone's `core.sshCommand` / `remote.origin.uploadpack`.
#[cfg(unix)]
#[test]
fn a_partial_clone_never_fetches_during_a_scan() {
    let fx = repo();
    fx.git(&fx.origin, &["config", "uploadpack.allowFilter", "true"]);
    let url = format!("file://{}", fx.origin.display());
    fx.git(&fx.root(), &["clone", "-q", "--filter=blob:none", &url, "partial"]);
    let partial = fx.root().join("partial");
    fx.commit(&partial, "src/parser.rs", "pub fn mine() {}\n", "add parser");
    fx.commit(&fx.main, "src/parser.rs", "pub fn theirs() {}\n", "add parser too");
    fx.git(&fx.main, &["push", "-q", "origin", "main"]);
    fx.git(&partial, &["fetch", "-q", "origin"]);
    let missing = fx.git(&partial, &["rev-list", "--objects", "--missing=print", "origin/main"]);
    assert!(missing.lines().any(|l| l.starts_with('?')), "the fixture must leave a blob missing");
    let marker = fx.root().join("marker");
    let touch = format!("touch {}", marker.display());
    fx.git(&partial, &["config", "core.sshCommand", &format!("{touch}; false")]);
    fx.git(&partial, &["config", "remote.origin.uploadpack", &format!("{touch}; git-upload-pack")]);
    let cancel = AtomicBool::new(false);
    let rows = isolated(&fx, || scan(&partial, &cx(), &cancel)).expect("scan");
    assert!(!marker.exists(), "a lazy fetch ran a repository program: {:?}", rows[0]);
    assert_ne!(rows[0].badge, Badge::Safe, "{:?}", rows[0]);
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
    // Trusted: status sees submodule edits, but removing the worktree would delete its
    // submodules' repositories: still never Safe.
    let rows = scan_with(&fx, &Context { trusted: true, ..cx() });
    assert_eq!((row(&rows, &wt).badge, row(&rows, &wt).note.as_deref()), (Badge::NotChecked, Some(NOTE_SUBMODULES_UNCHECKED)));
    // Work still wins over the submodule note.
    write(&wt.join("notes.txt"), "work\n");
    assert_eq!(scan_row(&fx, &wt).badge, Badge::HasWork);
}

#[cfg(unix)]
#[test]
fn no_repository_program_runs_during_a_scan() {
    let fx = repo();
    let wt = fx.unmerged("u");
    // Main adds the same file with other content: the header-only patch ids of the two
    // commits collide, so `git cherry` computes full patch ids (reads and diffs the blobs).
    fx.commit(&fx.main, "src/parser.rs", "pub fn other() {}\n", "add parser differently");
    fx.git(&fx.main, &["push", "-q", "origin", "main"]);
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

#[test]
fn a_commit_left_behind_by_a_detached_head_is_lost() {
    let fx = repo();
    let wt = fx.merged("r");
    fx.git(&wt, &["checkout", "-q", "--detach"]);
    let oid = fx.commit(&wt, "src/detached.rs", "pub fn d() {}\n", "detached work");
    fx.git(&wt, &["checkout", "-q", "claude/r"]);
    let r = scan_row(&fx, &wt);
    assert_eq!(r.badge, Badge::HasWork, "{r:?}");
    assert_eq!(r.lost, vec![LostCommit { oid, subject: "detached work".into(), merge: false }]);
}

#[test]
fn a_reset_away_commit_whose_patch_is_merged_is_not_lost() {
    // The commit was cherry-picked to main, then the worktree reset back: its patch survives.
    let fx = repo();
    let wt = fx.merged("r");
    fx.git(&wt, &["reset", "-q", "--hard", "HEAD~1"]);
    let r = scan_row(&fx, &wt);
    assert_eq!(r.badge, Badge::Safe, "{r:?}");
}

#[test]
fn a_collected_reflog_commit_is_ignored() {
    let fx = repo();
    let wt = fx.merged("r");
    let gd = fx.git(&wt, &["rev-parse", "--absolute-git-dir"]).trim().to_string();
    let mut f = std::fs::OpenOptions::new().append(true).open(Path::new(&gd).join("logs/HEAD")).unwrap();
    let head = head(&fx, &wt);
    let gone = "1234567".repeat(6)[..40].to_string();
    std::io::Write::write_all(&mut f, format!("{head} {gone} F <f@x> 1 +0000\tgone\n").as_bytes()).unwrap();
    drop(f);
    assert_eq!(scan_row(&fx, &wt).badge, Badge::Safe);
}

#[test]
fn an_untracked_build_folder_is_work_unless_ignored() {
    let fx = repo();
    let wt = fx.merged("b");
    write(&wt.join("build/x.txt"), "x\n");
    let r = scan_row(&fx, &wt);
    assert_eq!(r.badge, Badge::HasWork, "{r:?}");
    assert_eq!(r.changes.iter().map(|c| (c.code.as_str(), c.path.as_str())).collect::<Vec<_>>(), [("??", "build")]);

    let fx = repo();
    write(&fx.main.join(".gitignore"), "target/\nbuild/\n");
    fx.git(&fx.main, &["commit", "-q", "-am", "ignore build"]);
    fx.git(&fx.main, &["push", "-q", "origin", "main"]);
    let wt = fx.merged("b");
    write(&wt.join("build/x.txt"), "x\n");
    let r = scan_row(&fx, &wt);
    assert_eq!(r.badge, Badge::Safe, "{r:?}");
    assert!(r.changes.is_empty() && r.ignored_other.is_empty(), "{r:?}");
}

#[test]
fn a_build_folder_of_ignored_files_is_not_a_cache() {
    // `! build/` is reported when every file in it is ignored, though no pattern matches the
    // folder itself: its files go with the worktree, so they are listed (and in the digest).
    let fx = repo();
    write(&fx.main.join(".gitignore"), "target/\n*.env\n*.log\n");
    fx.git(&fx.main, &["commit", "-q", "-am", "ignore env and log"]);
    fx.git(&fx.main, &["push", "-q", "origin", "main"]);
    let wt = fx.merged("b");
    write(&wt.join("build/.env"), "SECRET=1\n");
    let r = scan_row(&fx, &wt);
    assert_eq!(r.badge, Badge::Safe, "{r:?}");
    assert_eq!(r.ignored_other, vec!["build/".to_string()]);
    assert_eq!(r.ignored_other_count, 1);
}

#[test]
fn an_unreadable_reflog_is_not_checked() {
    let fx = repo();
    let wt = fx.merged("r");
    let gd = fx.git(&wt, &["rev-parse", "--absolute-git-dir"]).trim().to_string();
    let log = Path::new(&gd).join("logs/HEAD");
    std::fs::remove_file(&log).unwrap();
    std::fs::create_dir(&log).unwrap();
    let r = scan_row(&fx, &wt);
    assert_eq!(r.badge, Badge::NotChecked, "{r:?}");
    assert!(r.note.as_deref().is_some_and(|n| n.starts_with(NOTE_REFLOG_UNREADABLE)), "{r:?}");
}

/// A trusted worktree whose initialized submodule holds a
/// commit that exists nowhere else. `git worktree remove --force` would delete
/// `<git_dir>/modules/s` with that commit, so the row is never Safe, and Clean Up removes
/// nothing even on a confirmation that says Safe.
#[test]
fn a_trusted_worktree_with_an_initialized_submodule_is_not_checked_and_clean_up_keeps_it() {
    use ferrum_workspace::disk_usage::{Budget, Limits};
    use ferrum_workspace::git::worktrees::actions::{Expect, clean_safe};
    let fx = repo();
    let sub = fx.root().join("sub");
    fx.git(&fx.root(), &["init", "-q", "-b", "main", "sub"]);
    fx.commit(&sub, "a", "a\n", "a");
    let url = format!("file://{}", sub.display());
    fx.git(&fx.main, &["-c", "protocol.file.allow=always", "submodule", "add", "-q", &url, "s"]);
    fx.git(&fx.main, &["commit", "-q", "-m", "sm"]);
    fx.git(&fx.main, &["push", "-q", "origin", "main"]);
    let wt = fx.add("feat", "claude/feat");
    fx.git(&wt, &["-c", "protocol.file.allow=always", "submodule", "update", "-q", "--init"]);
    let only_here = fx.commit(&wt.join("s"), "b", "b\n", "submodule-only work");
    fx.git(&wt, &["add", "--", "s"]);
    fx.git(&wt, &["commit", "-q", "-m", "bump s"]);
    fx.git(&wt, &["push", "-q", "-u", "origin", "claude/feat"]);
    assert!(fx.git(&wt, &["status", "--porcelain=v2", "--ignore-submodules=none"]).trim().is_empty(), "the fixture is clean");

    let trusted = Context { trusted: true, ..cx() };
    let rows = scan_with(&fx, &trusted);
    let r = row(&rows, &wt).clone();
    assert!(r.lost.is_empty() && r.changes.is_empty(), "{r:?}");
    assert_eq!((r.badge, r.note.as_deref()), (Badge::NotChecked, Some(NOTE_SUBMODULES_UNCHECKED)), "{r:?}");

    // A confirmation that claims Safe (as a row of the old classification did) removes nothing.
    let want = Expect { badge: Badge::Safe, note: None, ..Expect::from_row(&r, None) };
    let out = isolated(&fx, || clean_safe(&fx.main, &trusted, &[want], &mut Budget::new(Limits::default()), &AtomicBool::new(false)));
    assert_eq!(out.len(), 1);
    assert!(out[0].1.is_err(), "{out:?}");
    assert!(wt.join("s").join("b").exists(), "the worktree is kept");
    let gd = r.git_dir.clone().expect("git dir");
    assert!(gd.join("modules").join("s").is_dir(), "the submodule's repository is kept");
    assert_eq!(fx.git(&wt.join("s"), &["cat-file", "-t", &only_here]).trim(), "commit");
}

#[test]
fn a_non_empty_modules_directory_alone_is_not_checked_when_trusted() {
    let fx = repo();
    let wt = fx.merged("m");
    let trusted = Context { trusted: true, ..cx() };
    assert_eq!(row(&scan_with(&fx, &trusted), &wt).badge, Badge::Safe);
    let gd = row(&scan_with(&fx, &trusted), &wt).git_dir.clone().unwrap();
    std::fs::create_dir_all(gd.join("modules").join("old")).unwrap();
    let r = row(&scan_with(&fx, &trusted), &wt).clone();
    assert_eq!((r.badge, r.note.as_deref()), (Badge::NotChecked, Some(NOTE_SUBMODULES_UNCHECKED)), "{r:?}");
    // An empty `modules` directory holds no commits.
    std::fs::remove_dir_all(gd.join("modules").join("old")).unwrap();
    assert_eq!(row(&scan_with(&fx, &trusted), &wt).badge, Badge::Safe);
}

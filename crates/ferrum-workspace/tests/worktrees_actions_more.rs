//! Delete Build Cache, Prune Stale Entries and Unlock against real temporary repositories.
//! Nothing outside a fixture is ever deleted.
mod worktrees_fixture;

use ferrum_workspace::disk_usage::{Budget, Limits};
use ferrum_workspace::git::worktrees::actions::*;
use ferrum_workspace::git::worktrees::*;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use worktrees_fixture::{Fixture, isolated, repo};

fn cx() -> Context {
    Context { trusted: false, protect: vec![], codex_home: None }
}

fn scan_with(fx: &Fixture, c: &Context) -> Vec<Row> {
    isolated(fx, || scan(&fx.main, c, &AtomicBool::new(false))).expect("scan")
}

fn expect(rows: &[Row], path: &Path) -> Expect {
    let r = rows
        .iter()
        .find(|r| r.path == path)
        .unwrap_or_else(|| panic!("no row for {}: {:?}", path.display(), rows.iter().map(|r| &r.path).collect::<Vec<_>>()));
    Expect::from_row(r, None)
}

fn caches(fx: &Fixture, c: &Context, want: &Expect) -> Result<CacheOutcome, String> {
    isolated(fx, || delete_caches(&fx.main, c, want, &mut Budget::new(Limits::default())))
}

fn listed(fx: &Fixture) -> Vec<ListEntry> {
    isolated(fx, || list(&fx.main)).expect("list")
}

fn never(name: &str) -> String {
    format!("'{name}' is the main worktree or this window's folder and is never deleted.")
}

#[test]
fn delete_caches_frees_space_and_keeps_code() {
    let fx = repo();
    let wt = fx.merged("m");
    let target = fx.with_target(&wt);
    let rows = scan_with(&fx, &cx());
    let (freed, deleted, skipped) = caches(&fx, &cx(), &expect(&rows, &wt)).expect("deleted");
    assert!(freed >= 3_000_000, "freed {freed}");
    assert_eq!((deleted, skipped), (1, vec![]));
    assert!(!target.exists(), "target is gone");
    assert!(wt.join("README.md").is_file());
    assert!(wt.join("src/lib.rs").is_file());
    assert!(fx.outside.join("keep.txt").is_file(), "the escape link's target is intact");
    assert!(listed(&fx).iter().any(|e| e.path == wt), "the worktree is still listed");
}

#[test]
fn caches_of_main_are_never_deleted() {
    let fx = repo();
    let target = fx.with_target(&fx.main);
    let rows = scan_with(&fx, &cx());
    assert_eq!(caches(&fx, &cx(), &expect(&rows, &fx.main)), Err(never("main")));
    assert!(target.join("a").is_file());
}

#[test]
fn caches_of_the_window_folder_are_never_deleted() {
    let fx = repo();
    let wt = fx.merged("m");
    let target = fx.with_target(&wt);
    let c = Context { protect: vec![wt.clone()], ..cx() };
    let rows = scan_with(&fx, &c);
    assert_eq!(caches(&fx, &c, &expect(&rows, &wt)), Err(never("m")));
    assert!(target.join("a").is_file());
}

#[test]
fn caches_of_a_worktree_containing_another_are_kept() {
    let fx = repo();
    let a = fx.add_outside("a", "claude/a");
    let inner = a.join("inner");
    fx.git(&fx.main, &["worktree", "add", "-q", "-b", "claude/inner", inner.to_str().unwrap(), "main"]);
    let target = fx.with_target(&a);
    let rows = scan_with(&fx, &cx());
    assert_eq!(caches(&fx, &cx(), &expect(&rows, &a)), Err("'wt-a' contains another worktree.".to_string()));
    assert!(target.join("a").is_file());
}

#[cfg(unix)]
#[test]
fn caches_of_a_worktree_in_use_are_kept() {
    let mut fx = repo();
    let (wt, _pid) = fx.live_locked("l");
    let target = fx.with_target(&wt);
    let rows = scan_with(&fx, &cx());
    assert_eq!(caches(&fx, &cx(), &expect(&rows, &wt)), Err("'l' is in use.".to_string()));
    assert!(target.join("a").is_file());
}

#[cfg(unix)]
#[test]
fn a_symlinked_cache_is_never_touched() {
    let fx = repo();
    let wt = fx.merged("m");
    let target = fx.with_target(&wt);
    let data = fx.outside.join("venv-data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("python"), "bin").unwrap();
    std::os::unix::fs::symlink(&data, wt.join(".venv")).unwrap();
    let rows = scan_with(&fx, &cx());
    let (_, _, skipped) = caches(&fx, &cx(), &expect(&rows, &wt)).expect("deleted");
    assert_eq!(skipped, vec![]);
    assert!(!target.exists(), "target is gone");
    assert!(std::fs::symlink_metadata(wt.join(".venv")).unwrap().file_type().is_symlink(), "the link is intact");
    assert!(data.join("python").is_file(), "what the link points to is intact");
}

#[test]
fn a_missing_worktree_is_refused() {
    let fx = repo();
    let wt = fx.merged("gone");
    let rows = scan_with(&fx, &cx());
    std::fs::remove_dir_all(&wt).unwrap();
    assert_eq!(caches(&fx, &cx(), &expect(&rows, &wt)), Err("'gone' is missing; use Prune Stale Entries.".to_string()));
}

#[test]
fn a_build_folder_git_does_not_ignore_is_not_a_cache() {
    // `build/` is a cache only when git ignores the folder itself, also at
    // action time (cache_dirs is listed again, not taken from the scan).
    let fx = repo();
    let wt = fx.merged("m");
    std::fs::create_dir_all(wt.join("build")).unwrap();
    std::fs::write(wt.join("build/notes.txt"), "mine").unwrap();
    let target = fx.with_target(&wt);
    let rows = scan_with(&fx, &cx());
    let (_, _, skipped) = caches(&fx, &cx(), &expect(&rows, &wt)).expect("deleted");
    assert_eq!(skipped, vec![]);
    assert!(!target.exists());
    assert!(wt.join("build/notes.txt").is_file(), "an unignored build/ is work, kept");
}

#[test]
fn a_worktree_added_inside_a_cache_after_the_check_is_seen() {
    let fx = repo();
    let wt = fx.merged("m");
    let target = fx.with_target(&wt);
    let rows = scan_with(&fx, &cx());
    let want = expect(&rows, &wt);
    let inner = target.join("inner");
    let (root, main, ins) = (fx.root(), fx.main.clone(), inner.to_str().unwrap().to_string());
    let out = isolated(&fx, || {
        with_before_remove(
            move || {
                worktrees_fixture::git(&root, &main, &["worktree", "add", "-q", "-b", "claude/inner", &ins, "main"]);
            },
            || delete_caches(&fx.main, &cx(), &want, &mut Budget::new(Limits::default())),
        )
    });
    assert_eq!(out, Ok((0, 0, vec![(target.clone(), "'target' holds another worktree, left alone".to_string())])));
    assert!(inner.join("README.md").is_file(), "the inner worktree is intact");
    assert!(target.join("a").is_file());
}

#[test]
fn a_changed_row_is_refused() {
    let fx = repo();
    let wt = fx.merged("m");
    let target = fx.with_target(&wt);
    let rows = scan_with(&fx, &cx());
    std::fs::write(wt.join("notes.txt"), "new").unwrap();
    assert_eq!(
        caches(&fx, &cx(), &expect(&rows, &wt)),
        Err("'m' changed since it was checked; look at it again.".to_string())
    );
    assert!(target.join("a").is_file());
}

#[test]
fn an_exhausted_budget_is_replaced_by_a_fresh_one() {
    let fx = repo();
    let wt = fx.merged("m");
    let target = fx.with_target(&wt);
    let rows = scan_with(&fx, &cx());
    let mut spent = Budget::new(Limits { max_entries: 0, max_time: std::time::Duration::from_secs(120) });
    assert!(spent.exhausted());
    let (freed, deleted, skipped) =
        isolated(&fx, || delete_caches(&fx.main, &cx(), &expect(&rows, &wt), &mut spent)).expect("deleted");
    assert_eq!((deleted, skipped), (1, vec![]));
    assert!(freed >= 3_000_000);
    assert!(!target.exists());
}

#[test]
fn prune_removes_records_of_missing_folders() {
    let fx = repo();
    let p = fx.merged("p");
    let q = fx.merged("q");
    fx.lock(&q, "keep");
    std::fs::remove_dir_all(&p).unwrap();
    std::fs::remove_dir_all(&q).unwrap();
    let names = isolated(&fx, || prune(&fx.main, &cx(), std::slice::from_ref(&p))).expect("pruned");
    assert_eq!(names, vec!["p".to_string()]);
    let after = listed(&fx);
    assert!(!after.iter().any(|e| e.path == p), "p's record is gone");
    assert!(after.iter().any(|e| e.path == q), "the locked missing one stays");
    assert_eq!(isolated(&fx, || prune(&fx.main, &cx(), &[])), Ok(vec![]), "nothing left to prune");
}

fn missing_row(fx: &Fixture, wt: &Path) -> Row {
    scan_with(fx, &cx()).into_iter().find(|r| r.path == wt).expect("listed")
}

/// A folder that is only unreachable for a while, with a detached HEAD on a
/// commit no branch has. `git worktree prune` would delete its HEAD and reflog, and the commit
/// with them.
#[test]
fn a_missing_worktree_with_detached_work_is_judged_and_prune_refuses() {
    let fx = repo();
    let wt = fx.merged("p");
    fx.git(&wt, &["checkout", "-q", "--detach"]);
    let oid = fx.commit(&wt, "src/detached.rs", "pub fn d() {}\n", "detached work");
    std::fs::remove_dir_all(&wt).unwrap();
    let r = missing_row(&fx, &wt);
    assert_eq!(r.badge, Badge::Missing, "{r:?}");
    assert_eq!(r.lost.iter().map(|c| (c.oid.as_str(), c.subject.as_str())).collect::<Vec<_>>(), vec![(oid.as_str(), "detached work")], "{r:?}");
    assert!(prune_blocker(&r).is_some_and(|b| b.contains("'p'")), "{r:?}");
    let got = isolated(&fx, || prune(&fx.main, &cx(), std::slice::from_ref(&wt)));
    let err = got.expect_err("refused");
    assert!(err.starts_with("Prune Stale Entries was not run:") && err.contains("'p'"), "{err}");
    assert!(listed(&fx).iter().any(|e| e.path == wt), "the record is kept");
    assert!(fx.main.join(".git/worktrees/p/logs/HEAD").exists(), "its reflog is kept");
}

#[test]
fn a_missing_worktree_on_its_branch_loses_nothing_to_prune() {
    // The branch survives prune: commits on it are not lost by forgetting the worktree.
    let fx = repo();
    let wt = fx.unmerged("u");
    std::fs::remove_dir_all(&wt).unwrap();
    let r = missing_row(&fx, &wt);
    assert_eq!(r.badge, Badge::Missing);
    assert!(r.lost.is_empty() && r.note.is_none() && prune_blocker(&r).is_none(), "{r:?}");
}

#[test]
fn a_missing_worktree_that_cannot_be_judged_refuses_prune() {
    let fx = repo();
    let wt = fx.merged("p");
    std::fs::remove_dir_all(&wt).unwrap();
    // An unreadable HEAD history: the commits cannot be compared.
    let log = fx.main.join(".git/worktrees/p/logs/HEAD");
    std::fs::remove_file(&log).unwrap();
    std::fs::create_dir_all(&log).unwrap();
    let r = missing_row(&fx, &wt);
    assert_eq!(r.badge, Badge::Missing);
    assert!(r.note.as_deref().is_some_and(|n| n.starts_with(NOTE_PRUNE_UNCHECKED)), "{r:?}");
    assert!(prune_blocker(&r).is_some(), "{r:?}");
    assert!(isolated(&fx, || prune(&fx.main, &cx(), std::slice::from_ref(&wt))).is_err());
    assert!(listed(&fx).iter().any(|e| e.path == wt), "the record is kept");
}

#[test]
fn prune_refuses_a_stale_entry_the_user_did_not_confirm() {
    let fx = repo();
    let wt = fx.merged("p");
    std::fs::remove_dir_all(&wt).unwrap();
    let err = isolated(&fx, || prune(&fx.main, &cx(), &[])).expect_err("refused");
    assert_eq!(err, "'p' became a stale entry after the confirmation; look at it again.");
    assert!(listed(&fx).iter().any(|e| e.path == wt));
}

#[cfg(unix)]
#[test]
fn unlock_frees_a_stale_lock_only() {
    let mut fx = repo();
    let lock_of = |fx: &Fixture, wt: &Path| listed(fx).into_iter().find(|e| e.path == wt).expect("listed").locked;

    let (dead, _) = fx.dead_locked("d");
    assert_eq!(isolated(&fx, || unlock(&fx.main, &cx(), &dead, &reason_of(&fx, &dead), false)), Ok(()));
    assert_eq!(lock_of(&fx, &dead), None);

    let (live, pid) = fx.live_locked("l");
    assert_eq!(
        isolated(&fx, || unlock(&fx.main, &cx(), &live, &reason_of(&fx, &live), true)),
        Err(format!("The lock on 'l' is held by a running process (pid {pid})."))
    );
    assert!(lock_of(&fx, &live).is_some());

    let keep = fx.merged("k");
    fx.lock(&keep, "keep");
    assert_eq!(
        isolated(&fx, || unlock(&fx.main, &cx(), &keep, &reason_of(&fx, &keep), false)),
        Err("Ferrum cannot tell whether a program still uses 'k'.".to_string())
    );
    assert!(lock_of(&fx, &keep).is_some());
    assert_eq!(isolated(&fx, || unlock(&fx.main, &cx(), &keep, &reason_of(&fx, &keep), true)), Ok(()));
    assert_eq!(lock_of(&fx, &keep), None);
}

/// The lock reason as listed now ("" when not locked or not listed).
fn reason_of(fx: &Fixture, wt: &Path) -> String {
    listed(fx).into_iter().find(|e| e.path == wt).and_then(|e| e.locked).unwrap_or_default()
}

#[test]
fn unlock_refuses_a_lock_that_changed_since_it_was_seen() {
    let fx = repo();
    let wt = fx.merged("k");
    fx.lock(&wt, "first");
    let seen = reason_of(&fx, &wt);
    fx.git(&fx.main, &["worktree", "unlock", wt.to_str().unwrap()]);
    fx.lock(&wt, "second");
    assert_eq!(
        isolated(&fx, || unlock(&fx.main, &cx(), &wt, &seen, true)),
        Err("The lock on 'k' changed since it was checked; look at it again.".to_string())
    );
    assert_eq!(reason_of(&fx, &wt), "second", "still locked");
    assert_eq!(isolated(&fx, || unlock(&fx.main, &cx(), &wt, "second", true)), Ok(()));
}

#[test]
fn unlock_refuses_a_path_that_is_not_listed_or_not_locked() {
    let fx = repo();
    let wt = fx.merged("m");
    assert_eq!(isolated(&fx, || unlock(&fx.main, &cx(), &wt, &reason_of(&fx, &wt), true)), Err("'m' is not locked.".to_string()));
    let other = fx.root().join("nowhere");
    assert_eq!(
        isolated(&fx, || unlock(&fx.main, &cx(), &other, &reason_of(&fx, &other), true)),
        Err(format!("'{}' is not a worktree of this repository.", other.display()))
    );
}

//! Remove and Clean Up Safe Worktrees, each re-checked against the row the user saw, against
//! real temporary repositories. Nothing outside a fixture is ever deleted.
mod worktrees_fixture;

use ferrum_workspace::disk_usage::{Budget, Limits};
use ferrum_workspace::git::worktrees::actions::*;
use ferrum_workspace::git::worktrees::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use worktrees_fixture::{Fixture, isolated, repo};

fn cx() -> Context {
    Context { trusted: false, protect: vec![], codex_home: None }
}

fn scan_with(fx: &Fixture, c: &Context) -> Vec<Row> {
    isolated(fx, || scan(&fx.main, c, &AtomicBool::new(false))).expect("scan")
}

/// What the user saw for `path`, from a scan's rows (`size: None`).
fn expect(rows: &[Row], path: &Path) -> Expect {
    let r = rows
        .iter()
        .find(|r| r.path == path)
        .unwrap_or_else(|| panic!("no row for {}: {:?}", path.display(), rows.iter().map(|r| &r.path).collect::<Vec<_>>()));
    Expect::from_row(r, None)
}

fn budget() -> Budget {
    Budget::new(Limits::default())
}

fn remove_one(fx: &Fixture, c: &Context, want: &Expect, require_safe: bool) -> Result<Removed, String> {
    isolated(fx, || remove(&fx.main, c, want, require_safe, &mut budget()))
}

fn clean(fx: &Fixture, c: &Context, wants: &[Expect]) -> Vec<(PathBuf, Result<Removed, String>)> {
    isolated(fx, || clean_safe(&fx.main, c, wants, &mut budget(), &AtomicBool::new(false)))
}

fn branch_listed(fx: &Fixture, b: &str) -> bool {
    !fx.git(&fx.main, &["branch", "--list", b]).trim().is_empty()
}

fn write(p: &Path, text: &str) {
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(p, text).unwrap();
}

fn changed(name: &str) -> String {
    format!("'{name}' changed since it was checked; look at it again.")
}

fn never(name: &str) -> String {
    format!("'{name}' is the main worktree or this window's folder and is never deleted.")
}

#[test]
fn clean_safe_removes_a_merged_worktree_and_its_branch() {
    let fx = repo();
    let wt = fx.merged("m");
    let head = fx.git(&wt, &["rev-parse", "HEAD"]).trim().to_string();
    fx.git(&fx.main, &["config", "branch.claude/m.description", "agent work"]);
    let rows = scan_with(&fx, &cx());
    let out = clean(&fx, &cx(), &[expect(&rows, &wt)]);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].0, wt);
    let r = out[0].1.as_ref().expect("removed");
    assert_eq!(r.name, "m");
    assert_eq!(r.path, wt);
    assert_eq!(r.branch, Some(("claude/m".to_string(), head[..7].to_string())));
    assert!(!wt.exists(), "the folder is gone");
    assert!(!branch_listed(&fx, "claude/m"));
    assert!(!fx.git(&fx.main, &["config", "--list"]).contains("branch.claude/m."), "the branch's config section is gone");
    assert!(r.freed > 0, "measured before removal");
    assert!(fx.git(&fx.main, &["worktree", "list", "--porcelain"]).lines().all(|l| !l.ends_with("/m")));
}

#[test]
fn freed_uses_the_size_the_user_saw() {
    let fx = repo();
    let wt = fx.merged("m");
    let rows = scan_with(&fx, &cx());
    let mut want = expect(&rows, &wt);
    want.size = Some(12345);
    let r = clean(&fx, &cx(), &[want]).remove(0).1.expect("removed");
    assert_eq!(r.freed, 12345);
}

#[test]
fn clean_safe_skips_rows_that_are_not_safe() {
    let fx = repo();
    let u = fx.unmerged("u");
    let d = fx.dirty("d");
    let rows = scan_with(&fx, &cx());
    let out = clean(&fx, &cx(), &[expect(&rows, &u), expect(&rows, &d)]);
    assert_eq!(out[0].1, Err("'u' is no longer safe to delete.".to_string()));
    assert_eq!(out[1].1, Err("'d' is no longer safe to delete.".to_string()));
    assert!(u.join("src/parser.rs").is_file() && d.join("notes.txt").is_file());
    assert!(branch_listed(&fx, "claude/u") && branch_listed(&fx, "claude/d"));
}

#[test]
fn a_row_that_changed_after_the_scan_is_refused() {
    let fx = repo();
    let a = fx.merged("a");
    let b = fx.merged("b");
    let d = fx.dirty("d");
    let rows = scan_with(&fx, &cx());
    // A new commit (HEAD moves), and more edits to an already changed file (only the digest
    // sees those: same HEAD, same badge).
    fx.commit(&a, "src/late.rs", "pub fn late() {}\n", "late");
    write(&d.join("README.md"), "# fixture\nedited\nand more\n");
    let out = clean(&fx, &cx(), &[expect(&rows, &a), expect(&rows, &b), expect(&rows, &d)]);
    assert_eq!(out[0].1, Err(changed("a")));
    assert!(out[1].1.is_ok(), "{:?}", out[1].1);
    assert_eq!(out[2].1, Err(changed("d")));
    assert!(a.join("src/late.rs").is_file() && !b.exists() && d.join("notes.txt").is_file());
    assert!(branch_listed(&fx, "claude/a") && !branch_listed(&fx, "claude/b"));
}

#[test]
fn more_edits_to_a_listed_file_are_seen() {
    let fx = repo();
    let d = fx.dirty("d");
    let rows = scan_with(&fx, &cx());
    write(&d.join("README.md"), "# fixture\nedited\nagain\n");
    assert_eq!(remove_one(&fx, &cx(), &expect(&rows, &d), false).err(), Some(changed("d")));
    assert!(d.join("README.md").is_file());
}

#[test]
fn a_row_scanned_as_not_checked_is_not_removed_as_safe() {
    // A cancelled scan's row is Not checked with the same digest a Safe row has: the badge is
    // compared too.
    let fx = repo();
    let wt = fx.merged("m");
    let cancel = AtomicBool::new(true);
    let rows = isolated(&fx, || scan(&fx.main, &cx(), &cancel)).expect("scan");
    let want = expect(&rows, &wt);
    assert_eq!(want.badge, Badge::NotChecked);
    assert_eq!(remove_one(&fx, &cx(), &want, true).err(), Some(changed("m")));
    assert!(wt.is_dir() && branch_listed(&fx, "claude/m"));
}

#[test]
fn main_and_the_window_folder_are_never_deleted() {
    let fx = repo();
    let wt = fx.merged("w");
    let c = Context { protect: vec![wt.clone()], ..cx() };
    let rows = scan_with(&fx, &c);
    for require_safe in [true, false] {
        assert_eq!(remove_one(&fx, &c, &expect(&rows, &fx.main), require_safe).err(), Some(never("main")));
        assert_eq!(remove_one(&fx, &c, &expect(&rows, &wt), require_safe).err(), Some(never("w")));
    }
    let out = clean(&fx, &c, &[expect(&rows, &fx.main), expect(&rows, &wt)]);
    assert_eq!(out[0].1, Err(never("main")));
    assert_eq!(out[1].1, Err(never("w")));
    assert!(fx.main.join("README.md").is_file() && wt.join("README.md").is_file());
}

#[test]
fn a_worktree_containing_another_is_refused() {
    let fx = repo();
    let a = fx.add_outside("a", "a");
    let inner = a.join("inner");
    fx.git(&fx.main, &["worktree", "add", "-q", "-b", "inner", inner.to_str().unwrap(), "main"]);
    let rows = scan_with(&fx, &cx());
    // The folder name is the row's name.
    assert_eq!(remove_one(&fx, &cx(), &expect(&rows, &a), false).err(), Some("'wt-a' contains another worktree.".to_string()));
    assert!(a.join("README.md").is_file() && inner.join("README.md").is_file());
}

#[test]
fn a_missing_worktree_is_refused() {
    let fx = repo();
    let wt = fx.merged("gone");
    let rows = scan_with(&fx, &cx());
    std::fs::remove_dir_all(&wt).unwrap();
    assert_eq!(
        remove_one(&fx, &cx(), &expect(&rows, &wt), false).err(),
        Some("'gone' is missing; use Prune Stale Entries.".to_string())
    );
    assert!(branch_listed(&fx, "claude/gone"));
}

#[test]
fn a_path_outside_the_list_is_refused() {
    let fx = repo();
    fx.merged("x");
    let rows = scan_with(&fx, &cx());
    let fake = fx.root().join("fake");
    write(&fake.join(".git"), &format!("gitdir: {}\n", fx.main.join(".git/worktrees/x").display()));
    write(&fake.join("keep.txt"), "keep\n");
    let mut want = expect(&rows, &rows[1].path.clone());
    want.path = fake.clone();
    assert_eq!(
        remove_one(&fx, &cx(), &want, false).err(),
        Some(format!("'{}' is not a worktree of this repository.", fake.display()))
    );
    assert!(fake.join("keep.txt").is_file() && fake.join(".git").is_file());
    assert!(rows[1].path.is_dir());
}

#[cfg(unix)]
#[test]
fn protection_sees_through_symlinks_and_subfolders() {
    let fx = repo();
    let wt = fx.merged("w");
    let alias = fx.root().join("alias");
    std::os::unix::fs::symlink(&wt, &alias).unwrap();
    for protect in [alias.clone(), wt.join("src")] {
        let c = Context { protect: vec![protect], ..cx() };
        let rows = scan_with(&fx, &c);
        assert_eq!(remove_one(&fx, &c, &expect(&rows, &wt), false).err(), Some(never("w")));
        assert_eq!(clean(&fx, &c, &[expect(&rows, &wt)])[0].1, Err(never("w")));
    }
    assert!(wt.join("src/lib.rs").is_file());
}

#[test]
fn delete_with_work_removes_it_after_confirmation() {
    let fx = repo();
    let wt = fx.unmerged("u");
    let rows = scan_with(&fx, &cx());
    let want = expect(&rows, &wt);
    assert_eq!(want.badge, Badge::HasWork);
    let r = remove_one(&fx, &cx(), &want, false).expect("removed");
    assert_eq!(r.branch.as_ref().map(|b| b.0.as_str()), Some("claude/u"));
    assert!(!wt.exists());
    assert!(!branch_listed(&fx, "claude/u"));
}

#[test]
fn the_default_branch_is_kept() {
    let fx = repo();
    // A worktree on the default branch's name cannot exist beside main's checkout; detach
    // main so that one can.
    fx.git(&fx.main, &["checkout", "-q", "--detach"]);
    let on_main = fx.add_outside("onmain", "unused");
    fx.git(&on_main, &["checkout", "-q", "main"]);
    let rows = scan_with(&fx, &cx());
    let r = remove_one(&fx, &cx(), &expect(&rows, &on_main), false).expect("removed");
    assert_eq!(r.branch, None);
    assert!(!on_main.exists() && branch_listed(&fx, "main"));
}

#[test]
fn a_branch_checked_out_in_another_worktree_is_kept() {
    let fx = repo();
    let wt = fx.merged("m");
    let other = fx.add_outside("other", "other");
    fx.git(&other, &["checkout", "-q", "--ignore-other-worktrees", "claude/m"]);
    let rows = scan_with(&fx, &cx());
    let r = remove_one(&fx, &cx(), &expect(&rows, &wt), false).expect("removed");
    assert_eq!(r.branch, None);
    assert!(!wt.exists() && branch_listed(&fx, "claude/m") && other.is_dir());
}

#[test]
fn a_local_main_is_kept_when_origin_head_names_another_branch() {
    let fx = repo();
    fx.git(&fx.main, &["push", "-q", "origin", "main:dev"]);
    fx.git(&fx.main, &["remote", "set-head", "origin", "dev"]);
    fx.git(&fx.main, &["checkout", "-q", "--detach"]);
    let on_main = fx.add_outside("onmain", "unused");
    fx.git(&on_main, &["checkout", "-q", "main"]);
    let rows = scan_with(&fx, &cx());
    let r = remove_one(&fx, &cx(), &expect(&rows, &on_main), false).expect("removed");
    assert_eq!(r.branch, None);
    assert!(!on_main.exists() && branch_listed(&fx, "main"));
}

/// [`remove`] with `hook` run after its re-check, before the folder is removed.
fn remove_with_hook(fx: &Fixture, want: &Expect, hook: impl FnMut() + 'static) -> Result<Removed, String> {
    isolated(fx, || with_before_remove(hook, || remove(&fx.main, &cx(), want, false, &mut budget())))
}

#[test]
fn a_worktree_added_inside_after_the_check_is_seen() {
    let fx = repo();
    let wt = fx.merged("m");
    let rows = scan_with(&fx, &cx());
    let inner = wt.join("inner");
    let (root, main, ip) = (fx.root(), fx.main.clone(), inner.clone());
    let r = remove_with_hook(&fx, &expect(&rows, &wt), move || {
        worktrees_fixture::git(&root, &main, &["worktree", "add", "-q", "-b", "inner", ip.to_str().unwrap(), "main"]);
        std::fs::write(ip.join("untracked.txt"), "work\n").unwrap();
    });
    assert_eq!(r.err(), Some("'m' contains another worktree.".to_string()));
    assert!(inner.join("untracked.txt").is_file() && wt.join("README.md").is_file());
}

#[test]
fn a_branch_checked_out_elsewhere_after_the_check_is_kept() {
    let fx = repo();
    let wt = fx.merged("m");
    let other = fx.add_outside("other", "other");
    let rows = scan_with(&fx, &cx());
    let (root, o) = (fx.root(), other.clone());
    let r = remove_with_hook(&fx, &expect(&rows, &wt), move || {
        worktrees_fixture::git(&root, &o, &["checkout", "-q", "--ignore-other-worktrees", "claude/m"]);
    })
    .expect("removed");
    assert_eq!(r.branch, None);
    assert!(!wt.exists() && branch_listed(&fx, "claude/m"));
    assert_eq!(fx.git(&other, &["symbolic-ref", "HEAD"]).trim(), "refs/heads/claude/m");
}

#[test]
fn the_branch_a_bare_repository_head_names_is_kept() {
    let fx = repo();
    let bare = fx.origin.clone();
    fx.git(&bare, &["branch", "feat", "main"]);
    fx.git(&bare, &["symbolic-ref", "HEAD", "refs/heads/feat"]);
    let wt = fx.root().join("wt-feat");
    fx.git(&bare, &["worktree", "add", "-q", wt.to_str().unwrap(), "feat"]);
    let rows = isolated(&fx, || scan(&bare, &cx(), &AtomicBool::new(false))).expect("scan");
    let want = expect(&rows, &wt);
    let r = isolated(&fx, || remove(&bare, &cx(), &want, false, &mut budget())).expect("removed");
    assert_eq!(r.branch, None);
    assert!(!wt.exists());
    assert!(!fx.git(&bare, &["branch", "--list", "feat"]).trim().is_empty());
}

#[test]
fn no_hook_runs_even_when_trusted() {
    let fx = repo();
    let wt = fx.merged("m");
    let marker = fx.root().join("hook-ran");
    let hooks = fx.main.join(".git/hooks");
    for h in ["reference-transaction", "post-checkout"] {
        let p = hooks.join(h);
        write(&p, &format!("#!/bin/sh\ntouch '{}'\n", marker.display()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let c = Context { trusted: true, ..cx() };
    let rows = scan_with(&fx, &c);
    let out = clean(&fx, &c, &[expect(&rows, &wt)]);
    assert!(out[0].1.as_ref().is_ok_and(|r| r.branch.is_some()), "{:?}", out[0].1);
    assert!(!marker.exists(), "a hook ran");
    // The hook is live: a plain git run triggers it.
    #[cfg(unix)]
    {
        fx.git(&fx.main, &["update-ref", "refs/heads/probe", "HEAD"]);
        assert!(marker.exists(), "the test hook is not wired");
    }
}

/// `wt-x` on `feat`, and `wt-w`, detached at main, then switched to `feat` too and given
/// `commits` more commits on it. Returns (x, w).
fn feat_twice(fx: &Fixture, commits: usize) -> (PathBuf, PathBuf) {
    let x = fx.add_outside("x", "feat");
    let w = fx.root().join("wt-w");
    fx.git(&fx.main, &["worktree", "add", "-q", "--detach", w.to_str().unwrap(), "main"]);
    fx.git(&w, &["checkout", "-q", "--ignore-other-worktrees", "feat"]);
    for i in 0..commits {
        fx.commit(&w, &format!("src/feat{i}.rs"), "pub fn f() {}\n", &format!("feat {i}"));
    }
    (x, w)
}

fn detached_in_listing(fx: &Fixture, w: &Path) -> bool {
    let out = fx.git(&fx.main, &["worktree", "list", "--porcelain"]);
    out.split("\n\n").any(|rec| rec.starts_with(&format!("worktree {}\n", w.display().to_string().replace('\\', "/"))) && rec.contains("\ndetached"))
}

#[cfg(unix)]
#[test]
fn a_branch_being_rebased_in_another_worktree_is_kept() {
    let fx = repo();
    let (x, w) = feat_twice(&fx, 1);
    // An interactive rebase that stops at its first commit: HEAD detached, the branch named
    // only in rebase-merge/head-name.
    fx.git(&w, &["-c", "sequence.editor=sed -i -e s/^pick/edit/", "rebase", "-q", "-i", "HEAD~1"]);
    assert!(detached_in_listing(&fx, &w), "git lists the rebasing worktree as detached");
    let rows = scan_with(&fx, &cx());
    let r = remove_one(&fx, &cx(), &expect(&rows, &x), false).expect("removed");
    assert_eq!(r.branch, None);
    assert!(!x.exists() && branch_listed(&fx, "feat"));
}

#[test]
fn a_branch_being_bisected_in_another_worktree_is_kept() {
    let fx = repo();
    let (x, w) = feat_twice(&fx, 3);
    fx.git(&w, &["bisect", "start", "HEAD", "main"]);
    assert!(detached_in_listing(&fx, &w), "git lists the bisecting worktree as detached");
    let rows = scan_with(&fx, &cx());
    let r = remove_one(&fx, &cx(), &expect(&rows, &x), false).expect("removed");
    assert_eq!(r.branch, None);
    assert!(!x.exists() && branch_listed(&fx, "feat"));
}

#[test]
fn an_unreadable_rebase_state_of_a_detached_worktree_keeps_the_branch() {
    let fx = repo();
    let (x, w) = feat_twice(&fx, 0);
    fx.git(&w, &["checkout", "-q", "--detach"]);
    let admin = PathBuf::from(fx.git(&w, &["rev-parse", "--absolute-git-dir"]).trim());
    std::fs::create_dir_all(admin.join("rebase-merge").join("head-name")).unwrap();
    let rows = scan_with(&fx, &cx());
    let r = remove_one(&fx, &cx(), &expect(&rows, &x), false).expect("removed");
    assert_eq!(r.branch, None);
    assert!(branch_listed(&fx, "feat"));
}

#[test]
fn a_detached_worktree_without_rebase_or_bisect_does_not_keep_the_branch() {
    let fx = repo();
    let (x, w) = feat_twice(&fx, 0);
    fx.git(&w, &["checkout", "-q", "--detach"]);
    let rows = scan_with(&fx, &cx());
    let r = remove_one(&fx, &cx(), &expect(&rows, &x), false).expect("removed");
    assert_eq!(r.branch.as_ref().map(|(b, _)| b.as_str()), Some("feat"));
    assert!(!branch_listed(&fx, "feat"));
}

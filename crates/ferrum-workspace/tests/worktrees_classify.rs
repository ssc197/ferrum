mod worktrees_fixture;

use ferrum_workspace::git::worktrees::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use worktrees_fixture::{Fixture, git, isolated, repo};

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

/// Kills and reaps a child a test started, also when an assertion fails.
#[cfg(target_os = "linux")]
struct Kill(std::process::Child);
#[cfg(target_os = "linux")]
impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn main_comes_first_and_is_marked_main() {
    let fx = repo();
    fx.merged("a");
    fx.add_outside("b", "b");
    let rows = scan_with(&fx, &cx());
    assert_eq!(rows.len(), 3);
    assert!(rows[0].main);
    assert_eq!(rows[0].path, fx.main);
    assert_eq!(rows[0].creator, Creator::Main);
    assert!(rows[1..].iter().all(|r| !r.main));
    assert_eq!(row(&rows, &fx.root().join("wt-b")).creator, Creator::User);
}

#[test]
fn merged_worktree_lists_bases_and_creator() {
    let fx = repo();
    let wt = fx.merged("a");
    let rows = scan_with(&fx, &cx());
    let r = row(&rows, &wt);
    assert_eq!(r.name, "a");
    assert_eq!(r.branch.as_deref(), Some("claude/a"));
    assert_eq!(r.creator, Creator::ClaudeCode);
    assert_eq!(r.bases, vec!["main".to_string(), "origin/main".to_string()]);
    assert!(r.stamp_ms.is_some());
    assert!(r.last_activity_ms.is_some());
    assert_eq!(r.badge, Badge::Safe);
    assert!(r.lock.is_none() && r.holders.is_empty() && r.note.is_none());
    assert!(r.git_dir.as_ref().is_some_and(|g| g.join("HEAD").is_file()));
}

#[test]
fn an_upstream_comes_first() {
    let fx = repo();
    let wt = fx.add("u", "feat");
    fx.git(&wt, &["push", "-q", "-u", "origin", "feat"]);
    let rows = scan_with(&fx, &cx());
    assert_eq!(row(&rows, &wt).bases, vec!["origin/feat", "main", "origin/main"]);
}

#[test]
fn origin_head_names_the_default_branch() {
    let fx = repo();
    fx.git(&fx.main, &["push", "-q", "origin", "main:dev"]);
    fx.git(&fx.main, &["remote", "set-head", "origin", "dev"]);
    let wt = fx.merged("a");
    let rows = scan_with(&fx, &cx());
    // No local "dev": only the remote-tracking branch; "main" is no base any more.
    assert_eq!(row(&rows, &wt).bases, vec!["origin/dev"]);
}

#[test]
fn an_ambiguous_base_is_spelled_in_full() {
    // A local branch named "origin/main" would win over the remote-tracking branch if the
    // short name were passed to git.
    let fx = repo();
    let wt = fx.merged("a");
    fx.git(&fx.main, &["branch", "origin/main", "main"]);
    let rows = scan_with(&fx, &cx());
    assert_eq!(row(&rows, &wt).bases, vec!["main", "refs/remotes/origin/main"]);
}

#[test]
fn protection_rule() {
    let fx = repo();
    let wt = fx.merged("a");
    let with = |protect: Vec<PathBuf>| {
        let rows = scan_with(&fx, &Context { protect, ..cx() });
        (rows[0].protected, row(&rows, &wt).protected)
    };
    // The window on main: main is protected, the agent worktree inside it is not.
    assert_eq!(with(vec![fx.main.clone()]), (true, false));
    // The window on a subfolder of the worktree, or on the worktree itself.
    assert_eq!(with(vec![wt.join("src")]), (true, true));
    assert_eq!(with(vec![wt.clone()]), (true, true));
    // No window folder: only main.
    assert_eq!(with(vec![]), (true, false));

    assert!(is_protected(&fx.main, true, &[]));
    assert!(!is_protected(&wt, false, std::slice::from_ref(&fx.main)));
    assert!(is_protected(&fx.main, false, std::slice::from_ref(&wt)), "main contains the folder");
    // A sibling that merely shares a name prefix is not contained.
    assert!(!is_protected(&wt, false, &[PathBuf::from(format!("{}x", wt.display()))]));
}

#[test]
fn main_contains_worktrees() {
    let fx = repo();
    let wt = fx.merged("a");
    let out = fx.add_outside("b", "b");
    let rows = scan_with(&fx, &cx());
    assert!(rows[0].contains_worktree);
    assert!(!row(&rows, &wt).contains_worktree);
    assert!(!row(&rows, &out).contains_worktree);
}

#[cfg(unix)]
#[test]
fn live_lock_is_in_use() {
    let mut fx = repo();
    let (wt, pid) = fx.live_locked("a");
    let rows = scan_with(&fx, &cx());
    let r = row(&rows, &wt);
    assert_eq!(r.badge, Badge::InUse);
    let reason = format!("claude agent pid {pid}");
    assert_eq!(r.lock, Some(Lock { reason: reason.clone(), pid: Some(pid), alive: Some(true) }));
    assert!(!r.lock.as_ref().unwrap().stale());
    assert_eq!(r.note.as_deref(), Some(format!("locked: {reason}").as_str()));
}

#[cfg(unix)]
#[test]
fn dead_lock_is_in_use_and_stale() {
    let fx = repo();
    let (wt, pid) = fx.dead_locked("a");
    let rows = scan_with(&fx, &cx());
    let r = row(&rows, &wt);
    assert_eq!(r.badge, Badge::InUse);
    let lock = r.lock.as_ref().unwrap();
    assert_eq!(lock.pid, Some(pid));
    assert!(lock.stale());
    assert_eq!(r.note.as_deref(), Some("stale lock"));
}

#[test]
fn lock_without_pid_is_in_use() {
    let fx = repo();
    let wt = fx.merged("a");
    fx.lock(&wt, "keep");
    let rows = scan_with(&fx, &cx());
    let r = row(&rows, &wt);
    assert_eq!(r.badge, Badge::InUse);
    assert_eq!(r.lock, Some(Lock { reason: "keep".into(), pid: None, alive: None }));
    assert!(!r.lock.as_ref().unwrap().stale());
    assert_eq!(r.note.as_deref(), Some("locked: keep"));
}

#[cfg(target_os = "linux")]
#[test]
fn a_shell_inside_holds_it() {
    let fx = repo();
    let wt = fx.merged("a");
    let child = std::process::Command::new("sleep")
        .arg("30")
        .current_dir(wt.join("src"))
        .stdin(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let child = Kill(child);
    let rows = scan_with(&fx, &cx());
    let r = row(&rows, &wt);
    assert_eq!(r.badge, Badge::InUse);
    assert!(r.holders.contains(&child.0.id()), "holders {:?}", r.holders);
    assert!(r.lock.is_none());
    assert!(!r.holders.contains(&std::process::id()));
}

#[test]
fn missing_folder_is_missing() {
    let fx = repo();
    let wt = fx.merged("a");
    std::fs::remove_dir_all(&wt).unwrap();
    let rows = scan_with(&fx, &cx());
    assert_eq!(rows.len(), 2);
    let r = row(&rows, &wt);
    assert_eq!(r.badge, Badge::Missing);
    assert!(r.holders.is_empty());
    assert_ne!(rows[0].badge, Badge::Missing);
}

#[test]
fn a_locked_missing_folder_is_in_use() {
    let fx = repo();
    let wt = fx.merged("a");
    fx.lock(&wt, "");
    std::fs::remove_dir_all(&wt).unwrap();
    let rows = scan_with(&fx, &cx());
    let r = row(&rows, &wt);
    assert_eq!(r.badge, Badge::InUse);
    assert_eq!(r.note.as_deref(), Some("folder missing"));
    assert_eq!(r.lock, Some(Lock { reason: String::new(), pid: None, alive: None }));
}

#[test]
fn no_base_is_not_checked() {
    let fx = repo();
    let solo = fx.root().join("solo");
    std::fs::create_dir_all(&solo).unwrap();
    git(&fx.root(), &solo, &["init", "-q", "-b", "trunk"]);
    std::fs::write(solo.join("a.txt"), "a\n").unwrap();
    git(&fx.root(), &solo, &["add", "--", "a.txt"]);
    git(&fx.root(), &solo, &["commit", "-q", "-m", "one"]);
    git(&fx.root(), &solo, &["worktree", "add", "-q", "-b", "side", "../solo-side", "trunk"]);
    let cancel = AtomicBool::new(false);
    let rows = isolated(&fx, || scan(&solo, &cx(), &cancel)).expect("scan");
    assert_eq!(rows.len(), 2);
    for r in &rows {
        assert_eq!(r.badge, Badge::NotChecked, "{}", r.path.display());
        assert!(r.bases.is_empty());
        assert_eq!(r.note.as_deref(), Some("no upstream or main branch to compare with"));
    }
}

#[test]
fn a_failed_listing_is_an_error() {
    let fx = repo();
    let cancel = AtomicBool::new(false);
    assert!(isolated(&fx, || scan(&fx.outside, &cx(), &cancel)).is_err());
}

#[test]
fn the_fixture_refuses_a_directory_outside_it() {
    let fx = repo();
    let base = fx.root();
    assert!(std::panic::catch_unwind(|| git(&base, Path::new("/"), &["status"])).is_err());
    assert!(std::panic::catch_unwind(|| git(&base, &base.join(".."), &["status"])).is_err());
    assert!(std::panic::catch_unwind(|| git(&base, Path::new("relative"), &["status"])).is_err());
    // The fixture root is no repository, and git does not look above it.
    assert!(std::panic::catch_unwind(|| git(&base, &base, &["rev-parse", "--git-dir"])).is_err());
}

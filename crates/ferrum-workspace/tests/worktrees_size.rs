//! Cache directories, bounded disk sizing and symlink-safe cache deletion, against real
//! temporary repositories. Nothing outside a fixture is ever deleted.
mod worktrees_fixture;

use ferrum_workspace::disk_usage::*;
use ferrum_workspace::git::worktrees::cache_dirs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use worktrees_fixture::{Fixture, isolated, repo};

fn write(p: &Path, text: &str) {
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(p, text).unwrap();
}

fn caches(fx: &Fixture, wt: &Path) -> Vec<String> {
    isolated(fx, || cache_dirs(wt, false)).expect("cache_dirs")
}

fn measure_all(root: &Path, caches: &[String], skip: &[PathBuf]) -> Sizes {
    let mut budget = Budget::new(Limits::default());
    measure(root, caches, skip, &mut budget, &AtomicBool::new(false))
}

fn delete(root: &Path, rel: &str) -> Result<u64, String> {
    delete_dir_inside(root, rel, &mut Budget::new(Limits::default()))
}

fn assert_outside_intact(fx: &Fixture) {
    let md = std::fs::metadata(fx.outside.join("keep.txt")).expect("outside/keep.txt must remain");
    assert_eq!(md.len(), 8 << 20);
}

#[test]
fn human_bytes_is_decimal() {
    assert_eq!(human_bytes(0), "0 B");
    assert_eq!(human_bytes(512), "512 B");
    assert_eq!(human_bytes(999), "999 B");
    assert_eq!(human_bytes(1_000), "1.0 KB");
    assert_eq!(human_bytes(999_949), "999.9 KB");
    assert_eq!(human_bytes(999_950), "1.0 MB");
    assert_eq!(human_bytes(3_100_000), "3.1 MB");
    assert_eq!(human_bytes(48_200_000_000), "48.2 GB");
    assert_eq!(human_bytes(1_500_000_000_000), "1.5 TB");
    assert_eq!(human_bytes(u64::MAX), "18.4 EB");
}

#[test]
fn limits_default_to_the_plan() {
    let l = Limits::default();
    assert_eq!(l.max_entries, 4_000_000);
    assert_eq!(l.max_time, Duration::from_secs(120));
}

#[test]
fn cache_dirs_finds_ignored_and_untracked_caches() {
    let fx = repo();
    let wt = fx.merged("a");
    // Tracked, so git lists web/node_modules/ rather than the whole untracked web/.
    fx.commit(&wt, "web/package.json", "{}\n", "web");
    fx.with_target(&wt);
    write(&wt.join("web/node_modules/a.js"), "x\n");
    assert_eq!(caches(&fx, &wt), vec!["target".to_string(), "web/node_modules".to_string()]);
}

#[test]
fn a_tracked_build_dir_is_code() {
    let fx = repo();
    let wt = fx.merged("a");
    fx.commit(&wt, "build/keep.txt", "keep\n", "build");
    assert!(!caches(&fx, &wt).iter().any(|c| c == "build"));
}

#[test]
fn an_untracked_build_dir_that_is_not_ignored_is_code() {
    let fx = repo();
    let wt = fx.merged("a");
    write(&wt.join("build/x.txt"), "work\n");
    write(&wt.join("dist/y.txt"), "work\n");
    let c = caches(&fx, &wt);
    assert!(!c.iter().any(|c| c == "build" || c == "dist"), "{c:?}");
}

#[test]
fn an_ignored_build_dir_is_a_cache() {
    let fx = repo();
    let wt = fx.merged("a");
    write(&wt.join(".gitignore"), "target/\nbuild/\n");
    write(&wt.join("build/x.txt"), "generated\n");
    assert!(caches(&fx, &wt).iter().any(|c| c == "build"));
}

#[test]
fn a_build_dir_of_ignored_files_is_not_a_cache() {
    // git prints `! build/` here although no pattern matches the folder itself.
    let fx = repo();
    let wt = fx.merged("a");
    write(&wt.join(".gitignore"), "target/\n*.env\n*.log\n");
    write(&wt.join("build/.env"), "SECRET=1\n");
    write(&wt.join("web/dist/a.log"), "log\n");
    fx.commit(&wt, "web/package.json", "{}\n", "web");
    let c = caches(&fx, &wt);
    assert!(!c.iter().any(|c| c == "build" || c == "web/dist"), "{c:?}");
}

#[test]
fn ignored_build_dirs_are_checked_one_by_one() {
    let fx = repo();
    let wt = fx.merged("a");
    write(&wt.join(".gitignore"), "target/\n*.env\n/out/\n");
    write(&wt.join("build/.env"), "SECRET=1\n");
    write(&wt.join("out/x.o"), "obj\n");
    write(&wt.join("node_modules/a.js"), "x\n");
    assert_eq!(caches(&fx, &wt), vec!["node_modules".to_string(), "out".to_string()]);
}

#[test]
fn an_untracked_unambiguous_cache_is_a_cache() {
    let fx = repo();
    let wt = fx.merged("a");
    write(&wt.join("node_modules/a.js"), "x\n");
    assert_eq!(caches(&fx, &wt), vec!["node_modules".to_string()]);
}

#[cfg(unix)]
#[test]
fn a_symlinked_cache_is_not_a_cache() {
    let fx = repo();
    let wt = fx.merged("a");
    std::os::unix::fs::symlink(&fx.outside, wt.join("node_modules")).unwrap();
    assert!(!caches(&fx, &wt).iter().any(|c| c == "node_modules"));
}

#[test]
fn measure_splits_code_and_caches() {
    let fx = repo();
    let wt = fx.merged("a");
    fx.with_target(&wt);
    let c = caches(&fx, &wt);
    let s = measure_all(&wt, &c, &[]);
    assert_eq!(s.caches[0].rel, "target");
    assert!(s.caches[0].bytes >= 3_000_000, "{}", s.caches[0].bytes);
    assert!(s.code < 1_000_000, "{}", s.code);
    assert!(!s.partial);
    assert_eq!(s.total(), s.code + s.cache_total());
    assert!(s.newest_ms.is_some());
}

#[test]
fn newest_ms_ignores_files_in_caches() {
    let fx = repo();
    let wt = fx.merged("a");
    let t = fx.with_target(&wt);
    let before = measure_all(&wt, &["target".to_string()], &[]).newest_ms.unwrap();
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(t.join("new"), "x").unwrap();
    assert_eq!(measure_all(&wt, &["target".to_string()], &[]).newest_ms, Some(before));
}

#[cfg(unix)]
#[test]
fn measure_never_follows_a_link() {
    let fx = repo();
    let wt = fx.merged("a");
    fx.with_target(&wt);
    let s = measure_all(&wt, &["target".to_string()], &[]);
    assert!(s.cache_total() < 8_000_000, "{}", s.cache_total());
    assert!(s.total() < 8_000_000, "{}", s.total());
}

#[cfg(unix)]
#[test]
fn a_hard_link_counts_once() {
    let fx = repo();
    let wt = fx.add("h", "claude/h");
    let t = wt.join("target");
    std::fs::create_dir_all(&t).unwrap();
    std::fs::write(t.join("a"), vec![b'h'; 1 << 20]).unwrap();
    std::fs::hard_link(t.join("a"), t.join("b")).unwrap();
    let s = measure_all(&wt, &["target".to_string()], &[]);
    assert!(s.cache_total() >= 1_000_000, "{}", s.cache_total());
    assert!(s.cache_total() < 2_000_000, "{}", s.cache_total());
}

#[cfg(target_os = "linux")]
#[test]
fn measure_stays_on_one_file_system() {
    use std::os::unix::fs::MetadataExt;
    let (Ok(dev), Ok(shm)) = (std::fs::symlink_metadata("/dev"), std::fs::symlink_metadata("/dev/shm")) else {
        eprintln!("note: skipped, /dev or /dev/shm missing");
        return;
    };
    if !shm.is_dir() || dev.dev() == shm.dev() {
        eprintln!("note: skipped, /dev/shm is not a separate file system here");
        return;
    }
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let f = PathBuf::from(format!("/dev/shm/ferrum-size-test-{}-{nanos}", std::process::id()));
    struct Rm(PathBuf);
    impl Drop for Rm {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    if std::fs::write(&f, vec![b's'; 4 << 20]).is_err() {
        eprintln!("note: skipped, /dev/shm is not writable");
        return;
    }
    let _rm = Rm(f);
    let s = measure_all(Path::new("/dev"), &[], &[]);
    assert!(s.total() < 4_000_000, "{}", s.total());
}

#[test]
fn the_main_worktree_does_not_count_nested_worktrees() {
    let fx = repo();
    let wt = fx.merged("n");
    fx.with_target(&wt);
    assert!(measure_all(&fx.main, &[], &[]).total() >= 3_000_000, "the skip must matter");
    let s = measure_all(&fx.main, &[], &[wt]);
    assert!(s.total() < 1_000_000, "{}", s.total());
}

#[test]
fn the_budget_marks_sizes_partial() {
    let fx = repo();
    let mut budget = Budget::new(Limits { max_entries: 10, max_time: Duration::from_secs(120) });
    let s = measure(&fx.main, &[], &[], &mut budget, &AtomicBool::new(false));
    assert!(s.partial);
    assert!(budget.exhausted());
}

#[test]
fn a_cancelled_measure_is_partial() {
    let fx = repo();
    let mut budget = Budget::new(Limits::default());
    let s = measure(&fx.main, &[], &[], &mut budget, &AtomicBool::new(true));
    assert!(s.partial);
}

#[cfg(unix)]
#[test]
fn deleting_a_cache_keeps_code_and_outside() {
    let fx = repo();
    let wt = fx.merged("a");
    let t = fx.with_target(&wt);
    let n = delete(&wt, "target").expect("delete");
    assert!(n >= 3_000_000, "{n}");
    assert!(std::fs::symlink_metadata(&t).is_err(), "target must be gone");
    assert!(wt.join("README.md").is_file());
    assert!(wt.join("src/lib.rs").is_file());
    assert_outside_intact(&fx);
}

#[test]
fn deleting_a_nested_cache_keeps_its_parent() {
    let fx = repo();
    let wt = fx.merged("a");
    write(&wt.join("web/package.json"), "{}\n");
    write(&wt.join("web/node_modules/a.js"), "x\n");
    delete(&wt, "web/node_modules").expect("delete");
    assert!(!wt.join("web/node_modules").exists());
    assert!(wt.join("web/package.json").is_file());
}

#[test]
fn an_incomplete_check_refuses_the_delete() {
    let fx = repo();
    let wt = fx.merged("a");
    let t = fx.with_target(&wt);
    let mut budget = Budget::new(Limits { max_entries: 1, max_time: Duration::from_secs(120) });
    assert_eq!(
        delete_dir_inside(&wt, "target", &mut budget),
        Err("'target' could not be checked completely, left alone".to_string())
    );
    assert!(t.join("a").is_file());
}

#[test]
fn an_expired_budget_is_partial_from_the_start() {
    let fx = repo();
    let mut budget = Budget::new(Limits { max_entries: 4_000_000, max_time: Duration::ZERO });
    let s = measure(&fx.main, &[], &[], &mut budget, &AtomicBool::new(false));
    assert!(s.partial);
    assert_eq!(s.total(), 0, "{s:?}");
}

#[cfg(unix)]
#[test]
fn a_symlinked_cache_is_left_alone() {
    let fx = repo();
    let wt = fx.merged("a");
    std::os::unix::fs::symlink(&fx.outside, wt.join("target")).unwrap();
    assert_eq!(delete(&wt, "target"), Err("'target' is a link, left alone".to_string()));
    assert_outside_intact(&fx);
    assert!(std::fs::symlink_metadata(wt.join("target")).unwrap().file_type().is_symlink());
}

#[cfg(unix)]
#[test]
fn a_cache_under_a_symlinked_parent_is_left_alone() {
    let fx = repo();
    let wt = fx.merged("a");
    write(&fx.outside.join("node_modules/x"), "x\n");
    std::os::unix::fs::symlink(&fx.outside, wt.join("web")).unwrap();
    assert_eq!(delete(&wt, "web/node_modules"), Err("'web/node_modules' is a link, left alone".to_string()));
    assert!(fx.outside.join("node_modules/x").is_file());
    assert_outside_intact(&fx);
}

#[test]
fn escapes_and_non_caches_are_refused() {
    let fx = repo();
    let wt = fx.merged("a");
    for rel in ["../x", "/etc", "", "../outside/target", "a/../target", "./target", "target/", "web//node_modules", "a\\target"] {
        assert_eq!(delete(&wt, rel), Err(format!("'{rel}' is outside the worktree")), "{rel}");
    }
    assert_eq!(delete(&wt, "src"), Err("'src' is not a build cache".to_string()));
    write(&wt.join("target"), "a file\n");
    assert_eq!(delete(&wt, "target"), Err("'target' is not a folder".to_string()));
    assert!(wt.join("target").is_file());
    assert_eq!(delete(&wt, "node_modules"), Err("'node_modules' is not a folder".to_string()));
    assert!(wt.join("src/lib.rs").is_file());
    assert_outside_intact(&fx);
}

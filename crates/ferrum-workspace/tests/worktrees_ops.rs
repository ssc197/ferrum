//! The JSON request both hosts handle, against real temporary repositories.
mod worktrees_fixture;

use ferrum_workspace::disk_usage::{Limits, human_bytes};
use ferrum_workspace::git::worktrees::actions::Expect;
use ferrum_workspace::git::worktrees::ops::*;
use ferrum_workspace::git::worktrees::{Badge, NOTE_NOT_JUDGED, Row};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use worktrees_fixture::{Fixture, isolated, repo};

fn env(fx: &Fixture, own: Option<&Path>) -> Env {
    Env { repo: fx.main.clone(), trusted: false, own_folder: own.map(Path::to_path_buf), codex_home: None, limits: Limits::default() }
}

fn run(fx: &Fixture, own: Option<&Path>, req: Request, cancel: &AtomicBool) -> Response {
    isolated(fx, || handle(&env(fx, own), req, cancel))
}

fn scanned(fx: &Fixture, sizes: SizeWhat) -> ScanResult {
    match run(fx, None, Request::Scan { protect: vec![], sizes, light: false }, &AtomicBool::new(false)) {
        Response::Scanned(s) => s,
        other => panic!("{other:?}"),
    }
}

fn row<'a>(s: &'a ScanResult, p: &Path) -> &'a Row {
    s.rows.iter().find(|r| r.path == p).unwrap()
}

fn p(s: &str) -> PathBuf {
    PathBuf::from(s)
}

fn expect_of(r: &Row) -> Expect {
    Expect::from_row(r, None)
}

#[test]
fn requests_and_responses_round_trip_as_json() {
    let fx = repo();
    let wt = fx.merged("m");
    let s = scanned(&fx, SizeWhat::All);
    let want = expect_of(row(&s, &wt));
    let reqs = vec![
        Request::Scan { protect: vec![p("/a")], sizes: SizeWhat::Changed { known: BTreeMap::from([(p("/a"), Some(3)), (p("/b"), None)]), also: vec![p("/c")] }, light: false },
        Request::Scan { protect: vec![], sizes: SizeWhat::Only { paths: vec![p("/x")] }, light: true },
        Request::CleanSafe { protect: vec![p("/a")], want: vec![want.clone()] },
        Request::DeleteCaches { protect: vec![], want: want.clone() },
        Request::Delete { protect: vec![], want },
        Request::Prune { paths: vec![p("/gone")] },
        Request::Unlock { protect: vec![], path: p("/w"), reason: "pid 7".into(), allow_unknown: true },
    ];
    for r in reqs {
        let j = r.to_json();
        assert_eq!(Request::from_json(&j).unwrap(), r, "{j}");
        assert_eq!(r.is_scan(), matches!(r, Request::Scan { .. }));
    }
    assert!(Request::Unlock { protect: vec![], path: p("/w"), reason: "pid 7".into(), allow_unknown: true }.to_json().contains("\"allowUnknown\":true"));
    let resp = Response::Scanned(s.clone());
    assert!(!s.sizes.is_empty());
    assert_eq!(Response::from_json(&resp.to_json()).unwrap(), resp);
    let done = Response::Done { message: "m".into(), removed: vec![], failed: vec![(p("/a"), "r".into())], freed: 7 };
    assert_eq!(Response::from_json(&done.to_json()).unwrap(), done);
    let f = Response::Failed { message: "x".into() };
    assert_eq!(Response::from_json(&f.to_json()).unwrap(), f);
}

#[test]
fn size_what_merges() {
    use SizeWhat::*;
    let (a, b) = (p("/a"), p("/b"));
    assert_eq!(Only { paths: vec![a.clone()] }.merge(Only { paths: vec![b.clone(), a.clone()] }), Only { paths: vec![a.clone(), b.clone()] });
    assert_eq!(Only { paths: vec![a.clone()] }.merge(Agent), Agent);
    assert_eq!(Agent.merge(All), All);
    assert_eq!(All.merge(None), All);
    let x = Only { paths: vec![a.clone()] };
    assert_eq!(None.merge(x.clone()), x);
    let c = p("/c");
    let k = |v: &[(&PathBuf, u64)], also: &[&PathBuf]| Changed {
        known: v.iter().map(|(p, n)| ((*p).clone(), Some(*n))).collect(),
        also: also.iter().map(|p| (*p).clone()).collect(),
    };
    assert_eq!(k(&[(&a, 1), (&b, 2)], &[&a]).merge(k(&[(&a, 1), (&b, 3)], &[&c, &a])), k(&[(&a, 1)], &[&a, &c]));
    assert_eq!(Only { paths: vec![a.clone()] }.merge(k(&[(&a, 1), (&b, 2)], &[])), k(&[(&b, 2)], &[&a]));
    assert_eq!(k(&[(&a, 1), (&b, 2)], &[&c]).merge(Only { paths: vec![a.clone()] }), k(&[(&b, 2)], &[&a, &c]));
}

#[test]
fn scan_agent_sizes_only_agent_rows() {
    let fx = repo();
    let m = fx.merged("m");
    fx.add_outside("u", "feature");
    let s = scanned(&fx, SizeWhat::Agent);
    assert_eq!(s.sizes.keys().collect::<Vec<_>>(), vec![&m]);
    assert!(s.sizes[&m].total() > 0);
    assert!(row(&s, &m).last_activity_ms.is_some());
}

#[test]
fn changed_sizes_new_and_restamped_agent_rows() {
    let fx = repo();
    let a = fx.merged("a");
    let b = fx.merged("b");
    let first = scanned(&fx, SizeWhat::None);
    let (sa, sb) = (row(&first, &a).stamp_ms, row(&first, &b).stamp_ms);
    assert!(first.sizes.is_empty());
    std::thread::sleep(std::time::Duration::from_millis(1100));
    fx.commit(&a, "src/more.rs", "pub fn h() {}\n", "more");
    let s = scanned(&fx, SizeWhat::Changed { known: BTreeMap::from([(a.clone(), sa), (b.clone(), sb)]), also: vec![] });
    assert_eq!(s.sizes.keys().collect::<Vec<_>>(), vec![&a]);
    let new_a = row(&s, &a).stamp_ms;
    let s = scanned(&fx, SizeWhat::Changed { known: BTreeMap::from([(a.clone(), new_a)]), also: vec![] });
    assert_eq!(s.sizes.keys().collect::<Vec<_>>(), vec![&b]);
}

#[test]
fn own_folder_is_protected_without_being_asked() {
    let fx = repo();
    let wt = fx.merged("m");
    let s = scanned(&fx, SizeWhat::None);
    let want = expect_of(row(&s, &wt));
    match run(&fx, Some(&wt), Request::Delete { protect: vec![], want }, &AtomicBool::new(false)) {
        Response::Failed { message } => assert!(message.ends_with("never deleted."), "{message}"),
        other => panic!("{other:?}"),
    }
    assert!(wt.exists());
}

#[test]
fn clean_message_names_space_and_branches() {
    let fx = repo();
    let wt = fx.merged("m");
    fx.with_target(&wt);
    let s = scanned(&fx, SizeWhat::None);
    let r = row(&s, &wt);
    assert_eq!(r.badge, Badge::Safe);
    let oid7 = r.head.clone().unwrap()[..7].to_string();
    match run(&fx, None, Request::CleanSafe { protect: vec![], want: vec![expect_of(r)] }, &AtomicBool::new(false)) {
        Response::Done { message, removed, failed, freed } => {
            assert_eq!(message, format!("Removed 1 worktree, freed {}. Deleted branches: claude/m (was {oid7}).", human_bytes(freed)));
            assert_eq!(removed.len(), 1);
            assert!(failed.is_empty() && freed > 0);
        }
        other => panic!("{other:?}"),
    }
    assert!(!wt.exists());
}

#[test]
fn a_cancelled_scan_lists_rows_without_sizes() {
    let fx = repo();
    fx.merged("m");
    fx.add_outside("u", "feature");
    let cancel = AtomicBool::new(false);
    cancel.store(true, Ordering::Relaxed);
    match run(&fx, None, Request::Scan { protect: vec![], sizes: SizeWhat::All, light: false }, &cancel) {
        Response::Scanned(s) => {
            assert_eq!(s.rows.len(), 3);
            assert!(s.sizes.is_empty());
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn unknown_json_is_an_error_not_a_panic() {
    assert!(Request::from_json("{\"op\":\"format\"}").is_err());
    assert!(Request::from_json("nonsense").is_err());
    assert!(Response::from_json("{}").is_err());
}

#[cfg(unix)]
#[test]
fn a_non_utf8_path_is_refused_not_converted() {
    use std::os::unix::ffi::OsStringExt;
    let bad = PathBuf::from(std::ffi::OsString::from_vec(b"/tmp/\xff".to_vec()));
    let j = Request::Unlock { protect: vec![], path: bad, reason: String::new(), allow_unknown: true }.to_json();
    assert!(Request::from_json(&j).is_err());
}

#[cfg(unix)]
#[test]
fn prune_and_unlock_messages() {
    let fx = repo();
    match run(&fx, None, Request::Prune { paths: vec![] }, &AtomicBool::new(false)) {
        Response::Done { message, .. } => assert_eq!(message, "Nothing to prune."),
        other => panic!("{other:?}"),
    }
    let wt = fx.merged("m");
    let (dead, pid) = fx.dead_locked("d");
    match run(&fx, None, Request::Unlock { protect: vec![], path: wt.clone(), reason: String::new(), allow_unknown: false }, &AtomicBool::new(false)) {
        Response::Failed { message } => assert_eq!(message, "'m' is not locked."),
        other => panic!("{other:?}"),
    }
    match run(&fx, None, Request::Unlock { protect: vec![], path: dead, reason: format!("claude agent pid {pid}"), allow_unknown: false }, &AtomicBool::new(false)) {
        Response::Done { message, .. } => assert_eq!(message, "Unlocked 'd'."),
        other => panic!("{other:?}"),
    }
}

#[test]
fn delete_caches_message() {
    let fx = repo();
    let wt = fx.merged("m");
    fx.with_target(&wt);
    let s = scanned(&fx, SizeWhat::None);
    match run(&fx, None, Request::DeleteCaches { protect: vec![], want: expect_of(row(&s, &wt)) }, &AtomicBool::new(false)) {
        Response::Done { message, freed, .. } => assert_eq!(message, format!("Deleted build caches of 'm', freed {}.", human_bytes(freed))),
        other => panic!("{other:?}"),
    }
    assert!(wt.exists());
}

#[test]
fn delete_caches_of_empty_files_is_done_with_zero_freed() {
    let fx = repo();
    let wt = fx.merged("m");
    let target = wt.join("target");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("empty"), "").unwrap();
    let s = scanned(&fx, SizeWhat::None);
    match run(&fx, None, Request::DeleteCaches { protect: vec![], want: expect_of(row(&s, &wt)) }, &AtomicBool::new(false)) {
        Response::Done { message, freed, .. } => {
            assert_eq!(freed, 0);
            assert_eq!(message, "Deleted build caches of 'm', freed 0 B.");
        }
        other => panic!("{other:?}"),
    }
    assert!(!target.exists());
}

#[test]
fn delete_caches_with_nothing_to_delete_is_failed() {
    let fx = repo();
    let wt = fx.merged("m");
    let s = scanned(&fx, SizeWhat::None);
    match run(&fx, None, Request::DeleteCaches { protect: vec![], want: expect_of(row(&s, &wt)) }, &AtomicBool::new(false)) {
        Response::Failed { message } => assert_eq!(message, "'m' has no build caches to delete."),
        other => panic!("{other:?}"),
    }
}

#[test]
fn also_paths_are_measured_whatever_the_creator() {
    let fx = repo();
    let m = fx.merged("m");
    let u = fx.add_outside("u", "feature");
    let s = scanned(&fx, SizeWhat::Changed { known: BTreeMap::new(), also: vec![u.clone()] });
    let mut got: Vec<_> = s.sizes.keys().cloned().collect();
    got.sort();
    let mut want = vec![m, u];
    want.sort();
    assert_eq!(got, want);
}

/// A light scan lists and sizes, and judges no row.
#[test]
fn a_light_scan_judges_nothing_and_still_sizes_agent_rows() {
    let fx = repo();
    let dirty = fx.dirty("d");
    let unmerged = fx.unmerged("u");
    let gone = fx.merged("g");
    std::fs::remove_dir_all(&gone).unwrap();
    let s = match run(&fx, None, Request::Scan { protect: vec![], sizes: SizeWhat::Agent, light: true }, &AtomicBool::new(false)) {
        Response::Scanned(s) => s,
        other => panic!("{other:?}"),
    };
    assert!(s.light);
    assert_eq!(s.judged, 0);
    assert_eq!(s.rows.len(), 4);
    for p in [&dirty, &unmerged] {
        let r = row(&s, p);
        assert_eq!((r.badge, r.note.as_deref()), (Badge::NotChecked, Some(NOTE_NOT_JUDGED)), "{r:?}");
        assert!(r.lost.is_empty() && r.changes.is_empty() && r.bases.is_empty() && r.holders.is_empty(), "{r:?}");
        assert!(r.stamp_ms.is_some(), "{r:?}");
        assert!(s.sizes.contains_key(p.as_path()), "agent rows are sized: {:?}", s.sizes.keys());
    }
    let g = row(&s, &gone);
    assert_eq!((g.badge, g.note.as_deref()), (Badge::Missing, Some(NOTE_NOT_JUDGED)));
    assert!(ferrum_workspace::git::worktrees::prune_blocker(g).is_some_and(|b| b.contains("not checked yet")), "Prune waits for a full scan");
    // A full scan judges every row.
    let full = scanned(&fx, SizeWhat::None);
    assert!(!full.light);
    assert_eq!(full.judged, 4);
    assert_eq!(row(&full, &dirty).badge, Badge::HasWork);
    // A request without `light` is a full scan.
    assert_eq!(
        Request::from_json(r#"{"op":"scan","protect":[],"sizes":{"kind":"none"}}"#).unwrap(),
        Request::Scan { protect: vec![], sizes: SizeWhat::None, light: false }
    );
}

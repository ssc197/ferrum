use ferrum_workspace::git::worktrees::*;
use std::path::{Path, PathBuf};

fn e(path: &str, head: &str, branch: Option<&str>) -> ListEntry {
    ListEntry {
        path: PathBuf::from(path),
        head: Some(head.into()),
        branch: branch.map(Into::into),
        bare: false,
        detached: false,
        locked: None,
        prunable: None,
    }
}

fn expected(reason: &str) -> Vec<ListEntry> {
    let mut v = vec![
        e("/r/main", "aaa1", Some("main")),
        e("/r/wt", "bbb2", Some("feature")),
        e("/r/det", "ccc3", None),
        ListEntry { path: "/r/bare".into(), head: None, branch: None, bare: true, detached: false, locked: None, prunable: None },
        e("/r/lock0", "ddd4", Some("l0")),
        e("/r/lock1", "eee5", Some("l1")),
        e("/r/gone", "fff6", Some("gone")),
    ];
    v[2].detached = true;
    v[4].locked = Some(String::new());
    v[5].locked = Some(reason.into());
    v[6].prunable = Some("gitdir file points to non-existent location".into());
    v
}

#[test]
fn parses_the_nul_format() {
    let out = b"worktree /r/main\0HEAD aaa1\0branch refs/heads/main\0\0\
worktree /r/wt\0HEAD bbb2\0branch refs/heads/feature\0\0\
worktree /r/det\0HEAD ccc3\0detached\0\0\
worktree /r/bare\0bare\0\0\
worktree /r/lock0\0HEAD ddd4\0branch refs/heads/l0\0locked\0\0\
worktree /r/lock1\0HEAD eee5\0branch refs/heads/l1\0locked claude agent pid 4121\0\0\
worktree /r/gone\0HEAD fff6\0branch refs/heads/gone\0prunable gitdir file points to non-existent location\0\0";
    assert_eq!(parse_list(out, true), expected("claude agent pid 4121"));
}

#[test]
fn parses_the_newline_format() {
    let out = "worktree /r/main\nHEAD aaa1\nbranch refs/heads/main\n\n\
worktree /r/wt\nHEAD bbb2\nbranch refs/heads/feature\n\n\
worktree /r/det\nHEAD ccc3\ndetached\n\n\
worktree /r/bare\nbare\n\n\
worktree /r/lock0\nHEAD ddd4\nbranch refs/heads/l0\nlocked\n\n\
worktree /r/lock1\nHEAD eee5\nbranch refs/heads/l1\nlocked \"two\\nlines\"\n\n\
worktree /r/gone\nHEAD fff6\nbranch refs/heads/gone\nprunable gitdir file points to non-existent location\n";
    assert_eq!(parse_list(out.as_bytes(), false), expected("two\nlines"));
}

#[test]
fn lock_reasons_name_pids() {
    for (r, p) in [
        ("claude agent pid 4121", Some(4121)),
        ("pid=77", Some(77)),
        ("PID: 9", Some(9)),
        ("pid:8", Some(8)),
        ("pid#5", Some(5)),
        ("agent (123)", Some(123)),
        ("555", Some(555)),
        ("locked by hand", None),
        ("pid 0", None),
        ("pid 99999999999", None),
        ("", None),
    ] {
        assert_eq!(lock_pid(r), p, "{r:?}");
    }
}

#[test]
fn creators_from_path_then_branch() {
    let ch = Path::new("/h/.codex");
    let c = |p: &str, b: Option<&str>, m: bool| infer_creator(Path::new(p), b, m, Some(ch));
    assert_eq!(c("/r/.claude/worktrees/x", None, false), Creator::ClaudeCode);
    assert_eq!(c("/h/.codex/worktrees/a/r", None, false), Creator::Codex);
    assert_eq!(c("/tmp/x", Some("claude/fix"), false), Creator::ClaudeCode);
    assert_eq!(c("/tmp/x", Some("codex/y"), false), Creator::Codex);
    assert_eq!(c("/tmp/x", Some("feature"), false), Creator::User);
    assert_eq!(c("/r/.claude/worktrees/x", None, true), Creator::Main);
}

#[test]
fn cache_names() {
    assert!(is_cache_name("target") && is_cache_name("node_modules") && is_cache_name(".venv"));
    assert!(!is_cache_name("src") && !is_cache_name("Target"));
    assert_eq!(CACHE_DIR_NAMES.len(), 23);
}

#[cfg(unix)]
#[test]
fn worktree_paths_are_lossless() {
    use std::os::unix::ffi::OsStrExt;
    let nul = b"worktree /r/caf\xe9\0HEAD aaa1\0branch refs/heads/main\0\0";
    assert_eq!(parse_list(nul, true)[0].path.as_os_str().as_bytes(), b"/r/caf\xe9");
    let quoted = b"worktree \"/r/caf\\351\"\nHEAD aaa1\nbranch refs/heads/main\n\n";
    assert_eq!(parse_list(quoted, false)[0].path.as_os_str().as_bytes(), b"/r/caf\xe9");
}

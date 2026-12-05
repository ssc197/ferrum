//! The call log: lines, query values elided, rotation, clearing.

use ferrum_vault::log::{format_line, format_utc, log_path, CallLog, LogEntry};

fn entry(i: usize) -> LogEntry {
    LogEntry {
        at: format_utc(1_764_599_527 + i as u64),
        connection: "loremapi/catalog/stage".into(),
        method: "GET".into(),
        path: format!("/api/public/v2/prompts?limit=…&page=…&i={i}"),
        status: Some(200),
        outcome: "ok".into(),
        ms: Some(182),
        bytes: Some(4198),
        masked: 0,
        who: "Claude Code · chat \"Migrate prompts\"".into(),
        why: "read (allowed by rule)".into(),
    }
}

#[test]
fn utc_format() {
    assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
    assert_eq!(format_utc(1_764_599_527), "2025-12-01T14:32:07Z");
    assert_eq!(format_utc(951_782_400), "2000-02-29T00:00:00Z");
    assert_eq!(format_utc(4_107_542_399), "2100-02-28T23:59:59Z");
}

#[test]
fn query_values_are_elided() {
    assert_eq!(log_path("/a/b", false), "/a/b");
    assert_eq!(log_path("/a?limit=5&page=2&x", false), "/a?limit=…&page=…&x");
    assert_eq!(log_path("/a?limit=5&page=2", true), "/a?limit=5&page=2");
    assert_eq!(log_path("/a?q=s%20k", false), "/a?q=…");
}

#[test]
fn a_line_as_the_tab_shows_it() {
    let line = format_line(&entry(0));
    assert!(line.starts_with("2025-12-01 14:32:07  loremapi/catalog/stage  GET   /api/public/v2/prompts?"), "{line}");
    assert!(line.contains("  200  182 ms  4.1 KiB  Claude Code"), "{line}");
    let mut denied = entry(0);
    denied.status = None;
    denied.outcome = "denied".into();
    denied.ms = None;
    denied.bytes = None;
    let line = format_line(&denied);
    assert!(line.contains("  —    denied  "), "{line}");
}

#[test]
fn append_read_rotate_clear() {
    let dir = tempfile::tempdir().unwrap();
    let log = CallLog::with_max_bytes(dir.path().join("log"), 4096);
    for i in 0..100 {
        log.append("loremapi", &entry(i)).unwrap();
    }
    let all = log.read("loremapi").unwrap();
    // Two files at most: the current and one older.
    assert!(all.len() < 100 && all.len() > 10, "{}", all.len());
    assert_eq!(all.last().unwrap(), &entry(99));
    let names: Vec<String> = std::fs::read_dir(dir.path().join("log"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
    for f in std::fs::read_dir(dir.path().join("log")).unwrap() {
        assert!(f.unwrap().metadata().unwrap().len() <= 4096);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let m = std::fs::metadata(log.path("loremapi").unwrap()).unwrap();
        assert_eq!(m.permissions().mode() & 0o777, 0o600);
        let d = std::fs::metadata(dir.path().join("log")).unwrap();
        assert_eq!(d.permissions().mode() & 0o777, 0o700);
    }
    // Another template has its own file.
    log.append("stripe", &entry(1)).unwrap();
    assert_eq!(log.read("stripe").unwrap().len(), 1);
    log.clear("loremapi").unwrap();
    assert!(log.read("loremapi").unwrap().is_empty());
    assert_eq!(log.read("stripe").unwrap().len(), 1);
}

#[test]
fn template_names_cannot_leave_the_directory() {
    let dir = tempfile::tempdir().unwrap();
    let log = CallLog::new(dir.path().join("log"));
    for bad in ["../x", "a/b", "", "A", "x\\y", "."] {
        assert!(log.append(bad, &entry(0)).is_err(), "{bad}");
    }
}

/// A log directory swapped for a symbolic link to another
/// directory is refused, never followed: append writes nothing there, Clear Log removes
/// nothing there, and reading shows nothing from there.
#[cfg(unix)]
#[test]
fn a_log_directory_that_is_a_link_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let elsewhere = d.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let line = format!("{}\n", serde_json::to_string(&entry(1)).unwrap());
    for f in ["catalogs.jsonl", "catalogs.old.jsonl"] {
        std::fs::write(elsewhere.join(f), &line).unwrap();
    }
    let dir = d.path().join("log");
    std::os::unix::fs::symlink(&elsewhere, &dir).unwrap();
    let log = CallLog::new(dir);
    assert!(log.append("catalogs", &entry(2)).is_err(), "append through the link");
    assert_eq!(std::fs::read_to_string(elsewhere.join("catalogs.jsonl")).unwrap(), line, "nothing written there");
    assert!(log.read("catalogs").is_err(), "read through the link");
    assert!(log.clear("catalogs").is_err(), "clear through the link");
    for f in ["catalogs.jsonl", "catalogs.old.jsonl"] {
        assert!(elsewhere.join(f).exists(), "{f} removed through the link");
    }
}

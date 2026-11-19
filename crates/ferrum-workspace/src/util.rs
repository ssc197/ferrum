//! Small shared helpers.

use std::cmp::Ordering;

fn take_digits(it: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
    let mut s = String::new();
    while let Some(&c) = it.peek() {
        if c.is_ascii_digit() {
            s.push(c);
            it.next();
        } else {
            break;
        }
    }
    s
}

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// Case-insensitive natural ordering (`file2` < `file10`), with a
/// case-sensitive tie-break so the order is total and deterministic.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => break,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                if x.is_ascii_digit() && y.is_ascii_digit() {
                    let na = take_digits(&mut ai);
                    let nb = take_digits(&mut bi);
                    let ta = na.trim_start_matches('0');
                    let tb = nb.trim_start_matches('0');
                    let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                    if ord != Ordering::Equal {
                        return ord;
                    }
                } else {
                    let (lx, ly) = (lower(x), lower(y));
                    if lx != ly {
                        return lx.cmp(&ly);
                    }
                    ai.next();
                    bi.next();
                }
            }
        }
    }
    a.cmp(b)
}

static TMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn unique_tmp_path(target: &std::path::Path) -> std::path::PathBuf {
    let n = TMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let mut name = std::ffi::OsString::from(".");
    name.push(target.file_name().unwrap_or_default());
    name.push(format!(".{}.{n}.{nanos}.tmp", std::process::id()));
    target.with_file_name(name)
}

/// Write `bytes` to `path` via a uniquely named temp file + fsync + rename
/// (creating parent dirs). Concurrent writers never share a temp file (it is
/// opened with `create_new`, so a pre-planted file or symlink is never
/// followed), the permissions of an existing file are preserved, and the temp
/// file is removed on failure. If `path` is itself a symlink the link target
/// is replaced, so the link survives. Last writer wins; readers see either the
/// old or the new complete content. On Windows the replace is `ReplaceFileW`
/// (the target keeps its ACL and attributes) with a short retry while another
/// program holds the file open (`ferrum_platform::fsx::replace`).
pub fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let resolved;
    let path = if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        resolved.as_path()
    } else {
        path
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Windows: ReplaceFileW carries the target's attributes over; copying a read-only
    // attribute onto the temp file would only make the replace fail.
    let perms = std::fs::metadata(path).ok().map(|m| m.permissions()).filter(|_| cfg!(unix));
    let mut attempt = 0;
    let (tmp, mut file) = loop {
        let tmp = unique_tmp_path(path);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 8 => attempt += 1,
            Err(e) => return Err(e),
        }
    };
    let result = (|| {
        file.write_all(bytes)?;
        if let Some(p) = perms {
            file.set_permissions(p)?;
        }
        file.sync_all()?;
        drop(file);
        ferrum_platform::fsx::replace(&tmp, path).map_err(ferrum_platform::fsx::ReplaceError::into_io)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    } else if let Some(parent) = path.parent()
        && let Ok(d) = std::fs::File::open(parent)
    {
        let _ = d.sync_all();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural() {
        let mut v = vec!["file10", "File2", "file1", "b", "A", "file02"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, vec!["A", "b", "file1", "File2", "file02", "file10"]);
    }

    #[test]
    fn write_atomic_concurrent_writers_never_corrupt() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("state.json");
        for _ in 0..30 {
            let hs: Vec<_> = (0..4)
                .map(|i| {
                    let p = p.clone();
                    std::thread::spawn(move || {
                        let body = format!("{{\"v\":\"{}\"}}", "x".repeat(100_000 * (i + 1)));
                        write_atomic(&p, body.as_bytes())
                    })
                })
                .collect();
            for h in hs {
                h.join().unwrap().expect("concurrent write must succeed");
            }
            let t = std::fs::read_to_string(&p).unwrap();
            assert!(serde_json::from_str::<serde_json::Value>(&t).is_ok(), "corrupt result");
        }
        // No temp files left behind.
        let left: Vec<_> = std::fs::read_dir(d.path()).unwrap().flatten().collect();
        assert_eq!(left.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_preserves_mode_and_ignores_planted_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("f.txt");
        std::fs::write(&p, "old").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o640)).unwrap();
        write_atomic(&p, b"new").unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o640);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "new");

        // Old deterministic temp name planted as a symlink to a victim file.
        let victim = d.path().join("victim");
        std::fs::write(&victim, "keep").unwrap();
        std::os::unix::fs::symlink(&victim, d.path().join(format!("f.txt.tmp{}", std::process::id()))).unwrap();
        std::os::unix::fs::symlink(&victim, d.path().join(format!(".f.txt.tmp{}", std::process::id()))).unwrap();
        write_atomic(&p, b"newer").unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");

        // A symlinked target keeps being a symlink.
        let link = d.path().join("link.txt");
        std::os::unix::fs::symlink(&p, &link).unwrap();
        write_atomic(&link, b"via link").unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "via link");
    }
}

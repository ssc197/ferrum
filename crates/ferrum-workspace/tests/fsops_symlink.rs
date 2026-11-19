//! Links at the `fsops` level (its own test binary: it points the trash at a temporary
//! directory through `XDG_DATA_HOME`, which is process-wide).

#[cfg(unix)]
#[test]
fn create_overwrite_never_writes_through_a_symlink_and_trashes_the_old_entry() {
    use ferrum_workspace::fsops::{Applied, ResourceOp, apply};
    use std::fs;
    let d = tempfile::tempdir().unwrap();
    let base = d.path().canonicalize().unwrap();
    let xdg = base.join("xdg");
    fs::create_dir_all(&xdg).unwrap();
    // SAFETY: the only test in this binary; nothing else reads the environment concurrently.
    unsafe { std::env::set_var("XDG_DATA_HOME", &xdg) };
    let ws = base.join("ws");
    let outside = base.join("outside");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("victim.txt"), "precious").unwrap();
    std::os::unix::fs::symlink(outside.join("victim.txt"), ws.join("link")).unwrap();
    let roots = vec![ws.clone()];
    let r = apply(&ResourceOp::Create { path: ws.join("link"), overwrite: true, ignore_if_exists: false }, &roots);
    assert_eq!(fs::read_to_string(outside.join("victim.txt")).unwrap(), "precious", "{r:?}");
    assert_eq!(r, Ok(Applied::Created(ws.join("link"))));
    let md = fs::symlink_metadata(ws.join("link")).unwrap();
    assert!(md.is_file() && md.len() == 0, "the link was replaced by a new, empty, regular file");
    assert!(fs::symlink_metadata(xdg.join("Trash/files/link")).is_ok(), "the overwritten link went to the trash");
    // An overwritten regular file goes to the trash too (recoverable), not truncated in place.
    fs::write(ws.join("old.txt"), "old content").unwrap();
    let r = apply(&ResourceOp::Create { path: ws.join("old.txt"), overwrite: true, ignore_if_exists: false }, &roots);
    assert_eq!(r, Ok(Applied::Created(ws.join("old.txt"))));
    assert_eq!(fs::read_to_string(ws.join("old.txt")).unwrap(), "");
    assert_eq!(fs::read_to_string(xdg.join("Trash/files/old.txt")).unwrap(), "old content");
}

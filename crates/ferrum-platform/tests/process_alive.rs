//! `pid_alive` and `pids_with_cwd_under`.

use ferrum_platform::process::pid_alive;
use std::process::{Child, Command};

/// Kills and reaps the child on drop, so a failing test leaves nothing behind.
struct Kill(Child);

impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn quick_exit() -> Command {
    #[cfg(windows)]
    {
        let mut c = Command::new("cmd");
        c.args(["/c", "exit 0"]);
        c
    }
    #[cfg(not(windows))]
    {
        Command::new("true")
    }
}

#[test]
fn this_process_is_alive() {
    assert_eq!(pid_alive(std::process::id()), Some(true));
}

#[test]
fn a_reaped_child_is_gone() {
    let mut child = quick_exit().spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    assert_eq!(pid_alive(pid), Some(false));
}

#[test]
fn pid_zero_is_unknown() {
    assert_eq!(pid_alive(0), None);
    assert_eq!(pid_alive(u32::MAX), None);
}

#[cfg(target_os = "linux")]
#[test]
fn an_unreaped_zombie_is_gone() {
    let mut guard = Kill(quick_exit().spawn().unwrap());
    let pid = guard.0.id();
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(pid_alive(pid), Some(false));
    guard.0.wait().unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn a_process_in_a_subfolder_holds_it() {
    use ferrum_platform::process::pids_with_cwd_under;
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let deep = root.join("a").join("b");
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::create_dir_all(root.join("other")).unwrap();
    let link = root.join("link");
    std::os::unix::fs::symlink(root.join("a"), &link).unwrap();

    let guard = Kill(Command::new("sleep").arg("30").current_dir(&deep).spawn().unwrap());
    let pid = guard.0.id();

    assert!(pids_with_cwd_under(&root.join("a"), usize::MAX).contains(&pid));
    assert!(pids_with_cwd_under(&link, usize::MAX).contains(&pid));
    assert!(!pids_with_cwd_under(&root.join("other"), usize::MAX).contains(&pid));
}

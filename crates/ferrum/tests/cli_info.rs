//! `ferrum --version` / `--help` print and exit 0 with no window, no display and no files
//! created; a start with no display or a missing window library ends with one clear line and a
//! non-zero exit code, never a panic.

use std::process::{Command, Output};

/// Run the binary in a temp HOME with no display variables at all.
fn run(args: &[&str], extra_env: &[(&str, &str)]) -> (Output, tempfile::TempDir) {
    let home = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join("xdg-config"))
        .env("XDG_STATE_HOME", home.path().join("xdg-state"))
        .env("XDG_DATA_HOME", home.path().join("xdg-data"))
        .env("FERRUM_CONFIG_DIR", home.path().join("cfg"))
        .env("FERRUM_STATE_DIR", home.path().join("state"));
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    // a hard timeout: a start that opens a window (all libraries present and a reachable display) must fail, not hang
    let mut child = cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    // drain both pipes while waiting, so a chatty child cannot stall on a full pipe
    fn drain(mut r: impl std::io::Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut v = Vec::new();
            let _ = r.read_to_end(&mut v);
            v
        })
    }
    let (so, se) = (drain(child.stdout.take().unwrap()), drain(child.stderr.take().unwrap()));
    let t0 = std::time::Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        if t0.elapsed() > std::time::Duration::from_secs(20) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("ferrum {args:?} did not exit within 20 s");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let out = Output { status, stdout: so.join().unwrap(), stderr: se.join().unwrap() };
    (out, home)
}

fn nothing_created(home: &tempfile::TempDir) -> bool {
    std::fs::read_dir(home.path()).unwrap().next().is_none()
}

#[test]
fn version_prints_the_version_and_exits_zero() {
    for flag in ["--version", "-V"] {
        let (out, home) = run(&[flag], &[]);
        assert_eq!(out.status.code(), Some(0), "{flag}: {}", String::from_utf8_lossy(&out.stderr));
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(text.lines().next(), Some(concat!("ferrum ", env!("CARGO_PKG_VERSION"))), "{flag}");
        assert!(nothing_created(&home), "{flag} created files");
        assert!(out.stderr.is_empty(), "{flag}: {}", String::from_utf8_lossy(&out.stderr));
    }
}

#[test]
fn help_prints_the_flags_and_exits_zero() {
    for flag in ["--help", "-h"] {
        let (out, home) = run(&[flag], &[]);
        assert_eq!(out.status.code(), Some(0), "{flag}: {}", String::from_utf8_lossy(&out.stderr));
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(text.lines().next(), Some("ferrum: a native code editor."), "{flag}");
        for want in ["--new-window", "--agent", "--ide", "--join", "--remote", "--version", "--help"] {
            assert!(text.contains(want), "{flag}: help lacks {want}: {text}");
        }
        for test_only in ["--script", "--screenshot", "--no-render"] {
            assert!(!text.contains(test_only), "{flag}: help names the test flag {test_only}");
        }
        assert!(nothing_created(&home), "{flag} created files");
    }
}

#[test]
fn a_start_with_no_display_is_one_clear_line_and_a_non_zero_exit() {
    let (out, home) = run(&[], &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.starts_with("ferrum: no display"), "{err}");
    assert_eq!(err.trim_end().lines().count(), 1, "one line: {err}");
    assert!(!err.contains("panicked"), "{err}");
    assert!(nothing_created(&home), "the check runs before anything is written");
}

/// With an X11 display named but a library missing (as on a machine without `libxkbcommon-x11`),
/// the start names the library and the package. Where every library exists this checks only that
/// the start does not panic before it reaches the (unreachable) display.
#[test]
fn an_x11_start_names_a_missing_library_and_never_panics() {
    let (out, _home) = run(&["--new-window"], &[("DISPLAY", ":9999")]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("panicked"), "{err}");
    assert_ne!(out.status.code(), Some(0), "{err}");
    if !ferrum_platform::display::loadable("libxkbcommon-x11.so.0") {
        assert!(err.contains("ferrum: cannot open a window"), "{err}");
        assert!(err.contains("libxkbcommon-x11.so.0") && err.contains("libxkbcommon-x11-0"), "{err}");
        assert_eq!(err.trim_end().lines().count(), 1, "one line: {err}");
    }
}

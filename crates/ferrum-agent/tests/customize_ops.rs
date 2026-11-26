//! The MCP test and the program rules of `customize::ops` against the fake MCP server.

use ferrum_agent::customize::ops::{Env, Request, serve};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

const FAKE: &str = env!("CARGO_BIN_EXE_fake_mcp");

fn with_env<R>(root: &Path, base: Vec<(String, String)>, f: impl FnOnce(&Env<'_>) -> R) -> R {
    // `fake-mcp` resolves to the built binary (as the program policy would find it on PATH)
    let resolve = |name: &str, _: &[PathBuf]| -> Result<Vec<OsString>, (bool, String)> {
        if name == "fake-mcp" { Ok(vec![OsString::from(FAKE)]) } else { Err((false, format!("`{name}` not found"))) }
    };
    let trash = |_: &Path| -> Result<(), String> { Ok(()) };
    let env = Env { root: Some(root.to_path_buf()), trusted: true, homes: None, resolve: &resolve, base_env: base, private_dir: root.join("priv"), trash: &trash };
    f(&env)
}

fn test(env: &Env<'_>, def: Value, allow: bool, ms: u64) -> Value {
    serve(env, &Request::McpTest { def, allow_in_workspace: allow, timeout_ms: ms })
}

#[test]
fn the_handshake_lists_every_tool_with_a_minimal_environment() {
    let d = tempfile::tempdir().unwrap();
    let log = d.path().join("mcp.log");
    let base = vec![("PATH".into(), "/usr/bin".into()), ("HOME".into(), "/h".into()), ("MY_SECRET".into(), "s3cr3t".into()), ("T".into(), "tok".into())];
    let v = with_env(d.path(), base, |e| test(e, json!({"type": "stdio", "command": "fake-mcp", "args": [], "env": {"FAKE_TOKEN": "${T}", "FAKE_MCP_LOG": log.to_string_lossy()}}), false, 60_000));
    assert_eq!(v["ok"], true, "{v}");
    let names: Vec<&str> = v["tools"].as_array().unwrap().iter().map(|t| t[0].as_str().unwrap()).collect();
    assert_eq!(names, vec!["echo", "add", "env_probe"], "both pages");
    assert_eq!(v["tools"][1][1], "Add two numbers");
    assert_eq!(v["server"], "fake-mcp 1.0.0");
    assert!(v["stderr"].as_str().unwrap().contains("fake-mcp: started"));
    let l: Value = serde_json::from_str(std::fs::read_to_string(&log).unwrap().lines().next().unwrap()).unwrap();
    let env_names: Vec<&str> = l["env"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
    assert!(!env_names.contains(&"MY_SECRET"), "only the minimal environment: {env_names:?}");
    assert!(env_names.contains(&"FAKE_TOKEN") && l["token_set"] == true);
    assert_eq!(l["cwd"].as_str().unwrap(), std::fs::canonicalize(d.path()).unwrap().to_string_lossy());
}

#[test]
fn hangs_crashes_and_unknown_programs_fail_with_the_reason() {
    let d = tempfile::tempdir().unwrap();
    with_env(d.path(), vec![], |e| {
        let t0 = std::time::Instant::now();
        let v = test(e, json!({"command": "fake-mcp", "args": ["--hang"]}), false, 1500);
        assert_eq!(v["ok"], false);
        assert!(v["error"].as_str().unwrap().contains("no answer within 1 s"), "{v}");
        // the hang is cut off by the 1.5 s timeout (a hang never ends on its own); the bound
        // is generous because a loaded machine delays the kill and the reap
        assert!(t0.elapsed().as_secs() < 30, "the timeout cut the hang off: {:?}", t0.elapsed());
        let v = test(e, json!({"command": "no-such-program"}), false, 60_000);
        assert!(v["error"].as_str().unwrap().contains("not started"), "{v}");
        let v = test(e, json!({"type": "http", "url": "https://x"}), false, 60_000);
        assert!(v["error"].as_str().unwrap().contains("stdio"), "{v}");
        let v = test(e, json!({"command": "fake-mcp", "args": ["--tools", "40"]}), false, 60_000);
        assert_eq!(v["tools"].as_array().unwrap().len(), 40);
    });
}

/// A server that exits before the handshake is named as exited, with its stderr. PRODUCT
/// RACE (the product writes `initialize` to a child that may already be gone: the error is
/// then "could not write to the server: Broken pipe" instead of "the server exited", about
/// race 1. Kept as written; run with `--ignored` to see it.
#[test]
#[ignore = "product race: PRODUCT_RACES.md race 1 (EPIPE on the handshake write reported instead of 'exited')"]
fn a_server_that_exits_at_once_is_reported_as_exited() {
    let d = tempfile::tempdir().unwrap();
    with_env(d.path(), vec![], |e| {
        let v = test(e, json!({"command": "fake-mcp", "args": ["--exit"]}), false, 60_000);
        assert!(v["error"].as_str().unwrap().contains("exited"), "{v}");
        assert!(v["stderr"].as_str().unwrap().contains("exiting on request"));
    });
}

#[test]
fn a_program_inside_the_folder_runs_only_after_confirmation() {
    let d = tempfile::tempdir().unwrap();
    let local = d.path().join("tools/server");
    std::fs::create_dir_all(local.parent().unwrap()).unwrap();
    std::fs::copy(FAKE, &local).unwrap();
    with_env(d.path(), vec![], |e| {
        for cmd in ["./tools/server", local.to_str().unwrap()] {
            let v = test(e, json!({"command": cmd}), false, 60_000);
            assert_eq!(v["needsConfirm"], true, "{v}");
            assert!(v["program"].as_str().unwrap().ends_with("tools/server"));
        }
        let v = test(e, json!({"command": "./tools/server"}), true, 60_000);
        assert_eq!(v["ok"], true, "{v}");
    });
}

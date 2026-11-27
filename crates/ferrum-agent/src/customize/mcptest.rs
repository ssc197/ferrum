//! "Test" of an MCP server: start the stdio server the user clicked, perform the MCP
//! `initialize` handshake and `tools/list` (following `nextCursor`, at most 5 pages) within a
//! timeout, report the tools, stop it (its whole process group). Nothing is kept running.
//! The caller resolves the program by Ferrum's program policy and gives the environment
//! (minimal + the definition's env); see `ops::mcp_test`.

use serde_json::{Value, json};
use std::ffi::OsString;
use std::io::{BufRead, Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TestOutcome {
    pub ok: bool,
    /// (name, description) of every tool.
    pub tools: Vec<(String, String)>,
    /// `serverInfo` name and version.
    pub server: String,
    pub error: String,
    /// The last lines the server wrote to stderr (bounded).
    pub stderr: String,
    pub ms: u64,
}

impl TestOutcome {
    pub fn to_json(&self) -> Value {
        json!({"ok": self.ok, "tools": self.tools.iter().map(|(n, d)| json!([n, d])).collect::<Vec<_>>(), "server": self.server, "error": self.error, "stderr": self.stderr, "ms": self.ms})
    }
    pub fn from_json(v: &Value) -> TestOutcome {
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        TestOutcome {
            ok: v.get("ok").and_then(Value::as_bool).unwrap_or(false),
            tools: v.get("tools").and_then(Value::as_array).map(|a| a.iter().filter_map(|t| Some((t.get(0)?.as_str()?.to_string(), t.get(1)?.as_str().unwrap_or("").to_string()))).collect()).unwrap_or_default(),
            server: s("server"),
            error: s("error"),
            stderr: s("stderr"),
            ms: v.get("ms").and_then(Value::as_u64).unwrap_or(0),
        }
    }
    fn fail(e: impl Into<String>) -> TestOutcome {
        TestOutcome { error: e.into(), ..Default::default() }
    }
}

const MAX_LINE: usize = 4 << 20;
const PROTOCOL: &str = "2025-06-18";

/// Run the handshake against `launch` (program + its argv prefix) with `args`, in `cwd`,
/// with exactly `env` (nothing inherited; its PATH without relative, empty or in-folder
/// entries: the shared invocation of `ferrum_platform::cli`). `cwd` is the folder (the
/// agent starts its MCP servers there).
pub fn test_stdio(launch: &[OsString], args: &[String], env: &[(String, String)], cwd: &Path, timeout: Duration) -> TestOutcome {
    let started = Instant::now();
    let Some(program) = ferrum_platform::cli::Program::from_launch(launch) else { return TestOutcome::fail("no program") };
    let prog = program.exec.clone().into_os_string();
    let path = env.iter().rev().find(|(k, _)| k == "PATH").map(|(_, v)| OsString::from(v)).unwrap_or_default();
    let inv = ferrum_platform::cli::invocation(&program, args, ferrum_platform::cli::Cwd::Folder(cwd.to_path_buf()), &[cwd.to_path_buf()], Some(&path));
    let mut cmd = inv.command_env(true, env.iter().filter(|(k, _)| k != "PATH").map(|(k, v)| (k.as_str(), v.as_str())));
    cmd.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let (mut child, tree) = match ferrum_platform::process::spawn_contained(&mut cmd) {
        Ok(c) => c,
        Err(e) => return TestOutcome::fail(format!("could not start {}: {e}", Path::new(&prog).display())),
    };
    #[cfg(unix)]
    let pid = child.id();
    let kill = |child: &mut std::process::Child| {
        #[cfg(unix)]
        // SAFETY: kill(2) on the process group the child leads (created with process_group(0)).
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
        tree.kill();
        let _ = child.kill();
        let _ = child.wait();
    };
    let (Some(mut stdin), Some(stdout), Some(mut stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
        kill(&mut child);
        return TestOutcome::fail("no pipes");
    };
    let (tx, rx) = crossbeam_channel::bounded::<Result<String, String>>(64);
    std::thread::spawn(move || {
        let mut r = std::io::BufReader::new(stdout);
        loop {
            let mut buf = Vec::new();
            match (&mut r).take(MAX_LINE as u64 + 1).read_until(b'\n', &mut buf) {
                Ok(0) => {
                    let _ = tx.send(Err(EXITED.into()));
                    return;
                }
                Ok(_) if buf.len() > MAX_LINE => {
                    let _ = tx.send(Err("a line from the server is larger than 4 MiB".into()));
                    return;
                }
                Ok(_) => {
                    if tx.send(Ok(String::from_utf8_lossy(&buf).trim().to_string())).is_err() {
                        return;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e.to_string()));
                    return;
                }
            }
        }
    });
    let err_t = std::thread::spawn(move || {
        let mut tail: Vec<u8> = Vec::new();
        let mut b = [0u8; 4096];
        while let Ok(n) = stderr.read(&mut b) {
            if n == 0 {
                break;
            }
            tail.extend_from_slice(&b[..n]);
            if tail.len() > 8192 {
                tail.drain(..tail.len() - 4096);
            }
        }
        String::from_utf8_lossy(&tail).into_owned()
    });
    let deadline = started + timeout;
    let mut send = |v: Value| -> Result<(), String> { writeln!(stdin, "{v}").and_then(|_| stdin.flush()).map_err(|e| format!("{WRITE_FAILED}: {e}")) };
    // the answer to request `id`; notifications and server requests are skipped (a request
    // gets an error answer so the server does not wait)
    let wait = |id: u64, send: &mut dyn FnMut(Value) -> Result<(), String>| -> Result<Value, String> {
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(Ok(line)) => {
                    let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                    if v.get("id").and_then(Value::as_u64) == Some(id) && v.get("method").is_none() {
                        if let Some(e) = v.get("error") {
                            return Err(format!("the server answered with an error: {}", e.get("message").and_then(Value::as_str).unwrap_or("")));
                        }
                        return Ok(v.get("result").cloned().unwrap_or(Value::Null));
                    }
                    if let (Some(rid), Some(_)) = (v.get("id"), v.get("method")) {
                        let _ = send(json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32601,"message":"not supported by Ferrum's test"}}));
                    }
                }
                Ok(Err(e)) => return Err(e),
                Err(_) => return Err(format!("no answer within {} s", timeout.as_secs())),
            }
        }
    };
    let result = (|| -> Result<TestOutcome, String> {
        send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":PROTOCOL,"capabilities":{},"clientInfo":{"name":"ferrum","version":env!("CARGO_PKG_VERSION")}}}))?;
        let init = wait(1, &mut send)?;
        let info = init.get("serverInfo").cloned().unwrap_or(Value::Null);
        let server = format!("{} {}", info.get("name").and_then(Value::as_str).unwrap_or(""), info.get("version").and_then(Value::as_str).unwrap_or("")).trim().to_string();
        send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))?;
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        for page in 0..5u64 {
            let mut params = json!({});
            if let Some(c) = &cursor {
                params["cursor"] = json!(c);
            }
            send(json!({"jsonrpc":"2.0","id":2 + page,"method":"tools/list","params":params}))?;
            let r = wait(2 + page, &mut send)?;
            for t in r.get("tools").and_then(Value::as_array).into_iter().flatten().take(1000) {
                let n = t.get("name").and_then(Value::as_str).unwrap_or("").chars().take(200).collect();
                let d = t.get("description").and_then(Value::as_str).unwrap_or("").lines().next().unwrap_or("").chars().take(300).collect();
                tools.push((n, d));
            }
            cursor = r.get("nextCursor").and_then(Value::as_str).map(str::to_string);
            if cursor.is_none() {
                break;
            }
        }
        Ok(TestOutcome { ok: true, tools, server, ..Default::default() })
    })();
    drop(send);
    // A write fails when the server closed its stdin, almost always because it exited (a
    // server that dies on startup can be gone before `initialize` is written: EPIPE). Its
    // stdout then ends too: wait for that briefly, so the reason is "exited", whichever of
    // the write and the exit happened first.
    let result = match result {
        Err(e) if e.starts_with(WRITE_FAILED) => {
            let until = Instant::now() + EXIT_WAIT.min(deadline.saturating_duration_since(Instant::now()));
            let ended = loop {
                match rx.recv_deadline(until) {
                    Ok(Ok(_)) => continue,
                    Ok(Err(why)) => break why == EXITED,
                    Err(_) => break false,
                }
            };
            Err(if ended { EXITED.to_string() } else { e })
        }
        r => r,
    };
    // An exited server: its exit status (looked at without reaping it, so the group kill
    // below still names this process group).
    let result = match result {
        Err(e) if e == EXITED => Err(match exit_status(&mut child, deadline) {
            Some(s) => format!("{EXITED} ({s})"),
            None => e,
        }),
        r => r,
    };
    kill(&mut child);
    let stderr = err_t.join().unwrap_or_default();
    let mut out = result.unwrap_or_else(TestOutcome::fail);
    if out.error.starts_with(EXITED)
        && let Some(last) = stderr.lines().rev().map(str::trim).find(|l| !l.is_empty())
    {
        out.error = format!("{}: {}", out.error, last.chars().take(300).collect::<String>());
    }
    out.stderr = stderr.lines().rev().take(20).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
    out.ms = started.elapsed().as_millis() as u64;
    out
}

/// "code 3" / "signal 9" of a child that has exited or is about to (its stdout ended), within
/// [`EXIT_WAIT`] (and the test's deadline). `None`: still running, or unknown. Unix: looked
/// at with `waitid(WNOWAIT)`, which leaves the child to be reaped by the caller.
fn exit_status(child: &mut std::process::Child, deadline: Instant) -> Option<String> {
    let until = Instant::now() + EXIT_WAIT.min(deadline.saturating_duration_since(Instant::now()));
    loop {
        #[cfg(unix)]
        {
            // SAFETY: waitid(2) on our own child with WNOHANG | WNOWAIT (does not reap it);
            // `info` is zeroed and only read when the call reported a child.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let r = unsafe { libc::waitid(libc::P_PID, child.id(), &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) };
            if r != 0 {
                return None;
            }
            // SAFETY: the fields of a SIGCHLD siginfo filled by waitid
            let (pid, status) = unsafe { (info.si_pid(), info.si_status()) };
            if pid != 0 {
                return Some(if info.si_code == libc::CLD_EXITED { format!("code {status}") } else { format!("signal {status}") });
            }
        }
        #[cfg(not(unix))]
        {
            // (the child's handle keeps the process object: reaping here is harmless)
            match child.try_wait() {
                Ok(Some(s)) => return Some(s.code().map_or_else(|| s.to_string(), |c| format!("code {c}"))),
                Ok(None) => {}
                Err(_) => return None,
            }
        }
        if Instant::now() >= until {
            return None;
        }
        // bounded (EXIT_WAIT), on the test's own thread: a process that closed its stdout is
        // normally reaped by the kernel within microseconds
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The reason given when the server's stdout ended (it exited or closed it).
const EXITED: &str = "the server exited";
const WRITE_FAILED: &str = "could not write to the server";
/// How long a failed write waits for the server's exit to show.
const EXIT_WAIT: Duration = Duration::from_millis(1000);

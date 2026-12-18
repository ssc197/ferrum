//! gopls, the Go language server, is built by the user's own Go: found on `PATH` or where Go
//! installs programs, and otherwise offered as "Install gopls with Go", which runs
//! `go install golang.org/x/tools/gopls@<version>` in a terminal tab, on the user's choice
//! only. On the real `ferrum` binary in scripted headless mode. `go` is a shell script on the
//! test's `PATH` that records how it was run and "builds" the deterministic `ferrum-fake-lsp`;
//! no real Go runs, nothing is downloaded, and nothing touches the real user's data.
#![cfg(any(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")), all(target_os = "macos", target_arch = "aarch64")))]

mod common;

use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const FAKE: &str = env!("CARGO_BIN_EXE_ferrum-fake-lsp");
const KEY: &str = "components.lsp.gopls";
const TAG: &str = "lsp.install.gopls";
/// The one command line the install may run.
const INSTALL_ARGS: &str = "install golang.org/x/tools/gopls@v0.25.0";
const LABEL: &str = "Install gopls with Go";

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    cfg: PathBuf,
    ws: PathBuf,
    /// The only `PATH` entry of the editor: empty unless a test puts a program there.
    bin: PathBuf,
    home: PathBuf,
    log: PathBuf,
    fake_cfg: PathBuf,
    /// More environment of the editor (`GOPATH`, `GOBIN`).
    extra: Vec<(&'static str, PathBuf)>,
}

/// A trusted folder with a Go file, an empty `PATH` and an empty home.
fn env() -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let (cfg, ws, bin, home) = (root.join("cfg"), root.join("ws"), root.join("bin"), root.join("home"));
    for d in [&cfg, &ws, &bin, &home, &root.join("docs"), &root.join("components"), &root.join("install")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(ws.join("main.go"), "package main\n\nfunc main() {}\n").unwrap();
    let log = root.join("fake.jsonl");
    let fake_cfg = root.join("fake.json");
    std::fs::write(&fake_cfg, json!({ "doc_dir": root.join("docs"), "log": log }).to_string()).unwrap();
    let e = Env { _dir: dir, root, cfg, ws, bin, home, log, fake_cfg, extra: Vec::new() };
    e.trust(true);
    e
}

/// What the stand-in `go` does when it is run.
enum Go {
    /// Puts gopls where Go installs programs, as `go install` does.
    Builds,
    /// Says why and exits 1.
    Fails,
    /// Waits (to be cancelled) and builds nothing.
    Waits,
}

impl Env {
    fn trust(&self, trusted: bool) {
        let store = self.cfg.join("workspace-trust.json");
        let _ = std::fs::remove_file(&store);
        ferrum::trust::record_to(&store, &self.ws, trusted).unwrap();
    }

    /// Where the stand-in `go` writes how it was run: one `args=` and one `cwd=` line a run.
    fn go_log(&self) -> PathBuf {
        self.root.join("go.log")
    }

    fn go_runs(&self) -> Vec<String> {
        std::fs::read_to_string(self.go_log()).unwrap_or_default().lines().filter_map(|l| l.strip_prefix("args=").map(str::to_string)).collect()
    }

    /// Where Go installs programs for this test's home.
    fn go_bin(&self) -> PathBuf {
        self.home.join("go").join("bin")
    }

    /// Put a `go` on `PATH`.
    fn put_go(&self, does: Go) {
        let record = format!("echo \"args=$*\" >> '{log}'\necho \"cwd=$(pwd)\" >> '{log}'\n", log = self.go_log().display());
        let then = match does {
            Go::Builds => format!(
                "echo 'go: downloading golang.org/x/tools/gopls v0.25.0'\n/bin/mkdir -p '{dir}' && /bin/cp '{FAKE}' '{dir}/gopls' && /bin/chmod 755 '{dir}/gopls'\n",
                dir = self.go_bin().display()
            ),
            Go::Fails => "echo 'go: golang.org/x/tools/gopls@v0.25.0: no network' >&2\nexit 1\n".to_string(),
            Go::Waits => "echo 'go: downloading'\n/bin/sleep 120\n".to_string(),
        };
        let go = self.bin.join("go");
        std::fs::write(&go, format!("#!/bin/sh\n{record}{then}")).unwrap();
        std::fs::set_permissions(&go, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Put the "language server" at `dir/gopls`.
    fn put_gopls(&self, dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::copy(FAKE, dir.join("gopls")).unwrap();
        std::fs::set_permissions(dir.join("gopls"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn run(&self, script: &str) -> Value {
        let sp = self.root.join("script.txt");
        let state = self.root.join("state-dump.json");
        let _ = std::fs::remove_file(&state);
        std::fs::write(&sp, format!("{script}\ndump-state {}\n", state.display())).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
        cmd.arg("--no-render").arg("--size").arg("1440x900").arg("--script").arg(&sp).arg(&self.ws).arg(self.ws.join("main.go"));
        cmd.env("FERRUM_CONFIG_DIR", &self.cfg)
            .env("FERRUM_STATE_DIR", self.cfg.join("state"))
            .env("FERRUM_COMPONENTS_DIR", self.root.join("components"))
            .env("FERRUM_INSTALL_DIR", self.root.join("install"))
            .env("FERRUM_FAKE_LSP", &self.fake_cfg)
            .env("HOME", &self.home)
            .env("PATH", &self.bin)
            .env("FERRUM_ROUTINES_OS_LOG", self.root.join("os.log"))
            .env("XDG_CONFIG_HOME", self.root.join("xdg-config"))
            .env("SHELL", "/bin/sh")
            .env_remove("GOPATH")
            .env_remove("GOBIN")
            .env_remove("GOENV")
            .env("FERRUM_LOG", "warn");
        for (k, v) in &self.extra {
            cmd.env(k, v);
        }
        let out = common::output(&mut cmd);
        let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert_eq!(out.status.code(), Some(0), "ferrum failed: {text}");
        std::fs::read_to_string(&state).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null)
    }

    fn dumped(&self, name: &str) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.root.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))).unwrap()
    }

    /// How often the fake server was started.
    fn starts(&self) -> usize {
        std::fs::read_to_string(&self.log).unwrap_or_default().lines().filter(|l| l.contains("\"initialize\"")).count()
    }
}

fn prompts(st: &Value) -> Vec<(String, Vec<String>)> {
    st["toasts"]
        .as_array()
        .unwrap_or_else(|| panic!("no /toasts: {st}"))
        .iter()
        .filter(|t| t["key"] == KEY)
        .map(|t| {
            let buttons = t["buttons"].as_array().map(|b| b.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
            (t["message"].as_str().unwrap_or("").to_string(), buttons)
        })
        .collect()
}

fn notifications(st: &Value) -> Vec<String> {
    st["notifications"].as_array().unwrap().iter().filter_map(|n| n.as_str().map(str::to_string)).collect()
}

fn items(st: &Value) -> Vec<String> {
    st["quickInput"]["items"].as_array().unwrap_or_else(|| panic!("no list: {}", st["quickInput"])).iter().filter_map(|i| i.as_str().map(str::to_string)).collect()
}

/// The description of the "Language Servers..." row of gopls.
fn gopls_row(st: &Value) -> String {
    let i = items(st).iter().position(|i| i == "gopls (Go language server)").unwrap_or_else(|| panic!("no gopls row: {}", st["quickInput"]));
    st["quickInput"]["descriptions"][i].as_str().unwrap_or("").to_string()
}

const MISSING: &str = "wait-for 15000 /lsp/servers/0/status == \"NotInstalled\"";
const PROMPTED: &str = "wait-for 15000 /toasts contains \"Your Go can build it\"";
const READY: &str = "wait-for 30000 /lsp/servers/0/status == \"Ready\"";
const LIST: &str = "cmd ferrum.lsp.manageServers\nsettle";

/// gopls on `PATH` runs; nothing is offered and `go` is never run.
#[test]
fn gopls_on_path_runs_and_nothing_is_offered() {
    let e = env();
    e.put_go(Go::Builds);
    e.put_gopls(&e.bin);
    let st = e.run(&format!("settle\n{READY}\nsettle\n{LIST}"));
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert!(st["toasts"].as_array().unwrap().is_empty(), "{}", st["toasts"]);
    assert_eq!(st["lsp"]["gopls"]["prompts"], 0, "{}", st["lsp"]["gopls"]);
    assert!(e.go_runs().is_empty(), "go ran: {:?}", e.go_runs());
    assert_eq!(e.starts(), 1);
    assert_eq!(gopls_row(&st), format!("Installed with Go ({})", e.bin.join("gopls").display()));
}

/// gopls is also found where Go installs programs, which is often not on `PATH`: `GOBIN`, else
/// `bin` of the first `GOPATH`, else `go/bin` in the home. No `go` is needed for that.
#[test]
fn gopls_where_go_installs_programs_is_found() {
    type Place = (&'static str, fn(&mut Env) -> PathBuf);
    let places: [Place; 3] = [
        ("the home's go/bin", |e| e.go_bin()),
        ("the first GOPATH", |e| {
            let (first, second) = (e.root.join("gp1"), e.root.join("gp2"));
            let joined = std::env::join_paths([&first, &second]).unwrap();
            e.extra.push(("GOPATH", PathBuf::from(joined)));
            first.join("bin")
        }),
        ("GOBIN before GOPATH", |e| {
            e.extra.push(("GOPATH", e.root.join("gp1")));
            e.extra.push(("GOBIN", e.root.join("gobin")));
            e.root.join("gobin")
        }),
    ];
    for (what, place) in places {
        let mut e = env();
        let dir = place(&mut e);
        e.put_gopls(&dir);
        let st = e.run(&format!("settle\n{READY}\nsettle\n{LIST}"));
        assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{what}: {}", st["lsp"]);
        assert!(st["toasts"].as_array().unwrap().is_empty(), "{what}: {}", st["toasts"]);
        assert_eq!(e.starts(), 1, "{what}");
        assert_eq!(gopls_row(&st), format!("Installed with Go ({})", dir.join("gopls").display()), "{what}");
    }
    // A gopls in a GOPATH that is not the first one is not where Go installs: not found.
    let mut e = env();
    e.extra.push(("GOPATH", PathBuf::from(std::env::join_paths([e.root.join("gp1"), e.root.join("gp2")]).unwrap())));
    e.put_gopls(&e.root.join("gp2").join("bin"));
    let st = e.run(&format!("settle\n{MISSING}\nsettle"));
    assert_eq!(st["lsp"]["servers"][0]["status"], "NotInstalled", "{}", st["lsp"]);
    assert_eq!(e.starts(), 0);
}

/// gopls is missing and `go` is on `PATH`: the install is offered, and nothing runs before the
/// user chooses it. Choosing it runs the one command, with the version this build names, in a
/// terminal tab outside the folder; when it has ended the Go file gets its server.
#[test]
fn with_go_the_install_is_offered_and_runs_the_pinned_command() {
    let e = env();
    e.put_go(Go::Builds);
    let st = e.run(&format!(
        "settle\n{MISSING}\n{PROMPTED}\nsettle\ndump-state {}\n{LIST}\ndump-state {}\nkey escape\nsettle\nclick-toast {LABEL}\n\
         wait-for 15000 /panelViews contains \"{TAG}\"\n{READY}\nsettle\n{LIST}",
        e.root.join("asked.json").display(),
        e.root.join("list.json").display()
    ));
    let a = e.dumped("asked.json");
    let p = prompts(&a);
    assert_eq!(p.len(), 1, "{}", a["toasts"]);
    assert_eq!(p[0].0, "Go language support (gopls) is not installed. Your Go can build it: go install golang.org/x/tools/gopls@v0.25.0.");
    assert_eq!(p[0].1, vec![LABEL, "Not Now", "Don't Ask Again"]);
    assert!(!notifications(&a).iter().any(|n| n.contains("No language server for Go")), "{:?}", notifications(&a));
    assert_eq!(a["lsp"]["gopls"]["installs"], 0, "nothing runs before the choice: {}", a["lsp"]["gopls"]);
    assert_eq!(gopls_row(&e.dumped("list.json")), "Not installed (Install gopls with Go: go install golang.org/x/tools/gopls@v0.25.0)");

    // One run of go, with exactly the command, outside the folder.
    assert_eq!(e.go_runs(), [INSTALL_ARGS]);
    let log = std::fs::read_to_string(e.go_log()).unwrap();
    assert!(!log.contains(&format!("cwd={}", e.ws.display())), "go ran in the folder: {log}");
    let g = &st["lsp"]["gopls"];
    assert_eq!((g["installs"].as_u64(), g["running"].as_bool()), (Some(1), Some(false)), "{g}");
    assert_eq!(g["last"]["program"], e.bin.join("go").display().to_string(), "{g}");
    assert_eq!(g["last"]["args"], json!(["install", "golang.org/x/tools/gopls@v0.25.0"]), "{g}");
    // Started for the document that was open, from where Go put it.
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert_eq!(e.starts(), 1);
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
    assert_eq!(gopls_row(&st), format!("Installed with Go ({})", e.go_bin().join("gopls").display()));

    // The next start runs it and asks nothing; go is not run again.
    let st = e.run(&format!("settle\n{READY}\nsettle"));
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert!(st["toasts"].as_array().unwrap().is_empty(), "{}", st["toasts"]);
    assert_eq!(e.go_runs(), [INSTALL_ARGS]);
}

/// The status menu and the list offer the same install; "Not Now" runs nothing and asks no
/// more in the session, "Don't Ask Again" is remembered, and both leave the menu's entry.
#[test]
fn the_menu_and_the_list_offer_it_and_nothing_runs_unasked() {
    let e = env();
    e.put_go(Go::Builds);
    let st = e.run(&format!(
        "settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Not Now\nsettle\ncmd ferrum.lsp.restartServer\nsettle\n{MISSING}\nsettle\ndump-state {}\ncmd ferrum.lsp.statusMenu\nsettle",
        e.root.join("later.json").display()
    ));
    let later = e.dumped("later.json");
    assert!(prompts(&later).is_empty(), "{}", later["toasts"]);
    assert_eq!(later["lsp"]["gopls"]["prompts"], 1, "asked once: {}", later["lsp"]["gopls"]);
    assert!(items(&st).iter().any(|i| i == LABEL), "{:?}", items(&st));
    assert!(e.go_runs().is_empty(), "go ran unasked: {:?}", e.go_runs());

    // Don't Ask Again: the next session asks nothing; the menu's entry installs.
    e.run(&format!("settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Don't Ask Again\nsettle"));
    assert!(e.go_runs().is_empty());
    let st = e.run(&format!("settle\n{MISSING}\nsettle\nsettle\ndump-state {}\ncmd ferrum.lsp.statusMenu\nsettle\ntype {LABEL}\nsettle\nadvance 500\nkey enter\n{READY}\nsettle", e.root.join("quiet.json").display()));
    let quiet = e.dumped("quiet.json");
    assert!(quiet["toasts"].as_array().unwrap().is_empty(), "{}", quiet["toasts"]);
    assert_eq!(quiet["lsp"]["gopls"]["prompts"], 0, "{}", quiet["lsp"]["gopls"]);
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert_eq!(e.go_runs(), [INSTALL_ARGS]);

    // The list's row installs too.
    let e = env();
    e.put_go(Go::Builds);
    let st = e.run(&format!("settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Not Now\nsettle\n{LIST}\ntype gopls\nsettle\nadvance 500\nkey enter\n{READY}\nsettle"));
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert_eq!(e.go_runs(), [INSTALL_ARGS]);
}

/// Without `go` there is nothing to offer: the notification says to install Go, and the
/// install command, asked for by name, runs nothing.
#[test]
fn without_go_the_hint_says_to_install_go() {
    let e = env();
    let st = e.run(&format!("settle\n{MISSING}\nsettle\ncmd ferrum.lsp.gopls.install\nsettle\ncmd ferrum.lsp.statusMenu\nsettle\ndump-state {}\nkey escape\nsettle\n{LIST}", e.root.join("menu.json").display()));
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
    let said = notifications(&st);
    assert!(
        said.iter().any(|n| n == "No language server for Go: `gopls` was not found. Install Go (https://go.dev/dl/): Ferrum then offers to build gopls with it, or set \"ferrum.lsp.servers\"."),
        "{said:?}"
    );
    assert!(said.iter().any(|n| n.starts_with("Go was not found.")), "{said:?}");
    assert_eq!(st["lsp"]["gopls"]["installs"], 0, "{}", st["lsp"]["gopls"]);
    assert!(!items(&e.dumped("menu.json")).iter().any(|i| i == LABEL), "{:?}", items(&e.dumped("menu.json")));
    assert_eq!(gopls_row(&st), "Not installed (needs Go)");
    assert!(!st["panelViews"].to_string().contains(TAG), "{}", st["panelViews"]);
}

/// A folder that is not trusted is never offered the install, and the command, asked for by
/// name, does not run `go` there. An installed gopls is not started either.
#[test]
fn an_untrusted_folder_is_never_offered_the_install() {
    let e = env();
    e.put_go(Go::Builds);
    e.trust(false);
    let st = e.run(&format!("settle\nwait-for 15000 /active/loaded == true\nsettle\nsettle\ncmd ferrum.lsp.gopls.install\nsettle\nsettle\n{LIST}"));
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
    assert_eq!(st["lsp"]["gopls"]["offered"], false, "{}", st["lsp"]["gopls"]);
    assert_eq!(st["lsp"]["gopls"]["installs"], 0, "{}", st["lsp"]["gopls"]);
    assert!(e.go_runs().is_empty(), "go ran for an untrusted folder: {:?}", e.go_runs());
    assert!(!e.go_bin().exists());
    assert!(notifications(&st).iter().any(|n| n.contains("not trusted")), "{:?}", notifications(&st));
    assert_eq!(gopls_row(&st), "Not installed (the folder is not trusted)");
    assert!(!st["panelViews"].to_string().contains(TAG), "{}", st["panelViews"]);

    e.put_gopls(&e.go_bin());
    let st = e.run("settle\nwait-for 15000 /active/loaded == true\nsettle\nsettle");
    assert_eq!(st["lsp"]["servers"], json!([]), "{}", st["lsp"]);
    assert_eq!(e.starts(), 0);
}

/// The install can be ended while it runs: its terminal tab is closed, the command with it,
/// nothing is installed and the offer stays.
#[test]
fn the_install_can_be_cancelled() {
    let e = env();
    e.put_go(Go::Waits);
    let st = e.run(&format!(
        "settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast {LABEL}\nwait-for 15000 /panelViews contains \"{TAG}\"\nwait-for 15000 /lsp/gopls/running == true\nsettle\n\
         cmd ferrum.lsp.gopls.install\nsettle\ndump-state {}\ncmd ferrum.lsp.statusMenu\nsettle\ndump-state {}\nkey escape\nsettle\n\
         cmd ferrum.lsp.gopls.cancel\nwait-for 15000 /lsp/gopls/running == false\nsettle\ncmd ferrum.lsp.statusMenu\nsettle",
        e.root.join("running.json").display(),
        e.root.join("menu.json").display()
    ));
    let r = e.dumped("running.json");
    assert_eq!(r["lsp"]["gopls"]["installs"], 1, "a second choice while it runs starts nothing: {}", r["lsp"]["gopls"]);
    assert_eq!(r["focus"], "panel", "the terminal is in front: {}", r["focus"]);
    assert!(items(&e.dumped("menu.json")).iter().any(|i| i == "Cancel building gopls"), "{:?}", items(&e.dumped("menu.json")));
    assert!(notifications(&st).iter().any(|n| n == "Building gopls was cancelled."), "{:?}", notifications(&st));
    assert!(!st["panelViews"].to_string().contains(TAG), "the tab is closed: {}", st["panelViews"]);
    assert_eq!(st["lsp"]["servers"][0]["status"], "NotInstalled", "{}", st["lsp"]);
    assert!(!e.go_bin().exists(), "nothing was installed");
    assert_eq!(e.go_runs(), [INSTALL_ARGS], "one run, which was ended");
    assert!(items(&st).iter().any(|i| i == LABEL), "the offer stays: {:?}", items(&st));
    assert_eq!(e.starts(), 0);
}

/// A build that fails says so, starts nothing, and can be tried again.
#[test]
fn a_failed_build_is_said_and_can_be_tried_again() {
    let e = env();
    e.put_go(Go::Fails);
    let st = e.run(&format!(
        "settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast {LABEL}\nwait-for 15000 /notifications contains \"Go could not build gopls\"\nwait-for 15000 /lsp/gopls/running == false\nsettle\ncmd ferrum.lsp.statusMenu\nsettle"
    ));
    assert!(notifications(&st).iter().any(|n| n == "Go could not build gopls (exit code 1). What it said is in the terminal."), "{:?}", notifications(&st));
    assert_eq!(st["lsp"]["servers"][0]["status"], "NotInstalled", "{}", st["lsp"]);
    let panel = st["panelViews"].to_string();
    assert!(panel.contains("Install gopls") && panel.contains("go: golang.org/x/tools/gopls@v0.25.0: no network"), "what Go said stays in its tab: {panel}");
    assert!(items(&st).iter().any(|i| i == LABEL), "{:?}", items(&st));
    assert_eq!(e.go_runs(), [INSTALL_ARGS]);
    assert_eq!(e.starts(), 0);
}

/// Go's directory is not on `PATH`: a gopls there is started only when nobody but the user
/// could have put it there or could replace it. One in a directory the group or everyone may
/// write (a shared `GOPATH`), or a file others may write, is not started: gopls is missing, as
/// if it were not there.
#[test]
fn a_gopls_others_could_have_written_is_not_started() {
    for (dir_mode, file_mode, what) in [(0o775, 0o755, "a directory the group may write"), (0o1777, 0o755, "a sticky directory everyone may write"), (0o755, 0o757, "a file others may write")] {
        let e = env();
        e.put_gopls(&e.go_bin());
        std::fs::set_permissions(e.go_bin().join("gopls"), std::fs::Permissions::from_mode(file_mode)).unwrap();
        std::fs::set_permissions(e.go_bin(), std::fs::Permissions::from_mode(dir_mode)).unwrap();
        let st = e.run(&format!("settle\n{MISSING}\nsettle\n{LIST}"));
        assert_eq!(st["lsp"]["servers"][0]["status"], "NotInstalled", "{what}: {}", st["lsp"]);
        assert_eq!(e.starts(), 0, "{what}: it ran");
        assert_eq!(gopls_row(&st), "Not installed (needs Go)", "{what}");
        // Made the user's own alone, it is the user's program.
        std::fs::set_permissions(e.go_bin(), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(e.go_bin().join("gopls"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let st = e.run(&format!("settle\n{READY}\nsettle"));
        assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{what}: {}", st["lsp"]);
        assert_eq!(e.starts(), 1, "{what}");
    }
}

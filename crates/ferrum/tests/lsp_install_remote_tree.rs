//! Language servers of several files, and gopls, in a window on a WSL / SSH / container host:
//! clangd's archive is downloaded on this computer, sent over the open connection and unpacked
//! by the host's Ferrum server, which starts the program inside the unpacked tree; gopls is
//! built by the HOST's Go in a terminal of the host. The real `ferrum` binary runs in scripted
//! headless mode with `--remote test+direct:<name>`, whose connection starts a real
//! `ferrum-server` as a child process (no `wsl.exe`). The "language server" is the
//! deterministic `ferrum-fake-lsp`, the archive is served by a `FakeRelease` on loopback and
//! `go` is a shell script. Nothing here touches the network, a real language server, a real Go
//! or the real user's data.
#![cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]

mod common;

use ferrum_components::fake_release::{FakeRelease, tree_server};
use ferrum_components::hash::to_hex;
use ferrum_components::manifest::Entry;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const FAKE: &str = env!("CARGO_BIN_EXE_ferrum-fake-lsp");
const SV: &str = "9.0.1";
/// The window's place, as every message names it.
const PLACE: &str = "WSL: Ubuntu";
const GOPLS_KEY: &str = "components.lsp.gopls";
const GOPLS_LABEL: &str = "Install gopls with Go";
const INSTALL_ARGS: &str = "install golang.org/x/tools/gopls@v0.25.0";

/// The server binary next to the test's `ferrum` (cargo builds it for `--workspace` runs;
/// otherwise it is built here once).
fn server_bin() -> PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        if let Some(p) = std::env::var_os("FERRUM_TEST_SERVER") {
            return PathBuf::from(p);
        }
        let exe = PathBuf::from(env!("CARGO_BIN_EXE_ferrum"));
        let p = exe.with_file_name("ferrum-server");
        if !p.is_file() {
            let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
            let st = Command::new(cargo).args(["build", "-p", "ferrum-server"]).status().expect("cargo build -p ferrum-server");
            assert!(st.success(), "building ferrum-server failed");
        }
        assert!(p.is_file(), "no server binary at {}", p.display());
        p
    })
    .clone()
}

/// The other Linux architecture than this computer's: what the host says it has, so the
/// archive that is fetched and sent can only be the host's.
fn host_arch() -> &'static str {
    if std::env::consts::ARCH == "x86_64" { "aarch64" } else { "x86_64" }
}

fn clangd_files() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("LICENSE.TXT", b"the licence\n".to_vec()),
        ("bin/clangd", std::fs::read(FAKE).expect("ferrum-fake-lsp")),
        ("lib/clang/9/include/stddef.h", b"#define NULL 0\n".to_vec()),
        ("lib/clang/9/include/sub/deep.h", b"/* deep */\n".repeat(300)),
    ]
}

fn megabytes(n: u64) -> String {
    format!("{:.1} MB", n as f64 / 1_000_000.0)
}

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    cfg: PathBuf,
    comps: PathBuf,
    ws: PathBuf,
    /// The home of the "host user": the host's store of language servers is below it.
    home: PathBuf,
    /// The only `PATH` entry, of the editor and of the host's login shell.
    bin: PathBuf,
    log: PathBuf,
    fake_cfg: PathBuf,
    entry: Entry,
    server: FakeRelease,
}

/// A trusted folder on the host with a C and a Go file, nothing on the host's `PATH`, and a
/// component list and a release with clangd for the host's platform.
fn env() -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let (cfg, comps, ws, bin, home) = (root.join("cfg"), root.join("components"), root.join("ws"), root.join("bin"), root.join("home"));
    for d in [&cfg, &ws, &bin, &home, &root.join("install"), &root.join("docs")] {
        std::fs::create_dir_all(d).unwrap();
    }
    let files = clangd_files();
    let refs: Vec<(&str, &[u8])> = files.iter().map(|(p, d)| (*p, d.as_slice())).collect();
    let (entry, archive) = tree_server("clangd", &format!("linux-{}", host_arch()), SV, &refs);
    std::fs::write(root.join("components.tsv"), format!("{}\t{}\t{}\t{}\t{}\n", entry.id, entry.file, entry.size, to_hex(&entry.sha256), to_hex(&entry.tree.unwrap()))).unwrap();
    let server = FakeRelease::start(vec![(format!("/language-servers/{}", entry.file), archive)]).unwrap();
    std::fs::write(cfg.join("settings.json"), json!({ "ferrum.components.source": server.origin() }).to_string()).unwrap();
    std::fs::write(ws.join("main.c"), "int main(void) { return 0; }\n").unwrap();
    std::fs::write(ws.join("main.go"), "package main\n\nfunc main() {}\n").unwrap();
    // The host's login shell: exactly this PATH, whatever the system's profile says.
    std::fs::write(home.join(".profile"), format!("export PATH=\"{}\"\n", bin.display())).unwrap();
    let log = root.join("fake.jsonl");
    let fake_cfg = root.join("fake.json");
    std::fs::write(&fake_cfg, json!({ "doc_dir": root.join("docs"), "log": log }).to_string()).unwrap();
    let e = Env { _dir: dir, root, cfg, comps, ws, home, bin, log, fake_cfg, entry, server };
    e.trust(true);
    e
}

impl Env {
    /// The trust record of the remote folder, as the app keys it (`test+<name>:<path>`).
    fn trust(&self, trusted: bool) {
        let store = self.cfg.join("workspace-trust.json");
        let _ = std::fs::remove_file(&store);
        let key = format!("test+Ubuntu:{}", self.ws.display());
        ferrum::trust::record_key_to(&store, &key, ferrum::trust::identity_full(&self.ws), trusted, None).unwrap();
    }

    fn url(&self) -> String {
        format!("/language-servers/{}", self.entry.file)
    }

    /// Where the host keeps the unpacked tree.
    fn host_tree(&self) -> PathBuf {
        self.home.join(".ferrum-server").join("lsp").join("clangd").join(&to_hex(&self.entry.sha256)[..16]).join("tree")
    }

    /// Where this computer's store keeps the host's archive while it is to be sent.
    fn local_archive(&self) -> PathBuf {
        self.comps.join(&self.entry.id).join(SV).join(&self.entry.file)
    }

    fn go_log(&self) -> PathBuf {
        self.root.join("go.log")
    }

    fn go_runs(&self) -> Vec<String> {
        std::fs::read_to_string(self.go_log()).unwrap_or_default().lines().filter_map(|l| l.strip_prefix("args=").map(str::to_string)).collect()
    }

    /// Put a `go` on the host's `PATH` that records how it was run and "builds" gopls into the
    /// host user's `go/bin`.
    fn put_go(&self) {
        let dir = self.home.join("go").join("bin");
        let text = format!(
            "#!/bin/sh\necho \"args=$*\" >> '{log}'\necho \"cwd=$(pwd)\" >> '{log}'\necho 'go: downloading golang.org/x/tools/gopls v0.25.0'\n/bin/mkdir -p '{dir}' && /bin/cp '{FAKE}' '{dir}/gopls' && /bin/chmod 755 '{dir}/gopls'\n",
            log = self.go_log().display(),
            dir = dir.display()
        );
        let go = self.bin.join("go");
        std::fs::write(&go, text).unwrap();
        std::fs::set_permissions(&go, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Runs `script` in a window on the host with `doc` open; the final state dump.
    fn run(&self, doc: &str, script: &str) -> Value {
        let sp = self.root.join("script.txt");
        let state = self.root.join("state-dump.json");
        let _ = std::fs::remove_file(&state);
        let open = format!("cmd workbench.test.open {{\"path\": \"{}\"}}\nwait-for 10000 /active/loaded == true\n", self.ws.join(doc).display());
        let prelude = "wait-for 30000 /remote/state == \"connected\"\nwait-for 20000 /workspace != null\nsettle\n";
        std::fs::write(&sp, format!("{prelude}{open}{script}\ndump-state {}\n", state.display())).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
        cmd.arg("--no-render").arg("--size").arg("1440x900").arg("--script").arg(&sp).arg("--remote").arg("test+direct:Ubuntu").arg(&self.ws);
        cmd.env("FERRUM_CONFIG_DIR", &self.cfg)
            .env("FERRUM_STATE_DIR", self.cfg.join("state"))
            .env("FERRUM_COMPONENTS_DIR", &self.comps)
            .env("FERRUM_INSTALL_DIR", self.root.join("install"))
            .env("FERRUM_TEST_COMPONENTS_MANIFEST", self.root.join("components.tsv"))
            .env("FERRUM_TEST_SERVER", server_bin())
            .env("FERRUM_SERVER_TEST_ARCH", host_arch())
            .env("FERRUM_FAKE_LSP", &self.fake_cfg)
            // The "host user": its home and shell.
            .env("HOME", &self.home)
            .env("SHELL", "/bin/sh")
            .env("PATH", &self.bin)
            .env("XDG_DATA_HOME", self.root.join("xdg"))
            .env("XDG_CONFIG_HOME", self.root.join("xdg-config"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GOPATH")
            .env_remove("GOBIN")
            .env_remove("GOENV")
            .env("FERRUM_ROUTINES_OS_LOG", self.root.join("os.log"))
            .env("FERRUM_LOG", std::env::var("FERRUM_TEST_LOG").unwrap_or_else(|_| "warn".into()));
        let out = common::output(&mut cmd);
        let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        let tail: Vec<&str> = text.lines().rev().take(40).collect();
        assert_eq!(out.status.code(), Some(0), "ferrum failed: {}", tail.into_iter().rev().collect::<Vec<_>>().join("\n"));
        std::fs::read_to_string(&state).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null)
    }

    fn starts(&self) -> usize {
        std::fs::read_to_string(&self.log).unwrap_or_default().lines().filter(|l| l.contains("\"initialize\"")).count()
    }
}

fn read(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))).unwrap()
}

fn prompts(st: &Value, key: &str) -> Vec<(String, Vec<String>)> {
    st["toasts"]
        .as_array()
        .unwrap_or_else(|| panic!("no /toasts: {st}"))
        .iter()
        .filter(|t| t["key"] == key)
        .map(|t| {
            let buttons = t["buttons"].as_array().map(|b| b.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
            (t["message"].as_str().unwrap_or("").to_string(), buttons)
        })
        .collect()
}

fn notifications(st: &Value) -> Vec<String> {
    st["notifications"].as_array().unwrap().iter().filter_map(|n| n.as_str().map(str::to_string)).collect()
}

/// The description of the row of the open list whose label starts with `name`.
fn row(st: &Value, name: &str) -> String {
    let texts = |k: &str| st["quickInput"][k].as_array().unwrap_or_else(|| panic!("no list: {}", st["quickInput"])).iter().map(|x| x.as_str().unwrap_or("").to_string()).collect::<Vec<_>>();
    texts("items").into_iter().zip(texts("descriptions")).find(|(n, _)| n.starts_with(name)).unwrap_or_else(|| panic!("no row {name}: {}", st["quickInput"])).1
}

const MISSING: &str = "wait-for 15000 /lsp/servers/0/status == \"NotInstalled\"";
const PROMPTED: &str = "wait-for 15000 /toasts contains \"language support\"";
const READY: &str = "wait-for 30000 /lsp/servers/0/status == \"Ready\"";
/// The transfer has ended and its channel is closed.
const SENT: &str = "wait-for 20000 /components/host/channel == false";
const LIST: &str = "cmd ferrum.lsp.manageServers\nwait-for 10000 /quickInput/placeholder contains \"Language servers in\"\nsettle";

/// clangd is offered with the place named. Install fetches the HOST's archive to this
/// computer and sends it; the host unpacks it and the open C file gets its server from the
/// unpacked tree. The archive is kept on neither side, the list shows what the tree takes on
/// the host, and the next window runs it with nothing asked, fetched or sent.
#[test]
fn clangd_is_sent_as_an_archive_and_unpacked_by_the_host() {
    let e = env();
    let asked = e.root.join("asked.json");
    let st = e.run("main.c", &format!("settle\n{MISSING}\n{PROMPTED}\nsettle\ndump-state {}\nclick-toast Install\n{READY}\n{SENT}\nsettle\n{LIST}", asked.display()));
    let a = read(&asked);
    let p = prompts(&a, "components.lsp.clangd");
    assert_eq!(p.len(), 1, "{}", a["toasts"]);
    assert_eq!(p[0].0, format!("C language support (clangd) is not installed in {PLACE} ({}).", megabytes(e.entry.size)));

    let tree = e.host_tree();
    for (rel, data) in clangd_files() {
        assert_eq!(std::fs::read(tree.join(rel)).unwrap(), data, "{rel}");
    }
    assert_eq!(std::fs::metadata(tree.join("bin/clangd")).unwrap().permissions().mode() & 0o7777, 0o500);
    assert_eq!(std::fs::metadata(tree.join("lib/clang/9/include/stddef.h")).unwrap().permissions().mode() & 0o7777, 0o400);
    let beside: Vec<_> = std::fs::read_dir(tree.parent().unwrap()).unwrap().map(|d| d.unwrap().file_name()).collect();
    assert_eq!(beside, ["tree"], "the host keeps no archive: {beside:?}");
    assert!(!e.local_archive().exists(), "this computer keeps no archive once it was sent");
    assert!(!e.comps.join(&e.entry.id).join(SV).join("tree").exists(), "the host's server is never unpacked here");
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert_eq!(st["components"]["lastError"], Value::Null);
    assert_eq!((e.server.hits(&e.url()), e.starts()), (1, 1));
    let unpacked: u64 = clangd_files().iter().map(|(_, d)| d.len() as u64).sum();
    assert_ne!(megabytes(unpacked), megabytes(e.entry.size), "the test's sizes must differ");
    assert_eq!(row(&st, "clangd"), format!("Installed (Ferrum's copy, {})", megabytes(unpacked)));

    // The next window: the host's tree runs; nothing is asked, fetched or sent.
    let st = e.run("main.c", &format!("settle\n{READY}\nsettle"));
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert!(prompts(&st, "components.lsp.clangd").is_empty(), "{}", st["toasts"]);
    assert_eq!((e.server.hits(&e.url()), e.starts()), (1, 2));

    // A header of the host's tree was changed: the server is not started from it any more,
    // and the install is offered again.
    let header = tree.join("lib/clang/9/include/stddef.h");
    std::fs::set_permissions(&header, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(&header, b"#define NULL 1\n").unwrap();
    let st = e.run("main.c", &format!("settle\n{MISSING}\n{PROMPTED}\nsettle"));
    assert_eq!(st["lsp"]["servers"][0]["status"], "NotInstalled", "{}", st["lsp"]);
    assert_eq!(prompts(&st, "components.lsp.clangd").len(), 1, "{}", st["toasts"]);
    assert_eq!(e.starts(), 2, "the changed tree ran");
}

/// gopls is missing on the host and the host has `go`: the install is offered with the place
/// named and runs the one command on the HOST, in a terminal there; then the Go file gets
/// its server from where the host's Go put it.
#[test]
fn gopls_is_built_by_the_hosts_go() {
    let e = env();
    e.put_go();
    let asked = e.root.join("asked.json");
    let st = e.run(
        "main.go",
        &format!(
            "settle\n{MISSING}\nwait-for 15000 /toasts contains \"Your Go can build it\"\nsettle\ndump-state {}\nclick-toast {GOPLS_LABEL}\n{READY}\nsettle\n{LIST}",
            asked.display()
        ),
    );
    let a = read(&asked);
    let p = prompts(&a, GOPLS_KEY);
    assert_eq!(p.len(), 1, "{}", a["toasts"]);
    assert_eq!(p[0].0, format!("Go language support (gopls) is not installed in {PLACE}. Your Go can build it: go install golang.org/x/tools/gopls@v0.25.0."));
    assert_eq!(p[0].1, vec![GOPLS_LABEL, "Not Now", "Don't Ask Again"]);
    assert_eq!(a["lsp"]["gopls"]["go"], e.bin.join("go").display().to_string(), "the host's go: {}", a["lsp"]["gopls"]);
    assert!(e.go_runs().is_empty() || e.go_runs() == [INSTALL_ARGS], "nothing but the install ever runs");
    assert_eq!(a["lsp"]["gopls"]["installs"], 0, "nothing runs before the choice: {}", a["lsp"]["gopls"]);

    assert_eq!(e.go_runs(), [INSTALL_ARGS]);
    let log = std::fs::read_to_string(e.go_log()).unwrap();
    assert!(!log.contains(&format!("cwd={}", e.ws.display())), "go ran in the folder: {log}");
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert_eq!(e.starts(), 1);
    assert_eq!(row(&st, "gopls"), format!("Installed with Go ({})", e.home.join("go/bin/gopls").display()));
}

/// A host without `go` gets no offer: the notification says to install Go there. A folder that
/// is not trusted gets none either, with `go` on the host, and `go` is never run.
#[test]
fn a_host_without_go_or_an_untrusted_folder_gets_no_offer() {
    let e = env();
    let st = e.run("main.go", &format!("settle\n{MISSING}\nwait-for 15000 /notifications contains \"No language server for Go\"\nsettle\n{LIST}"));
    assert!(prompts(&st, GOPLS_KEY).is_empty(), "{}", st["toasts"]);
    assert!(
        notifications(&st).iter().any(|n| n == "No language server for Go: `gopls` was not found. Install Go in WSL (https://go.dev/dl/): Ferrum then offers to build gopls with it, or set \"ferrum.lsp.servers\"."),
        "{:?}",
        notifications(&st)
    );
    assert_eq!(row(&st, "gopls"), "Not installed (needs Go)");

    let e = env();
    e.put_go();
    e.trust(false);
    let st = e.run("main.go", "settle\nsettle\ncmd ferrum.lsp.gopls.install\nsettle\nsettle");
    assert!(prompts(&st, GOPLS_KEY).is_empty(), "{}", st["toasts"]);
    assert_eq!(st["lsp"]["gopls"]["installs"], 0, "{}", st["lsp"]["gopls"]);
    assert!(e.go_runs().is_empty(), "go ran for an untrusted folder: {:?}", e.go_runs());
}

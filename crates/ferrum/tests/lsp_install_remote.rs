//! Language servers installed on a host: in a window on a WSL / SSH / container host a missing
//! server that the component list has for the HOST's platform is offered with the place named,
//! downloaded on this computer, sent over the open connection, checked there and started for
//! the open document. The real `ferrum` binary runs in scripted headless mode with
//! `--remote test+direct:<name>`, whose connection starts a real `ferrum-server` as a child
//! process (no `wsl.exe`); the "language server" is the deterministic `ferrum-fake-lsp`, served
//! by a `FakeRelease` on loopback. Nothing here touches the network, a real language server or
//! the real user's data.
#![cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]

mod common;

use ferrum_components::fake_release::{FakeRelease, Fault};
use ferrum_components::hash::{Sha256, to_hex};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// The server's own version, as its file is named: its folder in the store, whatever the
/// version of Ferrum.
const SV: &str = "2026-12-14";
const FAKE: &str = env!("CARGO_BIN_EXE_ferrum-fake-lsp");
/// Rust's default server: the command is the bare name `rust-analyzer`.
const SERVER: &str = "rust-analyzer";
const KEY: &str = "components.lsp.rust-analyzer";
/// The window's place, as every message names it.
const PLACE: &str = "WSL: Ubuntu";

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

fn this_arch() -> &'static str {
    std::env::consts::ARCH
}

/// The other Linux architecture: what the host says it has when a test makes it differ from
/// this computer's.
fn other_arch() -> &'static str {
    if this_arch() == "x86_64" { "aarch64" } else { "x86_64" }
}

fn id_for(arch: &str) -> String {
    format!("lsp-{SERVER}-linux-{arch}")
}

/// The component's file name, as a release names it.
fn file_for(arch: &str) -> String {
    format!("ferrum-lsp-{SERVER}-{SV}-linux-{arch}")
}

fn url_path(arch: &str) -> String {
    format!("/language-servers/{}", file_for(arch))
}

fn sha(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finish()
}

fn line(id: &str, file: &str, data: &[u8]) -> String {
    format!("{id}\t{file}\t{}\t{}\n", data.len(), to_hex(&sha(data)))
}

fn size_text(data: &[u8]) -> String {
    format!("{:.1} MB", data.len() as f64 / 1_000_000.0)
}

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    cfg: PathBuf,
    comps: PathBuf,
    manifest: PathBuf,
    ws: PathBuf,
    /// The home of the "host user": the host's store of language servers is below it.
    home: PathBuf,
    /// The only `PATH` entry, of the editor and of the host's login shell.
    bin: PathBuf,
    log: PathBuf,
    fake_cfg: PathBuf,
    /// The architecture the host says it has.
    arch: &'static str,
    /// What the release serves as the host's file.
    data: Vec<u8>,
    server: FakeRelease,
}

/// A trusted folder on the host with a Rust file, no `rust-analyzer` on the host's `PATH`, and a
/// component list with the server for the host's platform (`arch`) and for the other one. Only
/// the host's file is served: a request for the other one would fail.
fn env_for(arch: &'static str, data: Vec<u8>) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let (cfg, comps, ws, bin, home) = (root.join("cfg"), root.join("components"), root.join("ws"), root.join("bin"), root.join("home"));
    for d in [&cfg, &ws, &bin, &home, &root.join("install"), &root.join("docs")] {
        std::fs::create_dir_all(d).unwrap();
    }
    let not_hosts = if arch == "x86_64" { "aarch64" } else { "x86_64" };
    let manifest = root.join("components.tsv");
    std::fs::write(&manifest, format!("{}{}", line(&id_for(arch), &file_for(arch), &data), line(&id_for(not_hosts), &file_for(not_hosts), b"another platform's"))).unwrap();
    let server = FakeRelease::start(vec![(url_path(arch), data.clone())]).unwrap();
    std::fs::write(cfg.join("settings.json"), json!({ "ferrum.components.source": server.origin() }).to_string()).unwrap();
    std::fs::write(ws.join("main.rs"), "fn main() {}\n").unwrap();
    // The host's login shell: exactly this PATH, whatever the system's profile says.
    std::fs::write(home.join(".profile"), format!("export PATH=\"{}\"\n", bin.display())).unwrap();
    let log = root.join("fake.jsonl");
    let fake_cfg = root.join("fake.json");
    let hover = json!({ "result": { "contents": { "kind": "markdown", "value": "the host's server answers" } } });
    std::fs::write(&fake_cfg, json!({ "doc_dir": root.join("docs"), "log": log, "responses": { "textDocument/hover": hover } }).to_string()).unwrap();
    let e = Env { _dir: dir, root, cfg, comps, manifest, ws, home, bin, log, fake_cfg, arch, data, server };
    e.trust(true);
    e
}

/// A host of the other architecture than this computer's, so the file that is fetched and sent
/// can only be the host's.
fn env() -> Env {
    env_for(other_arch(), std::fs::read(FAKE).expect("ferrum-fake-lsp"))
}

impl Env {
    /// The trust record of the remote folder, as the app keys it (`test+<name>:<path>`).
    fn trust(&self, trusted: bool) {
        let store = self.cfg.join("workspace-trust.json");
        let _ = std::fs::remove_file(&store);
        let key = format!("test+Ubuntu:{}", self.ws.display());
        ferrum::trust::record_key_to(&store, &key, ferrum::trust::identity_full(&self.ws), trusted, None).unwrap();
    }

    fn id(&self) -> String {
        id_for(self.arch)
    }

    fn url(&self) -> String {
        url_path(self.arch)
    }

    /// Where this computer's store keeps the host's file.
    fn local_copy(&self) -> PathBuf {
        self.comps.join(self.id()).join(SV).join(file_for(self.arch))
    }

    /// Where the host keeps it.
    fn host_copy(&self) -> PathBuf {
        self.home.join(".ferrum-server").join("lsp").join(SERVER).join(&to_hex(&sha(&self.data))[..16]).join(file_for(self.arch))
    }

    fn host_has_nothing(&self) -> bool {
        !self.home.join(".ferrum-server").join("lsp").join(SERVER).exists()
    }

    /// Put `data` in this computer's store as the host's file, the way a commit leaves it.
    fn put_local(&self, data: &[u8]) {
        let p = self.local_copy();
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, data).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o500)).unwrap();
    }

    /// Runs `script` in a window on the host with `main.rs` open; the final state dump.
    fn run(&self, script: &str) -> Value {
        self.run_with(script, &[])
    }

    fn run_with(&self, script: &str, env: &[(&str, &str)]) -> Value {
        let sp = self.root.join("script.txt");
        let state = self.root.join("state-dump.json");
        let _ = std::fs::remove_file(&state);
        let open = format!("cmd workbench.test.open {{\"path\": \"{}\"}}\nwait-for 10000 /active/loaded == true\n", self.ws.join("main.rs").display());
        let prelude = "wait-for 30000 /remote/state == \"connected\"\nwait-for 20000 /workspace != null\nsettle\n";
        std::fs::write(&sp, format!("{prelude}{open}{script}\ndump-state {}\n", state.display())).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
        cmd.arg("--no-render").arg("--size").arg("1440x900").arg("--script").arg(&sp).arg("--remote").arg("test+direct:Ubuntu").arg(&self.ws);
        cmd.env("FERRUM_CONFIG_DIR", &self.cfg)
            .env("FERRUM_STATE_DIR", self.cfg.join("state"))
            .env("FERRUM_COMPONENTS_DIR", &self.comps)
            .env("FERRUM_INSTALL_DIR", self.root.join("install"))
            .env("FERRUM_TEST_COMPONENTS_MANIFEST", &self.manifest)
            .env("FERRUM_TEST_SERVER", server_bin())
            .env("FERRUM_SERVER_TEST_ARCH", self.arch)
            .env("FERRUM_FAKE_LSP", &self.fake_cfg)
            // The "host user": its home and shell.
            .env("HOME", &self.home)
            .env("SHELL", "/bin/sh")
            .env("PATH", &self.bin)
            .env("XDG_DATA_HOME", self.root.join("xdg"))
            .env("XDG_CONFIG_HOME", self.root.join("xdg-config"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("FERRUM_ROUTINES_OS_LOG", self.root.join("os.log"))
            .env("FERRUM_LOG", std::env::var("FERRUM_TEST_LOG").unwrap_or_else(|_| "warn".into()));
        for (k, v) in env {
            cmd.env(k, v);
        }
        let out = common::output(&mut cmd);
        let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        let tail: Vec<&str> = text.lines().rev().take(40).collect();
        assert_eq!(out.status.code(), Some(0), "ferrum failed: {}", tail.into_iter().rev().collect::<Vec<_>>().join("\n"));
        std::fs::read_to_string(&state).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null)
    }

    /// The methods the fake server received, in order.
    fn received(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter_map(|m| m["method"].as_str().map(str::to_string))
            .collect()
    }
}

/// `/toasts` of a dump with the prompt's key: (message, buttons).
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

fn status_has(st: &Value, needle: &str) -> bool {
    st["status"].as_array().unwrap().iter().any(|s| s.as_str().unwrap_or("").contains(needle))
}

fn shown(st: &Value) -> &Value {
    &st["components"]["serverPrompts"][SERVER]
}

fn read(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))).unwrap()
}

/// The rows of the open list: (label, description).
fn list(st: &Value) -> Vec<(String, String)> {
    let texts = |k: &str| st["quickInput"][k].as_array().unwrap_or_else(|| panic!("no list: {}", st["quickInput"])).iter().map(|x| x.as_str().unwrap_or("").to_string()).collect::<Vec<_>>();
    texts("items").into_iter().zip(texts("descriptions")).collect()
}

fn row(st: &Value, name: &str) -> String {
    list(st).into_iter().find(|(n, _)| n.starts_with(name)).unwrap_or_else(|| panic!("no row {name}: {}", st["quickInput"])).1
}

const MISSING: &str = "wait-for 15000 /status contains \"rust-analyzer: not installed\"";
const PROMPTED: &str = "wait-for 15000 /toasts contains \"language support\"";
const READY: &str = "wait-for 20000 /lsp/servers/0/status == \"Ready\"";
/// The transfer has ended and its channel is closed.
const SENT: &str = "wait-for 20000 /components/host/channel == false";
/// The list is open (the host has answered).
const LIST: &str = "cmd ferrum.lsp.manageServers\nwait-for 10000 /quickInput/placeholder contains \"Language servers in\"\nsettle";
/// The plain notification of a server that cannot be installed from here.
const PLAIN: &str = "No language server for Rust";

fn pick(text: &str) -> String {
    format!("type {text}\nsettle\nkey enter\nsettle")
}

/// The missing server is offered once with the place named. Install fetches the file of the
/// HOST's platform to this computer, sends it, and the open document gets its server on the host
/// without a restart. The next window finds it there: nothing is asked, fetched or sent.
#[test]
fn prompt_names_the_place_and_install_sends_the_hosts_file_and_starts_it() {
    let e = env();
    let asked = e.root.join("asked.json");
    let st = e.run(&format!(
        "settle\n{MISSING}\n{PROMPTED}\nsettle\ndump-state {}\nclick-toast Install\n{READY}\nsettle\n\
         key ctrl+k ctrl+i\nwait-for 5000 /lsp/hover/text contains \"the host's server answers\"\nkey escape\n{SENT}\nsettle\n\
         cmd workbench.view.extensions\nwait-for 10000 /components/scans > 0\nsettle",
        asked.display()
    ));
    let a = read(&asked);
    let p = prompts(&a);
    assert_eq!(p.len(), 1, "{}", a["toasts"]);
    assert_eq!(p[0].0, format!("Rust language support (rust-analyzer) is not installed in {PLACE} ({}).", size_text(&e.data)));
    assert_eq!(p[0].1, vec!["Install", "Not Now", "Don't Ask Again"]);
    assert_eq!(*shown(&a), 1, "{}", a["components"]);
    assert_eq!(a["components"]["host"]["platform"], format!("linux-{}", e.arch));
    assert!(!notifications(&a).iter().any(|n| n.contains(PLAIN)), "{:?}", notifications(&a));
    assert_eq!(a["lsp"]["servers"][0]["status"], "NotInstalled", "{}", a["lsp"]);
    assert_eq!(a["components"]["host"]["sending"], Value::Null, "nothing is sent before the click");
    assert_eq!(a["components"]["host"]["channel"], false);
    assert_eq!(a["components"]["jobs"], json!({}), "nothing is fetched before the click");

    // Downloaded here (the host's file, once) and checked.
    assert_eq!(std::fs::read(e.local_copy()).unwrap(), e.data);
    assert_eq!(e.server.hits(&e.url()), 1);
    assert_eq!(e.server.hits(&url_path(this_arch())), 0, "this computer's own file was never asked for");
    assert_eq!(st["components"]["lastError"], Value::Null);
    // On the host: at the place its server works out, a private program, the same bytes.
    let at = e.host_copy();
    assert_eq!(std::fs::read(&at).unwrap(), e.data);
    assert_eq!(std::fs::metadata(&at).unwrap().permissions().mode() & 0o7777, 0o500);
    assert_eq!(std::fs::read_dir(at.parent().unwrap()).unwrap().count(), 1);
    // Started on the host for the document that was open, and it answers.
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert_eq!(st["lsp"]["docs"].as_array().unwrap().len(), 1, "{}", st["lsp"]);
    assert!(!status_has(&st, "not installed") && !status_has(&st, "Sending"), "{}", st["status"]);
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
    assert_eq!(st["components"]["host"]["sending"], Value::Null);
    let got = e.received();
    for m in ["initialize", "textDocument/didOpen", "textDocument/hover"] {
        assert_eq!(got.iter().filter(|x| *x == m).count(), 1, "{m}: {got:?}");
    }
    // The Extensions view is about this computer: one row for the server (this computer's
    // file, which is not installed), none for the host's.
    let rows: Vec<&Value> = st["extensions"]["rows"].as_array().unwrap_or_else(|| panic!("no rows: {}", st["extensions"])).iter().filter(|r| r.to_string().contains("rust-analyzer")).collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].to_string().contains("Not installed"), "{rows:?}");

    // The next window: the host's copy runs, nothing is asked and nothing is fetched.
    std::fs::remove_file(&e.log).unwrap();
    let st = e.run(&format!("settle\n{READY}\nsettle"));
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert_eq!(*shown(&st), 0);
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
    assert_eq!(e.received().iter().filter(|x| *x == "initialize").count(), 1);
    assert_eq!(e.server.hits(&e.url()), 1);
}

/// A file this computer already has (installed for another host earlier, or from a file) is
/// sent without a download; the status menu's entry does the same as the prompt's button.
#[test]
fn a_file_already_on_this_computer_is_sent_without_a_download() {
    let e = env();
    e.put_local(&e.data);
    let menu = e.root.join("menu.json");
    let st = e.run(&format!(
        "settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Not Now\nsettle\ncmd ferrum.lsp.statusMenu\nsettle\ndump-state {}\n{}\n{READY}\n{SENT}\nsettle",
        menu.display(),
        pick("Install rust-analyzer")
    ));
    let m = read(&menu);
    let entry = format!("Install rust-analyzer ({})", size_text(&e.data));
    assert!(list(&m).iter().any(|(n, _)| *n == entry), "{}", m["quickInput"]);
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert_eq!(std::fs::read(e.host_copy()).unwrap(), e.data);
    assert_eq!(e.server.hits(&e.url()), 0, "nothing was downloaded");
    assert_eq!(e.received().iter().filter(|x| *x == "initialize").count(), 1);
}

/// A download whose bytes differ from the list's entry is refused on this computer: nothing is
/// sent, nothing is on the host, the server stays "not installed". A damaged copy in this
/// computer's store is not sent either: it is fetched again, and the good bytes go to the host.
#[test]
fn what_fails_its_check_here_is_never_sent() {
    let e = env();
    e.server.set_fault(&e.url(), Some(Fault::Tamper));
    const REFUSED: &str = "The download did not match the expected checksum. Nothing was installed.";
    let st = e.run(&format!("settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Install\nwait-for 15000 /notifications contains \"{REFUSED}\"\nsettle"));
    assert!(notifications(&st).iter().any(|n| n == REFUSED), "{:?}", notifications(&st));
    assert_eq!(st["lsp"]["servers"][0]["status"], "NotInstalled", "{}", st["lsp"]);
    assert!(status_has(&st, "not installed"), "{}", st["status"]);
    assert!(!e.local_copy().exists());
    assert!(e.host_has_nothing(), "nothing reached the host");
    assert_eq!(st["components"]["host"]["sending"], Value::Null);
    assert!(e.received().is_empty(), "nothing was started");

    // A damaged copy of the right size here, a good release: fetched again, then sent.
    e.server.set_fault(&e.url(), None);
    let mut bad = e.data.clone();
    let i = bad.len() / 2;
    bad[i] ^= 0x55;
    e.put_local(&bad);
    let before = e.server.hits(&e.url());
    let st = e.run(&format!("settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Install\n{READY}\n{SENT}\nsettle"));
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert_eq!(e.server.hits(&e.url()), before + 1, "fetched again, once");
    assert_eq!(std::fs::read(e.local_copy()).unwrap(), e.data);
    assert_eq!(std::fs::read(e.host_copy()).unwrap(), e.data, "only the good bytes are on the host");
}

/// "Don't Ask Again" is remembered for the server: the next window asks nothing, and the status
/// menu still offers it.
#[test]
fn dont_ask_again_is_remembered() {
    let e = env();
    let st = e.run(&format!("settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Don't Ask Again\nsettle"));
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
    let st = e.run(&format!("settle\n{MISSING}\nsettle\nsettle\ncmd ferrum.lsp.statusMenu\nsettle"));
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
    assert_eq!(*shown(&st), 0, "{}", st["components"]);
    assert!(status_has(&st, "not installed"), "{}", st["status"]);
    assert!(list(&st).iter().any(|(n, _)| n.starts_with("Install rust-analyzer")), "{}", st["quickInput"]);
    assert!(e.host_has_nothing());
    assert_eq!(e.server.hits(&e.url()), 0);
}

/// "Language Servers..." in a window on a host: the host's states, install to the host, remove
/// from the host. A server on the host's `PATH` is shown with its path there and left alone.
#[test]
fn the_list_shows_the_hosts_states_installs_and_removes() {
    let e = env();
    // `ty` is the host user's own program.
    std::os::unix::fs::symlink(FAKE, e.bin.join("ty")).unwrap();
    let (first, installed, removing, removed) = (e.root.join("first.json"), e.root.join("installed.json"), e.root.join("removing.json"), e.root.join("removed.json"));
    let st = e.run(&format!(
        "settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Not Now\nsettle\n{LIST}\ndump-state {}\n{}\n{READY}\n{SENT}\nsettle\n\
         {LIST}\ndump-state {}\n{}\ndump-state {}\n{}\nwait-for 10000 /notifications contains \"Removed rust-analyzer\"\n{SENT}\nwait-for 15000 /lsp/servers/0/status == \"NotInstalled\"\nsettle\ndump-state {}\n{LIST}",
        first.display(),
        pick("Rust"),
        installed.display(),
        pick("Rust"),
        removing.display(),
        pick("Remove"),
        removed.display(),
    ));
    let a = read(&first);
    assert_eq!(a["quickInput"]["placeholder"], format!("Language servers in {PLACE}"));
    assert_eq!(list(&a).len(), 7, "{}", a["quickInput"]);
    assert_eq!(row(&a, "clangd"), "Not available for this host");
    assert_eq!(row(&a, "gopls"), "Not installed (needs Go)");
    assert_eq!(row(&a, "rust-analyzer"), format!("Not installed ({})", size_text(&e.data)));
    assert_eq!(row(&a, "ty"), format!("On PATH ({})", e.bin.join("ty").display()), "the host's login PATH");
    assert_eq!(row(&a, "Marksman"), "Not available for this host");
    assert_eq!(row(&a, "Taplo"), "Not available for this host");
    // Picked: installed to the host and started for the open document.
    let b = read(&installed);
    assert_eq!(row(&b, "rust-analyzer"), format!("Installed (Ferrum's copy, {})", size_text(&e.data)));
    assert_eq!(b["lsp"]["servers"][0]["status"], "Ready", "{}", b["lsp"]);
    assert_eq!(e.server.hits(&e.url()), 1);
    // Picked again: Remove or Keep, with the place.
    let c = read(&removing);
    assert_eq!(c["quickInput"]["placeholder"], format!("rust-analyzer (Rust language server) is installed in {PLACE}"));
    assert_eq!(list(&c), vec![("Remove rust-analyzer".to_string(), format!("Ferrum's copy in {PLACE}")), ("Keep".to_string(), String::new())]);
    // Removed from the host; this computer's copy stays for the next host.
    assert!(notifications(&st).iter().any(|n| *n == format!("Removed rust-analyzer from {PLACE}.")), "{:?}", notifications(&st));
    assert!(e.host_has_nothing());
    assert!(e.local_copy().is_file());
    assert_eq!(row(&st, "rust-analyzer"), format!("Not installed ({})", size_text(&e.data)));
    // The server that ran from the host's copy was stopped before the file went, and the prompt
    // does not offer it again in this session.
    let d = read(&removed);
    assert_eq!(d["lsp"]["servers"][0]["status"], "NotInstalled", "{}", d["lsp"]);
    assert!(prompts(&d).is_empty(), "{}", d["toasts"]);
    assert_eq!(*shown(&d), 1, "only the first prompt of the session: {}", d["components"]);
    let got = e.received();
    assert_eq!((got.iter().filter(|m| *m == "initialize").count(), got.iter().filter(|m| *m == "shutdown").count()), (1, 1), "{got:?}");
}

/// A host whose platform has no entry in the list, and a host whose Ferrum server does not keep
/// language servers: the plain notification, no prompt, no status menu entry, nothing fetched.
#[test]
fn a_host_that_cannot_be_served_keeps_the_plain_notification() {
    for (what, extra) in [("a platform without an entry", ("FERRUM_SERVER_TEST_ARCH", "riscv64")), ("a server without the store", ("FERRUM_SERVER_WITHOUT_CAPS", "lsp-install"))] {
        let e = env_for(this_arch(), std::fs::read(FAKE).unwrap());
        let st = e.run_with(&format!("settle\n{MISSING}\nwait-for 15000 /notifications contains \"{PLAIN}\"\nsettle\ncmd ferrum.lsp.statusMenu\nsettle"), &[extra]);
        assert!(prompts(&st).is_empty(), "{what}: {}", st["toasts"]);
        assert_eq!(*shown(&st), 0, "{what}");
        let plain: Vec<String> = notifications(&st).into_iter().filter(|n| n.contains(PLAIN)).collect();
        assert_eq!(plain.len(), 1, "{what}: {plain:?}");
        assert!(plain[0].contains("`rust-analyzer` was not found"), "{what}: {plain:?}");
        assert_eq!(st["components"]["host"]["platform"], Value::Null, "{what}");
        assert!(!list(&st).iter().any(|(n, _)| n.starts_with("Install ")), "{what}: {}", st["quickInput"]);
        assert_eq!(e.server.hits(&e.url()), 0, "{what}");
        assert!(e.host_has_nothing(), "{what}");
    }
}

/// An untrusted folder on the host: no prompt, nothing fetched or sent, and a copy the host
/// already has is not started.
#[test]
fn an_untrusted_folder_gets_no_prompt_and_no_stored_server() {
    let e = env();
    // The host has the server from an earlier, trusted window.
    let st = e.run(&format!("settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Install\n{READY}\n{SENT}\nsettle"));
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert!(e.host_copy().is_file());
    std::fs::remove_file(&e.log).unwrap();
    let hits = e.server.hits(&e.url());
    e.trust(false);
    let st = e.run("wait 800\nsettle\ncmd ferrum.lsp.statusMenu\nsettle");
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
    assert_eq!(*shown(&st), 0);
    assert!(!list(&st).iter().any(|(n, _)| n.starts_with("Install ")), "{}", st["quickInput"]);
    assert!(e.received().is_empty(), "the stored server ran for an untrusted folder");
    assert_eq!(e.server.hits(&e.url()), hits);
}

/// A server the host cannot execute (here: a file that says its C library is too old and exits):
/// one notification with the place and the reason, "not installed" in the status bar, no
/// restarts, and it is not offered again.
#[test]
fn a_server_the_host_cannot_run_is_said_once() {
    let script = b"#!/bin/sh\necho \"rust-analyzer: /lib/x86_64-linux-gnu/libc.so.6: version \\`GLIBC_2.39' not found (required by rust-analyzer)\" >&2\nexit 1\n".to_vec();
    let e = env_for(other_arch(), script);
    const CANNOT: &str = "rust-analyzer cannot run in WSL: Ubuntu";
    let st = e.run(&format!(
        "settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Install\nwait-for 20000 /notifications contains \"{CANNOT}\"\n{SENT}\nwait 600\nsettle\n{MISSING}\ncmd ferrum.lsp.statusMenu\nsettle"
    ));
    let said: Vec<String> = notifications(&st).into_iter().filter(|n| n.contains(CANNOT)).collect();
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(
        said[0],
        "rust-analyzer cannot run in WSL: Ubuntu: this system lacks what it needs (rust-analyzer: /lib/x86_64-linux-gnu/libc.so.6: version `GLIBC_2.39' not found (required by rust-analyzer)). Install rust-analyzer there yourself."
    );
    assert_eq!(st["lsp"]["servers"][0]["status"], "NotInstalled", "{}", st["lsp"]);
    assert!(status_has(&st, "rust-analyzer: not installed"), "{}", st["status"]);
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
    assert_eq!(st["components"]["host"]["cannotRun"], json!([SERVER]));
    assert!(!list(&st).iter().any(|(n, _)| n.starts_with("Install ")), "not offered again: {}", st["quickInput"]);
    assert!(!notifications(&st).iter().any(|n| n.contains("crashed too often")), "{:?}", notifications(&st));
    let log = st["lsp"]["log"].to_string();
    assert!(!log.contains("restart #"), "it was restarted: {log}");
    // The file is on the host (the user may remove it from the list); it was sent once.
    assert!(e.host_copy().is_file());
    assert_eq!(e.server.hits(&e.url()), 1);
}

/// An offline computer: the host's file is brought in with "Install from File..." in the window
/// on the host. That stores it here and sends nothing; the next Install sends it, with no
/// download. A language server file of a platform that is neither this computer's nor the
/// host's is still refused.
#[test]
fn install_from_file_takes_the_hosts_file_and_install_sends_it() {
    let e = env();
    // The list also names the Windows file; nothing in this window can use it.
    let windows = format!("ferrum-lsp-{SERVER}-{SV}-windows-x86_64.exe");
    let mut list = std::fs::read_to_string(&e.manifest).unwrap();
    list.push_str(&line(&format!("lsp-{SERVER}-windows-x86_64"), &windows, b"a Windows program"));
    std::fs::write(&e.manifest, list).unwrap();
    let from = e.root.join("from");
    std::fs::create_dir_all(&from).unwrap();
    std::fs::write(from.join(file_for(e.arch)), &e.data).unwrap();
    std::fs::write(from.join(&windows), b"a Windows program").unwrap();
    let stored = e.root.join("stored.json");
    let st = e.run(&format!(
        "settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Not Now\nsettle\n\
         cmd ferrum.components.installFromFile\ndialog pick {}\nwait-for 10000 /notifications contains \"not a component\"\nsettle\n\
         cmd ferrum.components.installFromFile\ndialog pick {}\nwait-for 10000 /notifications contains \"Installed: \"\nsettle\nwait 500\nsettle\ndump-state {}\n\
         cmd ferrum.lsp.statusMenu\nsettle\n{}\n{READY}\n{SENT}\nsettle",
        from.join(&windows).display(),
        from.join(file_for(e.arch)).display(),
        stored.display(),
        pick("Install rust-analyzer")
    ));
    // Stored here; nothing was sent or started by that alone.
    let a = read(&stored);
    assert_eq!(std::fs::read(e.local_copy()).unwrap(), e.data);
    assert_eq!(a["lsp"]["servers"][0]["status"], "NotInstalled", "{}", a["lsp"]);
    assert_eq!(a["components"]["host"]["sending"], Value::Null);
    assert!(!e.comps.join(format!("lsp-{SERVER}-windows-x86_64")).exists(), "the Windows file was stored");
    // The click sent it and the host started it.
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert_eq!(std::fs::read(e.host_copy()).unwrap(), e.data);
    assert_eq!(e.server.hits(&e.url()), 0, "nothing was downloaded");
}

/// Nothing asked on one host is acted on at another. Install is clicked in a window on host A;
/// while the download runs the window moves to host B, which has the same platform. The file
/// arrives: it stays on this computer, nothing is sent to B and nothing starts there. B asks
/// its own question. A prompt that was on screen for A is gone after the move.
#[test]
fn a_host_switch_drops_what_was_asked_on_the_old_host() {
    let e = env();
    // Host B's folder, trusted, with a Rust file.
    let ws_b = e.root.join("ws-b");
    std::fs::create_dir_all(&ws_b).unwrap();
    std::fs::write(ws_b.join("main.rs"), "fn main() {}\n").unwrap();
    let store = e.cfg.join("workspace-trust.json");
    ferrum::trust::record_key_to(&store, &format!("test+Other:{}", ws_b.display()), ferrum::trust::identity_full(&ws_b), true, None).unwrap();
    let to_b = format!(
        "cmd workbench.test.openRecent {{\"id\": \"\\u0000test+Other:{}\"}}\nwait-for 30000 /remote/label == \"WSL: Other\"\nwait-for 30000 /remote/state == \"connected\"\nwait-for 20000 /workspace != null\nsettle",
        ws_b.display()
    );
    let open_b = format!("cmd workbench.test.open {{\"path\": \"{}\"}}\nwait-for 10000 /active/loaded == true", ws_b.join("main.rs").display());

    // The download stops after its first bytes until the file `release` exists.
    let release = e.root.join("release");
    e.server.set_fault(&e.url(), Some(Fault::HoldUntil { after: 1000, release: release.clone() }));
    let (moved, asked_b) = (e.root.join("moved.json"), e.root.join("asked-b.json"));
    let st = e.run(&format!(
        "settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Install\nwait-for 15000 /components/host/wanted contains \"{id}\"\nwait-for 15000 /components/jobs/{id}/done > 0\n\
         {to_b}\ndump-state {}\n{open_b}\n{MISSING}\n{PROMPTED}\nsettle\ndump-state {}\n\
         write-file {} go\nwait-for 20000 /components/installed/{id} == \"downloaded\"\nwait 800\nsettle",
        moved.display(),
        asked_b.display(),
        release.display(),
        id = e.id(),
    ));
    // After the move: the download still runs, but it is no longer for any host.
    let m = read(&moved);
    assert_eq!(m["remote"]["label"], "WSL: Other");
    assert_eq!(m["components"]["host"]["wanted"], json!([]), "{}", m["components"]["host"]);
    assert!(prompts(&m).is_empty(), "{}", m["toasts"]);
    // B asks its own question, naming itself.
    let b = read(&asked_b);
    let p = prompts(&b);
    assert_eq!(p.len(), 1, "{}", b["toasts"]);
    assert_eq!(p[0].0, format!("Rust language support (rust-analyzer) is not installed in WSL: Other ({}).", size_text(&e.data)));
    // The file arrived: kept here, sent nowhere, started nowhere.
    assert_eq!(std::fs::read(e.local_copy()).unwrap(), e.data);
    assert!(e.host_has_nothing(), "the file was sent to a host nobody clicked Install for");
    assert_eq!(st["components"]["host"]["sending"], Value::Null);
    assert_eq!(st["components"]["host"]["channel"], false);
    assert_eq!(st["lsp"]["servers"][0]["status"], "NotInstalled", "{}", st["lsp"]);
    assert!(status_has(&st, "rust-analyzer: not installed"), "{}", st["status"]);
    assert_eq!(prompts(&st).len(), 1, "B's question is still there: {}", st["toasts"]);
    assert!(e.received().is_empty(), "a server was started");
    assert_eq!(e.server.hits(&e.url()), 1);
    // B's own Install now finds the file on this computer and sends it: no second download.
    let st = e.run(&format!("{to_b}\n{open_b}\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Install\n{READY}\n{SENT}\nsettle"));
    assert_eq!(st["remote"]["label"], "WSL: Other");
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert_eq!(e.server.hits(&e.url()), 1);

    // A prompt on screen for A, not clicked: gone with the move, and its host is not B's.
    let e = env();
    std::fs::create_dir_all(e.root.join("ws-b")).unwrap();
    let to_b = to_b.replace(&ws_b.display().to_string(), &e.root.join("ws-b").display().to_string());
    let st = e.run(&format!("settle\n{MISSING}\n{PROMPTED}\nsettle\n{to_b}\nwait 300\nsettle"));
    assert_eq!(st["remote"]["label"], "WSL: Other");
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
    assert!(e.host_has_nothing() && !e.local_copy().exists());
    assert_eq!(e.server.hits(&e.url()), 0);
}

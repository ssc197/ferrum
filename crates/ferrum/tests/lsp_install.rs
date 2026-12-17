//! Language servers installed on demand: a missing server that the component list has for this
//! platform is offered, downloaded, checked and started for the open document, on the real
//! `ferrum` binary in scripted headless mode. The "server" is the deterministic `ferrum-fake-lsp`,
//! served by a `FakeRelease` on loopback under the name the list gives it; nothing here touches
//! the network, a real language server or the real user's data.
#![cfg(any(
    all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")),
    all(windows, target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64")
))]

mod common;

use ferrum_components::fake_release::{FakeRelease, Fault};
use ferrum_components::hash::{Sha256, to_hex};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

const VER: &str = env!("CARGO_PKG_VERSION");
const FAKE: &str = env!("CARGO_BIN_EXE_ferrum-fake-lsp");
/// Rust's default server: the command is the bare name `rust-analyzer`.
const SERVER: &str = "rust-analyzer";
const KEY: &str = "components.lsp.rust-analyzer";

fn platform() -> &'static str {
    ferrum_components::lsp::this_platform().expect("a platform with language servers")
}

fn id() -> String {
    ferrum_components::lsp::id_here(SERVER).unwrap()
}

/// The server's own version, which its file name carries and the store keeps it under.
const SV: &str = "2026-12-14";

fn file_of(version: &str, platform: &str) -> String {
    format!("ferrum-lsp-{SERVER}-{version}-{platform}{}", if platform.starts_with("windows") { ".exe" } else { "" })
}

/// The component's file name, as a release names it.
fn file() -> String {
    file_of(SV, platform())
}

/// Where the release serves it: under the one tag all versions of Ferrum share.
fn url_path() -> String {
    format!("/language-servers/{}", file())
}

/// Where a release of this version of Ferrum would serve it, and never does.
fn versioned_url_path() -> String {
    format!("/v{VER}/{}", file())
}

/// The bytes of the served "language server".
fn server_bytes() -> Vec<u8> {
    std::fs::read(FAKE).expect("ferrum-fake-lsp")
}

fn line(id: &str, file: &str, data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    format!("{id}\t{file}\t{}\t{}\n", data.len(), to_hex(&h.finish()))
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
    /// The only `PATH` entry of the editor: empty unless a test puts a program there.
    bin: PathBuf,
    log: PathBuf,
    fake_cfg: PathBuf,
    server: FakeRelease,
}

/// A trusted folder with a Rust file, no `rust-analyzer` on `PATH`, and a component list that has
/// the server for this platform (and for another one, which is never offered here).
fn env() -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let (cfg, comps, ws, bin) = (root.join("cfg"), root.join("components"), root.join("ws"), root.join("bin"));
    for d in [&cfg, &ws, &bin, &root.join("install"), &root.join("home"), &root.join("docs")] {
        std::fs::create_dir_all(d).unwrap();
    }
    let data = server_bytes();
    let other = if platform() == "linux-x86_64" { "linux-aarch64" } else { "linux-x86_64" };
    let manifest = root.join("components.tsv");
    std::fs::write(&manifest, format!("{}{}", line(&id(), &file(), &data), line(&format!("lsp-{SERVER}-{other}"), &file_of(SV, other), b"another platform's"))).unwrap();
    let server = FakeRelease::start(vec![(url_path(), data)]).unwrap();
    std::fs::write(cfg.join("settings.json"), json!({ "ferrum.components.source": server.origin() }).to_string()).unwrap();
    std::fs::write(ws.join("main.rs"), "fn main() {}\n").unwrap();
    let log = root.join("fake.jsonl");
    let fake_cfg = root.join("fake.json");
    let hover = json!({ "result": { "contents": { "kind": "markdown", "value": "the installed server answers" } } });
    std::fs::write(&fake_cfg, json!({ "doc_dir": root.join("docs"), "log": log, "responses": { "textDocument/hover": hover } }).to_string()).unwrap();
    trust(&cfg, &ws, true);
    Env { _dir: dir, root, cfg, comps, manifest, ws, bin, log, fake_cfg, server }
}

fn trust(cfg: &Path, ws: &Path, trusted: bool) {
    let store = cfg.join("workspace-trust.json");
    let _ = std::fs::remove_file(&store);
    ferrum::trust::record_to(&store, ws, trusted).unwrap();
}

impl Env {
    fn stored(&self) -> PathBuf {
        self.comps.join(id()).join(SV).join(file())
    }

    /// Put `data` in the store as the server's file, the way a commit leaves it.
    fn put_stored(&self, data: &[u8]) {
        self.put_at(&self.stored(), data);
    }

    /// Put `data` at `p` in the store, the way a commit leaves a server's file.
    fn put_at(&self, p: &Path, data: &[u8]) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, data).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o500)).unwrap();
        }
    }

    /// Runs `script` on the folder with `main.rs` open; returns the exit code, the output and the
    /// final state dump.
    fn run(&self, script: &str) -> Value {
        let sp = self.root.join("script.txt");
        let state = self.root.join("state-dump.json");
        let _ = std::fs::remove_file(&state);
        std::fs::write(&sp, format!("{script}\ndump-state {}\n", state.display())).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
        cmd.arg("--no-render").arg("--size").arg("1440x900").arg("--script").arg(&sp).arg(&self.ws).arg(self.ws.join("main.rs"));
        cmd.env("FERRUM_CONFIG_DIR", &self.cfg)
            .env("FERRUM_STATE_DIR", self.cfg.join("state"))
            .env("FERRUM_COMPONENTS_DIR", &self.comps)
            .env("FERRUM_INSTALL_DIR", self.root.join("install"))
            .env("FERRUM_TEST_COMPONENTS_MANIFEST", &self.manifest)
            .env("FERRUM_FAKE_LSP", &self.fake_cfg)
            .env("HOME", self.root.join("home"))
            .env("PATH", &self.bin)
            .env("FERRUM_ROUTINES_OS_LOG", self.root.join("os.log"))
            .env("XDG_CONFIG_HOME", self.root.join("xdg-config"))
            .env("FERRUM_LOG", "warn");
        let out = common::output(&mut cmd);
        let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert_eq!(out.status.code(), Some(0), "ferrum failed: {text}");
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

const MISSING: &str = "wait-for 15000 /status contains \"rust-analyzer: not installed\"";
const PROMPTED: &str = "wait-for 15000 /toasts contains \"language support\"";
const READY: &str = "wait-for 20000 /lsp/servers/0/status == \"Ready\"";
/// A server that ran and whose program is gone (the status bar keeps the name the server gave).
const STOPPED_MISSING: &str = "wait-for 15000 /lsp/servers/0/status == \"NotInstalled\"";
/// The plain notification of a server that cannot be installed from here.
const PLAIN: &str = "No language server for Rust";

/// The missing server is offered once, in place of the plain notification; Install downloads and
/// checks it and the open document gets its server without a restart. The next start runs it from
/// the store and asks nothing.
#[test]
fn prompt_then_install_starts_the_server_for_the_open_document() {
    let e = env();
    let asked = e.root.join("asked.json");
    let st = e.run(&format!(
        "settle\n{MISSING}\n{PROMPTED}\nsettle\ndump-state {}\nclick-toast Install\n{READY}\nsettle\n\
         key ctrl+k ctrl+i\nwait-for 5000 /lsp/hover/text contains \"the installed server answers\"\nkey escape\nsettle",
        asked.display()
    ));
    let a: Value = serde_json::from_str(&std::fs::read_to_string(&asked).unwrap()).unwrap();
    let p = prompts(&a);
    assert_eq!(p.len(), 1, "{}", a["toasts"]);
    assert_eq!(p[0].0, format!("Rust language support (rust-analyzer) is not installed ({}).", size_text(&server_bytes())));
    assert_eq!(p[0].1, vec!["Install", "Not Now", "Don't Ask Again"]);
    assert_eq!(*shown(&a), 1, "{}", a["components"]);
    assert!(!notifications(&a).iter().any(|n| n.contains(PLAIN)), "{:?}", notifications(&a));
    assert_eq!(a["lsp"]["servers"][0]["status"], "NotInstalled", "{}", a["lsp"]);

    // Downloaded and checked: the store holds the served bytes, as a program nobody may write.
    assert_eq!(std::fs::read(e.stored()).unwrap(), server_bytes());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(e.stored()).unwrap().permissions().mode() & 0o777, 0o500);
    }
    assert_eq!(st["components"]["installed"][id()], "downloaded", "{}", st["components"]);
    assert_eq!(st["components"]["lastError"], Value::Null);
    // Started for the document that was open, and it answers.
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert_eq!(st["lsp"]["docs"].as_array().unwrap().len(), 1, "{}", st["lsp"]);
    assert!(!status_has(&st, "not installed"), "{}", st["status"]);
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
    assert!(!notifications(&st).iter().any(|n| n.contains(PLAIN)), "{:?}", notifications(&st));
    let got = e.received();
    for m in ["initialize", "textDocument/didOpen", "textDocument/hover"] {
        assert_eq!(got.iter().filter(|x| *x == m).count(), 1, "{m}: {got:?}");
    }
    assert_eq!(e.server.hits(&url_path()), 1);

    // The next start: the installed server runs, nothing is asked and nothing is fetched.
    std::fs::remove_file(&e.log).unwrap();
    let st = e.run(&format!("settle\n{READY}\nsettle"));
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert_eq!(*shown(&st), 0);
    assert!(st["toasts"].as_array().unwrap().is_empty(), "{}", st["toasts"]);
    assert_eq!(e.received().iter().filter(|x| *x == "initialize").count(), 1);
    assert_eq!(e.server.hits(&url_path()), 1);
    // The file came from the release all versions share, never from this version's.
    assert_eq!(e.server.hits(&versioned_url_path()), 0);
}

/// "Not Now" is for this session: a later start of the same server asks nothing more, the next
/// session asks again.
#[test]
fn not_now_asks_again_next_session_only() {
    let e = env();
    let st = e.run(&format!("settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Not Now\nsettle\ncmd ferrum.lsp.restartServer\nsettle\n{MISSING}\nsettle"));
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
    assert_eq!(*shown(&st), 1, "asked once: {}", st["components"]);
    assert!(status_has(&st, "not installed"), "{}", st["status"]);
    assert!(!e.stored().exists());
    let st = e.run(&format!("settle\n{MISSING}\n{PROMPTED}\nsettle"));
    assert_eq!(prompts(&st).len(), 1, "{}", st["toasts"]);
    assert_eq!(*shown(&st), 1);
}

/// "Don't Ask Again" is remembered: the next start opens the Rust file and asks nothing.
#[test]
fn dont_ask_again_is_remembered() {
    let e = env();
    let st = e.run(&format!("settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Don't Ask Again\nsettle"));
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
    let st = e.run(&format!("settle\n{MISSING}\nsettle\nsettle"));
    assert!(st["toasts"].as_array().unwrap().is_empty(), "{}", st["toasts"]);
    assert_eq!(*shown(&st), 0, "{}", st["components"]);
    assert!(status_has(&st, "not installed"), "{}", st["status"]);
    // The status menu still offers it.
    let st = e.run(&format!("settle\n{MISSING}\nsettle\ncmd ferrum.lsp.statusMenu\nsettle"));
    assert!(st["quickInput"]["items"].as_array().unwrap().iter().any(|i| i.as_str().unwrap_or("").starts_with("Install rust-analyzer")), "{}", st["quickInput"]);
}

/// A download whose bytes differ from the list's entry is refused: the error says so, nothing is
/// left in the store and the server stays "not installed". The next try, with the right bytes, works.
#[test]
fn tampered_download_is_refused_and_can_be_tried_again() {
    let e = env();
    e.server.set_fault(&url_path(), Some(Fault::Tamper));
    const REFUSED: &str = "The download did not match the expected checksum. Nothing was installed.";
    let st = e.run(&format!("settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Install\nwait-for 15000 /notifications contains \"{REFUSED}\"\nsettle"));
    assert!(notifications(&st).iter().any(|n| n == REFUSED), "{:?}", notifications(&st));
    assert_eq!(st["components"]["lastError"][0], id(), "{}", st["components"]);
    assert_eq!(st["components"]["installed"][id()], Value::Null);
    assert_eq!(st["lsp"]["servers"][0]["status"], "NotInstalled", "{}", st["lsp"]);
    assert!(status_has(&st, "not installed"), "{}", st["status"]);
    assert!(!e.stored().exists());
    let partial = e.comps.join(".partial");
    assert!(!partial.exists() || std::fs::read_dir(&partial).unwrap().next().is_none(), "a partial file was left");
    assert!(e.received().is_empty(), "nothing was started");
    // The same session can try again from the status menu; here the next session does, from the prompt.
    e.server.set_fault(&url_path(), None);
    let st = e.run(&format!("settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Install\n{READY}\nsettle"));
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert_eq!(std::fs::read(e.stored()).unwrap(), server_bytes());
}

/// A copy in the store whose bytes are not the list's is never started: the server is still
/// missing and is offered again.
#[test]
fn a_damaged_copy_in_the_store_is_not_started() {
    let e = env();
    let mut bad = server_bytes();
    let i = bad.len() / 2;
    bad[i] ^= 0x55;
    e.put_stored(&bad);
    let st = e.run(&format!("settle\n{MISSING}\n{PROMPTED}\nsettle"));
    assert_eq!(st["lsp"]["servers"][0]["status"], "NotInstalled", "{}", st["lsp"]);
    assert_eq!(prompts(&st).len(), 1, "{}", st["toasts"]);
    assert!(e.received().is_empty(), "the damaged copy ran");
}

/// The program on `PATH` comes first: nothing is asked, and it is the one that runs even with the
/// component in the store (here a file that is no program at all: had it been started, no server
/// would be ready).
#[test]
fn the_program_on_path_wins() {
    let e = env();
    let on_path = e.bin.join(format!("{SERVER}{}", if cfg!(windows) { ".exe" } else { "" }));
    std::fs::copy(FAKE, &on_path).unwrap();
    let junk = b"not a program\n".repeat(64);
    std::fs::write(&e.manifest, line(&id(), &file(), &junk)).unwrap();
    e.put_stored(&junk);
    let st = e.run(&format!("settle\n{READY}\nsettle"));
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert!(st["toasts"].as_array().unwrap().is_empty(), "{}", st["toasts"]);
    assert_eq!(*shown(&st), 0);
    assert_eq!(e.received().iter().filter(|x| *x == "initialize").count(), 1);
    assert_eq!(e.server.hits(&url_path()), 0);
    assert_eq!(std::fs::read(e.stored()).unwrap(), junk, "the store's copy is untouched");
}

/// A command the user set to another program, or to a path, is never served from the store.
#[test]
fn a_command_that_is_not_the_bare_name_gets_no_installed_server() {
    let e = env();
    e.put_stored(&server_bytes());
    for command in [if cfg!(windows) { r"C:\nonexistent\rust-analyzer.exe" } else { "/nonexistent/rust-analyzer" }, "rust-analyzer-nightly"] {
        std::fs::write(
            e.cfg.join("settings.json"),
            json!({ "ferrum.components.source": e.server.origin(), "ferrum.lsp.servers": { "rust": { "command": command } } }).to_string(),
        )
        .unwrap();
        let st = e.run("settle\nwait-for 15000 /status contains \"not installed\"\nsettle");
        assert_eq!(st["lsp"]["servers"][0]["status"], "NotInstalled", "{command}: {}", st["lsp"]);
        assert!(prompts(&st).is_empty(), "{command}: {}", st["toasts"]);
        assert!(notifications(&st).iter().any(|n| n.contains(PLAIN)), "{command}: {:?}", notifications(&st));
    }
    assert!(e.received().is_empty(), "the store's copy ran");
}

/// With no entry for this platform (a development build's empty list, or a list that has the
/// server for another platform only) the notification is the one a missing server always had.
#[test]
fn no_entry_keeps_the_plain_notification() {
    let hint = if cfg!(windows) { "in PowerShell" } else { "in a terminal" };
    let want = format!("No language server for Rust: `rust-analyzer` was not found. Install it {hint} with `rustup component add rust-analyzer`, or set \"ferrum.lsp.servers\".");
    let other = if platform() == "linux-x86_64" { "linux-aarch64" } else { "linux-x86_64" };
    for tsv in [String::new(), line(&format!("lsp-{SERVER}-{other}"), &file_of(SV, other), b"another platform's")] {
        let e = env();
        std::fs::write(&e.manifest, &tsv).unwrap();
        let st = e.run(&format!("settle\n{MISSING}\nwait-for 15000 /notifications contains \"{PLAIN}\"\nsettle\ncmd ferrum.lsp.statusMenu\nsettle"));
        assert_eq!(notifications(&st).iter().filter(|n| n.contains(PLAIN)).collect::<Vec<_>>(), vec![&want], "{tsv:?}");
        assert!(prompts(&st).is_empty(), "{tsv:?}: {}", st["toasts"]);
        assert_eq!(*shown(&st), 0);
        let items = st["quickInput"]["items"].as_array().unwrap_or_else(|| panic!("no menu: {}", st["quickInput"]));
        assert!(!items.iter().any(|i| i.as_str().unwrap_or("").starts_with("Install")), "{items:?}");
    }
}

/// A folder that is not trusted gets no language server, so nothing is offered there, and a
/// server that is already installed is not started for it.
#[test]
fn an_untrusted_folder_gets_no_prompt_and_no_installed_server() {
    let e = env();
    trust(&e.cfg, &e.ws, false);
    e.put_stored(&server_bytes());
    let st = e.run("settle\nwait-for 15000 /active/loaded == true\nsettle\nsettle");
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
    assert_eq!(*shown(&st), 0);
    assert_eq!(st["lsp"]["servers"], json!([]), "{}", st["lsp"]);
    assert!(e.received().is_empty(), "a server ran in an untrusted folder");
    // Nor without the copy: nothing is asked and nothing is fetched.
    let e = env();
    trust(&e.cfg, &e.ws, false);
    let st = e.run("settle\nwait-for 15000 /active/loaded == true\nsettle\nsettle");
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
    assert_eq!(e.server.hits(&url_path()), 0);
    assert!(!e.stored().exists());
}

/// The status item's menu of a missing server offers the install, and choosing it installs and
/// starts the server.
#[test]
fn the_status_menu_installs_the_missing_server() {
    let e = env();
    let menu = e.root.join("menu.json");
    let st = e.run(&format!(
        "settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Not Now\nsettle\ncmd ferrum.lsp.statusMenu\nsettle\ndump-state {}\ntype Install\nsettle\nadvance 500\nkey enter\n{READY}\nsettle",
        menu.display()
    ));
    let m: Value = serde_json::from_str(&std::fs::read_to_string(&menu).unwrap()).unwrap();
    let items: Vec<&str> = m["quickInput"]["items"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    let want = format!("Install rust-analyzer ({})", size_text(&server_bytes()));
    assert_eq!(items.iter().filter(|i| i.starts_with("Install")).collect::<Vec<_>>(), vec![&want.as_str()], "{items:?}");
    assert!(items.contains(&"Restart Server"), "{items:?}");
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert_eq!(std::fs::read(e.stored()).unwrap(), server_bytes());
    assert!(!status_has(&st, "not installed"), "{}", st["status"]);
    // Installed: the menu has no install entry any more.
    let st = e.run(&format!("settle\n{READY}\nsettle\ncmd ferrum.lsp.statusMenu\nsettle"));
    let items = st["quickInput"]["items"].as_array().unwrap();
    assert!(!items.iter().any(|i| i.as_str().unwrap_or("").starts_with("Install")), "{items:?}");
}

fn rows(st: &Value) -> &Vec<Value> {
    st["extensions"]["rows"].as_array().unwrap_or_else(|| panic!("no rows: {}", st["extensions"]))
}

/// The Extensions view has one row for the server, this platform's, with the server's name; its
/// Install button installs and starts the server, its Uninstall button removes the file.
#[test]
fn the_extensions_view_has_one_row_for_this_platform() {
    const OPEN: &str = "cmd workbench.view.extensions\nwait-state 10000 /components/scans 1\nsettle";
    let e = env();
    let st = e.run(&format!("settle\n{MISSING}\n{OPEN}"));
    let lsp: Vec<(usize, &Value)> = rows(&st).iter().enumerate().filter(|(_, r)| r["id"].as_str().is_some_and(|i| i.starts_with("lsp-"))).collect();
    assert_eq!(lsp.len(), 1, "{:?}", rows(&st));
    let (i, r) = lsp[0];
    assert_eq!(r["id"], id(), "{r}");
    assert_eq!(r["title"], "rust-analyzer (Rust language server)", "{r}");
    assert_eq!(r["state"], format!("Not installed ({} download)", size_text(&server_bytes())), "{r}");
    assert_eq!(r["buttons"], json!(["Install"]), "{r}");
    assert_eq!(r["buttonEnabled"], true, "{r}");

    // Install from the row: the server starts for the open document and its prompt goes.
    let st = e.run(&format!(
        "settle\n{MISSING}\n{PROMPTED}\n{OPEN}\nadvance 500\nclick-at /extensions/rows/{i}/buttonRects/0\n{READY}\nwait-state 10000 /extensions/rows/{i}/state \"Installed\"\nsettle"
    ));
    let r = &rows(&st)[i];
    assert_eq!(r["buttons"], json!(["Uninstall"]), "{r}");
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
    assert_eq!(std::fs::read(e.stored()).unwrap(), server_bytes());

    // Uninstall while the server runs: it is stopped first, then the file goes, on every system.
    // The row offers the install again and the prompt does not come back.
    std::fs::remove_file(&e.log).unwrap();
    let st = e.run(&format!(
        "settle\n{READY}\n{OPEN}\nwait-state 10000 /extensions/rows/{i}/state \"Installed\"\nadvance 500\nclick-at /extensions/rows/{i}/buttonRects/0\n{STOPPED_MISSING}\nwait-for 10000 /extensions/rows/{i}/buttons/0 == \"Install\"\nsettle"
    ));
    assert!(!e.stored().exists());
    assert!(!e.comps.join(id()).exists(), "the server's folder is gone too");
    assert_eq!(rows(&st)[i]["buttons"], json!(["Install"]), "{}", rows(&st)[i]);
    assert_eq!(st["lsp"]["servers"][0]["status"], "NotInstalled", "{}", st["lsp"]);
    assert!(e.received().iter().any(|m| m == "shutdown"), "the running server was asked to stop: {:?}", e.received());
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
    assert_eq!(*shown(&st), 0, "{}", st["components"]);
    assert!(!notifications(&st).iter().any(|n| n.contains(PLAIN) || n.contains("Could not remove")), "{:?}", notifications(&st));
}

/// An older version of the server, as an earlier Ferrum's list named it, with bytes of its own.
const OLD_SV: &str = "2026-11-02";

fn old_bytes() -> Vec<u8> {
    let mut b = server_bytes();
    b.extend_from_slice(b"an older build");
    b
}

/// A version of Ferrum whose list names the server file that is already installed runs it with
/// no download: the store keeps it under the server's own version, so no part of its path is
/// Ferrum's version, and nothing is asked of the release, shared or this version's.
#[test]
fn an_installed_server_outlives_an_update_of_ferrum() {
    let e = env();
    e.put_stored(&server_bytes());
    assert_eq!(e.stored(), e.comps.join(id()).join("2026-12-14").join(file()));
    assert!(!e.stored().components().any(|c| c.as_os_str() == VER), "{}", e.stored().display());
    let st = e.run(&format!("settle\n{READY}\nsettle"));
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert_eq!(*shown(&st), 0);
    assert!(st["toasts"].as_array().unwrap().is_empty(), "{}", st["toasts"]);
    assert_eq!(st["components"]["installed"][id()], "downloaded", "{}", st["components"]);
    assert_eq!((e.server.hits(&url_path()), e.server.hits(&versioned_url_path())), (0, 0));
    assert_eq!(std::fs::read(e.stored()).unwrap(), server_bytes());
    assert!(!e.comps.join(id()).join(VER).exists());
}

/// The list names a newer version of the server: the installed older copy is not run and the
/// install is offered. Once the newer file has arrived and passed its check, the older copy is
/// deleted, and so is one that an earlier build kept under Ferrum's version.
#[test]
fn a_newer_server_version_is_offered_and_replaces_the_older_copy() {
    let e = env();
    let old = e.comps.join(id()).join(OLD_SV).join(file_of(OLD_SV, platform()));
    let by_ferrum_version = e.comps.join(id()).join(VER).join(format!("{SERVER}-{VER}-{}", platform()));
    e.put_at(&old, &old_bytes());
    e.put_at(&by_ferrum_version, &old_bytes());
    let asked = e.root.join("asked.json");
    let st = e.run(&format!("settle\n{MISSING}\n{PROMPTED}\nsettle\ndump-state {}\nclick-toast Install\n{READY}\nsettle", asked.display()));
    let a: Value = serde_json::from_str(&std::fs::read_to_string(&asked).unwrap()).unwrap();
    assert_eq!(prompts(&a).len(), 1, "{}", a["toasts"]);
    assert_eq!(a["components"]["installed"][id()], Value::Null, "{}", a["components"]);
    assert_eq!(e.received().iter().filter(|m| *m == "initialize").count(), 1, "only the newer server ran: {:?}", e.received());

    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert_eq!(std::fs::read(e.stored()).unwrap(), server_bytes());
    assert!(!old.exists() && !old.parent().unwrap().exists(), "the older copy is gone");
    assert!(!by_ferrum_version.parent().unwrap().exists(), "the copy kept under Ferrum's version is gone");
    let left: Vec<_> = std::fs::read_dir(e.comps.join(id())).unwrap().map(|d| d.unwrap().file_name()).collect();
    assert_eq!(left, [SV], "one copy of the server");
    assert_eq!(e.server.hits(&url_path()), 1);
}

/// A download of the newer version that ends early, or with other bytes, installs nothing and
/// deletes nothing: the older copy is where it was.
#[test]
fn a_failed_download_of_a_newer_version_leaves_the_older_copy() {
    for (fault, said) in [
        (Fault::Truncate(4096), "The download ended early"),
        (Fault::Tamper, "The download did not match the expected checksum. Nothing was installed."),
    ] {
        let e = env();
        let old = e.comps.join(id()).join(OLD_SV).join(file_of(OLD_SV, platform()));
        e.put_at(&old, &old_bytes());
        e.server.set_fault(&url_path(), Some(fault.clone()));
        let st = e.run(&format!("settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Install\nwait-for 15000 /notifications contains \"{said}\"\nsettle"));
        assert_eq!(st["components"]["lastError"][0], id(), "{fault:?}: {}", st["components"]);
        assert_eq!(std::fs::read(&old).unwrap(), old_bytes(), "{fault:?}: the older copy is whole");
        assert!(!e.stored().exists(), "{fault:?}");
        assert_eq!(st["lsp"]["servers"][0]["status"], "NotInstalled", "{fault:?}: {}", st["lsp"]);
        assert!(e.received().is_empty(), "{fault:?}: nothing was started");
    }
}

/// Removing the installed server from the list while it runs: the server is stopped, then its
/// file is deleted. The prompt does not offer it again in this session, also when the server is
/// looked for again; the status menu and the list still offer the install.
#[test]
fn removing_a_running_server_stops_it_and_is_not_prompted_again() {
    let e = env();
    e.put_stored(&server_bytes());
    let gone = format!("/components/installed/{}", id());
    let st = e.run(&format!(
        "settle\n{READY}\nsettle\ncmd ferrum.lsp.manageServers\nsettle\ntype Rust\nsettle\nadvance 500\nkey enter\nsettle\ntype Remove\nsettle\nadvance 500\nkey enter\n\
         wait-state 10000 {gone} null\n{STOPPED_MISSING}\nsettle\ncmd ferrum.lsp.restartServer\nsettle\n{STOPPED_MISSING}\nsettle\ndump-state {}\ncmd ferrum.lsp.statusMenu\nsettle\ndump-state {}\nkey escape\nsettle\ncmd ferrum.lsp.manageServers\nsettle",
        e.root.join("removed.json").display(),
        e.root.join("menu.json").display()
    ));
    assert!(!e.stored().exists());
    assert!(!e.comps.join(id()).exists());
    let got = e.received();
    assert_eq!(got.iter().filter(|m| *m == "initialize").count(), 1, "{got:?}");
    assert!(got.iter().any(|m| m == "shutdown"), "the running server was asked to stop: {got:?}");
    let r: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("removed.json")).unwrap()).unwrap();
    assert_eq!(r["lsp"]["servers"][0]["status"], "NotInstalled", "{}", r["lsp"]);
    assert!(prompts(&r).is_empty(), "{}", r["toasts"]);
    assert_eq!(*shown(&r), 0, "{}", r["components"]);
    assert!(!notifications(&r).iter().any(|n| n.contains(PLAIN) || n.contains("Could not remove")), "{:?}", notifications(&r));
    let m: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("menu.json")).unwrap()).unwrap();
    let want = format!("Install rust-analyzer ({})", size_text(&server_bytes()));
    assert!(m["quickInput"]["items"].as_array().unwrap().iter().any(|i| i == want.as_str()), "{}", m["quickInput"]);
    let items = st["quickInput"]["items"].as_array().unwrap_or_else(|| panic!("no list: {}", st["quickInput"]));
    assert_eq!(items[0], "rust-analyzer (Rust language server)", "{items:?}");
    assert_eq!(st["quickInput"]["descriptions"][0], format!("Not installed ({})", size_text(&server_bytes())), "{}", st["quickInput"]);
    assert_eq!(e.server.hits(&url_path()), 0);
}

/// The user's own server, on `PATH`, is never stopped or touched when Ferrum's copy is removed.
#[test]
fn removing_ferrums_copy_leaves_the_users_server_running() {
    let e = env();
    let on_path = e.bin.join(format!("{SERVER}{}", if cfg!(windows) { ".exe" } else { "" }));
    std::fs::copy(FAKE, &on_path).unwrap();
    e.put_stored(&server_bytes());
    let gone = format!("/components/installed/{}", id());
    let st = e.run(&format!("settle\n{READY}\nsettle\ncmd ferrum.components.remove {{\"id\":\"{}\"}}\nwait-state 10000 {gone} null\nsettle\nsettle", id()));
    assert!(!e.stored().exists());
    assert!(on_path.is_file(), "the user's program is untouched");
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    // One start and, when Ferrum closed, one stop: it ran from before the removal to the end.
    let got = e.received();
    assert_eq!(got.iter().filter(|m| *m == "initialize").count(), 1, "{got:?}");
    assert_eq!(got.iter().filter(|m| *m == "shutdown").count(), 1, "{got:?}");
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
}

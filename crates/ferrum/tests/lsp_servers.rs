//! A language with several default servers, and the "Language Servers..." list, on the real
//! `ferrum` binary in scripted headless mode. Python's defaults are `ty server`, then
//! `pyright-langserver --stdio`: the first whose program is on `PATH` runs, the first one is the
//! one offered when none is there, and what the user set in `ferrum.lsp.servers` is the only one.
//! Every "server" is the deterministic `ferrum-fake-lsp` under another name; nothing here touches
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

const FAKE: &str = env!("CARGO_BIN_EXE_ferrum-fake-lsp");
const TY: &str = "ty";
const OLD: &str = "pyright-langserver";
const KEY: &str = "components.lsp.ty";

fn platform() -> &'static str {
    ferrum_components::lsp::this_platform().expect("a platform with language servers")
}

fn id(server: &str) -> String {
    ferrum_components::lsp::id_here(server).unwrap()
}

/// The servers' own version, which a file name carries and the store keeps the file under.
const SV: &str = "1.5.0";

/// The component's file name, as a release names it.
fn file(server: &str) -> String {
    format!("ferrum-lsp-{server}-{SV}-{}{}", platform(), if cfg!(windows) { ".exe" } else { "" })
}

/// Where the release serves it: under the one tag all versions of Ferrum share.
fn url_path(server: &str) -> String {
    format!("/language-servers/{}", file(server))
}

fn server_bytes() -> Vec<u8> {
    std::fs::read(FAKE).expect("ferrum-fake-lsp")
}

fn line(server: &str, data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    format!("{}\t{}\t{}\t{}\n", id(server), file(server), data.len(), to_hex(&h.finish()))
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

/// A trusted folder with a Python file, nothing on `PATH`, and a component list that has ty and
/// rust-analyzer for this platform (Marksman and Taplo have no entry).
fn env() -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let (cfg, comps, ws, bin) = (root.join("cfg"), root.join("components"), root.join("ws"), root.join("bin"));
    for d in [&cfg, &ws, &bin, &root.join("install"), &root.join("home"), &root.join("docs")] {
        std::fs::create_dir_all(d).unwrap();
    }
    let data = server_bytes();
    let manifest = root.join("components.tsv");
    std::fs::write(&manifest, format!("{}{}", line(TY, &data), line("rust-analyzer", &data))).unwrap();
    let server = FakeRelease::start(vec![(url_path(TY), data)]).unwrap();
    std::fs::write(cfg.join("settings.json"), json!({ "ferrum.components.source": server.origin() }).to_string()).unwrap();
    std::fs::write(ws.join("main.py"), "x = 1\n").unwrap();
    let log = root.join("fake.jsonl");
    let fake_cfg = root.join("fake.json");
    std::fs::write(&fake_cfg, json!({ "doc_dir": root.join("docs"), "log": log }).to_string()).unwrap();
    trust(&cfg, &ws, true);
    Env { _dir: dir, root, cfg, comps, manifest, ws, bin, log, fake_cfg, server }
}

fn trust(cfg: &Path, ws: &Path, trusted: bool) {
    let store = cfg.join("workspace-trust.json");
    let _ = std::fs::remove_file(&store);
    ferrum::trust::record_to(&store, ws, trusted).unwrap();
}

impl Env {
    fn stored(&self, server: &str) -> PathBuf {
        self.comps.join(id(server)).join(SV).join(file(server))
    }

    /// Put `data` in the store as the server's file, the way a commit leaves it.
    fn put_stored(&self, server: &str, data: &[u8]) {
        let p = self.stored(server);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, data).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o500)).unwrap();
        }
    }

    fn on_path(&self, name: &str) -> PathBuf {
        self.bin.join(format!("{name}{}", if cfg!(windows) { ".exe" } else { "" }))
    }

    /// Put the fake server on `PATH` as `name`. On Unix it is a script that first writes the name
    /// and the arguments it was started with to `started.txt`.
    fn put_server(&self, name: &str) {
        let p = self.on_path(name);
        #[cfg(unix)]
        {
            let script = format!("#!/bin/sh\necho \"{name} $*\" >> '{}'\nexec '{FAKE}' \"$@\"\n", self.root.join("started.txt").display());
            std::fs::write(&p, script).unwrap();
            self.executable(&p);
        }
        #[cfg(not(unix))]
        std::fs::copy(FAKE, &p).unwrap();
    }

    /// Put a file on `PATH` as `name` that is found as a program and cannot run.
    fn put_junk(&self, name: &str) {
        let p = self.on_path(name);
        std::fs::write(&p, b"not a program\n".repeat(64)).unwrap();
        self.executable(&p);
    }

    fn executable(&self, p: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let _ = p;
    }

    /// What the scripts of [`Env::put_server`] wrote: one "name arguments" line per start.
    #[cfg(unix)]
    fn started(&self) -> Vec<String> {
        std::fs::read_to_string(self.root.join("started.txt")).unwrap_or_default().lines().map(str::to_string).collect()
    }

    fn settings(&self, servers: Value) {
        std::fs::write(self.cfg.join("settings.json"), json!({ "ferrum.components.source": self.server.origin(), "ferrum.lsp.servers": servers }).to_string()).unwrap();
    }

    /// Runs `script` on the folder with `main.py` open; returns the final state dump.
    fn run(&self, script: &str) -> Value {
        let sp = self.root.join("script.txt");
        let state = self.root.join("state-dump.json");
        let _ = std::fs::remove_file(&state);
        std::fs::write(&sp, format!("{script}\ndump-state {}\n", state.display())).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
        cmd.arg("--no-render").arg("--size").arg("1440x900").arg("--script").arg(&sp).arg(&self.ws).arg(self.ws.join("main.py"));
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

    fn dump(&self, name: &str) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.root.join(name)).unwrap()).unwrap()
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

    fn initialized(&self) -> usize {
        self.received().iter().filter(|m| *m == "initialize").count()
    }
}

/// `/toasts` of a dump with ty's prompt key: (message, buttons).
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

/// The rows of the open list: (name, state).
fn list(st: &Value) -> Vec<(String, String)> {
    let texts = |k: &str| st["quickInput"][k].as_array().unwrap_or_else(|| panic!("no list: {}", st["quickInput"])).iter().map(|x| x.as_str().unwrap_or("").to_string()).collect::<Vec<_>>();
    texts("items").into_iter().zip(texts("descriptions")).collect()
}

fn state_of(st: &Value, name: &str) -> String {
    list(st).into_iter().find(|(n, _)| n == name).unwrap_or_else(|| panic!("no row {name}: {}", st["quickInput"])).1
}

const MISSING: &str = "wait-for 15000 /status contains \"ty: not installed\"";
const PROMPTED: &str = "wait-for 15000 /toasts contains \"language support\"";
const READY: &str = "wait-for 20000 /lsp/servers/0/status == \"Ready\"";
const PLAIN: &str = "No language server for Python";
const LIST: &str = "cmd ferrum.lsp.manageServers\nsettle";
const TY_ROW: &str = "ty (Python language server)";

/// Picks the row whose name contains `text` in the open list.
fn pick(text: &str) -> String {
    format!("type {text}\nsettle\nadvance 500\nkey enter")
}

/// Nothing on `PATH`: the first default, ty, is the one that is missing and offered; Install
/// downloads it and the open document gets its server, started as `ty server`.
#[test]
fn python_with_nothing_on_path_is_offered_ty() {
    let e = env();
    let st = e.run(&format!("settle\n{MISSING}\n{PROMPTED}\nsettle\ndump-state {}\nclick-toast Install\n{READY}\nsettle", e.root.join("asked.json").display()));
    let a = e.dump("asked.json");
    let p = prompts(&a);
    assert_eq!(p.len(), 1, "{}", a["toasts"]);
    assert_eq!(p[0].0, format!("Python language support (ty) is not installed ({}).", size_text(&server_bytes())));
    assert_eq!(p[0].1, vec!["Install", "Not Now", "Don't Ask Again"]);
    assert_eq!(a["components"]["serverPrompts"][TY], 1, "{}", a["components"]);
    assert_eq!(a["lsp"]["servers"][0]["status"], "NotInstalled", "{}", a["lsp"]);
    assert!(!notifications(&a).iter().any(|n| n.contains(PLAIN) || n.contains(OLD)), "{:?}", notifications(&a));
    assert!(!status_has(&a, OLD), "{}", a["status"]);

    assert_eq!(std::fs::read(e.stored(TY)).unwrap(), server_bytes());
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert_eq!(st["lsp"]["servers"][0]["language"], "python", "{}", st["lsp"]);
    assert_eq!(st["lsp"]["docs"].as_array().unwrap().len(), 1, "{}", st["lsp"]);
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
    assert!(!status_has(&st, "not installed"), "{}", st["status"]);
    assert_eq!(e.initialized(), 1);
    assert_eq!(e.server.hits(&url_path(TY)), 1);

    // With no entry for ty, the plain notification names ty and how to get it.
    let e = env();
    std::fs::write(&e.manifest, "").unwrap();
    let st = e.run(&format!("settle\n{MISSING}\nwait-for 15000 /notifications contains \"{PLAIN}\"\nsettle"));
    let hint = if cfg!(windows) { "in PowerShell" } else { "in a terminal" };
    let want = format!("{PLAIN}: `ty` was not found. Install it {hint} with `uv tool install ty` (or `pip install ty`), or set \"ferrum.lsp.servers\".");
    assert_eq!(notifications(&st).iter().filter(|n| n.contains(PLAIN)).collect::<Vec<_>>(), vec![&want]);
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
}

/// Only the earlier default, pyright, is on `PATH`: it runs as before, with its own arguments,
/// and nothing is asked or said, although ty could be installed from here. An installed copy of
/// ty does not come before it either.
#[test]
fn python_with_only_the_old_default_on_path_keeps_it() {
    for ty_in_store in [false, true] {
        let e = env();
        e.put_server(OLD);
        if ty_in_store {
            // Had this copy been started, no server would be ready.
            let junk = b"not a program\n".repeat(64);
            std::fs::write(&e.manifest, line(TY, &junk)).unwrap();
            e.put_stored(TY, &junk);
        }
        let st = e.run(&format!("settle\n{READY}\nsettle"));
        assert_eq!(st["lsp"]["servers"].as_array().unwrap().len(), 1, "{}", st["lsp"]);
        assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{ty_in_store}: {}", st["lsp"]);
        assert_eq!(st["lsp"]["servers"][0]["language"], "python");
        assert!(st["toasts"].as_array().unwrap().is_empty(), "{}", st["toasts"]);
        assert!(notifications(&st).is_empty(), "{:?}", notifications(&st));
        assert_eq!(st["components"]["serverPrompts"][TY], 0, "{}", st["components"]);
        assert!(!status_has(&st, "not installed"), "{}", st["status"]);
        assert_eq!(e.initialized(), 1);
        assert_eq!(e.server.hits(&url_path(TY)), 0);
        #[cfg(unix)]
        assert_eq!(e.started(), vec![format!("{OLD} --stdio")]);
    }
}

/// Both on `PATH`: the first default runs. (pyright here is a file that cannot run: had it been
/// chosen, no server would be ready.)
#[test]
fn python_with_both_on_path_runs_ty() {
    let e = env();
    e.put_server(TY);
    e.put_junk(OLD);
    let st = e.run(&format!("settle\n{READY}\nsettle"));
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert!(st["toasts"].as_array().unwrap().is_empty(), "{}", st["toasts"]);
    assert!(notifications(&st).is_empty(), "{:?}", notifications(&st));
    assert_eq!(e.initialized(), 1);
    assert_eq!(e.server.hits(&url_path(TY)), 0);
    #[cfg(unix)]
    assert_eq!(e.started(), vec!["ty server".to_string()]);
}

/// What the user set in `ferrum.lsp.servers` is the only server for Python: it runs although
/// both defaults are on `PATH`, and when it is not found nothing else is started in its place.
#[test]
fn the_users_python_server_still_wins() {
    let e = env();
    e.put_server("my-python-server");
    e.put_junk(TY);
    e.put_junk(OLD);
    e.settings(json!({ "python": { "command": "my-python-server", "args": ["--mine"] } }));
    let st = e.run(&format!("settle\n{READY}\nsettle"));
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert!(st["toasts"].as_array().unwrap().is_empty(), "{}", st["toasts"]);
    assert_eq!(e.initialized(), 1);
    #[cfg(unix)]
    assert_eq!(e.started(), vec!["my-python-server --mine".to_string()]);

    // Naming the old default keeps it, with ty on PATH as well.
    let e = env();
    e.put_server(OLD);
    e.put_junk(TY);
    e.settings(json!({ "python": { "command": OLD, "args": ["--stdio"] } }));
    let st = e.run(&format!("settle\n{READY}\nsettle"));
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    #[cfg(unix)]
    assert_eq!(e.started(), vec![format!("{OLD} --stdio")]);

    // A command that is not found: neither default is started for it, and ty is not offered.
    let e = env();
    e.put_server(TY);
    e.put_server(OLD);
    e.settings(json!({ "python": { "command": "no-such-python-server" } }));
    let st = e.run("settle\nwait-for 15000 /status contains \"no-such-python-server: not installed\"\nsettle");
    assert_eq!(st["lsp"]["servers"][0]["status"], "NotInstalled", "{}", st["lsp"]);
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
    assert!(notifications(&st).iter().any(|n| n.contains(PLAIN) && n.contains("`no-such-python-server` was not found")), "{:?}", notifications(&st));
    assert!(e.received().is_empty(), "a default ran in place of the user's command");
}

/// "Language Servers..." lists every server of the catalogue with its state, installs the one
/// that is picked (the open document gets it) and offers to remove Ferrum's installed copy. The
/// status item's menu opens the same list.
#[test]
fn the_list_shows_states_installs_and_removes() {
    let e = env();
    e.put_server("taplo");
    e.put_stored("rust-analyzer", &server_bytes());
    let installed = format!("/components/installed/{}", id(TY));
    let installed_text = format!("Installed (Ferrum's copy, {})", size_text(&server_bytes()));
    let mut script = format!(
        "settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Not Now\nsettle\n{LIST}\ndump-state {}\n{}\n{READY}\nsettle\n{LIST}\ndump-state {}\n{}\nsettle\ndump-state {}\n",
        e.root.join("list.json").display(),
        pick("Python"),
        e.root.join("after.json").display(),
        pick("Python"),
        e.root.join("offer.json").display(),
    );
    // Remove it from the list too: the running server is stopped first, so the file goes on
    // every system.
    script.push_str(&format!("{}\nwait-state 10000 {installed} null\nwait-for 15000 /lsp/servers/0/status == \"NotInstalled\"\nsettle\n", pick("Remove")));
    script.push_str(&format!("cmd ferrum.lsp.statusMenu\nsettle\ndump-state {}\n{}\nsettle", e.root.join("menu.json").display(), pick("Language Servers")));
    let st = e.run(&script);

    let first = e.dump("list.json");
    let taplo = e.on_path("taplo");
    let want = vec![
        ("rust-analyzer (Rust language server)".to_string(), installed_text.clone()),
        (TY_ROW.to_string(), format!("Not installed ({})", size_text(&server_bytes()))),
        ("Marksman (Markdown language server)".to_string(), "Not available as a download".to_string()),
        ("Taplo (TOML language server)".to_string(), format!("On PATH ({})", taplo.display())),
        ("clangd (C and C++ language server)".to_string(), "Not available as a download".to_string()),
        ("tsgo (TypeScript 7 native language server)".to_string(), "Not available as a download".to_string()),
        // gopls is no download: the user's Go builds it, and there is none here.
        ("gopls (Go language server)".to_string(), "Not installed (needs Go)".to_string()),
    ];
    assert_eq!(list(&first), want);

    // Installed from the list: the file is in the store and the waiting document has its server.
    let after = e.dump("after.json");
    // An installed copy is listed with its size on disk.
    assert_eq!(state_of(&after, TY_ROW), installed_text);
    assert_eq!(after["lsp"]["servers"][0]["status"], "Ready", "{}", after["lsp"]);
    assert_eq!(after["components"]["installed"][id(TY)], "downloaded", "{}", after["components"]);
    assert_eq!(e.server.hits(&url_path(TY)), 1);
    assert_eq!(e.initialized(), 1);

    // Picking the installed copy offers to remove it.
    let offer = e.dump("offer.json");
    assert_eq!(list(&offer), vec![("Remove ty".to_string(), "Ferrum's copy".to_string()), ("Keep".to_string(), String::new())]);

    let menu = e.dump("menu.json");
    assert!(list(&menu).iter().any(|(n, _)| n == "Language Servers..."), "{}", menu["quickInput"]);
    // The menu's entry opened the list again.
    assert_eq!(list(&st).iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), want.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>());
    assert!(!e.stored(TY).exists());
    assert_eq!(state_of(&st, TY_ROW), want[1].1);
    // The server that ran from the removed copy was stopped; the prompt does not come back.
    assert_eq!(st["lsp"]["servers"][0]["status"], "NotInstalled", "{}", st["lsp"]);
    assert!(e.received().iter().any(|m| m == "shutdown"), "{:?}", e.received());
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
    assert_eq!(st["components"]["serverPrompts"][TY], 1, "asked once, before the install: {}", st["components"]);
    assert!(e.stored("rust-analyzer").exists(), "the other server's copy is untouched");
}

/// "Keep" removes nothing, and a server on `PATH` or without a download is left alone when picked.
#[test]
fn the_list_changes_nothing_unless_asked() {
    let e = env();
    e.put_server("taplo");
    e.put_stored(TY, &server_bytes());
    let st = e.run(&format!("settle\n{READY}\nsettle\n{LIST}\n{}\nsettle\n{}\nsettle\n{LIST}\n{}\nsettle\n{LIST}\n{}\nsettle\n{LIST}", pick("Python"), pick("Keep"), pick("TOML"), pick("Markdown")));
    assert_eq!(state_of(&st, TY_ROW), format!("Installed (Ferrum's copy, {})", size_text(&server_bytes())));
    assert_eq!(std::fs::read(e.stored(TY)).unwrap(), server_bytes());
    assert_eq!(st["components"]["jobs"], json!({}), "{}", st["components"]);
    assert_eq!(st["components"]["lastError"], Value::Null);
    assert_eq!(e.server.hits(&url_path(TY)), 0);
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
}

/// While the download runs the row says how far it is, and picking it again starts no second one.
#[test]
fn the_list_shows_a_running_download() {
    let e = env();
    e.server.set_fault(&url_path(TY), Some(Fault::Stall));
    let jobs = format!("/components/jobs/{}/done", id(TY));
    let st = e.run(&format!("settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Not Now\nsettle\n{LIST}\n{}\nwait-for 15000 {jobs} > 0\nsettle\n{LIST}\n{}\nsettle\n{LIST}", pick("Python"), pick("Python")));
    let state = state_of(&st, TY_ROW);
    let percent: u32 = state.strip_prefix("Downloading ").and_then(|s| s.strip_suffix('%')).and_then(|n| n.parse().ok()).unwrap_or_else(|| panic!("{state}"));
    assert!((1..100).contains(&percent), "{state}");
    assert_eq!(st["components"]["jobs"].as_object().unwrap().len(), 1, "{}", st["components"]);
    assert_eq!(e.server.hits(&url_path(TY)), 1);
    assert!(!e.stored(TY).exists());
    assert!(e.received().is_empty());
}

/// A folder that is not trusted: the list is shown, and a server installed from it is stored and
/// not started there.
#[test]
fn the_list_in_an_untrusted_folder_starts_nothing() {
    let e = env();
    trust(&e.cfg, &e.ws, false);
    let installed = format!("/components/installed/{}", id(TY));
    let st = e.run(&format!(
        "settle\nwait-for 15000 /active/loaded == true\nsettle\n{LIST}\ndump-state {}\n{}\nwait-state 15000 {installed} \"downloaded\"\nsettle\nsettle\n{LIST}",
        e.root.join("list.json").display(),
        pick("Python")
    ));
    let first = e.dump("list.json");
    assert_eq!(state_of(&first, TY_ROW), format!("Not installed ({})", size_text(&server_bytes())));
    assert_eq!(list(&first).len(), 7, "{}", first["quickInput"]);
    assert_eq!(state_of(&st, TY_ROW), format!("Installed (Ferrum's copy, {})", size_text(&server_bytes())));
    assert_eq!(std::fs::read(e.stored(TY)).unwrap(), server_bytes());
    assert_eq!(st["lsp"]["servers"], json!([]), "{}", st["lsp"]);
    assert!(prompts(&st).is_empty(), "{}", st["toasts"]);
    assert!(e.received().is_empty(), "a server ran in an untrusted folder");
}

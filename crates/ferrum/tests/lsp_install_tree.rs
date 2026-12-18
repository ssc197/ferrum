//! Language servers of several files, installed on demand: clangd (its program and the headers
//! it needs) and the native TypeScript server (its program and its library files) come as one
//! archive that is checked, unpacked into the store and started from the unpacked tree, on the
//! real `ferrum` binary in scripted headless mode. The "server" is the deterministic
//! `ferrum-fake-lsp` inside an archive a `FakeRelease` serves on loopback; nothing here touches
//! the network, a real language server or the real user's data.
#![cfg(any(
    all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")),
    all(windows, target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64")
))]

mod common;

use ferrum_components::fake_release::{FakeRelease, Fault, tree_server};
use ferrum_components::hash::to_hex;
use ferrum_components::manifest::Entry;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

const FAKE: &str = env!("CARGO_BIN_EXE_ferrum-fake-lsp");
/// The servers' own version, which the archive's name carries and the store keeps the tree under.
const SV: &str = "9.0.1";
const HEADER: &str = "lib/clang/9/include/stddef.h";
const HEADER_TEXT: &[u8] = b"#define NULL 0\n";

fn platform() -> &'static str {
    ferrum_components::lsp::this_platform().expect("a platform with language servers")
}

fn id(server: &str) -> String {
    ferrum_components::lsp::id_here(server).unwrap()
}

/// The program's path inside the server's tree, as the catalogue names it for this platform.
fn program(server: &str) -> &'static str {
    ferrum_components::lsp::server(server).unwrap().program_in_tree(platform()).expect("a server of several files")
}

fn server_bytes() -> Vec<u8> {
    std::fs::read(FAKE).expect("ferrum-fake-lsp")
}

/// The files of the server's tree: the program and what it needs beside it.
fn files(server: &str) -> Vec<(&'static str, Vec<u8>)> {
    let exe = (program(server), server_bytes());
    match server {
        "clangd" => vec![("LICENSE.TXT", b"the licence\n".to_vec()), exe, (HEADER, HEADER_TEXT.to_vec()), ("lib/clang/9/include/sub/deep.h", b"/* deep */\n".repeat(300))],
        _ => vec![("LICENSE", b"the licence\n".to_vec()), exe, ("lib/lib.d.ts", b"declare var x: number;\n".to_vec()), ("lib/lib.es5.d.ts", b"// es5\n".repeat(500))],
    }
}

/// The entry of the component list and the archive a release serves for `server` at `version`.
fn built(server: &str, version: &str) -> (Entry, Vec<u8>) {
    let f = files(server);
    let refs: Vec<(&str, &[u8])> = f.iter().map(|(p, d)| (*p, d.as_slice())).collect();
    tree_server(server, platform(), version, &refs)
}

fn unpacked_bytes(server: &str) -> u64 {
    files(server).iter().map(|(_, d)| d.len() as u64).sum()
}

fn line(e: &Entry) -> String {
    format!("{}\t{}\t{}\t{}\t{}\n", e.id, e.file, e.size, to_hex(&e.sha256), to_hex(&e.tree.unwrap()))
}

fn url_path(e: &Entry) -> String {
    format!("/language-servers/{}", e.file)
}

fn megabytes(n: u64) -> String {
    format!("{:.1} MB", n as f64 / 1_000_000.0)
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
    /// The open file's name in the folder.
    doc: &'static str,
    entry: Entry,
}

/// A trusted folder with one source file (`doc`), nothing on `PATH`, and a component list and a
/// release that have `server` for this platform.
fn env(server: &str, doc: &'static str) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let (cfg, comps, ws, bin) = (root.join("cfg"), root.join("components"), root.join("ws"), root.join("bin"));
    for d in [&cfg, &ws, &bin, &root.join("install"), &root.join("home"), &root.join("docs")] {
        std::fs::create_dir_all(d).unwrap();
    }
    let (entry, archive) = built(server, SV);
    let manifest = root.join("components.tsv");
    std::fs::write(&manifest, line(&entry)).unwrap();
    let release = FakeRelease::start(vec![(url_path(&entry), archive)]).unwrap();
    std::fs::write(cfg.join("settings.json"), json!({ "ferrum.components.source": release.origin() }).to_string()).unwrap();
    std::fs::write(ws.join(doc), "int main(void) { return 0; }\n").unwrap();
    let log = root.join("fake.jsonl");
    let fake_cfg = root.join("fake.json");
    let hover = json!({ "result": { "contents": { "kind": "markdown", "value": "the installed server answers" } } });
    std::fs::write(&fake_cfg, json!({ "doc_dir": root.join("docs"), "log": log, "responses": { "textDocument/hover": hover } }).to_string()).unwrap();
    let store = cfg.join("workspace-trust.json");
    ferrum::trust::record_to(&store, &ws, true).unwrap();
    Env { _dir: dir, root, cfg, comps, manifest, ws, bin, log, fake_cfg, server: release, doc, entry }
}

impl Env {
    /// The directory of the server's version in the store, and the unpacked tree in it.
    fn version_dir(&self) -> PathBuf {
        self.comps.join(&self.entry.id).join(SV)
    }

    fn tree(&self) -> PathBuf {
        self.version_dir().join("tree")
    }

    fn in_tree(&self, rel: &str) -> PathBuf {
        rel.split('/').fold(self.tree(), |p, n| p.join(n))
    }

    fn run(&self, script: &str) -> Value {
        let sp = self.root.join("script.txt");
        let state = self.root.join("state-dump.json");
        let _ = std::fs::remove_file(&state);
        std::fs::write(&sp, format!("{script}\ndump-state {}\n", state.display())).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
        cmd.arg("--no-render").arg("--size").arg("1440x900").arg("--script").arg(&sp).arg(&self.ws).arg(self.ws.join(self.doc));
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

    fn hits(&self) -> usize {
        self.server.hits(&url_path(&self.entry))
    }

    /// Install through the prompt and wait for the server; the state at the end.
    fn install(&self) -> Value {
        self.run(&format!("settle\n{PROMPTED}\nsettle\nclick-toast Install\n{READY}\nsettle"))
    }
}

/// `/toasts` of a dump with the key of `server`'s prompt: (message, buttons).
fn prompts(st: &Value, server: &str) -> Vec<(String, Vec<String>)> {
    let key = format!("components.lsp.{server}");
    st["toasts"]
        .as_array()
        .unwrap_or_else(|| panic!("no /toasts: {st}"))
        .iter()
        .filter(|t| t["key"] == key.as_str())
        .map(|t| {
            let buttons = t["buttons"].as_array().map(|b| b.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
            (t["message"].as_str().unwrap_or("").to_string(), buttons)
        })
        .collect()
}

fn notifications(st: &Value) -> Vec<String> {
    st["notifications"].as_array().unwrap().iter().filter_map(|n| n.as_str().map(str::to_string)).collect()
}

#[cfg(unix)]
fn mode(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777
}

/// Let a test change a file the store made read-only.
fn make_writable(p: &Path) {
    let mut perm = std::fs::metadata(p).unwrap().permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        perm.set_mode(0o700);
    }
    #[cfg(not(unix))]
    #[allow(clippy::permissions_set_readonly_false)]
    perm.set_readonly(false);
    std::fs::set_permissions(p, perm).unwrap();
}

const PROMPTED: &str = "wait-for 15000 /toasts contains \"language support\"";
const READY: &str = "wait-for 20000 /lsp/servers/0/status == \"Ready\"";
const MISSING: &str = "wait-for 15000 /lsp/servers/0/status == \"NotInstalled\"";

/// clangd is offered for a C file with the size of its download; Install fetches the archive,
/// unpacks it and starts the program inside the tree for the open document. The archive is not
/// kept, the tree is private, and the next start runs it with no request to the release.
#[test]
fn clangd_is_installed_as_a_tree_and_started_from_it() {
    let e = env("clangd", "main.c");
    let asked = e.root.join("asked.json");
    let st = e.run(&format!(
        "settle\n{MISSING}\n{PROMPTED}\nsettle\ndump-state {}\nclick-toast Install\n{READY}\nsettle\n\
         key ctrl+k ctrl+i\nwait-for 5000 /lsp/hover/text contains \"the installed server answers\"\nkey escape\nsettle",
        asked.display()
    ));
    let a: Value = serde_json::from_str(&std::fs::read_to_string(&asked).unwrap()).unwrap();
    let p = prompts(&a, "clangd");
    assert_eq!(p.len(), 1, "{}", a["toasts"]);
    assert_eq!(p[0].0, format!("C language support (clangd) is not installed ({}).", megabytes(e.entry.size)));
    assert_eq!(p[0].1, vec!["Install", "Not Now", "Don't Ask Again"]);

    // The tree: every file of the archive, and the listing; nothing else beside it.
    for (rel, data) in files("clangd") {
        assert_eq!(std::fs::read(e.in_tree(rel)).unwrap(), data, "{rel}");
    }
    assert!(e.tree().join(ferrum_unpack::STAMP).is_file());
    let beside: Vec<_> = std::fs::read_dir(e.version_dir()).unwrap().map(|d| d.unwrap().file_name()).collect();
    assert_eq!(beside, ["tree"], "the archive and the unpacking directory are gone: {beside:?}");
    let partial = e.comps.join(".partial");
    assert!(!partial.exists() || std::fs::read_dir(&partial).unwrap().next().is_none(), "a partial file was left");
    #[cfg(unix)]
    {
        assert_eq!(mode(&e.in_tree(program("clangd"))), 0o500);
        assert_eq!(mode(&e.in_tree(HEADER)), 0o400);
        assert_eq!(mode(&e.tree()), 0o700);
        assert_eq!(mode(&e.in_tree("lib/clang/9/include/sub")), 0o700);
    }
    assert_eq!(st["components"]["installed"][id("clangd")], "downloaded", "{}", st["components"]);
    assert_eq!(st["components"]["lastError"], Value::Null);
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert!(prompts(&st, "clangd").is_empty(), "{}", st["toasts"]);
    let got = e.received();
    for m in ["initialize", "textDocument/didOpen", "textDocument/hover"] {
        assert_eq!(got.iter().filter(|x| *x == m).count(), 1, "{m}: {got:?}");
    }
    assert_eq!(e.hits(), 1);

    // The next start: the installed server runs, nothing is asked and nothing is fetched. The
    // list shows what the tree takes on disk, not the size of the download.
    std::fs::remove_file(&e.log).unwrap();
    let st = e.run(&format!("settle\n{READY}\nsettle\ncmd ferrum.lsp.manageServers\nsettle"));
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert!(st["toasts"].as_array().unwrap().is_empty(), "{}", st["toasts"]);
    assert_eq!(e.received().iter().filter(|x| *x == "initialize").count(), 1);
    assert_eq!(e.hits(), 1);
    let items = st["quickInput"]["items"].as_array().unwrap_or_else(|| panic!("no list: {}", st["quickInput"]));
    let i = items.iter().position(|i| i == "clangd (C and C++ language server)").unwrap_or_else(|| panic!("{items:?}"));
    assert_ne!(megabytes(unpacked_bytes("clangd")), megabytes(e.entry.size), "the test's sizes must differ");
    assert_eq!(st["quickInput"]["descriptions"][i], format!("Installed (Ferrum's copy, {})", megabytes(unpacked_bytes("clangd"))), "{}", st["quickInput"]);
}

/// After the install nothing in the tree may differ from what the component list names: a file
/// with other bytes (also one that is not the program, and of the same size), a file that was
/// added, one that was removed, a tree without its listing. Such a tree is never started: the
/// server is missing and the install is offered again.
#[test]
fn a_changed_tree_is_not_started() {
    type Change = (&'static str, fn(&Env));
    let changes: [Change; 5] = [
        ("a header with other bytes of the same size", |e| {
            let h = e.in_tree(HEADER);
            make_writable(&h);
            std::fs::write(&h, b"#define NULL 1\n").unwrap();
        }),
        ("the program with other bytes", |e| {
            let p = e.in_tree(program("clangd"));
            let mut bytes = std::fs::read(&p).unwrap();
            let i = bytes.len() / 2;
            bytes[i] ^= 0x55;
            make_writable(&p);
            std::fs::write(&p, &bytes).unwrap();
        }),
        ("a file that was added", |e| {
            let d = e.in_tree("lib/clang/9/include");
            make_writable(&d);
            std::fs::write(d.join("added.h"), b"x").unwrap();
        }),
        ("a file that was removed", |e| {
            make_writable(&e.tree());
            make_writable(&e.in_tree("LICENSE.TXT"));
            std::fs::remove_file(e.in_tree("LICENSE.TXT")).unwrap();
        }),
        ("the listing is gone", |e| {
            make_writable(&e.tree());
            make_writable(&e.tree().join(ferrum_unpack::STAMP));
            std::fs::remove_file(e.tree().join(ferrum_unpack::STAMP)).unwrap();
        }),
    ];
    for (what, change) in changes {
        let e = env("clangd", "main.c");
        let st = e.install();
        assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{what}: {}", st["lsp"]);
        std::fs::remove_file(&e.log).unwrap();
        change(&e);
        let st = e.run(&format!("settle\n{MISSING}\n{PROMPTED}\nsettle"));
        assert_eq!(st["lsp"]["servers"][0]["status"], "NotInstalled", "{what}: {}", st["lsp"]);
        assert_eq!(prompts(&st, "clangd").len(), 1, "{what}: {}", st["toasts"]);
        assert!(e.received().is_empty(), "{what}: the changed tree ran");
    }
}

/// An archive that is not the one the list names, or whose files are not, installs nothing and
/// leaves nothing: bytes that were changed on the way, a download that ended early, and an
/// archive with the right bytes whose tree is not the one of the list.
#[test]
fn a_bad_archive_installs_nothing_and_leaves_nothing() {
    for (fault, said) in [(Fault::Tamper, "The download did not match the expected checksum. Nothing was installed."), (Fault::Truncate(700), "The download ended early")] {
        let e = env("clangd", "main.c");
        e.server.set_fault(&url_path(&e.entry), Some(fault.clone()));
        let st = e.run(&format!("settle\n{PROMPTED}\nsettle\nclick-toast Install\nwait-for 15000 /notifications contains \"{said}\"\nsettle"));
        assert_eq!(st["components"]["lastError"][0], id("clangd"), "{fault:?}: {}", st["components"]);
        assert_eq!(st["lsp"]["servers"][0]["status"], "NotInstalled", "{fault:?}: {}", st["lsp"]);
        assert!(!e.comps.join(&e.entry.id).exists() || std::fs::read_dir(e.comps.join(&e.entry.id)).unwrap().next().is_none(), "{fault:?}: something was left in the store");
        assert!(e.received().is_empty(), "{fault:?}: nothing was started");
    }
    // The archive is the one the list names, the tree in it is not.
    let e = env("clangd", "main.c");
    let mut wrong = e.entry.clone();
    wrong.tree.as_mut().unwrap()[0] ^= 1;
    std::fs::write(&e.manifest, line(&wrong)).unwrap();
    let st = e.run(&format!("settle\n{PROMPTED}\nsettle\nclick-toast Install\nwait-state 15000 /components/lastError/0 \"{}\"\nsettle", id("clangd")));
    assert_eq!(st["lsp"]["servers"][0]["status"], "NotInstalled", "{}", st["lsp"]);
    assert!(notifications(&st).iter().any(|n| n.contains("Nothing was installed")), "{:?}", notifications(&st));
    assert!(!e.tree().exists(), "a tree that is not the list's was kept");
    assert!(!e.version_dir().exists() || std::fs::read_dir(e.version_dir()).unwrap().next().is_none(), "something was left beside it");
    assert!(e.received().is_empty());
}

/// Removing the installed server from the list while it runs: the server is stopped, then the
/// whole tree is deleted.
#[test]
fn removing_a_running_tree_server_stops_it_and_deletes_the_tree() {
    let e = env("clangd", "main.c");
    e.install();
    std::fs::remove_file(&e.log).unwrap();
    let gone = format!("/components/installed/{}", id("clangd"));
    let st = e.run(&format!(
        "settle\n{READY}\nsettle\ncmd ferrum.lsp.manageServers\nsettle\ntype clangd\nsettle\nadvance 500\nkey enter\nsettle\ntype Remove\nsettle\nadvance 500\nkey enter\n\
         wait-state 10000 {gone} null\n{MISSING}\nsettle"
    ));
    assert!(!e.comps.join(&e.entry.id).exists(), "the tree and its directories are gone");
    let got = e.received();
    assert_eq!(got.iter().filter(|m| *m == "initialize").count(), 1, "{got:?}");
    assert!(got.iter().any(|m| m == "shutdown"), "the running server was asked to stop: {got:?}");
    assert_eq!(st["lsp"]["servers"][0]["status"], "NotInstalled", "{}", st["lsp"]);
    assert!(!notifications(&st).iter().any(|n| n.contains("Could not remove")), "{:?}", notifications(&st));
}

/// The list names a newer version of the server: the older tree is not run and the install is
/// offered; once the newer tree is unpacked and checked the older one is deleted. A newer
/// archive that does not pass leaves the older tree where it was.
#[test]
fn a_newer_version_replaces_the_older_tree_only_when_it_is_whole() {
    const NEWER: &str = "9.0.2";
    let e = env("clangd", "main.c");
    e.install();
    let older = e.tree();
    let (newer, archive) = built("clangd", NEWER);
    std::fs::write(&e.manifest, line(&newer)).unwrap();
    // The release serves other bytes under the newer name: refused, the older tree is whole.
    let bad = FakeRelease::start(vec![(url_path(&newer), b"not an archive".repeat(40))]).unwrap();
    std::fs::write(e.cfg.join("settings.json"), json!({ "ferrum.components.source": bad.origin() }).to_string()).unwrap();
    std::fs::remove_file(&e.log).unwrap();
    let st = e.run(&format!("settle\n{MISSING}\n{PROMPTED}\nsettle\nclick-toast Install\nwait-state 15000 /components/lastError/0 \"{}\"\nsettle", id("clangd")));
    assert_eq!(st["lsp"]["servers"][0]["status"], "NotInstalled", "{}", st["lsp"]);
    assert!(older.join(ferrum_unpack::STAMP).is_file(), "the older tree is where it was");
    assert!(e.received().is_empty(), "the older tree is not the list's: it is not run");
    // The real newer archive: installed, started, and the older tree is gone.
    let good = FakeRelease::start(vec![(url_path(&newer), archive)]).unwrap();
    std::fs::write(e.cfg.join("settings.json"), json!({ "ferrum.components.source": good.origin() }).to_string()).unwrap();
    let st = e.install();
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    let left: Vec<_> = std::fs::read_dir(e.comps.join(&e.entry.id)).unwrap().map(|d| d.unwrap().file_name()).collect();
    assert_eq!(left, [NEWER], "one copy of the server");
    assert_eq!(good.hits(&url_path(&newer)), 1);
}

/// TypeScript's first default server is `typescript-language-server`, which needs Node.js. The
/// native server is the other default: Ferrum can install it, so it is the one offered when
/// neither is there, and once installed it serves the open document. (TypeScript and JavaScript
/// share one server, which the prompt names by the first of them.)
#[test]
fn the_native_typescript_server_is_offered_and_runs_as_the_other_default() {
    let e = env("tsgo", "main.ts");
    let asked = e.root.join("asked.json");
    let st = e.run(&format!("settle\n{MISSING}\n{PROMPTED}\nsettle\ndump-state {}\nclick-toast Install\n{READY}\nsettle", asked.display()));
    let a: Value = serde_json::from_str(&std::fs::read_to_string(&asked).unwrap()).unwrap();
    let p = prompts(&a, "tsgo");
    assert_eq!(p.len(), 1, "{}", a["toasts"]);
    assert_eq!(p[0].0, format!("JavaScript language support (tsgo) is not installed ({}).", megabytes(e.entry.size)));
    assert_eq!(a["lsp"]["servers"][0]["command"], "typescript-language-server", "the first default is the one that was looked for: {}", a["lsp"]);
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert_eq!(st["components"]["installed"][id("tsgo")], "downloaded", "{}", st["components"]);
    assert_eq!(std::fs::read(e.in_tree(program("tsgo"))).unwrap(), server_bytes());
    assert_eq!(std::fs::read(e.in_tree("lib/lib.d.ts")).unwrap(), b"declare var x: number;\n");
    assert_eq!(e.received().iter().filter(|m| *m == "initialize").count(), 1);
}

/// `typescript-language-server` on `PATH` stays the server of a TypeScript file: nothing is
/// offered, and an installed native server is left alone.
#[test]
fn typescript_language_server_on_path_stays_the_default() {
    let e = env("tsgo", "main.ts");
    let on_path = e.bin.join(format!("typescript-language-server{}", if cfg!(windows) { ".exe" } else { "" }));
    std::fs::copy(FAKE, &on_path).unwrap();
    let st = e.run(&format!("settle\n{READY}\nsettle"));
    assert_eq!(st["lsp"]["servers"][0]["status"], "Ready", "{}", st["lsp"]);
    assert_eq!(e.received().iter().filter(|m| *m == "initialize").count(), 1);
    assert!(st["toasts"].as_array().unwrap().is_empty(), "{}", st["toasts"]);
    assert_eq!(e.hits(), 0);
    assert!(!e.comps.join(&e.entry.id).exists());
}

/// A folder that is not trusted gets no prompt, no download and no start of an installed tree.
#[test]
fn an_untrusted_folder_gets_no_tree_server() {
    let e = env("clangd", "main.c");
    e.install();
    std::fs::remove_file(&e.log).unwrap();
    let store = e.cfg.join("workspace-trust.json");
    std::fs::remove_file(&store).unwrap();
    ferrum::trust::record_to(&store, &e.ws, false).unwrap();
    let st = e.run("settle\nwait-for 15000 /active/loaded == true\nsettle\nsettle");
    assert!(prompts(&st, "clangd").is_empty(), "{}", st["toasts"]);
    assert_eq!(st["lsp"]["servers"], json!([]), "{}", st["lsp"]);
    assert!(e.received().is_empty(), "a server ran in an untrusted folder");
    assert_eq!(e.hits(), 1, "only the install of the trusted run");
}

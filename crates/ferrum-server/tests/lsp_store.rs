//! The host's store of language servers, client and server as separate processes over pipes:
//! a file sent by the editor lands at the path the server works out, private and checked; what
//! does not match is refused and leaves nothing; and the hosted manager starts a stored program
//! only for a command it does not find on `PATH`, only while the file equals what the editor
//! named, and only in a trusted folder. The "language server" is the scripted fake of
//! `ferrum-lsp`; nothing touches the network or the real user's home.
#![cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]

#[path = "../../ferrum-remote/tests/common/mod.rs"]
mod common;

use common::*;
use ferrum_remote::msg_types::*;
use ferrum_remote::wire::Bytes;
use ferrum_remote::*;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn server_bin() -> String {
    std::env::var("FERRUM_E2E_SERVER").unwrap_or_else(|_| env!("CARGO_BIN_EXE_ferrum-server").to_string())
}

const FAKE: &str = env!("CARGO_BIN_EXE_ferrum-server-fake-lsp");

fn platform() -> String {
    format!("linux-{}", std::env::consts::ARCH)
}

fn sha(data: &[u8]) -> [u8; 32] {
    ferrum_remote::sha256::sha256(data)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The fake server's bytes as the editor's component list would name them for `server`.
fn host_file(server: &str) -> HostFile {
    let data = std::fs::read(FAKE).unwrap();
    HostFile { id: format!("lsp-{server}-{}", platform()), file: format!("ferrum-lsp-{server}-0.1.2-{}", platform()), size: data.len() as u64, sha256: sha(&data), tree: None }
}

fn wire(f: &HostFile) -> LspFileW {
    LspFileW { id: f.id.clone(), file: f.file.clone(), size: f.size, sha256: Bytes(f.sha256.to_vec()), tree: None }
}

struct Host {
    e: Env,
    home: tempfile::TempDir,
}

/// A server whose home is a private temp dir; `on_path`: programs of these names (the fake
/// language server) are on its login `PATH`.
fn host_with(on_path: &[&str], extra: &[(&str, &str)]) -> Host {
    let home = tempfile::tempdir().unwrap();
    let bin = home.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    for name in on_path {
        std::os::unix::fs::symlink(FAKE, bin.join(name)).unwrap();
    }
    // The login shell reads this: the user's own programs come first.
    std::fs::write(home.path().join(".profile"), format!("export PATH=\"{}:$PATH\"\n", bin.display())).unwrap();
    let mut spec = SpawnSpec::direct(server_bin())
        .with_env("XDG_DATA_HOME", home.path())
        .with_env("XDG_CONFIG_HOME", home.path())
        .with_env("FERRUM_SERVER_LOG", "info")
        .with_env("SHELL", "/bin/sh")
        .with_env("HOME", home.path());
    for (k, v) in extra {
        spec = spec.with_env(*k, *v);
    }
    Host { e: Env::new(spec, Some(FAKE.to_string())), home }
}

fn host() -> Host {
    host_with(&[], &[])
}

impl Host {
    fn store_root(&self) -> PathBuf {
        self.home.path().join(".ferrum-server").join("lsp")
    }

    fn stored(&self, f: &HostFile) -> PathBuf {
        let server = f.id.strip_prefix("lsp-").unwrap().strip_suffix(&format!("-{}", platform())).unwrap();
        self.store_root().join(server).join(&hex(&f.sha256)[..16]).join(&f.file)
    }

    fn store(&self) -> RemoteLspStore {
        RemoteLspStore::open(&self.e.conn, self.e.waker.clone()).expect("the server keeps language servers")
    }

    /// Send the fake server as `f`; the transfer's end.
    fn put(&self, store: &mut RemoteLspStore, f: &HostFile) -> StoreEvent {
        let id = store.put(f.clone(), Box::new(|| std::fs::File::open(FAKE).map_err(|e| e.to_string())));
        self.end(store, id)
    }

    fn end(&self, store: &mut RemoteLspStore, id: u64) -> StoreEvent {
        self.e.wait("the store's answer", 60, || {
            store.poll().into_iter().find(|e| match e {
                StoreEvent::State { id: i, .. } | StoreEvent::Done { id: i } | StoreEvent::Failed { id: i, .. } => *i == id,
            })
        })
    }

    fn rows(&self, store: &mut RemoteLspStore, files: &[HostFile]) -> Vec<HostRow> {
        let id = store.query(files);
        match self.end(store, id) {
            StoreEvent::State { rows, .. } => rows,
            other => panic!("{other:?}"),
        }
    }

    /// Nothing of `server` is in the store: no file, no directory, no private leftover.
    fn nothing_of(&self, server: &str) -> bool {
        !self.store_root().join(server).exists()
    }

    /// A hosted manager with `command` for `.fake` files, the folder trusted or not, and what
    /// the editor says the host may start.
    fn lsp(&self, command: &str, alternatives: &[&str], files: Vec<(String, HostFile)>, trusted: bool) -> (RemoteLsp, RemoteServerKey) {
        let mut l = RemoteLsp::new(&self.e.conn, self.e.waker.clone());
        l.set_host_files(files);
        let cfg = ferrum_lsp::ServerConfig {
            command: command.into(),
            alternatives: alternatives.iter().map(|a| (a.to_string(), Vec::new())).collect(),
            language_ids: vec!["fake".into()],
            ..Default::default()
        };
        l.set_configs(vec![cfg]);
        let root = self.e.path("");
        l.set_trust(if trusted { std::slice::from_ref(&root) } else { &[] }, &[]);
        let uri: ferrum_lsp::lsp_types::Uri = self.e.path(&format!("{command}-{}.fake", alternatives.len())).to_file_uri().parse().unwrap();
        let key = l.did_open(&root, &uri, "fake", 1, "x").expect("configured");
        (l, key)
    }

    /// What became of the server: the program that runs (`/proc/<pid>/exe`), or the event that
    /// says why none does.
    fn outcome(&self, l: &mut RemoteLsp, key: &RemoteServerKey) -> Result<PathBuf, String> {
        let started = self.e.wait("the language server's start or its refusal", 60, || {
            l.poll().into_iter().find_map(|e| match e {
                RemoteManagerEvent::Lsp { event: ferrum_lsp::LspEvent::Initialized { .. }, .. } => Some(Ok(())),
                RemoteManagerEvent::ServerNotInstalled { command, .. } => Some(Err(format!("not installed: {command}"))),
                RemoteManagerEvent::ServerRefused { reason, .. } => Some(Err(format!("refused: {reason}"))),
                RemoteManagerEvent::ServerCannotRun { reason, .. } => Some(Err(format!("cannot run: {reason}"))),
                _ => None,
            })
        });
        started?;
        let pid = self.pid(l, key);
        Ok(std::fs::read_link(format!("/proc/{pid}/exe")).unwrap())
    }

    /// The process id of the running server.
    fn pid(&self, l: &mut RemoteLsp, key: &RemoteServerKey) -> u64 {
        let id = l.request_raw(key, "fake/pid", serde_json::Value::Null);
        self.e.wait("the server's pid", 30, || {
            l.poll().into_iter().find_map(|e| match e {
                RemoteManagerEvent::Lsp { event: ferrum_lsp::LspEvent::Response { id: rid, result, .. }, .. } if rid == id => Some(result.unwrap()["pid"].as_u64().unwrap()),
                _ => None,
            })
        })
    }
}

fn mode(p: &Path) -> u32 {
    std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777
}

#[test]
fn the_server_announces_the_store_and_its_platform() {
    let h = host();
    assert!(h.e.conn.server_has(version::CAP_LSP_INSTALL));
    assert_eq!(format!("{}-{}", h.e.info.os, h.e.info.arch), platform());
    // A server that says it has another architecture, and one that lacks the capability.
    let other = host_with(&[], &[("FERRUM_SERVER_TEST_ARCH", "riscv64")]);
    assert_eq!(other.e.info.arch, "riscv64");
    let old = host_with(&[], &[("FERRUM_SERVER_WITHOUT_CAPS", "lsp-install")]);
    assert!(RemoteLspStore::open(&old.e.conn, old.e.waker.clone()).is_none(), "nothing is opened on a server without the capability");
    // Opened all the same (a client that did not look): refused, never served, no hang.
    let raw = RelayChannel::open(&old.e.conn, Msg::OpenLspStore(OpenLspStore {}), old.e.waker.clone(), None);
    raw.send(Msg::LspStorePut(LspStorePut { id: 1, file: wire(&host_file("taplo")) }));
    let why = old.e.wait("the refusal", 30, || {
        raw.drain();
        raw.dead()
    });
    assert!(why.contains("keeps no language servers"), "{why}");
    assert!(old.nothing_of("taplo"));
    for x in [h, other, old] {
        x.e.finish();
    }
}

#[test]
fn a_sent_file_is_stored_private_at_the_servers_path_and_can_be_removed() {
    let h = host_with(&["ty"], &[]);
    let mut store = h.store();
    let f = host_file("taplo");
    let before = h.rows(&mut store, std::slice::from_ref(&f));
    assert_eq!(before.iter().map(|r| r.server.as_str()).collect::<Vec<_>>(), ["rust-analyzer", "ty", "marksman", "taplo", "clangd", "tsgo"]);
    assert!(before.iter().all(|r| !r.installed));
    let ty = before.iter().find(|r| r.server == "ty").unwrap();
    assert_eq!(ty.on_path.as_deref(), Some(h.home.path().join("bin/ty").to_str().unwrap()), "the host's login PATH");
    assert_eq!(before.iter().find(|r| r.server == "taplo").unwrap().on_path, None);

    assert!(matches!(h.put(&mut store, &f), StoreEvent::Done { .. }));
    let at = h.stored(&f);
    assert_eq!(std::fs::read(&at).unwrap(), std::fs::read(FAKE).unwrap());
    assert_eq!(mode(&at), 0o500);
    for dir in [h.store_root(), h.store_root().join("taplo"), at.parent().unwrap().to_path_buf()] {
        assert_eq!(mode(&dir), 0o700, "{}", dir.display());
    }
    assert_eq!(std::fs::read_dir(at.parent().unwrap()).unwrap().count(), 1, "only the file");
    let after = h.rows(&mut store, std::slice::from_ref(&f));
    assert!(after.iter().find(|r| r.server == "taplo").unwrap().installed);
    assert!(!after.iter().find(|r| r.server == "ty").unwrap().installed);
    // Sent again: the same place, still one file.
    assert!(matches!(h.put(&mut store, &f), StoreEvent::Done { .. }));
    assert_eq!(std::fs::read_dir(at.parent().unwrap()).unwrap().count(), 1);

    // Removing: by the server's name of the id; ids that are no language server of this host
    // are refused and touch nothing.
    let keep = h.home.path().join("keep.txt");
    std::fs::write(&keep, "the user's").unwrap();
    for bad in ["grammars-web", "lsp-pyright-linux-x86_64", "lsp-../..-linux-x86_64", "lsp-taplo-windows-x86_64", "../keep.txt", ""] {
        let id = store.remove(bad);
        assert!(matches!(h.end(&mut store, id), StoreEvent::Failed { why: StoreFailure::Host, .. }), "{bad:?}");
    }
    assert!(at.is_file() && keep.is_file());
    let id = store.remove(&f.id);
    assert!(matches!(h.end(&mut store, id), StoreEvent::Done { .. }));
    assert!(h.nothing_of("taplo"));
    assert!(!h.rows(&mut store, std::slice::from_ref(&f)).iter().any(|r| r.installed));
    let id = store.remove(&f.id);
    assert!(matches!(h.end(&mut store, id), StoreEvent::Done { .. }), "nothing to remove is no error");
    h.e.finish();
}

#[test]
fn what_does_not_match_is_refused_and_leaves_nothing() {
    let h = host();
    let mut store = h.store();
    // The bytes are not the ones the request named.
    let mut wrong = host_file("taplo");
    wrong.sha256[0] ^= 1;
    match h.put(&mut store, &wrong) {
        StoreEvent::Failed { why: StoreFailure::Host, message, .. } => assert!(message.contains("checksum"), "{message}"),
        other => panic!("{other:?}"),
    }
    assert!(h.nothing_of("taplo"));
    // A file this computer refuses is never sent.
    let id = store.put(host_file("taplo"), Box::new(|| Err("it does not match its checksum".into())));
    assert!(matches!(h.end(&mut store, id), StoreEvent::Failed { why: StoreFailure::Local, .. }));
    assert!(h.nothing_of("taplo"));
    // Ids and names that are no language server file of this host.
    let other_arch = if std::env::consts::ARCH == "x86_64" { "aarch64" } else { "x86_64" };
    let edits: [&dyn Fn(&mut HostFile); 7] = [
        &|f| f.id = "lsp-pyright-linux-x86_64".into(),
        &|f| f.id = "server-x86_64".into(),
        &|f| f.id = format!("lsp-taplo-linux-{other_arch}"),
        &|f| f.file = "../../.profile".into(),
        &|f| f.file = "/tmp/taplo".into(),
        &|f| f.file = ".profile".into(),
        &|f| f.size = 1 << 40,
    ];
    for edit in edits {
        let mut f = host_file("taplo");
        edit(&mut f);
        assert!(matches!(h.put(&mut store, &f), StoreEvent::Failed { why: StoreFailure::Host, .. }), "{f:?}");
    }
    assert!(!h.store_root().exists() || std::fs::read_dir(h.store_root()).unwrap().count() == 0, "nothing was made");
    assert_eq!(std::fs::read_to_string(h.home.path().join(".profile")).unwrap().lines().count(), 1, "the user's file is untouched");

    // More bytes than the request named, by hand: refused at the byte that is too many.
    let raw = RelayChannel::open(&h.e.conn, Msg::OpenLspStore(OpenLspStore {}), h.e.waker.clone(), None);
    let small = LspFileW { id: format!("lsp-ty-{}", platform()), file: format!("ferrum-lsp-ty-1-{}", platform()), size: 4, sha256: Bytes(sha(b"abcd").to_vec()), tree: None };
    let answer = |what: &str| {
        h.e.wait(what, 30, || {
            raw.drain().into_iter().find_map(|m| match m {
                Msg::Error(e) => Some(Err((e.code, e.message))),
                Msg::LspStoreDone(d) => Some(Ok(d.id)),
                _ => None,
            })
        })
    };
    raw.send(Msg::LspStorePut(LspStorePut { id: 71, file: small.clone() }));
    raw.send(Msg::LspStoreData(LspStoreData { id: 71, data: Bytes(b"abc".to_vec()) }));
    raw.send(Msg::LspStoreData(LspStoreData { id: 71, data: Bytes(b"de".to_vec()) }));
    let (c, _) = answer("the oversize refusal").unwrap_err();
    assert_eq!(c, code::TOO_LARGE);
    raw.send(Msg::LspStoreCommit(LspStoreCommit { id: 71 }));
    assert!(h.nothing_of("ty"));
    // Too few bytes, and a cancel.
    raw.send(Msg::LspStorePut(LspStorePut { id: 72, file: small.clone() }));
    raw.send(Msg::LspStoreData(LspStoreData { id: 72, data: Bytes(b"abc".to_vec()) }));
    raw.send(Msg::LspStoreCommit(LspStoreCommit { id: 72 }));
    assert_eq!(answer("the short refusal").unwrap_err().0, code::REFUSED);
    assert!(h.nothing_of("ty"));
    raw.send(Msg::LspStorePut(LspStorePut { id: 73, file: small.clone() }));
    raw.send(Msg::LspStoreData(LspStoreData { id: 73, data: Bytes(b"ab".to_vec()) }));
    raw.send(Msg::LspStoreCancel(LspStoreCancel { id: 73 }));
    assert_eq!(answer("the cancel").unwrap_err().0, code::CANCELLED);
    assert!(h.nothing_of("ty"));
    // And the same request done right is taken: a failure can be tried again.
    raw.send(Msg::LspStorePut(LspStorePut { id: 74, file: small.clone() }));
    raw.send(Msg::LspStoreData(LspStoreData { id: 74, data: Bytes(b"abcd".to_vec()) }));
    raw.send(Msg::LspStoreCommit(LspStoreCommit { id: 74 }));
    assert_eq!(answer("the good one"), Ok(74));
    assert_eq!(std::fs::read(h.store_root().join("ty").join(&hex(&sha(b"abcd"))[..16]).join(format!("ferrum-lsp-ty-1-{}", platform()))).unwrap(), b"abcd");
    h.e.finish();
}

#[test]
fn one_transfer_at_a_time_and_a_closed_channel_leaves_nothing() {
    let h = host();
    let open = || RelayChannel::open(&h.e.conn, Msg::OpenLspStore(OpenLspStore {}), h.e.waker.clone(), None);
    let file = |server: &str| LspFileW { id: format!("lsp-{server}-{}", platform()), file: format!("ferrum-lsp-{server}-1-{}", platform()), size: 4, sha256: Bytes(sha(b"abcd").to_vec()), tree: None };
    let answer = |c: &RelayChannel, what: &str| {
        h.e.wait(what, 30, || {
            c.drain().into_iter().find_map(|m| match m {
                Msg::Error(e) => Some(Err(e.code)),
                Msg::LspStoreDone(d) => Some(Ok(d.id)),
                _ => None,
            })
        })
    };
    let (a, b) = (open(), open());
    a.send(Msg::LspStorePut(LspStorePut { id: 1, file: file("taplo") }));
    a.send(Msg::LspStoreData(LspStoreData { id: 1, data: Bytes(b"ab".to_vec()) }));
    // The first one is under way (its private file exists) before the second asks.
    let dir = h.store_root().join("taplo").join(&hex(&sha(b"abcd"))[..16]);
    h.e.wait("the first transfer's file", 30, || std::fs::read_dir(&dir).ok().map(Iterator::count).filter(|n| *n == 1));
    let part = std::fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
    assert_eq!(mode(&part), 0o600);
    // A second one on the same connection, on another channel and on the same one: refused.
    b.send(Msg::LspStorePut(LspStorePut { id: 2, file: file("ty") }));
    assert_eq!(answer(&b, "busy on another channel"), Err(code::BUSY));
    a.send(Msg::LspStorePut(LspStorePut { id: 3, file: file("ty") }));
    assert_eq!(answer(&a, "busy on the same channel"), Err(code::BUSY));
    assert!(h.nothing_of("ty"));
    // Other requests are served meanwhile; the server that is being sent cannot be removed
    // from under its transfer, on whichever channel of the connection the removal arrives.
    b.send(Msg::LspStoreRemove(LspStoreRemove { id: 4, file_id: format!("lsp-ty-{}", platform()) }));
    assert_eq!(answer(&b, "a removal of another server"), Ok(4));
    for c in [&b, &a] {
        c.send(Msg::LspStoreRemove(LspStoreRemove { id: 40, file_id: format!("lsp-taplo-{}", platform()) }));
        let refused = h.e.wait("the refused removal", 30, || {
            c.drain().into_iter().find_map(|m| match m {
                Msg::Error(e) if e.id == 40 => Some((e.code, e.message)),
                _ => None,
            })
        });
        assert_eq!(refused, (code::REFUSED, "it is being sent".to_string()));
    }
    assert!(part.is_file(), "the transfer's file is untouched");
    // The channel of the running transfer closes: what it received is deleted, and the
    // connection may send again.
    drop(a);
    h.e.wait("the leftover to go", 30, || h.nothing_of("taplo").then_some(()));
    b.send(Msg::LspStorePut(LspStorePut { id: 5, file: file("ty") }));
    b.send(Msg::LspStoreData(LspStoreData { id: 5, data: Bytes(b"abcd".to_vec()) }));
    b.send(Msg::LspStoreCommit(LspStoreCommit { id: 5 }));
    assert_eq!(answer(&b, "the next transfer"), Ok(5));
    // The connection drops in the middle of a transfer: nothing is left either.
    b.send(Msg::LspStorePut(LspStorePut { id: 6, file: file("marksman") }));
    b.send(Msg::LspStoreData(LspStoreData { id: 6, data: Bytes(b"ab".to_vec()) }));
    let mdir = h.store_root().join("marksman");
    h.e.wait("the transfer's file", 30, || mdir.exists().then_some(()));
    h.e.conn.shutdown();
    assert!(h.e.conn.wait_exit(Duration::from_secs(20)), "the server ends");
    assert!(h.nothing_of("marksman"), "a dropped connection leaves no private file");
}

#[test]
fn a_stored_program_starts_only_when_it_matches_and_the_folder_is_trusted() {
    let h = host();
    let mut store = h.store();
    let f = host_file("taplo");
    let named = |f: &HostFile| vec![("taplo".to_string(), f.clone())];
    // Nothing stored yet: not installed, as ever.
    let (mut l, key) = h.lsp("taplo", &[], named(&f), true);
    assert_eq!(h.outcome(&mut l, &key), Err("not installed: taplo".into()));
    assert!(matches!(h.put(&mut store, &f), StoreEvent::Done { .. }));
    // Stored and named: the server's restart of the slot starts it, no new channel needed.
    l.restart(&key);
    assert_eq!(h.outcome(&mut l, &key), Ok(h.stored(&f)));
    drop(l);

    // The editor named no file (an older editor, or no entry in its list): nothing starts.
    let (mut l, key) = h.lsp("taplo", &[], Vec::new(), true);
    assert_eq!(h.outcome(&mut l, &key), Err("not installed: taplo".into()));
    // The editor's list names other bytes: the stored file is not the one, nothing starts.
    let mut other = f.clone();
    other.sha256[31] ^= 1;
    let (mut l, key) = h.lsp("taplo", &[], named(&other), true);
    assert_eq!(h.outcome(&mut l, &key), Err("not installed: taplo".into()));
    // A file named for another command than the one it is the program of.
    let (mut l, key) = h.lsp("marksman", &[], vec![("marksman".to_string(), f.clone())], true);
    assert_eq!(h.outcome(&mut l, &key), Err("not installed: marksman".into()));
    // A folder the client did not mark trusted gets nothing.
    let (mut l, key) = h.lsp("taplo", &[], named(&f), false);
    let refused = h.outcome(&mut l, &key).unwrap_err();
    assert!(refused.starts_with("refused:") && refused.contains("not trusted"), "{refused}");
    // The stored file was changed after it was checked (same size): refused at the next start.
    let at = h.stored(&f);
    let mut bytes = std::fs::read(&at).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(&at, &bytes).unwrap();
    std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o500)).unwrap();
    let (mut l, key) = h.lsp("taplo", &[], named(&f), true);
    assert_eq!(h.outcome(&mut l, &key), Err("not installed: taplo".into()));
    // And the list does not call it installed: only a copy that would be started is.
    assert!(at.is_file() && !h.rows(&mut store, std::slice::from_ref(&f)).iter().any(|r| r.installed));
    // Sent again, the good bytes replace it; a newer file of the server replaces that copy.
    assert!(matches!(h.put(&mut store, &f), StoreEvent::Done { .. }));
    assert!(h.rows(&mut store, std::slice::from_ref(&f)).iter().any(|r| r.server == "taplo" && r.installed));
    let raw = RelayChannel::open(&h.e.conn, Msg::OpenLspStore(OpenLspStore {}), h.e.waker.clone(), None);
    let newer = HostFile { id: f.id.clone(), file: format!("ferrum-lsp-taplo-0.1.3-{}", platform()), size: 4, sha256: sha(b"abcd"), tree: None };
    raw.send(Msg::LspStorePut(LspStorePut { id: 9, file: wire(&newer) }));
    raw.send(Msg::LspStoreData(LspStoreData { id: 9, data: Bytes(b"abcd".to_vec()) }));
    raw.send(Msg::LspStoreCommit(LspStoreCommit { id: 9 }));
    h.e.wait("the newer file", 30, || raw.drain().into_iter().find_map(|m| matches!(m, Msg::LspStoreDone(_)).then_some(())));
    assert!(h.stored(&newer).is_file() && !at.exists(), "the older copy is removed");
    assert_eq!(std::fs::read_dir(h.store_root().join("taplo")).unwrap().count(), 1);
    h.e.finish();
}

/// Removing a stored server while it runs: the server is stopped first and has ended when the
/// removal is answered, every stored copy is gone, and the server reports its program missing.
/// A server that runs from the user's own program, on another channel of the connection, is
/// not stopped.
#[test]
fn removing_a_stored_server_stops_the_one_that_runs_from_it() {
    let h = host_with(&["ty"], &[]);
    let mut store = h.store();
    let f = host_file("taplo");
    assert!(matches!(h.put(&mut store, &f), StoreEvent::Done { .. }));
    let (mut stored, stored_key) = h.lsp("taplo", &[], vec![("taplo".to_string(), f.clone())], true);
    assert_eq!(h.outcome(&mut stored, &stored_key), Ok(h.stored(&f)));
    let stored_pid = h.pid(&mut stored, &stored_key);
    let (mut own, own_key) = h.lsp("ty", &[], Vec::new(), true);
    assert_eq!(h.outcome(&mut own, &own_key), Ok(std::fs::canonicalize(FAKE).unwrap()));
    let own_pid = h.pid(&mut own, &own_key);
    let running = |pid: u64| Path::new(&format!("/proc/{pid}")).exists();
    assert!(running(stored_pid) && running(own_pid));

    let id = store.remove(&f.id);
    assert!(matches!(h.end(&mut store, id), StoreEvent::Done { .. }));
    assert!(!running(stored_pid), "the server that ran from the stored copy has ended before the answer");
    assert!(h.nothing_of("taplo"));
    // The stopped server looks for its program again and finds none.
    let missing = h.e.wait("the stopped server's report", 30, || {
        stored.poll().into_iter().find_map(|e| match e {
            RemoteManagerEvent::ServerNotInstalled { command, .. } => Some(command),
            _ => None,
        })
    });
    assert_eq!(missing, "taplo");
    // The user's own server was not touched: the same process still answers.
    assert!(running(own_pid));
    assert_eq!(h.pid(&mut own, &own_key), own_pid);
    // Removing what is not there, with nothing running from it, is answered at once.
    let id = store.remove(&f.id);
    assert!(matches!(h.end(&mut store, id), StoreEvent::Done { .. }));
    h.e.finish();
}

#[test]
fn a_program_on_path_wins_over_the_stored_one() {
    // `taplo` and `ty` are the user's own programs on the login PATH.
    let h = host_with(&["taplo", "ty"], &[]);
    let mut store = h.store();
    let (taplo, marksman) = (host_file("taplo"), host_file("marksman"));
    assert!(matches!(h.put(&mut store, &taplo), StoreEvent::Done { .. }));
    assert!(matches!(h.put(&mut store, &marksman), StoreEvent::Done { .. }));
    let fake = std::fs::canonicalize(FAKE).unwrap();
    let (mut l, key) = h.lsp("taplo", &[], vec![("taplo".to_string(), taplo.clone())], true);
    assert_eq!(h.outcome(&mut l, &key), Ok(fake.clone()), "the user's taplo, not the stored copy");
    // Another command line of the language is on PATH: it comes before the stored copy of the first.
    let (mut l, key) = h.lsp("marksman", &["ty"], vec![("marksman".to_string(), marksman.clone())], true);
    assert_eq!(h.outcome(&mut l, &key), Ok(fake));
    // None of them on PATH: the stored copy.
    let (mut l, key) = h.lsp("marksman", &["no-such-server"], vec![("marksman".to_string(), marksman.clone())], true);
    assert_eq!(h.outcome(&mut l, &key), Ok(h.stored(&marksman)));
    h.e.finish();
}

/// A stored program the host cannot execute (here: a file whose loader does not exist, and one
/// that says its C library is too old): said once with the reason, reported as not installed,
/// not started again.
#[test]
fn a_stored_program_the_host_cannot_run_is_said_once() {
    let h = host();
    let raw = RelayChannel::open(&h.e.conn, Msg::OpenLspStore(OpenLspStore {}), h.e.waker.clone(), None);
    let send = |id: u64, server: &str, text: &str| {
        let f = HostFile { id: format!("lsp-{server}-{}", platform()), file: format!("ferrum-lsp-{server}-1-{}", platform()), tree: None, size: text.len() as u64, sha256: sha(text.as_bytes()) };
        raw.send(Msg::LspStorePut(LspStorePut { id, file: wire(&f) }));
        raw.send(Msg::LspStoreData(LspStoreData { id, data: Bytes(text.as_bytes().to_vec()) }));
        raw.send(Msg::LspStoreCommit(LspStoreCommit { id }));
        h.e.wait("the file", 30, || raw.drain().into_iter().find_map(|m| matches!(m, Msg::LspStoreDone(_)).then_some(())));
        f
    };
    let no_loader = send(1, "taplo", "#!/nonexistent/ld-musl-x86_64.so.1\n");
    let old_libc = send(2, "marksman", "#!/bin/sh\necho \"marksman: /lib/libc.so.6: version \\`GLIBC_2.38' not found (required by marksman)\" >&2\nexit 1\n");
    for (command, f, expect) in [("taplo", no_loader, "No such file or directory"), ("marksman", old_libc, "GLIBC_2.38' not found")] {
        let (mut l, key) = h.lsp(command, &[], vec![(command.to_string(), f)], true);
        let why = h.outcome(&mut l, &key).unwrap_err();
        assert!(why.starts_with("cannot run:") && why.contains(expect), "{why}");
        h.e.wait("the status", 30, || {
            l.poll();
            (l.status(&key) == Some(ferrum_lsp::manager::ServerStatus::NotInstalled)).then_some(())
        });
        // Negative check: nothing restarts it.
        std::thread::sleep(Duration::from_millis(400));
        let later = l.poll();
        assert!(!later.iter().any(|e| matches!(e, RemoteManagerEvent::ServerRestarting { .. } | RemoteManagerEvent::ServerStarted { .. } | RemoteManagerEvent::ServerCannotRun { .. })), "{later:?}");
    }
    h.e.finish();
}

/// Cancelling a transfer: before anything was sent nothing reaches the host; in the middle the
/// host is told and deletes what it has. Progress counts what was handed to the connection.
#[test]
fn a_cancelled_transfer_leaves_nothing_on_the_host() {
    use std::io::Write;
    let h = host();
    let mut store = h.store();
    // Cancelled at once.
    let id = store.put(host_file("taplo"), Box::new(|| std::fs::File::open(FAKE).map_err(|e| e.to_string())));
    store.cancel(id);
    assert!(matches!(h.end(&mut store, id), StoreEvent::Failed { why: StoreFailure::Cancelled, .. }));
    // In the middle: the file is a pipe that has given half of its bytes.
    let data = vec![7u8; 400_000];
    let f = HostFile { id: format!("lsp-ty-{}", platform()), file: format!("ferrum-lsp-ty-1-{}", platform()), size: data.len() as u64, sha256: sha(&data), tree: None };
    let (reader, mut writer) = std::io::pipe().unwrap();
    let source = std::fs::File::from(std::os::fd::OwnedFd::from(reader));
    let id = store.put(f.clone(), Box::new(move || Ok(source)));
    let half = data[..200_000].to_vec();
    let feeder = std::thread::spawn(move || {
        writer.write_all(&half).unwrap();
        writer
    });
    h.e.wait("half of the file to be on its way", 30, || {
        store.poll();
        store.progress(id).filter(|(sent, total)| *sent >= 150_000 && *total == 400_000)
    });
    h.e.wait("the host's private file", 30, || h.store_root().join("ty").exists().then_some(()));
    store.cancel(id);
    // The thread sees the cancel at its next piece: let the pipe give one.
    let mut writer = feeder.join().unwrap();
    let _ = writer.write_all(&data[200_000..260_000]);
    assert!(matches!(h.end(&mut store, id), StoreEvent::Failed { why: StoreFailure::Cancelled, .. }));
    assert_eq!(store.progress(id), None);
    h.e.wait("the host to delete what it had", 30, || h.nothing_of("ty").then_some(()));
    // The connection is free for the next transfer.
    assert!(matches!(h.put(&mut store, &host_file("taplo")), StoreEvent::Done { .. }));
    h.e.finish();
}

// ---------------------------------------------------------------- servers of several files

use ferrum_unpack::fixture;

/// The archive of a server of several files and what the editor's list would say of it: the
/// program (`bin/clangd`, the fake server) and what it needs beside it.
fn tree_of(entries: &[fixture::Entry], digest_of: &[fixture::Entry]) -> (HostFile, Vec<u8>) {
    let archive = fixture::tar_gz(entries);
    let tree = sha(fixture::listing_text(digest_of, &|d: &[u8]| sha(d)).as_bytes());
    let f = HostFile { id: format!("lsp-clangd-{}", platform()), file: format!("ferrum-lsp-clangd-9.0-{}.tar.gz", platform()), size: archive.len() as u64, sha256: sha(&archive), tree: Some(tree) };
    (f, archive)
}

fn clangd_files() -> Vec<fixture::Entry> {
    let program = std::fs::read(FAKE).unwrap();
    vec![fixture::file("LICENSE.TXT", b"the licence\n"), fixture::file("bin/clangd", &program), fixture::file("lib/clang/9/include/stddef.h", b"#define NULL 0\n"), fixture::file("lib/clang/9/include/sub/x.h", b"")]
}

impl Host {
    fn tree(&self, f: &HostFile) -> PathBuf {
        self.store_root().join("clangd").join(&hex(&f.sha256)[..16]).join("tree")
    }

    /// Send `archive` as `f`; the transfer's end.
    fn put_bytes(&self, store: &mut RemoteLspStore, f: &HostFile, archive: &[u8]) -> StoreEvent {
        let at = self.home.path().join("to-send.tar.gz");
        std::fs::write(&at, archive).unwrap();
        let id = store.put(f.clone(), Box::new(move || std::fs::File::open(&at).map_err(|e| e.to_string())));
        self.end(store, id)
    }
}

fn clangd_row(rows: &[HostRow]) -> &HostRow {
    rows.iter().find(|r| r.server == "clangd").unwrap()
}

/// A server of several files arrives as one archive and is unpacked by the host: the tree is
/// private, the archive is not kept, the list says what the tree takes, and the program that
/// starts is the one inside the tree.
#[test]
fn a_server_of_several_files_is_unpacked_on_the_host_and_started_from_its_tree() {
    let h = host();
    let mut store = h.store();
    let files = clangd_files();
    let (f, archive) = tree_of(&files, &files);
    let named = |f: &HostFile| vec![("clangd".to_string(), f.clone())];
    let (mut l, key) = h.lsp("clangd", &[], named(&f), true);
    assert_eq!(h.outcome(&mut l, &key), Err("not installed: clangd".into()));

    assert!(matches!(h.put_bytes(&mut store, &f, &archive), StoreEvent::Done { .. }));
    let tree = h.tree(&f);
    assert_eq!(std::fs::read(tree.join("bin/clangd")).unwrap(), std::fs::read(FAKE).unwrap());
    assert_eq!(std::fs::read(tree.join("lib/clang/9/include/stddef.h")).unwrap(), b"#define NULL 0\n");
    assert_eq!(mode(&tree.join("bin/clangd")), 0o500);
    for file in ["LICENSE.TXT", "lib/clang/9/include/stddef.h", "lib/clang/9/include/sub/x.h", ferrum_unpack::STAMP] {
        assert_eq!(mode(&tree.join(file)), 0o400, "{file}");
    }
    for dir in [tree.clone(), tree.join("bin"), tree.join("lib/clang/9/include/sub"), tree.parent().unwrap().to_path_buf()] {
        assert_eq!(mode(&dir), 0o700, "{}", dir.display());
    }
    // Only the tree: the archive and what was written while it arrived are gone.
    let beside: Vec<_> = std::fs::read_dir(tree.parent().unwrap()).unwrap().map(|d| d.unwrap().file_name()).collect();
    assert_eq!(beside, ["tree"], "{beside:?}");
    let row = clangd_row(&h.rows(&mut store, std::slice::from_ref(&f))).clone();
    let unpacked: u64 = files.iter().map(|e| e.data.len() as u64).sum();
    assert!(row.installed);
    assert_eq!(row.bytes, unpacked, "the size of the unpacked files");

    l.restart(&key);
    assert_eq!(h.outcome(&mut l, &key), Ok(tree.join("bin/clangd")));
    drop(l);

    // The editor's list names another tree for the same archive: this one is not it.
    let mut other = f.clone();
    other.tree.as_mut().unwrap()[0] ^= 1;
    let (mut l, key) = h.lsp("clangd", &[], named(&other), true);
    assert_eq!(h.outcome(&mut l, &key), Err("not installed: clangd".into()));
    drop(l);
    // An editor that names the archive as a file of its own (no tree): never started as one.
    let mut plain = f.clone();
    plain.tree = None;
    let (mut l, key) = h.lsp("clangd", &[], named(&plain), true);
    assert_eq!(h.outcome(&mut l, &key), Err("not installed: clangd".into()));
    drop(l);

    // Removing takes the whole tree.
    let id = store.remove(&f.id);
    assert!(matches!(h.end(&mut store, id), StoreEvent::Done { .. }));
    assert!(h.nothing_of("clangd"));
    assert!(!clangd_row(&h.rows(&mut store, std::slice::from_ref(&f))).installed);
    h.e.finish();
}

/// After the install nothing in the tree may differ: a file that was changed (also one that
/// is not the program, and with the same size), added or removed, or a link in a file's
/// place, and the server is not started and not listed as installed. Sent again, it is whole.
#[test]
fn a_changed_tree_on_the_host_is_not_started() {
    let h = host();
    let mut store = h.store();
    let files = clangd_files();
    let (f, archive) = tree_of(&files, &files);
    let named = vec![("clangd".to_string(), f.clone())];
    let tree = h.tree(&f);
    let header = tree.join("lib/clang/9/include/stddef.h");
    let writable = |p: &Path, m: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    type Change<'a> = (&'a str, Box<dyn Fn() + 'a>);
    let changes: Vec<Change> = vec![
        ("a header with other bytes of the same size", Box::new(|| {
            writable(&header, 0o600);
            std::fs::write(&header, b"#define NULL 1\n").unwrap();
            writable(&header, 0o400);
        })),
        ("a file that was added", Box::new(|| std::fs::write(tree.join("lib/clang/9/include/added.h"), b"x").unwrap())),
        ("a file that was removed", Box::new(|| std::fs::remove_file(tree.join("LICENSE.TXT")).unwrap())),
        ("an empty directory that was added", Box::new(|| std::fs::create_dir(tree.join("lib/more")).unwrap())),
        ("a link in a file's place", Box::new(|| {
            let kept = h.home.path().join("stddef.h");
            std::fs::copy(&header, &kept).unwrap();
            std::fs::remove_file(&header).unwrap();
            std::os::unix::fs::symlink(&kept, &header).unwrap();
        })),
        ("the listing is gone", Box::new(|| std::fs::remove_file(tree.join(ferrum_unpack::STAMP)).unwrap())),
        ("the program can be written by others", Box::new(|| writable(&tree.join("bin/clangd"), 0o777))),
    ];
    for (what, change) in &changes {
        assert!(matches!(h.put_bytes(&mut store, &f, &archive), StoreEvent::Done { .. }), "{what}");
        let (mut l, key) = h.lsp("clangd", &[], named.clone(), true);
        assert_eq!(h.outcome(&mut l, &key), Ok(tree.join("bin/clangd")), "{what}: whole before the change");
        drop(l);
        change();
        let (mut l, key) = h.lsp("clangd", &[], named.clone(), true);
        assert_eq!(h.outcome(&mut l, &key), Err("not installed: clangd".into()), "{what}");
        drop(l);
        assert!(!clangd_row(&h.rows(&mut store, std::slice::from_ref(&f))).installed, "{what}");
    }
    h.e.finish();
}

/// An archive the host will not unpack leaves nothing of the server there: a link, a path that
/// leaves the tree, an entry that claims more than it holds, and a tree that is not the one the
/// editor's list names. A copy that was installed before stays as it was.
#[test]
fn an_archive_the_host_refuses_leaves_nothing() {
    let h = host();
    let mut store = h.store();
    let good = clangd_files();
    let with = |extra: fixture::Entry| {
        let mut v = clangd_files();
        v.push(extra);
        v
    };
    let mut lying = fixture::file("lib/big.h", b"small");
    lying.claimed = Some(1 << 32);
    let hostile: Vec<(&str, Vec<fixture::Entry>)> = vec![
        ("a symbolic link", with(fixture::special("lib/link", b'2', "/etc/passwd"))),
        ("a hard link", with(fixture::special("lib/hard", b'1', "bin/clangd"))),
        ("a path that leaves the tree", with(fixture::file("lib/../../../escaped", b"x"))),
        ("an absolute path", with(fixture::file("/tmp/escaped", b"x"))),
        ("the same file twice", with(fixture::file("LICENSE.TXT", b"again"))),
        ("two names that differ in case only", with(fixture::file("license.txt", b"again"))),
        ("an entry larger than the archive", with(lying)),
    ];
    for (what, entries) in &hostile {
        let (f, archive) = tree_of(entries, &good);
        let end = h.put_bytes(&mut store, &f, &archive);
        assert!(matches!(end, StoreEvent::Failed { why: StoreFailure::Host, .. }), "{what}: {end:?}");
        assert!(h.nothing_of("clangd") || std::fs::read_dir(h.store_root().join("clangd")).unwrap().next().is_none(), "{what}: something was left");
        assert!(!h.home.path().join("escaped").exists() && !h.store_root().join("escaped").exists(), "{what}");
    }
    // Good bytes, but not the tree the list names: refused after unpacking, nothing kept.
    let (mut f, archive) = tree_of(&good, &good);
    f.tree.as_mut().unwrap()[5] ^= 0x40;
    let end = h.put_bytes(&mut store, &f, &archive);
    assert!(matches!(end, StoreEvent::Failed { why: StoreFailure::Host, .. }), "{end:?}");
    assert!(h.nothing_of("clangd") || std::fs::read_dir(h.store_root().join("clangd")).unwrap().next().is_none());

    // An installed copy is not harmed by a later archive that is refused.
    let (f, archive) = tree_of(&good, &good);
    assert!(matches!(h.put_bytes(&mut store, &f, &archive), StoreEvent::Done { .. }));
    let (bad, bad_archive) = tree_of(&with(fixture::special("lib/link", b'2', "/etc/passwd")), &good);
    assert!(matches!(h.put_bytes(&mut store, &bad, &bad_archive), StoreEvent::Failed { .. }));
    assert!(clangd_row(&h.rows(&mut store, std::slice::from_ref(&f))).installed, "the copy that was there is whole");
    assert!(!h.tree(&bad).exists());
    h.e.finish();
}

/// gopls is no stored server: the host's Go builds it into Go's own directory, which is often
/// not on `PATH`. One there is started only when nobody but the user could have put it there
/// or could replace it: not from a directory the group or everyone may write (a shared
/// `GOPATH`, `/go` of a container image), and not a file others may write.
#[test]
fn a_gopls_in_gos_directory_starts_only_when_it_is_the_users_alone() {
    let h = host();
    let bin = h.home.path().join("go").join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let program = bin.join("gopls");
    std::fs::copy(FAKE, &program).unwrap();
    let set = |p: &Path, m: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    for (dir, file, what) in [(0o775, 0o755, "a directory the group may write"), (0o1777, 0o755, "a sticky directory everyone may write"), (0o755, 0o775, "a file the group may write")] {
        set(&bin, dir);
        set(&program, file);
        let (mut l, key) = h.lsp("gopls", &[], Vec::new(), true);
        assert_eq!(h.outcome(&mut l, &key), Err("not installed: gopls".into()), "{what}");
    }
    set(&bin, 0o755);
    set(&program, 0o755);
    let (mut l, key) = h.lsp("gopls", &[], Vec::new(), true);
    assert_eq!(h.outcome(&mut l, &key), Ok(program.clone()));
    h.e.finish();
}

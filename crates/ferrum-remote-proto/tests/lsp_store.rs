//! Protocol 22: the language server store (`OpenLspStore` and its messages, capability
//! `lsp-install`), `ServerConfigW.installable` and `LspManagerMsg` kind 5 are additive.

use ferrum_remote_proto::msg::{self, Msg};
use ferrum_remote_proto::version::{self, CAP_LSP_INSTALL, CAPABILITIES, MIN_COMPATIBLE, PROTOCOL_VERSION};
use ferrum_remote_proto::wire::{Bytes, Wire, from_slice, to_vec};
use ferrum_remote_proto::{RemotePath, record};

fn file() -> msg::LspFileW {
    msg::LspFileW { id: "lsp-taplo-linux-x86_64".into(), file: "ferrum-lsp-taplo-0.1.2-linux-x86_64".into(), size: 4_321, sha256: Bytes(vec![7; 32]), tree: None }
}

#[test]
fn the_store_messages_round_trip_and_are_announced() {
    const { assert!(PROTOCOL_VERSION >= 22) };
    assert_eq!(MIN_COMPATIBLE, 1, "additions never raise the minimum");
    assert!(version::check((22, 1), (21, 1)).is_ok());
    assert!(version::check((21, 1), (22, 1)).is_ok());
    assert!(CAPABILITIES.contains(&CAP_LSP_INSTALL));
    let all = [
        Msg::OpenLspStore(msg::OpenLspStore {}),
        Msg::LspStoreQuery(msg::LspStoreQuery { id: 3, files: vec![file()] }),
        Msg::LspStoreState(msg::LspStoreState {
            id: 3,
            rows: vec![
                msg::LspStoreRowW { server: "taplo".into(), on_path: Some("/usr/bin/taplo".into()), installed: false, bytes: 0 },
                msg::LspStoreRowW { server: "ty".into(), on_path: None, installed: true, bytes: 0 },
            ],
            go: None,
            gopls: None,
        }),
        Msg::LspStorePut(msg::LspStorePut { id: 4, file: file() }),
        Msg::LspStoreData(msg::LspStoreData { id: 4, data: Bytes(vec![1, 2, 3]) }),
        Msg::LspStoreCommit(msg::LspStoreCommit { id: 4 }),
        Msg::LspStoreCancel(msg::LspStoreCancel { id: 4 }),
        Msg::LspStoreRemove(msg::LspStoreRemove { id: 5, file_id: "lsp-taplo-linux-x86_64".into() }),
        Msg::LspStoreDone(msg::LspStoreDone { id: 5 }),
    ];
    for m in &all {
        assert_eq!(&Msg::decode(&m.encode()), m);
    }
    // The three that are answered are requests: a peer that does not know them can still say so.
    assert_eq!(all[1].request_id(), Some(3));
    assert_eq!(all[3].request_id(), Some(4));
    assert_eq!(all[7].request_id(), Some(5));
    for m in [&all[4], &all[5], &all[6]] {
        assert_eq!(m.request_id(), None, "{}", m.name());
    }
}

record! {
    /// `ServerConfigW` as protocol 21 wrote and read it.
    struct ServerConfig21 {
        command: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
        init_options_json: Option<String>,
        language_ids: Vec<String>,
        allow_utf8: bool,
    }
    ext {
        alternatives: Vec<(String, Vec<String>)> = Vec::new(),
    }
}

fn config(installable: Option<msg::LspFileW>) -> msg::ServerConfigW {
    msg::ServerConfigW {
        command: "taplo".into(),
        args: vec!["lsp".into(), "stdio".into()],
        env: vec![("A".into(), "b".into())],
        init_options_json: None,
        language_ids: vec!["toml".into()],
        allow_utf8: true,
        alternatives: vec![("other".into(), vec!["--stdio".into()])],
        installable,
    }
}

#[test]
fn the_installable_file_of_a_config_is_a_trailing_field() {
    let c = config(Some(file()));
    assert_eq!(from_slice::<msg::ServerConfigW>(&to_vec(&c)).unwrap(), c);
    // A protocol 21 peer reads the record and skips the field it does not know.
    let old: ServerConfig21 = from_slice(&to_vec(&c)).unwrap();
    assert_eq!((old.command.as_str(), old.args.len(), old.alternatives.len()), ("taplo", 2, 1));
    // What a protocol 21 peer wrote has no file: nothing is started from the store for it.
    let from_old = ServerConfig21 { command: "taplo".into(), args: vec![], env: vec![], init_options_json: None, language_ids: vec!["toml".into()], allow_utf8: false, alternatives: vec![] };
    let read: msg::ServerConfigW = from_slice(&to_vec(&from_old)).unwrap();
    assert_eq!(read.installable, None);
    // Inside the message that carries it.
    let m = Msg::LspSetConfigs(msg::LspSetConfigs { base: vec![config(Some(file())), config(None)], scoped: vec![(RemotePath::parse("/w").unwrap(), vec![config(Some(file()))])] });
    assert_eq!(Msg::decode(&m.encode()), m);
}

/// A peer of protocol 21 does not know the store's types. Its decoder gives `Unknown` for a
/// type outside its table, with the id of a request (so it answers `UNSUPPORTED`) and none for
/// the open message (so it refuses the channel); neither is a decode error.
#[test]
fn a_peer_without_the_store_sees_unknown_types() {
    let ty = |m: Msg| m.type_id();
    assert_eq!(ty(Msg::OpenLspStore(msg::OpenLspStore {})), 0x0114);
    assert_eq!(ty(Msg::LspStoreQuery(msg::LspStoreQuery { id: 8, files: vec![] })), 0x8F01);
    assert_eq!(ty(Msg::LspStorePut(msg::LspStorePut { id: 9, file: file() })), 0x8F03);
    assert_eq!(ty(Msg::LspStoreRemove(msg::LspStoreRemove { id: 9, file_id: String::new() })), 0x8F07);
    // The same bodies under type numbers this build does not know.
    let mut request = Vec::new();
    0x8F7Fu16.put(&mut request);
    msg::LspStorePut { id: 11, file: file() }.put(&mut request);
    assert_eq!(Msg::decode(&request), Msg::Unknown { ty: 0x8F7F, id: Some(11) });
    let mut open = Vec::new();
    0x017Fu16.put(&mut open);
    msg::OpenLspStore {}.put(&mut open);
    assert_eq!(Msg::decode(&open), Msg::Unknown { ty: 0x017F, id: None });
}

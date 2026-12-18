//! Protocol 23: a language server of several files (`LspFileW.tree`, capability `lsp-trees`),
//! the installed copy's size (`LspStoreRowW.bytes`) and the host's Go (`LspStoreState.go`,
//! `.gopls`) are additive: trailing fields an older peer does not write and does not read.

use ferrum_remote_proto::msg::{self, Msg};
use ferrum_remote_proto::record;
use ferrum_remote_proto::version::{self, CAP_LSP_INSTALL, CAP_LSP_TREES, CAPABILITIES, MIN_COMPATIBLE, PROTOCOL_VERSION};
use ferrum_remote_proto::wire::{Bytes, from_slice, to_vec};

record! {
    /// `LspFileW` as protocol 22 wrote and read it.
    struct LspFile22 { id: String, file: String, size: u64, sha256: Bytes }
}
record! {
    /// `LspStoreRowW` and `LspStoreState` as protocol 22 wrote and read them.
    struct LspStoreRow22 { server: String, on_path: Option<String>, installed: bool }
}
record! { struct LspStoreState22 { id: u64, rows: Vec<LspStoreRow22> } }
record! { struct LspStorePut22 { id: u64, file: LspFile22 } }

fn tree() -> msg::LspFileW {
    msg::LspFileW { id: "lsp-clangd-linux-x86_64".into(), file: "ferrum-lsp-clangd-23.1.0-linux-x86_64.tar.gz".into(), size: 54_321, sha256: Bytes(vec![7; 32]), tree: Some(Bytes(vec![9; 32])) }
}

#[test]
fn the_version_is_23_and_the_capability_is_announced() {
    const { assert!(PROTOCOL_VERSION >= 23) };
    assert_eq!(MIN_COMPATIBLE, 1, "additions never raise the minimum");
    assert!(version::check((23, 1), (22, 1)).is_ok());
    assert!(version::check((22, 1), (23, 1)).is_ok());
    assert!(CAPABILITIES.contains(&CAP_LSP_TREES) && CAPABILITIES.contains(&CAP_LSP_INSTALL));
    assert_eq!(CAP_LSP_TREES, "lsp-trees");
}

#[test]
fn the_messages_round_trip_with_the_new_fields() {
    let state = msg::LspStoreState {
        id: 3,
        rows: vec![msg::LspStoreRowW { server: "clangd".into(), on_path: None, installed: true, bytes: 165_000_000 }],
        go: Some("/usr/local/go/bin/go".into()),
        gopls: Some("/home/u/go/bin/gopls".into()),
    };
    for m in [Msg::LspStorePut(msg::LspStorePut { id: 4, file: tree() }), Msg::LspStoreQuery(msg::LspStoreQuery { id: 3, files: vec![tree()] }), Msg::LspStoreState(state)] {
        assert_eq!(Msg::decode(&m.encode()), m);
    }
}

/// A protocol 22 server reads a file without the digest of its files (and then refuses the
/// archive's name by its own rules); a protocol 23 server reads a protocol 22 client's file as a
/// one-file server.
#[test]
fn the_digest_of_the_files_is_a_trailing_field() {
    let put = msg::LspStorePut { id: 4, file: tree() };
    let old: LspStorePut22 = from_slice(&to_vec(&put)).unwrap();
    assert_eq!((old.id, old.file.file.as_str(), old.file.size, &old.file.sha256), (4, "ferrum-lsp-clangd-23.1.0-linux-x86_64.tar.gz", 54_321, &Bytes(vec![7; 32])));
    let from_old = LspStorePut22 { id: 5, file: LspFile22 { id: "lsp-taplo-linux-x86_64".into(), file: "ferrum-lsp-taplo-0.1.2-linux-x86_64".into(), size: 1, sha256: Bytes(vec![1; 32]) } };
    let new: msg::LspStorePut = from_slice(&to_vec(&from_old)).unwrap();
    assert_eq!((new.id, new.file.tree, new.file.size), (5, None, 1));
    // In a list of files too: each record ends where its own length says.
    let query = msg::LspStoreQuery { id: 1, files: vec![tree(), tree()] };
    assert_eq!(from_slice::<msg::LspStoreQuery>(&to_vec(&query)).unwrap(), query);
}

/// What a protocol 22 server answers has no size and says nothing of Go: read as "not said".
#[test]
fn an_older_servers_answer_says_nothing_of_sizes_and_go() {
    let old = LspStoreState22 { id: 2, rows: vec![LspStoreRow22 { server: "ty".into(), on_path: Some("/usr/bin/ty".into()), installed: true }] };
    let new: msg::LspStoreState = from_slice(&to_vec(&old)).unwrap();
    assert_eq!((new.rows.len(), new.rows[0].bytes, new.rows[0].installed, new.go, new.gopls), (1, 0, true, None, None));
    let state = msg::LspStoreState { id: 2, rows: vec![msg::LspStoreRowW { server: "ty".into(), on_path: None, installed: true, bytes: 9 }], go: Some("/go".into()), gopls: None };
    let read: LspStoreState22 = from_slice(&to_vec(&state)).unwrap();
    assert_eq!((read.rows.len(), read.rows[0].installed), (1, true));
}

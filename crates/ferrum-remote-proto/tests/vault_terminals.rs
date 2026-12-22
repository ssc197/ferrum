//! Protocol 24: Vault terminals (capability `vault-terminals`) are additive, and the token of a
//! terminal's address never shows in a `Debug` output.

use ferrum_remote_proto::msg::{self, Msg, VaultTermW};
use ferrum_remote_proto::version::{self, CAP_VAULT_TERMINALS, CAPABILITIES, MIN_COMPATIBLE, PROTOCOL_VERSION};
use ferrum_remote_proto::wire::{self, Opaque};
use ferrum_remote_proto::{RemotePath, record};

const TOKEN: &str = "zq7secretword_AAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

fn plain() -> msg::OpenTerminal {
    msg::OpenTerminal {
        shell: Some("/bin/sh".into()),
        args: vec![],
        cwd: None,
        env: vec![("STRIPE_API_KEY".into(), "fake".into())],
        cols: 80,
        rows: 24,
        scrollback: 100,
        osc52: 0,
        visibility: 0,
        agent_host: 0,
        expect: None,
        gate: None,
        notify: false,
        expect_launch: msg::LaunchW::default(),
        chat: false,
        vault: None,
    }
}

fn with_vault() -> msg::OpenTerminal {
    let names = vec![("FERRUM_VAULT_URL".to_string(), String::new()), ("STRIPE_BASE_URL".to_string(), "/stripe".to_string())];
    msg::OpenTerminal { vault: Some(VaultTermW { token: Opaque(TOKEN.as_bytes().to_vec()), names }), ..plain() }
}

#[test]
fn vault_terminals_round_trip_and_are_announced() {
    const { assert!(PROTOCOL_VERSION >= 24) };
    assert_eq!(MIN_COMPATIBLE, 1);
    assert!(version::check((24, 1), (23, 1)).is_ok());
    assert!(version::check((23, 1), (24, 1)).is_ok());
    assert!(CAPABILITIES.contains(&CAP_VAULT_TERMINALS));
    assert_eq!(CAP_VAULT_TERMINALS, "vault-terminals");
    let relay = msg::OpenVaultTermRelay { terminal: 7, port: 49731 };
    for m in [Msg::OpenTerminal(with_vault()), Msg::OpenTerminal(plain()), Msg::OpenVaultTermRelay(relay), Msg::TermVaultEnd(msg::TermVaultEnd {})] {
        assert_eq!(Msg::decode(&m.encode()), m);
        assert_eq!(m.request_id(), None);
    }
    assert_ne!(Msg::OpenVaultTermRelay(msg::OpenVaultTermRelay { terminal: 1, port: 1 }).type_id(), Msg::OpenVaultRelay(msg::OpenVaultRelay {}).type_id());
}

// `OpenTerminal` as protocol 23 wrote it.
record! {
    struct OldOpenTerminal {
        shell: Option<String>,
        args: Vec<String>,
        cwd: Option<RemotePath>,
        env: Vec<(String, String)>,
        cols: u16,
        rows: u16,
        scrollback: u32,
        osc52: u8,
        visibility: u8,
    }
    ext {
        agent_host: u32 = 0,
        expect: Option<RemotePath> = None,
        gate: Option<msg::AgentGateW> = None,
        notify: bool = false,
        expect_launch: msg::LaunchW = msg::LaunchW::default(),
        chat: bool = false,
    }
}

#[test]
fn an_older_peer_and_this_one_read_each_other() {
    // an older server reads a plain terminal: why a client sends the field only with the capability
    let old: OldOpenTerminal = wire::from_slice(&wire::to_vec(&with_vault())).unwrap();
    assert_eq!((old.shell.as_deref(), old.env.len(), old.chat), (Some("/bin/sh"), 1, false));
    // an older client's message has no address
    let new: msg::OpenTerminal = wire::from_slice(&wire::to_vec(&old)).unwrap();
    assert_eq!(new, plain());
}

#[test]
fn the_token_never_shows_in_debug() {
    let d = format!("{:?}", Msg::OpenTerminal(with_vault()));
    assert!(!d.contains("zq7secretword"), "{d}");
    assert!(d.contains("STRIPE_BASE_URL"), "{d}");
}

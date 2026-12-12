//! Protocol 17: the Vault relay (capability `vault-relay`) is additive,
//! and the relayed bytes never show in a `Debug` output.

use ferrum_remote_proto::frame::SERVER_CHAN_BIT;
use ferrum_remote_proto::msg::{self, Msg};
use ferrum_remote_proto::version::{self, CAP_VAULT_RELAY, CAPABILITIES, MIN_COMPATIBLE, PROTOCOL_VERSION};
use ferrum_remote_proto::wire::Opaque;

#[test]
fn the_vault_relay_round_trips_and_is_announced() {
    const { assert!(PROTOCOL_VERSION >= 17) };
    assert_eq!(MIN_COMPATIBLE, 1);
    assert!(version::check((17, 1), (16, 1)).is_ok());
    assert!(version::check((16, 1), (17, 1)).is_ok());
    assert!(CAPABILITIES.contains(&CAP_VAULT_RELAY));
    assert_eq!(CAP_VAULT_RELAY, "vault-relay");
    let q = Msg::VaultRelayListen(msg::VaultRelayListen { id: 7, on: true });
    assert_eq!(Msg::decode(&q.encode()), q);
    assert_eq!(q.request_id(), Some(7), "a request: an older server answers UNSUPPORTED");
    let a = Msg::VaultRelayListening(msg::VaultRelayListening { id: 7, port: 49731, other: 1, unknown: 2, busy: 3 });
    assert_eq!(Msg::decode(&a.encode()), a);
    assert_eq!(a.request_id(), None);
    for m in [Msg::OpenVaultRelay(msg::OpenVaultRelay {}), Msg::VaultRelayData(msg::VaultRelayData { data: Opaque((0..=255).collect()) }), Msg::VaultRelayEof(msg::VaultRelayEof {})] {
        assert_eq!(Msg::decode(&m.encode()), m);
        assert_eq!(m.request_id(), None);
    }
    // the server's channel ids and the client's never meet (the client counts from 1)
    assert_eq!(SERVER_CHAN_BIT, 0x8000_0000);
}

/// An older peer (protocol 16) knows none of the new types: it decodes them as `Unknown`, and
/// the request keeps its id so it can be answered `UNSUPPORTED`.
#[test]
fn an_older_peer_skips_the_relay_messages() {
    let new = [0x801Au16, 0x001B, 0x0113, 0x0E01, 0x0E02];
    for ty in new {
        assert!(msg::ALL_TYPES.contains(&ty), "{ty:#06x}");
    }
    // what a protocol 16 decoder does with a type it does not know
    let q = Msg::VaultRelayListen(msg::VaultRelayListen { id: 42, on: true }).encode();
    let mut unknown = q.clone();
    unknown[0] = 0xFF; // 0x80FF: a request type nobody knows, same body
    assert_eq!(Msg::decode(&unknown), Msg::Unknown { ty: 0x80FF, id: Some(42) });
}

/// `Debug` of a relayed chunk prints its length only (the bytes are an agent's request).
#[test]
fn a_relayed_chunk_never_shows_in_debug() {
    let m = Msg::VaultRelayData(msg::VaultRelayData { data: Opaque(b"GET /k/zq7secretword HTTP/1.1".to_vec()) });
    let d = format!("{m:?}");
    assert!(!d.contains("zq7secretword") && !d.contains("GET"), "{d}");
    assert!(d.contains("29 bytes"), "{d}");
}

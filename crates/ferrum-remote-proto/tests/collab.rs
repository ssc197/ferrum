//! Protocol 13: the collaboration messages, the `collab`
//! capability, and interoperation with a protocol 12 peer.

use ferrum_remote_proto::msg::{self, ALL_TYPES, Msg, REQUEST_BIT};
use ferrum_remote_proto::version::{self, CAP_COLLAB, CAPABILITIES, MIN_COMPATIBLE, PROTOCOL_VERSION};
use ferrum_remote_proto::wire;
use ferrum_remote_proto::{RemotePath, record};

#[test]
fn protocol_13_is_additive() {
    const { assert!(PROTOCOL_VERSION >= 13) };
    assert_eq!(MIN_COMPATIBLE, 1, "additions never raise the minimum");
    // A protocol 12 server and a protocol 13 client (and the other way round) talk.
    assert!(version::check((13, 1), (12, 1)).is_ok());
    assert!(version::check((12, 1), (13, 1)).is_ok());
    // The capability exists, but `ferrum-server` does not implement collaboration, so it
    // must never announce it.
    assert_eq!(CAP_COLLAB, "collab");
    assert!(!CAPABILITIES.contains(&CAP_COLLAB));
}

/// Every collaboration type id, with its name (ids in this order).


const COLLAB: &[(u16, &str)] = &[
    (0x0111, "OpenCollabSession"),
    (0x0112, "OpenCollabDocs"),
    (0x0C01, "Roster"),
    (0x0C02, "FocusRequested"),
    (0x0C03, "SessionEnded"),
    (0x0C04, "Notice"),
    (0x0C05, "FocusRequest"),
    (0x0C06, "Leave"),
    (0x8D01, "DocOpen"),
    (0x0D02, "DocReady"),
    (0x0D03, "DocOps"),
    (0x0D04, "DocAck"),
    (0x8D05, "DocSave"),
    (0x0D06, "DocResync"),
    (0x0D07, "DocClose"),
    (0x0D08, "DocResume"),
    (0x0D09, "PresenceMine"),
    (0x0D20, "DocOpened"),
    (0x0D21, "DocOpenFailed"),
    (0x0D22, "DocSnap"),
    (0x0D23, "DocSnapEnd"),
    (0x0D24, "DocReplicaRefused"),
    (0x0D25, "DocRelay"),
    (0x0D26, "DocFloor"),
    (0x0D27, "DocState"),
    (0x0D28, "DocCheck"),
    (0x0D29, "DocSaveDone"),
    (0x0D2A, "DocReset"),
    (0x0D2B, "DocMoved"),
    (0x0D2C, "DocClosed"),
    (0x0D2D, "PresenceOf"),
];

#[test]
fn collaboration_messages_exist_and_roundtrip() {
    for &(ty, name) in COLLAB {
        assert!(ALL_TYPES.contains(&ty), "{name} ({ty:#06x}) missing");
        for seed in 0..500u64 {
            let mut g = ferrum_remote_proto::arb::Gen::new(seed ^ ty as u64);
            g.size = (seed % 7) as usize;
            let m = msg::arb_of_type(ty, &mut g).unwrap();
            assert_eq!(m.name(), name);
            assert_eq!(Msg::decode(&m.encode()), m);
            if ty & REQUEST_BIT != 0 {
                assert!(m.request_id().is_some());
            }
        }
    }
}

#[test]
fn a_protocol_12_peer_skips_collaboration_messages() {
    // A protocol 12 decoder does not know these types: they decode to `Unknown`, and the
    // requests among them still carry their id so the peer can answer UNSUPPORTED. Here
    // we check the property that makes this work: every request's id is the first field.
    let open = Msg::DocOpen(msg::DocOpen { id: 77, path: RemotePath::parse("/proj/a.rs").unwrap() });
    assert_eq!(open.request_id(), Some(77));
    let save = Msg::DocSave(msg::DocSave { id: 78, doc: 3 });
    assert_eq!(save.request_id(), Some(78));
}

// `DocSnapEnd` as the sync layer writes it; a later version may add trailing fields.
record! {
    struct DocAckV13 { doc: u32, generation: u32, upto: u64 }
}

#[test]
fn trailing_fields_from_a_newer_peer_are_ignored() {
    let a = msg::DocAck { doc: 1, generation: 2, upto: 3 };
    let mut b = wire::to_vec(&DocAckV13 { doc: 1, generation: 2, upto: 3 });
    b.extend_from_slice(&[9, 9, 9]);
    let len = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) + 3;
    b[0..4].copy_from_slice(&len.to_le_bytes());
    let back: msg::DocAck = wire::from_slice(&b).unwrap();
    assert_eq!(back, a);
}

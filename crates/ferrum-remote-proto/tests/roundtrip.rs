//! Round-trip property tests for every message type, and version-skew behaviour.

use ferrum_remote_proto::arb::Gen;
use ferrum_remote_proto::msg::{self, ALL_TYPES, Msg};
use ferrum_remote_proto::wire::{self, Bytes, Reader, Wire};
use ferrum_remote_proto::{RemotePath, record};

#[test]
fn every_message_roundtrips() {
    assert!(ALL_TYPES.len() >= 100, "{} message types", ALL_TYPES.len());
    let mut seen = std::collections::HashSet::new();
    for &ty in ALL_TYPES {
        assert!(seen.insert(ty), "duplicate type id {ty:#06x}");
        for seed in 0..300u64 {
            let mut g = Gen::new(seed * 7919 + ty as u64);
            g.size = (seed % 9) as usize;
            let m = msg::arb_of_type(ty, &mut g).expect("generator");
            assert_eq!(m.type_id(), ty);
            let bytes = m.encode();
            let back = Msg::decode(&bytes);
            assert_eq!(back, m, "type {ty:#06x} ({}) seed {seed}", m.name());
            if ty & msg::REQUEST_BIT != 0 {
                assert!(m.request_id().is_some(), "{} has an id", m.name());
            }
        }
    }
}

#[test]
fn unknown_types_are_skippable_and_requests_answerable() {
    // A request type from a newer peer: id still readable.
    let mut b = Vec::new();
    0xF001u16.put(&mut b);
    let at = wire::begin_len(&mut b);
    42u64.put(&mut b);
    "future".to_string().put(&mut b);
    wire::end_len(&mut b, at);
    assert_eq!(Msg::decode(&b), Msg::Unknown { ty: 0xF001, id: Some(42) });
    // A notification type: no id.
    let mut n = Vec::new();
    0x7001u16.put(&mut n);
    assert_eq!(Msg::decode(&n), Msg::Unknown { ty: 0x7001, id: None });
}

#[test]
fn newer_peer_trailing_fields_are_ignored() {
    // A newer peer appended two fields to `Listing` (inside the record) and a whole extra
    // record after it: the older decoder sees exactly what it knows.
    let m = Msg::Listing(msg::Listing {
        id: 9,
        dir: RemotePath::parse("/home/u").unwrap(),
        entries: vec![msg::ListEntry { name: Bytes(b"a".to_vec()), kind: msg::EntryKindW::File, is_dir: false, ignored: true }],
        more: 3,
        error: None,
    });
    let enc = m.encode();
    let mut longer = enc.clone();
    longer.extend_from_slice(&777u64.to_le_bytes());
    longer.extend_from_slice(&[1, 2, 3]);
    let len = u32::from_le_bytes([longer[2], longer[3], longer[4], longer[5]]) + 11;
    longer[2..6].copy_from_slice(&len.to_le_bytes());
    longer.extend_from_slice(b"another record from the future");
    assert_eq!(Msg::decode(&longer), m);
}

record! {
    struct V1 { a: u32, b: String }
}
record! {
    struct V2 { a: u32, b: String }
    ext { c: Option<u64> = Some(5), d: Vec<String> = vec!["default".into()] }
}

#[test]
fn older_peer_missing_fields_take_defaults() {
    let v1 = V1 { a: 1, b: "x".into() };
    let v2: V2 = wire::from_slice(&wire::to_vec(&v1)).unwrap();
    assert_eq!(v2, V2 { a: 1, b: "x".into(), c: Some(5), d: vec!["default".into()] });
    // And the other way round: v1 reads v2 and ignores c / d.
    let full = V2 { a: 2, b: "y".into(), c: None, d: vec![] };
    let back: V1 = wire::from_slice(&wire::to_vec(&full)).unwrap();
    assert_eq!(back, V1 { a: 2, b: "y".into() });
    // Nested inside a vector: still skippable, because every record is length-prefixed.
    let many = vec![full.clone(), full];
    let olds: Vec<V1> = wire::from_slice(&wire::to_vec(&many)).unwrap();
    assert_eq!(olds.len(), 2);
}

#[test]
fn malformed_known_message_is_invalid_not_a_panic() {
    let m = Msg::Ping(msg::Ping { id: 3, payload: Bytes(vec![1, 2, 3]) });
    let mut b = m.encode();
    let n = b.len();
    b.truncate(n - 2);
    match Msg::decode(&b) {
        Msg::Invalid { ty, id, .. } => {
            assert_eq!(ty, 0x8003);
            assert_eq!(id, Some(3));
        }
        other => panic!("{other:?}"),
    }
    // Bad bool.
    let mut r = Reader::new(&[7]);
    assert!(bool::get(&mut r).is_err());
}

// ---- phase 2a additions: identity fields of `PathInfo`, `server_events` on open --------

// `PathInfo` / `OpenFinder` / `OpenGit` as protocol 1 (phase 1) wrote them.
record! {
    struct PathInfoV1 { id: u64, kind: u8, canonical: Option<RemotePath>, stamp: Option<msg::Stamp>, readonly: bool }
}
record! { struct OpenFinderV1 { root: RemotePath, limit: u32 } }
record! { struct OpenGitV1 { dir: RemotePath, trusted: bool, watch: bool } }

fn with_type(ty: u16, body: Vec<u8>) -> Vec<u8> {
    let mut b = ty.to_le_bytes().to_vec();
    b.extend_from_slice(&body);
    b
}

#[test]
fn path_info_identity_fields_skew_both_ways() {
    let root = RemotePath::parse("/home/u/proj").unwrap();
    let new = msg::PathInfo {
        id: 7,
        kind: 2,
        canonical: Some(root.clone()),
        stamp: Some(msg::Stamp { mtime: Some((1_700_000_000, 5)), len: 4096, id: Some((7, 9)) }),
        readonly: false,
        ident: true,
        dev: 0x803,
        ino: 123_456_789_012,
        btime: Some((1_600_000_000, 999_999_999)),
        mount_point: true,
        contains_mount: true,
        scratch: false,
    };
    assert_eq!(Msg::decode(&Msg::PathInfo(new.clone()).encode()), Msg::PathInfo(new.clone()));
    // An old client reads a new server's reply: the extra fields are skipped.
    let old: PathInfoV1 = wire::from_slice(&wire::to_vec(&new)).unwrap();
    assert_eq!(old, PathInfoV1 { id: 7, kind: 2, canonical: Some(root.clone()), stamp: new.stamp.clone(), readonly: false });
    // A new client reads an old server's reply: identity defaults to "not valid".
    match Msg::decode(&with_type(0x000E, wire::to_vec(&old))) {
        Msg::PathInfo(p) => {
            assert_eq!((p.id, p.kind, p.canonical.as_ref()), (7, 2, Some(&root)));
            assert!(!p.ident && !p.mount_point && !p.contains_mount);
            assert_eq!((p.dev, p.ino, p.btime), (0, 0, None));
        }
        other => panic!("{other:?}"),
    }
    // A partial ext section (a peer between versions): later fields take their defaults.
    let mut partial = Vec::new();
    let at = wire::begin_len(&mut partial);
    7u64.put(&mut partial);
    2u8.put(&mut partial);
    None::<RemotePath>.put(&mut partial);
    None::<msg::Stamp>.put(&mut partial);
    false.put(&mut partial);
    true.put(&mut partial); // ident
    9u64.put(&mut partial); // dev
    wire::end_len(&mut partial, at);
    let p: msg::PathInfo = wire::from_slice(&partial).unwrap();
    assert!(p.ident);
    assert_eq!((p.dev, p.ino, p.btime, p.mount_point, p.contains_mount), (9, 0, None, false, false));
}

#[test]
fn server_events_flag_skew_both_ways() {
    let root = RemotePath::parse("/w").unwrap();
    // A new client opening on an old server: the old server reads the open message as it
    // knows it (no subscription; the client keeps forwarding then, see `ferrum-remote`).
    let f = msg::OpenFinder { root: root.clone(), limit: 50, server_events: true };
    let old: OpenFinderV1 = wire::from_slice(&wire::to_vec(&f)).unwrap();
    assert_eq!(old, OpenFinderV1 { root: root.clone(), limit: 50 });
    let g = msg::OpenGit { dir: root.clone(), trusted: false, watch: true, server_events: true };
    let oldg: OpenGitV1 = wire::from_slice(&wire::to_vec(&g)).unwrap();
    assert_eq!(oldg, OpenGitV1 { dir: root.clone(), trusted: false, watch: true });
    // An old client opening on a new server: no subscription.
    match Msg::decode(&with_type(0x0104, wire::to_vec(&old))) {
        Msg::OpenFinder(o) => assert!(!o.server_events && o.limit == 50),
        other => panic!("{other:?}"),
    }
    match Msg::decode(&with_type(0x0107, wire::to_vec(&oldg))) {
        Msg::OpenGit(o) => assert!(!o.server_events && o.watch),
        other => panic!("{other:?}"),
    }
    // Unknown trailing fields after the new ones are still skipped.
    let mut longer = wire::to_vec(&g);
    longer.extend_from_slice(&[0xAA; 5]);
    let len = u32::from_le_bytes([longer[0], longer[1], longer[2], longer[3]]) + 5;
    longer[0..4].copy_from_slice(&len.to_le_bytes());
    let back: msg::OpenGit = wire::from_slice(&longer).unwrap();
    assert_eq!(back, g);
}

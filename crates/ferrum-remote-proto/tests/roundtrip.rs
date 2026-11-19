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

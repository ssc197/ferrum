//! Protocol 14: `PathProbe` / `PathProbed` (capability `path-probe`) are additive.

use ferrum_remote_proto::RemotePath;
use ferrum_remote_proto::msg::{self, Msg};
use ferrum_remote_proto::version::{self, CAP_PATH_PROBE, CAPABILITIES, MIN_COMPATIBLE, PROTOCOL_VERSION};

#[test]
fn path_probe_round_trips_and_is_announced() {
    const { assert!(PROTOCOL_VERSION >= 14) };
    assert_eq!(MIN_COMPATIBLE, 1, "additions never raise the minimum");
    assert!(version::check((14, 1), (13, 1)).is_ok());
    assert!(version::check((13, 1), (14, 1)).is_ok());
    assert!(CAPABILITIES.contains(&CAP_PATH_PROBE));
    let p = |s: &str| RemotePath::parse(s).unwrap();
    let q = Msg::PathProbe(msg::PathProbe { id: 7, paths: vec![p("/w/a.ts"), p("/w/b")], read: vec![p("/w/package.json")], contains: "helper".into(), list: vec![p("/w")] });
    assert_eq!(Msg::decode(&q.encode()), q);
    assert_eq!(q.request_id(), Some(7), "a request: an older server answers UNSUPPORTED");
    let a = Msg::PathProbed(msg::PathProbed { id: 7, kinds: vec![1, 0], texts: vec![Some("{}".into()), None], lists: vec![vec!["a.ts".into(), "lib/".into()]] });
    assert_eq!(Msg::decode(&a.encode()), a);
}

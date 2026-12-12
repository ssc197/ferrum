//! Protocol 15 (Agent Mode), additive: `AgentPaths` /
//! `AgentPathsDone` on the agent host channel (capability `agent-paths`, the remote `@`);
//! `ScratchNew` / `ScratchMade` and `AgentFind` / `AgentFound` on the control channel and
//! `PathInfo.scratch` (capability `agent-scratch`, a chat without a project on a remote
//! host). A protocol 14 peer skips the new types and reads `PathInfo` without the field.

use ferrum_remote_proto::RemotePath;
use ferrum_remote_proto::msg::{self, Msg};
use ferrum_remote_proto::version::{self, CAP_AGENT_PATHS, CAP_AGENT_SCRATCH, CAPABILITIES, MIN_COMPATIBLE, PROTOCOL_VERSION};

fn p(s: &str) -> RemotePath {
    RemotePath::parse(s).unwrap()
}

#[test]
fn protocol_15_is_additive_and_announced() {
    const { assert!(PROTOCOL_VERSION >= 15) };
    assert_eq!(MIN_COMPATIBLE, 1, "additions never raise the minimum");
    assert!(version::check((15, 1), (14, 1)).is_ok());
    assert!(version::check((14, 1), (15, 1)).is_ok());
    assert!(CAPABILITIES.contains(&CAP_AGENT_PATHS));
    assert!(CAPABILITIES.contains(&CAP_AGENT_SCRATCH));
}

#[test]
fn the_new_requests_round_trip_and_carry_their_id() {
    let q = Msg::AgentPaths(msg::AgentPaths { id: 3, query: "main".into(), limit: 400 });
    assert_eq!(Msg::decode(&q.encode()), q);
    assert_eq!(q.request_id(), Some(3), "a request: an older server answers UNSUPPORTED");
    let a = Msg::AgentPathsDone(msg::AgentPathsDone { id: 3, paths: vec!["src/main.rs".into()], more: true });
    assert_eq!(Msg::decode(&a.encode()), a);
    let q = Msg::ScratchNew(msg::ScratchNew { id: 4 });
    assert_eq!(Msg::decode(&q.encode()), q);
    assert_eq!(q.request_id(), Some(4));
    let a = Msg::ScratchMade(msg::ScratchMade { id: 4, path: Some(p("/home/u/.local/share/ferrum/scratch/20261201-0a1b2c")), error: String::new() });
    assert_eq!(Msg::decode(&a.encode()), a);
    // `terminal` added (terminal agents: a new trailing field of `AgentProgramW`)
    let q = Msg::AgentFind(msg::AgentFind { id: 5, programs: vec![msg::AgentProgramW { name: "claude".into(), user_defined: false, terminal: false }] });
    assert_eq!(Msg::decode(&q.encode()), q);
    assert_eq!(q.request_id(), Some(5));
    let a = Msg::AgentFound(msg::AgentFound { id: 5, found: vec![true] });
    assert_eq!(Msg::decode(&a.encode()), a);
}

/// `PathInfo.scratch` is a trailing field with a default: a protocol 14 encoding (without
/// it) decodes as "not a scratch folder", and the new encoding keeps it.
#[test]
fn path_info_scratch_defaults_to_false() {
    let mut info = msg::PathInfo { id: 1, kind: 2, canonical: Some(p("/s/20261201-0a1b2c")), stamp: None, readonly: false, ident: true, dev: 1, ino: 2, btime: None, mount_point: false, contains_mount: false, scratch: true };
    let m = Msg::PathInfo(info.clone());
    assert_eq!(Msg::decode(&m.encode()), m);
    // an older server: the record ends before the field
    info.scratch = false;
    let full = Msg::PathInfo(info.clone()).encode();
    let mut old = full.clone();
    // the last byte is the bool; the record's length prefix (after the 2-byte type) shrinks by one
    old.pop();
    let len = u32::from_le_bytes([old[2], old[3], old[4], old[5]]) - 1;
    old[2..6].copy_from_slice(&len.to_le_bytes());
    assert_eq!(Msg::decode(&old), Msg::PathInfo(info));
}

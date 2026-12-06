//! Terminal agents (capability `terminal-agents`): the trailing fields of `OpenTerminal`,
//! `AgentProgramW.terminal`, and the event kinds 6 (notification) and 7 (progress) of
//! `TermEventW`, all additive. Nothing here tests the protocol number itself: the client
//! checks the capability, the server the fields.

use ferrum_remote_proto::msg::{self, Msg};
use ferrum_remote_proto::version::{self, CAP_TERMINAL_AGENTS, MIN_COMPATIBLE, PROTOCOL_VERSION};
use ferrum_remote_proto::wire::{self, Bytes};
use ferrum_remote_proto::{RemotePath, record};

fn p(s: &str) -> RemotePath {
    RemotePath::parse(s).unwrap()
}

fn launch(items: &[&str]) -> msg::LaunchW {
    msg::LaunchW(items.iter().map(|a| Bytes(a.as_bytes().to_vec())).collect())
}

fn plain() -> msg::OpenTerminal {
    msg::OpenTerminal {
        shell: Some("/bin/sh".into()),
        args: vec!["-l".into()],
        cwd: Some(p("/home/u/project")),
        env: vec![("A".into(), "1".into())],
        cols: 80,
        rows: 24,
        scrollback: 10_000,
        osc52: 0,
        visibility: 2,
        agent_host: 0,
        expect: None,
        gate: None,
        notify: false,
        expect_launch: msg::LaunchW::default(),
    }
}

fn agent() -> msg::OpenTerminal {
    msg::OpenTerminal {
        agent_host: 7,
        expect: Some(p("/usr/local/bin/gemini")),
        gate: Some(msg::AgentGateW { tag: "term:gemini terminal 0123abcd".into(), accepted: Some(Bytes(vec![9; 32])), once: true, decision: 41 }),
        notify: true,
        expect_launch: launch(&["/usr/bin/node", "/usr/lib/node_modules/@google/gemini-cli/dist/index.js"]),
        ..plain()
    }
}

// `OpenTerminal`, `TermEventW` and `AgentProgramW` as a peer before terminal agents wrote them (test-only copies
// of the old record shapes).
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
}
record! {
    struct OldTermEventW { kind: u8, text: String, code: Option<i32>, bytes: u64, path: Option<RemotePath> }
}
record! {
    struct OldAgentProgramW { name: String, user_defined: bool }
}

fn old_of(o: &msg::OpenTerminal) -> OldOpenTerminal {
    OldOpenTerminal {
        shell: o.shell.clone(),
        args: o.args.clone(),
        cwd: o.cwd.clone(),
        env: o.env.clone(),
        cols: o.cols,
        rows: o.rows,
        scrollback: o.scrollback,
        osc52: o.osc52,
        visibility: o.visibility,
    }
}

/// Step 0 of the task: a record with a trailing `Option<AgentGateW>` `ext` field round-trips
/// (the `record!` macro expresses it; the gate is one field, not three).
#[test]
fn open_terminal_round_trips_with_the_new_fields() {
    for o in [plain(), agent()] {
        let m = Msg::OpenTerminal(o.clone());
        assert_eq!(Msg::decode(&m.encode()), m);
        let back: msg::OpenTerminal = wire::from_slice(&wire::to_vec(&o)).unwrap();
        assert_eq!(back, o);
    }
    // a gate without an accepted key, and a once-only decision of 0, survive as sent
    let mut o = agent();
    o.gate = Some(msg::AgentGateW { tag: String::new(), accepted: None, once: false, decision: 0 });
    let m = Msg::OpenTerminal(o);
    assert_eq!(Msg::decode(&m.encode()), m);
}

#[test]
fn an_older_open_terminal_decodes_with_defaults() {
    let old = old_of(&agent());
    let new: msg::OpenTerminal = wire::from_slice(&wire::to_vec(&old)).unwrap();
    assert_eq!(new, msg::OpenTerminal { agent_host: 0, expect: None, gate: None, notify: false, expect_launch: msg::LaunchW::default(), ..agent() });
    // the same through the message layer: an older client's `OpenTerminal` is a plain terminal
    let mut enc = Vec::new();
    wire::Wire::put(&0x0109u16, &mut enc);
    wire::Wire::put(&old, &mut enc);
    assert_eq!(Msg::decode(&enc), Msg::OpenTerminal(plain_like(&agent())));
}

fn plain_like(o: &msg::OpenTerminal) -> msg::OpenTerminal {
    msg::OpenTerminal { agent_host: 0, expect: None, gate: None, notify: false, expect_launch: msg::LaunchW::default(), ..o.clone() }
}

#[test]
fn an_older_peer_reads_a_new_open_terminal() {
    // the extra bytes are ignored: the older server sees the plain terminal it knows (and
    // a client must therefore never send agent fields to a server without the capability)
    for o in [plain(), agent()] {
        let old: OldOpenTerminal = wire::from_slice(&wire::to_vec(&o)).unwrap();
        assert_eq!(old, old_of(&o));
    }
    let e = msg::TermEventW { kind: 6, text: "body".into(), code: None, bytes: 0, path: None, title: "title".into() };
    let old: OldTermEventW = wire::from_slice(&wire::to_vec(&e)).unwrap();
    assert_eq!(old, OldTermEventW { kind: 6, text: "body".into(), code: None, bytes: 0, path: None });
    let a = msg::AgentProgramW { name: "gemini".into(), user_defined: true, terminal: true };
    let old: OldAgentProgramW = wire::from_slice(&wire::to_vec(&a)).unwrap();
    assert_eq!(old, OldAgentProgramW { name: "gemini".into(), user_defined: true });
}

/// The old fields keep their bytes: a new encoding is the old encoding with the new fields
/// appended inside the record (only the record's length prefix grows).
#[test]
fn the_old_bytes_are_unchanged_and_the_new_fields_trail() {
    fn body(b: &[u8]) -> &[u8] {
        &b[4..]
    }
    let o = plain();
    let (new, old) = (wire::to_vec(&o), wire::to_vec(&old_of(&o)));
    assert!(body(&new).starts_with(body(&old)));
    // agent_host u32 0, expect None, gate None, notify false, expect_launch: no items
    assert_eq!(&body(&new)[body(&old).len()..], &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    let e = msg::TermEventW { kind: 0, text: "t".into(), code: Some(3), bytes: 1, path: None, title: String::new() };
    let (new, old) = (wire::to_vec(&e), wire::to_vec(&OldTermEventW { kind: 0, text: "t".into(), code: Some(3), bytes: 1, path: None }));
    assert!(body(&new).starts_with(body(&old)));
    assert_eq!(&body(&new)[body(&old).len()..], &[0, 0, 0, 0]);
    let a = msg::AgentProgramW { name: "claude".into(), user_defined: false, terminal: false };
    let (new, old) = (wire::to_vec(&a), wire::to_vec(&OldAgentProgramW { name: "claude".into(), user_defined: false }));
    assert!(body(&new).starts_with(body(&old)));
    assert_eq!(&body(&new)[body(&old).len()..], &[0]);
}

#[test]
fn term_event_kind_6_and_7_round_trip() {
    let m = Msg::TermEvents(msg::TermEvents {
        events: vec![
            msg::TermEventW { kind: 6, text: "build finished".into(), code: None, bytes: 0, path: None, title: "Gemini".into() },
            msg::TermEventW { kind: 7, text: String::new(), code: None, bytes: 1, path: None, title: String::new() },
            msg::TermEventW { kind: 7, text: String::new(), code: None, bytes: 4, path: None, title: String::new() },
        ],
    });
    assert_eq!(Msg::decode(&m.encode()), m);
    // an older server's event (no `title`) decodes with an empty title
    let old = OldTermEventW { kind: 6, text: "b".into(), code: None, bytes: 0, path: None };
    let new: msg::TermEventW = wire::from_slice(&wire::to_vec(&old)).unwrap();
    assert_eq!(new, msg::TermEventW { kind: 6, text: "b".into(), code: None, bytes: 0, path: None, title: String::new() });
}

#[test]
fn agent_program_terminal_defaults_to_false() {
    let old = OldAgentProgramW { name: "gemini".into(), user_defined: true };
    let new: msg::AgentProgramW = wire::from_slice(&wire::to_vec(&old)).unwrap();
    assert_eq!(new, msg::AgentProgramW { name: "gemini".into(), user_defined: true, terminal: false });
    // nested (inside `AgentResolve`): still the record's own default
    let q = Msg::AgentResolve(msg::AgentResolve { id: 3, program: msg::AgentProgramW { name: "gemini".into(), user_defined: true, terminal: true } });
    assert_eq!(Msg::decode(&q.encode()), q);
}

#[test]
fn adjacent_versions_are_compatible() {
    assert_eq!(MIN_COMPATIBLE, 1);
    assert!(version::check((PROTOCOL_VERSION, MIN_COMPATIBLE), (PROTOCOL_VERSION - 1, MIN_COMPATIBLE)).is_ok());
    assert!(version::check((PROTOCOL_VERSION - 1, MIN_COMPATIBLE), (PROTOCOL_VERSION, MIN_COMPATIBLE)).is_ok());
    assert_eq!(CAP_TERMINAL_AGENTS, "terminal-agents");
}

/// A malformed new field (a bad `bool`, a cut `Option` tag) makes the message `Invalid`:
/// skipped, never half-accepted with the old fields.
#[test]
fn a_malformed_new_field_is_invalid_not_half_read() {
    let mut b = Msg::OpenTerminal(agent()).encode();
    // `notify` is the byte before `expect_launch`
    let n = b.len() - wire::to_vec(&agent().expect_launch).len();
    b[n - 1] = 7;
    assert!(matches!(Msg::decode(&b), Msg::Invalid { .. }), "{:?}", Msg::decode(&b));
    // a gate tag that claims more bytes than there are
    let e = Msg::TermEvents(msg::TermEvents { events: vec![msg::TermEventW { kind: 6, text: "b".into(), code: None, bytes: 0, path: None, title: "t".into() }] });
    let mut b = e.encode();
    let n = b.len();
    // the title is `u32 len` + "t": claim 2^30 bytes
    b[n - 5..n - 1].copy_from_slice(&(1u32 << 30).to_le_bytes());
    assert!(matches!(Msg::decode(&b), Msg::Invalid { .. }), "{:?}", Msg::decode(&b));
}

// `OpenTerminal` as an earlier build sent it (the four agent fields, no `expect_launch`).
record! {
    struct OpenTerminalNoLaunch {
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
    }
}

/// `expect_launch` (the launch prefix the user was shown: interpreter, its arguments, the
/// script) is the last field of the record, so a decoder that does not know it skips it, and
/// it round-trips exactly.
#[test]
fn expect_launch_is_the_last_field_and_an_older_decoder_skips_it() {
    let o = agent();
    let enc = wire::to_vec(&o);
    assert!(enc.ends_with(&wire::to_vec(&o.expect_launch)), "strictly trailing");
    let back: msg::OpenTerminal = wire::from_slice(&enc).unwrap();
    assert_eq!(back.expect_launch, o.expect_launch);
    let older: OpenTerminalNoLaunch = wire::from_slice(&enc).unwrap();
    assert_eq!((older.agent_host, older.notify, older.expect.clone()), (o.agent_host, o.notify, o.expect.clone()));
    // and the encoding before the field decodes with an empty launch
    let back: msg::OpenTerminal = wire::from_slice(&wire::to_vec(&older)).unwrap();
    assert_eq!(back, msg::OpenTerminal { expect_launch: msg::LaunchW::default(), ..o });
}

fn with_launch(items: Vec<Vec<u8>>) -> Vec<u8> {
    Msg::OpenTerminal(msg::OpenTerminal { expect_launch: msg::LaunchW(items.into_iter().map(Bytes).collect()), ..agent() }).encode()
}

/// The launch vector is bounded: at most `LAUNCH_MAX_ITEMS` items, each at most
/// `MAX_PATH_BYTES`, at most `LAUNCH_MAX_BYTES` together, no NUL. Anything else makes the
/// whole message `Invalid` (never cut, never half-read).
#[test]
fn an_oversized_or_malformed_launch_is_invalid() {
    use ferrum_remote_proto::path::MAX_PATH_BYTES;
    let ok = |b: &[u8]| matches!(Msg::decode(b), Msg::OpenTerminal(_));
    let bad = |b: &[u8]| matches!(Msg::decode(b), Msg::Invalid { .. });
    // at the bounds: accepted
    assert!(ok(&with_launch(vec![b"x".to_vec(); msg::LAUNCH_MAX_ITEMS])));
    assert!(ok(&with_launch(vec![vec![b'a'; MAX_PATH_BYTES]; msg::LAUNCH_MAX_BYTES / MAX_PATH_BYTES])));
    // one over each bound: the whole message is invalid
    assert!(bad(&with_launch(vec![b"x".to_vec(); msg::LAUNCH_MAX_ITEMS + 1])), "too many items");
    assert!(bad(&with_launch(vec![vec![b'a'; MAX_PATH_BYTES + 1]])), "an item too long");
    let mut over = vec![vec![b'a'; MAX_PATH_BYTES]; msg::LAUNCH_MAX_BYTES / MAX_PATH_BYTES];
    over.push(b"a".to_vec());
    assert!(bad(&with_launch(over)), "too many bytes together");
    assert!(bad(&with_launch(vec![b"/usr/bin/node".to_vec(), b"a\0b".to_vec()])), "a NUL");
    // a count that claims more items than there are bytes: invalid, nothing allocated for it
    let mut b = with_launch(vec![]);
    let n = b.len();
    b[n - 4..].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(bad(&b));
}

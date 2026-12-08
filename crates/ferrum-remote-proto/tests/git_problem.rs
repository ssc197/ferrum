//! Protocol 18: why a repository could not be read (`GitProblem`), that its first read is slow
//! (`GitSlow`) and the cancel of that read (`GitCancelLoad`), behind capability `git-problem`.
//! All additive: an older peer skips them.

use ferrum_remote_proto::msg::{self, GitProblemKindW, Msg};
use ferrum_remote_proto::version::{self, CAP_GIT_PROBLEM, CAPABILITIES, MIN_COMPATIBLE, PROTOCOL_VERSION};

#[test]
fn the_git_problem_messages_round_trip_and_are_announced() {
    const { assert!(PROTOCOL_VERSION >= 18) };
    assert_eq!(MIN_COMPATIBLE, 1);
    assert!(version::check((18, 1), (17, 1)).is_ok());
    assert!(version::check((17, 1), (18, 1)).is_ok());
    assert!(CAPABILITIES.contains(&CAP_GIT_PROBLEM));
    assert_eq!(CAP_GIT_PROBLEM, "git-problem");
    for kind in [GitProblemKindW::Unsafe, GitProblemKindW::GitMissing, GitProblemKindW::Cancelled, GitProblemKindW::Failed] {
        let m = Msg::GitProblem(msg::GitProblem { problem: Some(msg::RepoProblemW { kind, text: "fatal: x".into() }) });
        assert_eq!(Msg::decode(&m.encode()), m);
        assert_eq!(m.request_id(), None);
    }
    let none = Msg::GitProblem(msg::GitProblem { problem: None });
    assert_eq!(Msg::decode(&none.encode()), none);
    for m in [Msg::GitSlow(msg::GitSlow { slow: true }), Msg::GitSlow(msg::GitSlow { slow: false }), Msg::GitCancelLoad(msg::GitCancelLoad {})] {
        assert_eq!(Msg::decode(&m.encode()), m);
        assert_eq!(m.request_id(), None, "not a request: an older peer ignores it silently");
    }
}

/// An older peer (protocol 17) decodes the three types as `Unknown` and the git channel ignores
/// them, so a new server with an old client (and the reverse) keeps today's behaviour.
#[test]
fn an_older_peer_skips_the_git_problem_messages() {
    for ty in [0x070Au16, 0x0717, 0x0718] {
        assert!(msg::ALL_TYPES.contains(&ty), "{ty:#06x}");
    }
    let mut raw = Msg::GitSlow(msg::GitSlow { slow: true }).encode();
    raw[0] = 0xFF; // little endian: 0x07FF
    raw[1] = 0x07; // a type protocol 17 does not know, same body
    assert!(matches!(Msg::decode(&raw), Msg::Unknown { ty: 0x07FF, id: None }));
}

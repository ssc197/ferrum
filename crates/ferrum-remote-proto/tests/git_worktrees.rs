//! Protocol 16: `GitWorktrees` / `GitWorktreesDone` (capability `git-worktrees`) are additive.

use ferrum_remote_proto::msg::{self, Msg};
use ferrum_remote_proto::version::{self, CAP_GIT_WORKTREES, CAPABILITIES, MIN_COMPATIBLE, PROTOCOL_VERSION};

#[test]
fn git_worktrees_round_trips_and_is_announced() {
    const { assert!(PROTOCOL_VERSION >= 16) };
    assert_eq!(MIN_COMPATIBLE, 1);
    assert!(version::check((16, 1), (15, 1)).is_ok());
    assert!(version::check((15, 1), (16, 1)).is_ok());
    assert!(CAPABILITIES.contains(&CAP_GIT_WORKTREES));
    let q = Msg::GitWorktrees(msg::GitWorktrees { id: 9, json: "{\"op\":\"prune\"}".into() });
    assert_eq!(Msg::decode(&q.encode()), q);
    assert_eq!(q.request_id(), Some(9), "a request: an older server answers UNSUPPORTED");
    let a = Msg::GitWorktreesDone(msg::GitWorktreesDone { id: 9, json: "{}".into() });
    assert_eq!(Msg::decode(&a.encode()), a);
}

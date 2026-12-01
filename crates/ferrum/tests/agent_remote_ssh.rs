//! The agent suites of `agent_remote.rs` (chat with the fake ACP agent, Claude Code through
//! the native bridge with `fake_claude`, including process cleanup) in a window on an SSH
//! host: `--remote ssh-remote+devbox <folder>` with the fake `ssh` of
//! `tests/remote_fakes` first on the client's PATH. The bootstrap probes the "host",
//! installs the server into its home and starts it over the ssh channel; everything else is
//! the same remote code path as WSL. `agent_env::launcher()` sees this binary's name.
#![cfg(unix)]
#![allow(clippy::duplicate_mod)]

#[path = "agent_env/mod.rs"]
mod agent_env;

#[path = "agent_chat.rs"]
mod chat_suite;
#[path = "agent_claude.rs"]
mod claude_suite;
#[path = "agent_slash.rs"]
mod slash_suite;

#[test]
fn this_binary_runs_the_suites_over_ssh() {
    assert!(agent_env::remote());
    assert_eq!(agent_env::launcher(), Some(agent_env::remote_fakes::Launcher::Ssh));
}

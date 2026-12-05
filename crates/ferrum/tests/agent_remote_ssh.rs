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
#[path = "agent_vault_env/mod.rs"]
mod agent_vault_env;

// The Vault suites: the hub, its tools, notices and cards with
// the agent on the remote host; requests are made by the editor, never by the server.
#[path = "agent_vault.rs"]
mod vault_suite;
#[path = "agent_vault_notices.rs"]
mod vault_notices_suite;
#[path = "agent_vault_cards.rs"]
mod vault_cards_suite;
#[path = "agent_vault_approvals.rs"]
mod vault_approvals_suite;
#[path = "agent_vault_hostile.rs"]
mod vault_hostile_suite;

#[test]
fn this_binary_runs_the_suites_over_ssh() {
    assert!(agent_env::remote());
    assert_eq!(agent_env::launcher(), Some(agent_env::remote_fakes::Launcher::Ssh));
}

#[test]
fn the_vault_suites_run_through_the_server() {
    assert!(agent_env::remote());
    // a folder of the host is keyed by the host's label, as the window keys it
    assert_eq!(agent_vault_env::window_key("/w"), format!("{}:/w", agent_vault_env::remote_label()));
    assert!(ferrum_vault::model::folder_key_ok(&agent_vault_env::window_key("/w")));
}

/// While a vault request is in flight in a remote window, no `ferrum-server` of the test
/// holds a key in its memory or on the host's disk, and the engine runs in the client only.
#[cfg(target_os = "linux")]
#[test]
fn the_server_never_holds_a_key() {
    agent_vault_env::check_the_server_never_holds_a_key(&[]);
}

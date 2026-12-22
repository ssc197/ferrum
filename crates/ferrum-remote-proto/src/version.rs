//! Protocol versioning.
//!
//! `PROTOCOL_VERSION` grows whenever messages or fields are added. Additions are made so
//! that a peer one version older can ignore them (new message types, new trailing record
//! fields with defaults). `MIN_COMPATIBLE` is raised only when a change cannot be ignored
//! (a field's meaning changed, a message became mandatory); a client then refuses an older
//! server and the bootstrap installs the matching one.

/// History: 1 = the first protocol. 2 = `PathInfo` identity fields (`ident`, `dev`, `ino`,
/// `btime`, `mount_point`, `contains_mount`), `OpenFinder.server_events` /
/// `OpenGit.server_events` (capability [`CAP_FS_SUBSCRIPTIONS`]). Both additive.
/// 3 = editable remote documents (all additive, each behind a capability): `DocHead.canonical`,
/// `DocEnd.len` / `hash` ([`CAP_DOC_IDENTITY`]); the two-phase save `DocSaveBegin.two_phase`
/// with `DocSavePrepared` / `DocSaveFinish` ([`CAP_SAVE_TWO_PHASE`]); `ResourceOpReq` /
/// `ResourceOpDone` ([`CAP_RESOURCE_OPS`]); `GitOpKind::Init` ([`CAP_GIT_INIT`]);
/// `LspSetLimits` ([`CAP_LSP_LIMITS`]); the server refuses `LspDidOpen` for a root the
/// client has not sent as trusted ([`CAP_LSP_TRUST_ROOTS`]). A client needs
/// `save-two-phase` + `doc-identity` for editable remote documents; without them (an older
/// server) remote files open read-only and the user is told to reconnect.
/// 4 = the save guard (additive, behind [`CAP_SAVE_GUARD`]): the save's identity guard on the
/// server — `Stamp.id` (device, inode), `DocSaveBegin.guard` / `believed` / `overwrite` /
/// `only` / `only_stamp`, `SaveFailKind::Changed` with `DocSaveFailed.written` / `found`;
/// `DocSaved.stamp` is the stamp of the handle the server wrote through. A client needs
/// `save-guard` too for editable remote documents (the Windows client embeds its server, so
/// the two always travel together; an older server: read-only, reconnect to update).
/// 5 = agents on the remote host (additive, behind [`CAP_AGENTS`]): the agent host channel
/// (`OpenAgentHost`: `AgentResolve`, `AgentProbe`, `AgentScan`, `AgentSnapshot`, `AgentStat`,
/// `AgentRead` and their answers) and one channel per agent process (`OpenAgentChild`:
/// `AgentStarted` / `AgentRefused`, `AgentStdin`, `AgentStdinClose`, `AgentStdout`,
/// `AgentStderr`, `AgentExit`, `AgentKill`, `AgentGateUsed`). A server without it: agents
/// are unavailable in that window and the chat says why.
/// 6 = the server's own guard on agent spawns (additive, behind
/// [`CAP_AGENT_GUARD`]): `OpenAgentChild.host` (the agent host channel whose folder and
/// trust the child gets) and `AgentGateW.decision` (the id of a once-only decision the server
/// lets pass once). With it the server REQUIRES a gate on every spawn, pins the child to the
/// host channel's folder, refuses the forbidden permission flags, accepts a user-defined
/// program only as an absolute path outside the folder, and passes only allow-listed
/// environment variables. A client needs it for agents (an older server: agents are
/// unavailable in that window, reconnect to update; client and server ship together).
/// 7 = git sync (additive, behind [`CAP_GIT_SYNC`]): `GitNetReq` / `GitNetCancel` /
/// `GitNetDone` (fetch, pull, push, sync, publish on the server's git, cancellable), and
/// `BranchW.remotes`. A server without it: the window offers no Synchronize Changes / Publish
/// Branch item and the commands say to reconnect to update.
/// 8 = agent customizations (additive, behind [`CAP_AGENT_CUSTOMIZE`]): `AgentCustomize` /
/// `AgentCustomizeDone` on the agent host channel (the Agent Customizations view: scan,
/// fixed CLI commands, MCP test, private launch files, customization files; a scan is
/// answered also for an untrusted folder, everything else is refused there). Without it the
/// view says to reconnect to update the server.
/// 9 = agent customization switches and edits (additive, behind [`CAP_AGENT_CUSTOMIZE_2`]):
/// the `mcpReplace` request of `AgentCustomize` (edit a CLI-owned MCP server: remove, add the
/// new definition from standard input, the old one put back when that fails) and the
/// scan's `extra` facts (hooks, plugins) and `skillOverrides`. Without it the view lists and
/// switches as before and says to reconnect to edit a server.
/// 10 = the user's Auto mode (additive): `OpenAgentChild.user_modes`, the permission modes
/// the user chose for the process (Claude Code's `auto`); the server lets
/// `--permission-mode auto` pass only when it is named there. An older server refuses
/// such a spawn (`auto` was forbidden outright) and the chat says so; reconnect to update.
/// 11 = routines (additive, behind [`CAP_AGENT_ROUTINES`]): `AgentRoutine` /
/// `AgentRoutineDone` on the agent host channel (a routine of a WSL folder runs inside the
/// distribution, with the server's program policy, trust and gate). Without it a WSL
/// window says to reconnect to update the server.
/// 12 = chat history (additive, behind [`CAP_AGENT_HISTORY`]): `AgentHistory` /
/// `AgentHistoryDone` on the agent host channel (list / read / trash of Claude Code's own
/// session store for the channel's folder, inside the distribution). Without it a WSL
/// window lists only Ferrum's own index and Codex's threads and says to reconnect to update.
/// 13 = real-time collaboration (additive, behind [`CAP_COLLAB`]): the
/// collaboration session and documents channels (`OpenCollabSession`, `OpenCollabDocs`) and
/// their messages. Spoken only between two Ferrum processes (a host and its guests);
/// `ferrum-server` neither implements nor announces it, and a protocol 12 peer skips the new
/// types as `Unknown`.
/// 14 = batched path questions (additive, behind [`CAP_PATH_PROBE`]): `PathProbe` /
/// `PathProbed` on the control channel (kinds, small reads, directory listings in one round
/// trip), for Ctrl+click's resolver and definition search in a remote window. Without it a
/// remote window's Ctrl+click has the language server and the same-file fallback only.
/// 15 = Agent Mode (additive): `AgentPaths` / `AgentPathsDone` on
/// the agent host channel ([`CAP_AGENT_PATHS`]: the remote `@` of a window whose finder is
/// dormant); `ScratchNew` / `ScratchMade`, `AgentFind` / `AgentFound` on the control
/// channel and `PathInfo.scratch` ([`CAP_AGENT_SCRATCH`]: a chat without a project in a
/// scratch folder on the remote host, created and recognised by the server with the rules
/// of `ferrum_agent::scratch`). Without them: `@` lists the files named in the chat and asks
/// to reconnect; no scratch folder on that host.
/// 16 = Source Control Worktrees (additive, behind [`CAP_GIT_WORKTREES`]): `GitWorktrees` /
/// `GitWorktreesDone` on the git channel carry one JSON request of
/// `ferrum_workspace::git::worktrees::ops` and its answer. Without it the section says to
/// reconnect to update the server.
/// 17 = the Vault relay (additive, behind [`CAP_VAULT_RELAY`]):
/// `VaultRelayListen` / `VaultRelayListening` on the control channel, and the first channel
/// kind the SERVER opens (`OpenVaultRelay`, on an id with `frame::SERVER_CHAN_BIT`) carrying
/// one accepted loopback connection's bytes (`VaultRelayData`, `VaultRelayEof`). A server
/// without it answers `VaultRelayListen` `UNSUPPORTED` and an agent in that window gets no
/// Vault address (reconnect to update). A client that never asked to listen closes any such
/// channel at once.
/// 18 = a repository git cannot read (additive, behind [`CAP_GIT_PROBLEM`]): `GitProblem`
/// (ownership refusal, git missing, cancelled, other failure), `GitSlow` and `GitCancelLoad`
/// on the git channel. An older server never sends them and ignores the cancel (the client
/// does not send it): the Source Control view of that window behaves as before (it may keep
/// "Loading repository..." for a repository whose status fails, with no Cancel). An older
/// client skips the two messages.
/// 19 = terminal agents (additive, behind [`CAP_TERMINAL_AGENTS`]): `OpenTerminal.agent_host` /
/// `expect` / `gate` / `notify`, `AgentProgramW.terminal`, `TermEventW` kinds 6 (notification,
/// with `TermEventW.title`) and 7 (progress), `TermVisibility` values 3 / 4 (hidden with /
/// without title wakes). Nothing branches on this number: the client checks the capability,
/// the server the fields. (The number is set in this one constant.) A protocol 18 server (git
/// problem, no terminal agents) does not list the capability: the client sends none of these
/// fields and a terminal agent cannot start in that window (reconnect to update).
/// 20 = terminal in chat (additive, behind [`CAP_TERMINAL_CHAT`]): `OpenTerminal.chat`, one
/// trailing `bool`: the server starts the host user's shell with its own rules (an absolute
/// `shell` or the login shell, no `FERRUM_` name and no `FERRUM_REMOTE` in its environment,
/// no client variable, OSC 52 denied, stopped with the server on Linux together with its
/// background jobs except those left by a shell that exited on its own, no frame while
/// hidden). Nothing branches on this
/// number (the client checks the capability, the server the field). A protocol 19 server does
/// not list the capability and would read the record without `chat` (a plain terminal, with
/// `FERRUM_REMOTE` and its own `FERRUM_` names): the client sends no `chat` to it and a
/// terminal in a chat does not start in that window (reconnect to update). A protocol 19
/// client never sends the field: its terminals are as before.
/// 21 = several default language servers (additive, no capability):
/// `ServerConfigW.alternatives`, trailing: the other command lines of a language's server, tried
/// in order when the first one's program is not found on the host. A protocol 20 server does not
/// read the field and starts the first command line only (not found: reported as before); a
/// protocol 20 client never sends it. Nothing branches on this number.
/// 22 = language servers sent to the host (additive, behind [`CAP_LSP_INSTALL`]): the store
/// channel (`OpenLspStore`: `LspStoreQuery` / `LspStoreState`, `LspStorePut` / `LspStoreData` /
/// `LspStoreCommit` / `LspStoreCancel`, `LspStoreRemove`, `LspStoreDone`), by which the editor
/// asks what the host has, sends a language server's program in bounded pieces and removes it;
/// `ServerConfigW.installable`, trailing: the file (name, size, SHA-256) of the editor's
/// component list that the host may start for a command it does not find on its `PATH`; and
/// `LspManagerMsg` kind 5 (an installed program the host cannot execute). A protocol 21 server
/// does not list the capability: the client opens no store channel and sends no such field (a
/// missing server is reported as before), and such a server never sends kind 5. A protocol 21
/// client never opens the channel and never sends the field: nothing is started from the
/// host's store for it. Nothing branches on this number.
/// 23 = language servers of several files (additive, behind [`CAP_LSP_TREES`]):
/// `LspFileW.tree`, trailing: the file is an archive the host unpacks in its store, with its own
/// bounds, and this is the digest of the unpacked files; `LspStoreRowW.bytes`, trailing: the
/// installed copy's size on the host's disk; `LspStoreState.go` and `.gopls`, trailing: the
/// host's `go` and its gopls. A protocol 22 server does not list the capability: the client
/// names no such file to it (the server would refuse the archive's name), offers no such
/// server there, and takes the trailing fields it does not get as "not said". A protocol 22
/// client never sends the field. Nothing branches on this number.
/// 24 = Vault terminals (additive, behind [`CAP_VAULT_TERMINALS`]): `OpenTerminal.vault`,
/// trailing: the server listens on a loopback port of its host for this one terminal, names it
/// in the shell's environment and lets in only programs of that shell; `OpenVaultTermRelay`, a
/// channel the SERVER opens per accepted connection (its bytes in `VaultRelayData` /
/// `VaultRelayEof`, as the Vault relay's); `TermVaultEnd`, the terminal's address is over. A
/// protocol 23 server does not list the capability and would read the record without `vault` (a
/// plain terminal): the client sends no `vault` to it and a Vault terminal does not start in
/// that window (reconnect to update). A protocol 23 client never sends the field: no such port
/// is opened and no such channel comes. Nothing branches on this number.
pub const PROTOCOL_VERSION: u16 = 24;
pub const MIN_COMPATIBLE: u16 = 1;

/// What a server of this version implements (sent in `Welcome.caps`; the client hides
/// features the server does not list).
pub const CAPABILITIES: &[&str] = &[
    "fs",
    "tree",
    "watcher",
    "finder",
    "search",
    "replace",
    "git",
    "lsp",
    "terminal",
    "settings",
    "env",
    "tempdir",
    CAP_FS_SUBSCRIPTIONS,
    CAP_PATH_IDENTITY,
    CAP_DOC_IDENTITY,
    CAP_SAVE_TWO_PHASE,
    CAP_SAVE_GUARD,
    CAP_RESOURCE_OPS,
    CAP_GIT_INIT,
    CAP_LSP_LIMITS,
    CAP_LSP_TRUST_ROOTS,
    CAP_AGENTS,
    CAP_AGENT_GUARD,
    CAP_GIT_SYNC,
    CAP_AGENT_CUSTOMIZE,
    CAP_AGENT_CUSTOMIZE_2,
    CAP_AGENT_ROUTINES,
    CAP_AGENT_HISTORY,
    CAP_PATH_PROBE,
    CAP_AGENT_PATHS,
    CAP_AGENT_SCRATCH,
    CAP_VAULT_RELAY,
    CAP_TERMINAL_AGENTS,
    CAP_TERMINAL_CHAT,
    CAP_GIT_PROBLEM,
    CAP_GIT_WORKTREES,
    CAP_LSP_INSTALL,
    CAP_LSP_TREES,
    CAP_VAULT_TERMINALS,
];

/// The server gives a terminal an address of the editor's Vault (protocol 24, see
/// [`PROTOCOL_VERSION`]): it starts an `OpenTerminal` with `vault` with a loopback port of its
/// own and checks that every caller belongs to that terminal's shell (`ferrum-server`'s
/// `term_relay`; announced only together with that check). A client sends no `vault` to a
/// server that does not list it.
pub const CAP_VAULT_TERMINALS: &str = "vault-terminals";

/// The server unpacks a language server of several files that the editor sends as one archive
/// (protocol 23, see [`PROTOCOL_VERSION`]): `LspFileW.tree`. A client names no such file to a
/// server that does not list it.
pub const CAP_LSP_TREES: &str = "lsp-trees";

/// The server keeps language servers the editor sends it (protocol 22, see
/// [`PROTOCOL_VERSION`]): it serves the store channel (`OpenLspStore`) and starts a stored
/// program for a `ServerConfigW` with `installable`, after checking the file against it. A
/// client opens no such channel and sends no such field to a server that does not list it.
pub const CAP_LSP_INSTALL: &str = "lsp-install";

/// The git channel reports why a repository cannot be read and answers `GitCancelLoad`
/// (`GitProblem`, `GitSlow`; protocol 18).
pub const CAP_GIT_PROBLEM: &str = "git-problem";

/// The server relays a loopback port of its host to the editor's Vault endpoint
/// (`VaultRelayListen`, `OpenVaultRelay`; protocol 17).
pub const CAP_VAULT_RELAY: &str = "vault-relay";

/// Terminal agents (see [`PROTOCOL_VERSION`]): the server applies the agent rules to an `OpenTerminal` with
/// `agent_host`, sends notification and progress events for one with `notify`, and resolves
/// `AgentProgramW { terminal: true }` (`ferrum-server`'s `agent::check_terminal_agent`;
/// announced only together with those rules, never without them): a client sends none of
/// the new fields or values to a server that does not list it. A window whose feature Terminal
/// agents is off treats the capability as absent and sends none of these fields; the server has
/// no feature switches.
pub const CAP_TERMINAL_AGENTS: &str = "terminal-agents";

/// Terminal in chat (protocol 20, see [`PROTOCOL_VERSION`]): the server starts an
/// `OpenTerminal` with `chat` by its own rules (`ferrum-server`'s `TermSvc::open_chat`;
/// announced only together with them): a client sends no `chat` to a server that does not
/// list it.
pub const CAP_TERMINAL_CHAT: &str = "terminal-chat";

/// The git channel runs worktree requests (`GitWorktrees`, protocol 16).
pub const CAP_GIT_WORKTREES: &str = "git-worktrees";

/// The agent host channel answers `AgentPaths` (protocol 15).
pub const CAP_AGENT_PATHS: &str = "agent-paths";

/// The server makes and recognises scratch folders (`ScratchNew`, `AgentFind`,
/// `PathInfo.scratch`; protocol 15).
pub const CAP_AGENT_SCRATCH: &str = "agent-scratch";

/// The server answers `PathProbe` (protocol 14, see [`PROTOCOL_VERSION`]).
pub const CAP_PATH_PROBE: &str = "path-probe";

/// The peer serves a collaboration session (protocol 13): announced by a hosting Ferrum
/// process to its guests, never by `ferrum-server` (so it is not in [`CAPABILITIES`]).
pub const CAP_COLLAB: &str = "collab";

/// The agent host channel serves chat history (`AgentHistory`, protocol 12).
pub const CAP_AGENT_HISTORY: &str = "agent-history";

/// The agent host channel runs routines (`AgentRoutine`, protocol 11).
pub const CAP_AGENT_ROUTINES: &str = "agent-routines";

/// The server runs git network operations (protocol 7, see [`PROTOCOL_VERSION`]).
pub const CAP_GIT_SYNC: &str = "git-sync";

/// The agent host channel answers `AgentCustomize` (protocol 8).
pub const CAP_AGENT_CUSTOMIZE: &str = "agent-customize";

/// `AgentCustomize` also edits CLI-owned MCP servers (`mcpReplace`, protocol 9).
pub const CAP_AGENT_CUSTOMIZE_2: &str = "agent-customize-2";

/// The server enforces its own rules on agent spawns (protocol 6, see [`PROTOCOL_VERSION`]).
pub const CAP_AGENT_GUARD: &str = "agent-guard";

/// The server hosts agents: the agent host channel and agent child channels (protocol 5).
pub const CAP_AGENTS: &str = "agents";
pub const CAP_DOC_IDENTITY: &str = "doc-identity";
pub const CAP_SAVE_TWO_PHASE: &str = "save-two-phase";
/// The server checks the identity of the file a save replaces (`DocSaveBegin.guard`): before
/// it writes and again right before the rename into place; a mismatch leaves the file
/// untouched and answers `SaveFailKind::Changed`.
pub const CAP_SAVE_GUARD: &str = "save-guard";
pub const CAP_RESOURCE_OPS: &str = "resource-ops";
pub const CAP_GIT_INIT: &str = "git-init";
pub const CAP_LSP_LIMITS: &str = "lsp-limits";
pub const CAP_LSP_TRUST_ROOTS: &str = "lsp-trust-roots";

/// The server honours `server_events` on `OpenFinder` / `OpenGit` (it feeds its own watcher
/// events to them). A client must forward events itself to a server without it.
pub const CAP_FS_SUBSCRIPTIONS: &str = "fs-subscriptions";
/// `PathInfo` carries the identity fields (`ident` set when they are valid).
pub const CAP_PATH_IDENTITY: &str = "path-identity";

/// `Ok` when two peers can talk: each one's version is at least the other's minimum.
pub fn check(own: (u16, u16), peer: (u16, u16)) -> Result<(), String> {
    let (own_v, own_min) = own;
    let (peer_v, peer_min) = peer;
    if peer_v < own_min {
        return Err(format!("the peer speaks protocol {peer_v}, this side needs at least {own_min}"));
    }
    if own_v < peer_min {
        return Err(format!("the peer needs protocol {peer_min} or newer, this side speaks {own_v}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn skew() {
        use super::check;
        assert!(check((1, 1), (1, 1)).is_ok());
        assert!(check((2, 1), (1, 1)).is_ok());
        assert!(check((1, 1), (2, 1)).is_ok());
        assert!(check((3, 3), (2, 1)).is_err());
        assert!(check((1, 1), (3, 2)).is_err());
    }
}

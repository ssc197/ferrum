//! Ferrum AI agents (headless): hosts external coding agents (Claude Code, Codex, any
//! Agent Client Protocol agent) as supervised side processes, mediates what they may do
//! in the editor, and derives the data the agent UI needs (activity, follow, presence,
//! context audit, replay, catch-up, deterministic review).
//!
//! No UI, no async runtime: threads + channels + a [`Waker`]; the UI thread drains events
//! with `poll`. for the protocol summary, the safety model and the
//! phase-2 UI proposal.
//!
//! Layout:
//! * [`jsonrpc`], [`protocol`]: ACP v1 framing and message shapes (untrusted input).
//! * [`transport`], [`connection`]: process / byte-stream transport, supervision, the
//!   bounded coalescing event queue.
//! * [`registry`]: declarative agent entries (Claude Code, Codex, user-defined), detection.
//! * [`bridge`]: built-in translators that present a native agent CLI as an ACP agent.
//! * [`policy`], [`host`], [`command_class`]: the safety layer between agent requests and
//!   the editor; command risk classification.
//! * [`runtime`]: sessions, prompt turns (one `GroupId` per turn), tool calls,
//!   permissions, run control; ties connection + policy + host together.
//! * [`activity`], [`follow`], [`presence`], [`audit`], [`replay`], [`catchup`]: what the
//!   agent did, where it is, what it looked at versus what it changed.
//! * [`review`]: deterministic review data for a finished turn.
//! * [`diff`]: minimal edits (attribution of untouched text survives).
//! * [`inline_edit`]: inline edit (Ctrl+I) through an agent session: prompt and reply
//!   handling.

pub mod activity;
pub mod audit;
pub mod bridge;
pub mod catchup;
pub mod command_class;
pub mod connection;
pub mod contain;
pub mod customize;
pub mod diff;
pub mod editor_tools;
pub mod follow;
pub mod fuzzy;
pub mod glob;
pub mod handoff;
pub mod history;
pub mod host;
pub mod hostops;
pub mod inline_edit;
pub mod jsonrpc;
pub mod launchguard;
pub mod manifest;
pub mod pathrules;
pub mod policy;
pub mod presence;
pub mod project_config;
pub mod protocol;
pub mod registry;
pub mod replay;
pub mod review;
pub mod routines;
pub mod runtime;
pub mod scratch;
pub mod sha256;
pub mod slash;
pub mod subagent;
pub mod terminal_agent;
pub mod transport;
pub mod util;

pub use connection::{AgentConnection, AgentEvent, ConnectionConfig, ReqId, Waker};

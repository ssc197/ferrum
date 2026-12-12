//! Ferrum real-time collaboration, headless. No UI, no async runtime:
//! threads and channels only, every thread blocks until there is work, services take a
//! [`Waker`].
//!
//! The secure transport: [`keys`] (session id and secret) and [`net`]
//! (listener, dialer, Noise handshake and records, admission, resource limits). The
//! headless models: [`sync`] (the per-document sync state machines of host and guest,
//! messages in and messages out, no threads, no IO), [`presence`] (clamp, replace,
//! re-publish, caret mapping), [`jail`] (virtual paths, exclusions; the link check behind a
//! trait) and [`invite`] (the invite link), the [`gateway`] and the gateway's relay to a
//! remote window's server (`gateway::relay`) and the ssh transport (`net::ssh`).

pub mod invite;
pub mod jail;
pub mod keys;
pub mod net;
pub mod presence;
pub mod sync;
pub mod gateway;

/// Called from background threads after they enqueue something (the same shape as
/// `ferrum_remote::Waker`).
pub type Waker = std::sync::Arc<dyn Fn() + Send + Sync>;

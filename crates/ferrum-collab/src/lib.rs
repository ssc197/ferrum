//! Ferrum real-time collaboration, headless. No UI, no async runtime:
//! threads and channels only, every thread blocks until there is work, services take a
//! [`Waker`].
//!
//! Built so far: [`keys`] (session id and secret) and [`net`]
//! (listener, dialer, Noise handshake and records, admission, resource limits). The

pub mod keys;
pub mod net;

/// Called from background threads after they enqueue something (the same shape as
/// `ferrum_remote::Waker`).
pub type Waker = std::sync::Arc<dyn Fn() + Send + Sync>;

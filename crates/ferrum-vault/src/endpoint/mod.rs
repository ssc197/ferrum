//! The local endpoint: a second front door to the hub's call path, by
//! plain HTTP/1.1 on `127.0.0.1`. [`http`] is the strict reader and writer (pure: no thread,
//! no socket), [`listener`] the loopback listener, [`translate`] the step between an HTTP
//! request and the hub's `ToolCall`.
//!
//! **No panic site** (the app's release build has `panic = "abort"`, and everything here runs
//! on threads that serve a hostile local program): outside tests, this module and every
//! submodule (`http`, `listener`, `translate`) deny `unwrap`, `expect`, indexing, `panic!`
//! and arithmetic that can overflow. Use `get`, `checked_*`, `saturating_*` or
//! `wrapping_*` instead.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::arithmetic_side_effects))]

pub mod http;
pub mod listener;
pub mod translate;

use std::io;
use std::net::TcpStream;
use std::time::Duration;

/// A socket's read deadline is `SO_RCVTIMEO`: no timer of Ferrum's.
impl http::Conn for TcpStream {
    fn limit_read(&mut self, within: Option<Duration>) -> io::Result<()> {
        self.set_read_timeout(within)
    }

    fn shutdown_write(&mut self) -> io::Result<()> {
        TcpStream::shutdown(self, std::net::Shutdown::Write)
    }

    /// The same socket (`SO_RCVTIMEO` is the socket's: the watcher sets none, and the
    /// handler sets its own before each read of the linger).
    fn try_clone(&self) -> Option<Box<dyn http::Conn + Send>> {
        Some(Box::new(TcpStream::try_clone(self).ok()?))
    }

    fn shutdown(&mut self) -> io::Result<()> {
        TcpStream::shutdown(self, std::net::Shutdown::Both)
    }

    /// A clone of the socket, shut down both ways (`None`: the OS gave no clone).
    fn closer(&self) -> Option<http::Closer> {
        let s = self.try_clone().ok()?;
        Some(Box::new(move || {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }))
    }
}

//! The local endpoint: a second front door to the hub's call path, by
//! plain HTTP/1.1 on `127.0.0.1`. [`http`] is the strict reader and writer (pure: no thread,
//! no socket), [`listener`] the loopback listener, [`translate`] the step between an HTTP
//! request and the hub's `ToolCall`.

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
}

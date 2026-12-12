//! The guest's side of the two collaboration channels: the session
//! channel (`OpenCollabSession`: roster, session end, notices) and the documents channel
//! (`OpenCollabDocs`: snapshots, relays, presence). Raw message channels: the state
//! machines that read and write them are `ferrum_collab::sync` and the app's.

use crate::conn::{Chan, Connection};
use crate::{Msg, Waker, msg_types as msg};

/// The documents channel's receive window: snapshots stream through it (as the remote
/// documents channel's).
pub const DOCS_WINDOW: u32 = 8 << 20;

/// One open collaboration channel. Dropping it closes the channel.
pub struct CollabChannel {
    chan: Chan,
}

impl CollabChannel {
    pub fn open_session(conn: &Connection, waker: Waker) -> CollabChannel {
        CollabChannel { chan: Chan::open(conn, Msg::OpenCollabSession(msg::OpenCollabSession {}), waker, None) }
    }

    pub fn open_docs(conn: &Connection, waker: Waker) -> CollabChannel {
        CollabChannel { chan: Chan::open(conn, Msg::OpenCollabDocs(msg::OpenCollabDocs {}), waker, Some(DOCS_WINDOW)) }
    }

    /// Queue a message (false: the connection is gone). Never blocks.
    pub fn send(&self, m: Msg) -> bool {
        self.chan.send(m)
    }

    /// Every message received since the last call (credit is returned for each).
    pub fn drain(&self) -> Vec<Msg> {
        self.chan.drain()
    }

    /// Why the channel is dead (connection lost, refused), if it is.
    pub fn dead(&self) -> Option<String> {
        self.chan.dead()
    }
}

/// One channel of a host window's own connection that a collaboration gateway relays to a
/// guest `RelayShare`: opened with any open message, raw
/// messages both ways. Credit goes back to the server only as [`RelayChannel::drain`] takes
/// messages, so a guest that reads slowly holds the server back (the gateway drains while
/// the guest's link has room). Dropping it closes the channel on the server.
pub struct RelayChannel {
    chan: Chan,
}

impl RelayChannel {
    /// Open on `conn` from any thread (`Connection` is `Send + Sync`). `window`: the receive
    /// window (`None`: the link's default).
    pub fn open(conn: &Connection, open: Msg, waker: Waker, window: Option<u32>) -> RelayChannel {
        RelayChannel { chan: Chan::open(conn, open, waker, window) }
    }

    /// Queue a message (false: the connection is gone). Never blocks.
    pub fn send(&self, m: Msg) -> bool {
        self.chan.send(m)
    }

    /// Every message received since the last call (credit is returned for each).
    pub fn drain(&self) -> Vec<Msg> {
        self.chan.drain()
    }

    /// Why the channel is dead (connection lost, refused, closed by the server), if it is.
    pub fn dead(&self) -> Option<String> {
        self.chan.dead()
    }
}

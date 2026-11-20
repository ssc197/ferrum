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
pub const PROTOCOL_VERSION: u16 = 2;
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
];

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

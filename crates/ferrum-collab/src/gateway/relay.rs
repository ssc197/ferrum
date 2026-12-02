//! `RelayShare`: the gateway of a host whose window is itself
//! a remote (WSL, SSH, a container). For each guest channel the gateway opens the same kind
//! of channel on the host window's own `Connection` and relays the allow-listed messages
//! both ways:
//!
//! * guest to server: every path passes the jail's steps 1 to 3 and is rewritten from the
//!   virtual path to `root + relative`; a directory before its listing, a watched path and
//!   the roots of finder and search are checked by the server (`PathQuery { canonicalize }`,
//!   step 4: the canonical path must lie under the canonical root and not be excluded);
//! * server to guest: listings, watcher events, finder and search results are filtered
//!   (exclusions, names a guest could not send back) and rewritten back to virtual paths;
//!   search totals count only what was sent;
//! * nothing outside the allow-list is ever sent to the server (no `FileOp`, no
//!   `GitSetTrusted`, no `LspSetTrust`): a guest cannot change what runs in the host's
//!   remote.
//!
//! When the host's remote is not connected, a guest's requests are answered "The host is
//! not connected to <label>." and its relayed channels end (the guest's proxies show it).
//! The server's credit goes back only as the relay takes its messages, and it takes them
//! only while the guest's link has room: a slow guest holds the server back, not the host.

use super::{Cx, Outbox, Service};
use crate::jail::{Jail, Refusal};
use ferrum_remote::{Connection, RelayChannel};
use ferrum_remote_proto::RemotePath;
use ferrum_remote_proto::msg::{self, FsEventW, Msg, code};
use std::sync::{Arc, RwLock};
use std::time::Duration;

/// How long the relay waits for the server's answer to a path check.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// The host window's folder on its remote, and the connection to reach it.
pub struct RelayShare {
    /// The canonical folder on the server (what the host's window opened).
    root: RemotePath,
    conn: RwLock<Option<Connection>>,
    /// `WSL: Ubuntu`, `SSH: box`: names the remote in the offline answer.
    label: String,
}

/// Why a path cannot be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayRefusal {
    /// The jail refused it (or the server does not have it): "not found".
    NotFound(Option<Refusal>),
    /// The host's remote is not connected.
    Offline(String),
}

fn read<T>(l: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    l.read().unwrap_or_else(|e| e.into_inner())
}

impl RelayShare {
    pub fn new(root: RemotePath, conn: Option<Connection>, label: &str) -> Arc<RelayShare> {
        Arc::new(RelayShare { root, conn: RwLock::new(conn), label: label.to_string() })
    }

    pub fn root(&self) -> &RemotePath {
        &self.root
    }

    /// The host's remote reconnected (a new `Connection`) or disconnected (`None`).
    pub fn set_connection(&self, c: Option<Connection>) {
        *self.conn.write().unwrap_or_else(|e| e.into_inner()) = c;
    }

    /// The connection, while it is connected.
    pub fn conn(&self) -> Option<Connection> {
        read(&self.conn).clone().filter(Connection::is_connected)
    }

    pub fn offline_text(&self) -> String {
        format!("The host is not connected to {}.", self.label)
    }

    /// Steps 1 to 3: the server's path of a guest's virtual path, and its relative path.
    pub fn remote_of(&self, jail: &Jail, v: &RemotePath) -> Result<(RemotePath, String), Refusal> {
        let a = jail.admit(v)?;
        Ok((if a.rel.is_empty() { self.root.clone() } else { self.root.join_str(&a.rel) }, a.rel))
    }

    /// The relative path of a server path under the root (`""`: the root), as UTF-8.
    pub fn rel_of(&self, p: &RemotePath) -> Option<String> {
        let rest = p.strip_prefix(&self.root)?;
        String::from_utf8(rest.to_vec()).ok()
    }

    /// A server path's virtual path, or `None` when a guest must not see it.
    pub fn virtual_of(&self, jail: &Jail, p: &RemotePath) -> Option<RemotePath> {
        jail.to_virtual_rel(&self.rel_of(p)?)
    }

    /// All four steps, the fourth by the server (blocking: worker threads only): the
    /// server's path and its kind (`PathInfo.kind`: 1 file, 2 directory, 4 other).
    pub fn resolve(&self, jail: &Jail, v: &RemotePath) -> Result<(RemotePath, u8), RelayRefusal> {
        let (remote, _) = self.remote_of(jail, v).map_err(|r| RelayRefusal::NotFound(Some(r)))?;
        let Some(conn) = self.conn() else { return Err(RelayRefusal::Offline(self.offline_text())) };
        let id = conn.next_id();
        match conn.call_blocking(id, Msg::PathQuery(msg::PathQuery { id, path: remote.clone(), canonicalize: true }), CHECK_TIMEOUT) {
            Msg::PathInfo(i) if i.kind != 0 => {
                // Step 4: links followed, the result must stay inside and not be excluded.
                let canonical = i.canonical.unwrap_or_else(|| remote.clone());
                let ok = self.rel_of(&canonical).is_some_and(|rel| jail.to_virtual_rel(&rel).is_some());
                if !ok {
                    return Err(RelayRefusal::NotFound(Some(Refusal::Outside)));
                }
                Ok((remote, i.kind))
            }
            Msg::PathInfo(_) => Err(RelayRefusal::NotFound(None)),
            Msg::Error(e) if e.code == code::DISCONNECTED || e.code == code::TIMEOUT => Err(RelayRefusal::Offline(self.offline_text())),
            _ => Err(RelayRefusal::NotFound(None)),
        }
    }
}

/// `PathQuery` of a guest on the control channel, answered through the server (on the
/// gateway's control-relay thread): the kind and the virtual path, never a real path.
pub(crate) fn path_info(share: &RelayShare, jail: &Jail, q: msg::PathQuery) -> Msg {
    match share.resolve(jail, &q.path) {
        Ok((_, kind)) => Msg::PathInfo(msg::PathInfo {
            id: q.id,
            kind,
            canonical: q.canonicalize.then(|| q.path.clone()),
            stamp: None,
            readonly: true,
            ident: false,
            dev: 0,
            ino: 0,
            btime: None,
            mount_point: false,
            contains_mount: false,
            // a guest never learns that a host folder is a scratch folder (no trust from it)
            scratch: false,
        }),
        Err(RelayRefusal::Offline(t)) => Msg::Error(msg::Error { id: q.id, code: code::DISCONNECTED, message: t }),
        Err(RelayRefusal::NotFound(_)) => Msg::Error(msg::Error { id: q.id, code: code::NOT_FOUND, message: "not found".into() }),
    }
}

pub(crate) type OpenResult = Result<Box<dyn Service>, (u16, String)>;

fn refusal(r: RelayRefusal) -> (u16, String) {
    match r {
        RelayRefusal::Offline(t) => (code::DISCONNECTED, t),
        RelayRefusal::NotFound(_) => (code::NOT_FOUND, "not found".into()),
    }
}

/// The jail's exclusions as the server's search globs: each ASCII letter as `[xX]` (the
/// server's globs compare with case; the jail's do not), and a pattern ending in `/**`
/// also as the directory itself. A pattern with its own `[` class is kept as given.
pub(crate) fn server_excludes(patterns: &[String]) -> Vec<String> {
    let fold = |p: &str| -> String {
        if p.contains('[') {
            return p.to_string();
        }
        p.chars()
            .map(|c| if c.is_ascii_alphabetic() { format!("[{}{}]", c.to_ascii_lowercase(), c.to_ascii_uppercase()) } else { c.to_string() })
            .collect()
    };
    let mut out = Vec::new();
    for p in patterns {
        out.push(fold(p));
        if let Some(dir) = p.strip_suffix("/**") {
            out.push(fold(dir));
        }
    }
    out
}

/// A directory the guest names, checked by the server.
fn dir_of(share: &RelayShare, jail: &Jail, v: &RemotePath) -> Result<RemotePath, (u16, String)> {
    match share.resolve(jail, v) {
        Ok((p, 2)) => Ok(p),
        Ok(_) => Err((code::NOT_FOUND, "not found".into())),
        Err(r) => Err(refusal(r)),
    }
}

pub(crate) fn open(cx: &Cx, share: &Arc<RelayShare>, m: Msg) -> OpenResult {
    let jail = cx.jail();
    let (kind, open) = match m {
        Msg::OpenTree(o) => {
            let root = dir_of(share, jail, &o.root)?;
            // Trash, file operations: never (the guest cannot change files).
            (Kind::Tree, Msg::OpenTree(msg::OpenTree { root, excludes: o.excludes, use_trash: true }))
        }
        Msg::OpenWatcher(o) => (Kind::Watcher, Msg::OpenWatcher(o)),
        Msg::OpenFinder(o) => {
            let root = dir_of(share, jail, &o.root)?;
            (Kind::Finder, Msg::OpenFinder(msg::OpenFinder { root, limit: o.limit, server_events: false }))
        }
        Msg::OpenSearch(o) => {
            let root = dir_of(share, jail, &o.root)?;
            // The host's exclusions go to the server's walk, after the guest's own globs (the
            // last matching glob wins), spelled without case: an excluded file is never
            // read, whatever the guest's include globs say.
            let mut query = o.query;
            query.exclude_globs.extend(server_excludes(jail.patterns()));
            (Kind::Search, Msg::OpenSearch(msg::OpenSearch { root, query }))
        }
        _ => return Err((code::UNSUPPORTED, "not available to collaboration guests".into())),
    };
    let Some(conn) = share.conn() else { return Err((code::DISCONNECTED, share.offline_text())) };
    let chan = RelayChannel::open(&conn, open, cx.waker.clone(), None);
    Ok(Box::new(RelaySvc { share: share.clone(), kind, chan, out: Outbox::default(), files: 0, matches: 0, ended: None, watched: Default::default() }))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Tree,
    Watcher,
    Finder,
    Search,
}

struct RelaySvc {
    share: Arc<RelayShare>,
    kind: Kind,
    chan: RelayChannel,
    out: Outbox,
    /// Search totals of what was sent.
    files: u64,
    matches: u64,
    ended: Option<(u16, String)>,
    /// The guest's watched paths (watcher channels).
    watched: std::collections::HashSet<RemotePath>,
}

impl RelaySvc {
    /// Guest-to-server paths of fs events for the server's finder: a removal through steps
    /// 1 to 3 (it only drops entries); anything else may make the finder walk the path, so
    /// the server checks it (step 4): a link out of the root is never walked
    /// Refused ones are dropped.
    fn events_in(&self, jail: &Jail, evs: Vec<FsEventW>) -> Vec<FsEventW> {
        evs.into_iter()
            .take(256)
            .filter_map(|e| {
                let path = if e.kind == msg::FsKind::Removed { self.share.remote_of(jail, &e.path).ok()?.0 } else { self.share.resolve(jail, &e.path).ok()?.0 };
                Some(FsEventW { path, kind: e.kind })
            })
            .collect()
    }

    /// Server-to-guest paths of fs events (filtered, rewritten).
    fn events_out(&self, jail: &Jail, evs: Vec<FsEventW>) -> Vec<FsEventW> {
        evs.into_iter().filter_map(|e| self.share.virtual_of(jail, &e.path).map(|p| FsEventW { path: p, kind: e.kind })).collect()
    }

    /// One server message for the guest (`None`: nothing to send).
    fn for_guest(&mut self, jail: &Jail, m: Msg) -> Option<Msg> {
        Some(match m {
            Msg::Opened(_) => return None,
            Msg::Listing(l) => {
                let dir = self.share.virtual_of(jail, &l.dir)?;
                let rel = self.share.rel_of(&l.dir).unwrap_or_default();
                let entries = l.entries.into_iter().filter(|e| std::str::from_utf8(&e.name.0).is_ok_and(|n| jail.visible(&rel, n))).collect();
                Msg::Listing(msg::Listing { id: l.id, dir, entries, more: l.more, error: l.error })
            }
            Msg::FsEvents(f) => {
                let events = self.events_out(jail, f.events);
                if events.is_empty() && !f.overflowed {
                    return None;
                }
                Msg::FsEvents(msg::FsEvents { events, overflowed: f.overflowed })
            }
            Msg::FinderResults(r) => Msg::FinderResults(msg::FinderResults {
                version: r.version,
                query: r.query,
                matches: r.matches.into_iter().filter_map(|x| self.share.virtual_of(jail, &x.path).map(|path| msg::MatchW { path, ..x })).collect(),
                indexing: r.indexing,
                file_count: r.file_count,
                index_bytes: 0,
            }),
            Msg::SearchFiles(s) => {
                let files: Vec<msg::FileMatchesW> = s
                    .files
                    .into_iter()
                    .filter_map(|f| {
                        let path = self.share.virtual_of(jail, &f.path)?;
                        // The host's file identity stays on the host.
                        Some(msg::FileMatchesW { path, matches: f.matches, stamp: None })
                    })
                    .collect();
                for f in &files {
                    self.files += 1;
                    self.matches += f.matches.iter().map(|m| m.ranges.len().max(1) as u64).sum::<u64>();
                }
                if files.is_empty() {
                    return None;
                }
                Msg::SearchFiles(msg::SearchFiles { files })
            }
            Msg::SearchDone(d) => Msg::SearchDone(msg::SearchDone { total_matches: self.matches, files_with_matches: self.files, truncated: d.truncated, cancelled: d.cancelled }),
            Msg::SearchFailed(f) => Msg::SearchFailed(f),
            Msg::Error(e) => Msg::Error(e),
            Msg::ChannelError(e) => {
                self.ended = Some((e.code, e.message));
                return None;
            }
            Msg::Closed(c) => {
                if self.ended.is_none() {
                    self.ended = Some((code::IO, format!("closed by the host's remote: {}", c.reason)));
                }
                return None;
            }
            other => {
                log::debug!("collab relay: dropped a {} from the server", other.name());
                return None;
            }
        })
    }
}

impl Service for RelaySvc {
    fn on_msg(&mut self, cx: &Cx, m: Msg) {
        let jail = cx.jail();
        let not_found = |id: u64| cx.error(id, code::NOT_FOUND, "not found");
        let fwd = match (self.kind, m) {
            (Kind::Tree, Msg::ListDir(q)) => match self.share.resolve(jail, &q.dir) {
                Ok((dir, 2)) => Some(Msg::ListDir(msg::ListDir { id: q.id, dir, parent_ignored: q.parent_ignored, limit: q.limit })),
                Ok(_) | Err(RelayRefusal::NotFound(_)) => {
                    self.out.push(msg::Listing { id: q.id, dir: q.dir, entries: vec![], more: 0, error: Some("not found".into()) });
                    None
                }
                Err(RelayRefusal::Offline(t)) => {
                    self.out.push(msg::Listing { id: q.id, dir: q.dir, entries: vec![], more: 0, error: Some(t) });
                    None
                }
            },
            (Kind::Tree, Msg::SetExcludes(s)) => Some(Msg::SetExcludes(s)),
            (Kind::Tree, Msg::SetUseTrash(_)) => None,
            (Kind::Tree, Msg::FileOp(f)) => {
                cx.error(f.id, code::REFUSED, "Guests cannot change files and folders in this version.");
                None
            }
            // At most MAX_WATCHES paths per channel.
            (Kind::Watcher, Msg::Watch(w)) if w.on && !self.watched.contains(&w.path) && self.watched.len() >= super::local::MAX_WATCHES => None,
            (Kind::Watcher, Msg::Watch(w)) if !w.on && !self.watched.contains(&w.path) => None,
            (Kind::Watcher, Msg::Watch(w)) => match self.share.resolve(jail, &w.path) {
                // A path the guest may not see is silently not watched (no oracle).
                Ok((path, _)) => {
                    if w.on {
                        self.watched.insert(w.path.clone());
                    } else {
                        self.watched.remove(&w.path);
                    }
                    Some(Msg::Watch(msg::Watch { target: w.target, on: w.on, path }))
                }
                Err(_) => None,
            },
            (Kind::Finder, Msg::FinderQuery(q)) => Some(Msg::FinderQuery(q)),
            (Kind::Finder, Msg::FinderRefresh(r)) => Some(Msg::FinderRefresh(r)),
            (Kind::Finder, Msg::FinderLimit(l)) => Some(Msg::FinderLimit(l)),
            (Kind::Finder, Msg::FinderApply(a)) => {
                let events = self.events_in(jail, a.events);
                (!events.is_empty()).then_some(Msg::FinderApply(msg::FinderApply { events }))
            }
            (Kind::Search, m @ (Msg::SearchCancel(_) | Msg::Cancel(_))) => Some(m),
            (_, other) => {
                if let Some(id) = other.request_id() {
                    if matches!(other, Msg::ListDir(_)) {
                        not_found(id);
                    } else {
                        cx.error(id, code::UNSUPPORTED, format!("{} is not available to collaboration guests", other.name()));
                    }
                }
                None
            }
        };
        if let Some(m) = fwd
            && !self.chan.send(m)
        {
            self.ended = Some((code::DISCONNECTED, self.share.offline_text()));
        }
        self.out.flush(cx);
    }

    fn on_wake(&mut self, cx: &Cx) {
        self.out.flush(cx);
        let jail = cx.jail();
        // Take the server's messages only while the guest's link has room (the server's
        // credit returns as they are taken).
        while cx.room() {
            let msgs = self.chan.drain();
            if msgs.is_empty() {
                break;
            }
            for m in msgs {
                if let Some(g) = self.for_guest(jail, m) {
                    self.out.push(g);
                }
            }
            self.out.flush(cx);
        }
        if self.ended.is_none()
            && let Some(why) = self.chan.dead()
        {
            self.ended = Some(if self.share.conn().is_none() { (code::DISCONNECTED, self.share.offline_text()) } else { (code::IO, why) });
        }
    }

    fn ended(&self) -> Option<(u16, String)> {
        self.ended.clone()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn server_excludes_ignore_case_and_cover_the_directory() {
        let got = super::server_excludes(&["**/.env".into(), "**/.git/**".into(), "a[bc]".into()]);
        assert_eq!(got, vec!["**/.[eE][nN][vV]", "**/.[gG][iI][tT]/**", "**/.[gG][iI][tT]", "a[bc]"]);
        let set = globset::GlobBuilder::new(&got[0]).literal_separator(true).build().unwrap().compile_matcher();
        assert!(set.is_match("x/.ENV") && set.is_match(".env") && !set.is_match(".envx"));
    }
}

//! "Follow the agent": where the agent is now, from the activity stream.
//!
//! * [`raw_target`]: a pure function of the log: the newest place the agent touched,
//!   preferring edits over reads (an edit in the last [`EDIT_PREFERENCE_MS`] beats newer
//!   reads), never a path the policy would not show.
//! * [`FollowSmoother`]: debounces hops so the view does not flicker between 30 files a
//!   second: a new target replaces the shown one only after it stayed the raw target for
//!   `dwell_ms` (edits: after the shown one was visible `min_show_ms`). It reports the
//!   one deadline the UI needs ([`FollowSmoother::next_deadline`]): a timer only while a
//!   hop is pending, nothing when idle.
//! * [`FollowState`]: the UI mode (Off / Side / Peek) and the user-interaction pause. In
//!   Side mode the UI drives a dedicated "agent" editor group: the user's own group,
//!   cursor and scroll are never touched; any interaction with the followed view pauses
//!   following until an explicit resume.

use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::activity::{ActivityLog, Entry, EntryId, Kind, Provenance, TurnId};
use crate::protocol::ToolKind;

/// An edit this recent (relative to the newest entry) wins over newer reads.
pub const EDIT_PREFERENCE_MS: u64 = 1500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Doing {
    Reading,
    Writing,
    Searching,
    Running,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FollowTarget {
    pub path: PathBuf,
    /// 0-based, half-open.
    pub lines: Option<Range<u32>>,
    pub doing: Doing,
    pub entry: EntryId,
    pub at_ms: u64,
    pub provenance: Provenance,
}

fn target_of(e: &Entry) -> Option<FollowTarget> {
    let (path, lines, doing) = match &e.kind {
        Kind::Read { path, lines, .. } => (path.clone(), lines.clone(), Doing::Reading),
        Kind::Edit { path, pieces, .. } => {
            (path.clone(), pieces.first().map(|p| p.lines_after.start..p.lines_after.end.max(p.lines_after.start + 1)), Doing::Writing)
        }
        Kind::Create { path } | Kind::DiskChange { path } => (path.clone(), None, Doing::Writing),
        Kind::Tool { tool_kind, locations, .. } => {
            let l = locations.first()?;
            let doing = match tool_kind {
                ToolKind::Read => Doing::Reading,
                ToolKind::Edit | ToolKind::Delete | ToolKind::Move => Doing::Writing,
                ToolKind::Search => Doing::Searching,
                ToolKind::Execute => Doing::Running,
                _ => Doing::Other,
            };
            (l.path.clone(), l.lines.clone(), doing)
        }
        _ => return None,
    };
    if matches!(e.status, crate::activity::Status::Denied) {
        return None;
    }
    Some(FollowTarget { path, lines, doing, entry: e.id, at_ms: e.at_ms, provenance: e.provenance })
}

/// Where the agent is now in `turn` (see module docs). `allowed` is the policy's
/// [`crate::policy::Policy::may_show`].
pub fn raw_target(log: &ActivityLog, turn: TurnId, allowed: &dyn Fn(&Path) -> bool) -> Option<FollowTarget> {
    let mut newest: Option<FollowTarget> = None;
    for e in log.turn_entries(turn).collect::<Vec<_>>().into_iter().rev() {
        let Some(t) = target_of(e) else { continue };
        if !allowed(&t.path) {
            continue;
        }
        match &newest {
            None => {
                if t.doing == Doing::Writing {
                    return Some(t);
                }
                newest = Some(t);
            }
            Some(n) => {
                if n.at_ms.saturating_sub(t.at_ms) > EDIT_PREFERENCE_MS {
                    break;
                }
                if t.doing == Doing::Writing {
                    return Some(t);
                }
            }
        }
    }
    newest
}

/// Debounce (see module docs).
#[derive(Clone, Debug)]
pub struct FollowSmoother {
    pub dwell_ms: u64,
    pub min_show_ms: u64,
    current: Option<FollowTarget>,
    shown_since: u64,
    candidate: Option<(FollowTarget, u64)>,
    hops: u64,
}

impl Default for FollowSmoother {
    fn default() -> Self {
        FollowSmoother::new(800, 300)
    }
}

impl FollowSmoother {
    pub fn new(dwell_ms: u64, min_show_ms: u64) -> Self {
        FollowSmoother { dwell_ms, min_show_ms, current: None, shown_since: 0, candidate: None, hops: 0 }
    }

    pub fn current(&self) -> Option<&FollowTarget> {
        self.current.as_ref()
    }

    /// How many times the shown file changed.
    pub fn hops(&self) -> u64 {
        self.hops
    }

    /// Feed the raw target at `now_ms`; returns the smoothed one.
    pub fn update(&mut self, raw: Option<FollowTarget>, now_ms: u64) -> Option<&FollowTarget> {
        let Some(raw) = raw else { return self.current.as_ref() };
        let Some(cur) = &mut self.current else {
            self.current = Some(raw);
            self.shown_since = now_ms;
            self.hops += 1;
            self.candidate = None;
            return self.current.as_ref();
        };
        if cur.path == raw.path {
            *cur = raw; // same file: move within it, no hop
            self.candidate = None;
            return self.current.as_ref();
        }
        let first_seen = match &self.candidate {
            Some((c, t)) if c.path == raw.path => *t,
            _ => now_ms,
        };
        let shown_for = now_ms.saturating_sub(self.shown_since);
        let stable_for = now_ms.saturating_sub(first_seen);
        let preempt = raw.doing == Doing::Writing && cur.doing != Doing::Writing && shown_for >= self.min_show_ms;
        if preempt || (stable_for >= self.dwell_ms && shown_for >= self.dwell_ms) {
            self.current = Some(raw);
            self.shown_since = now_ms;
            self.hops += 1;
            self.candidate = None;
        } else {
            self.candidate = Some((raw, first_seen));
        }
        self.current.as_ref()
    }

    /// When the UI should call [`update`](Self::update) again without new activity (a
    /// pending hop); `None` = nothing pending (no timer).
    pub fn next_deadline(&self) -> Option<u64> {
        let (c, first) = self.candidate.as_ref()?;
        let shown = self.shown_since + if c.doing == Doing::Writing { self.min_show_ms } else { self.dwell_ms };
        Some((first + self.dwell_ms).max(shown).min(if c.doing == Doing::Writing { shown } else { u64::MAX }))
    }
}

/// How the UI presents following.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowMode {
    Off,
    /// A dedicated "agent" editor group follows; the user's own editors never move.
    Side,
    /// A small preview (peek) of the current target.
    Peek,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FollowState {
    pub mode: FollowMode,
    /// The user interacted with the followed view: following is paused until resumed.
    pub paused: bool,
}

impl Default for FollowState {
    fn default() -> Self {
        FollowState { mode: FollowMode::Off, paused: false }
    }
}

impl FollowState {
    /// Any key / click / scroll in the followed view.
    pub fn user_interacted(&mut self) {
        if self.mode != FollowMode::Off {
            self.paused = true;
        }
    }

    pub fn resume(&mut self) {
        self.paused = false;
    }

    /// May the UI move the followed view now?
    pub fn should_follow(&self) -> bool {
        self.mode != FollowMode::Off && !self.paused
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::{Location, Status};

    fn read(log: &mut ActivityLog, t: TurnId, at: u64, p: &str) {
        log.push(t, at, Status::Done, Provenance::Observed, Kind::Read { path: p.into(), lines: Some(0..10), total_lines: 100, bytes: 10, source: None, version: None }, Some(Location { path: p.into(), lines: Some(0..10) }), None);
    }

    fn edit(log: &mut ActivityLog, t: TurnId, at: u64, p: &str) {
        log.push(
            t,
            at,
            Status::Done,
            Provenance::Observed,
            Kind::Edit {
                path: p.into(),
                pieces: vec![crate::host::EditPiece { before: 0..1, after: 0..2, lines_before: 4..5, lines_after: 4..5 }],
                lines_added: 1,
                lines_removed: 1,
                group: Default::default(),
                minimal: true,
                version_before: 0,
                version_after: 1,
                created: false,
                frontier_after: Default::default(),
            },
            None,
            None,
        );
    }

    #[test]
    fn prefers_recent_edits_and_respects_policy() {
        let mut log = ActivityLog::default();
        let t = TurnId(1);
        log.begin_turn(t, 0, 1);
        read(&mut log, t, 100, "/w/a");
        edit(&mut log, t, 200, "/w/b");
        read(&mut log, t, 300, "/w/c");
        let all = |_: &Path| true;
        let r = raw_target(&log, t, &all).unwrap();
        assert_eq!((r.path.as_path(), r.doing), (Path::new("/w/b"), Doing::Writing));
        read(&mut log, t, 5000, "/w/d");
        assert_eq!(raw_target(&log, t, &all).unwrap().path, PathBuf::from("/w/d"));
        read(&mut log, t, 5100, "/etc/shadow");
        let only_w = |p: &Path| p.starts_with("/w");
        assert_eq!(raw_target(&log, t, &only_w).unwrap().path, PathBuf::from("/w/d"));
    }

    #[test]
    fn smoother_debounces_hops() {
        let mut s = FollowSmoother::new(800, 300);
        let mk = |p: &str, doing| FollowTarget { path: p.into(), lines: None, doing, entry: EntryId(1), at_ms: 0, provenance: Provenance::Observed };
        s.update(Some(mk("/a", Doing::Reading)), 0);
        // 30 files in one second: no hop
        for i in 0..30u64 {
            s.update(Some(mk(&format!("/f{i}"), Doing::Reading)), 10 + i * 30);
        }
        assert_eq!(s.current().unwrap().path, PathBuf::from("/a"));
        assert_eq!(s.hops(), 1);
        // a pending hop has one deadline; idle has none
        assert!(s.next_deadline().is_some());
        // a stable target hops after the dwell
        s.update(Some(mk("/b", Doing::Reading)), 1000);
        s.update(Some(mk("/b", Doing::Reading)), 1900);
        assert_eq!(s.current().unwrap().path, PathBuf::from("/b"));
        assert!(s.next_deadline().is_none());
        // an edit preempts a read after the minimum show time
        s.update(Some(mk("/c", Doing::Writing)), 2300);
        assert_eq!(s.current().unwrap().path, PathBuf::from("/c"));
        let mut f = FollowState { mode: FollowMode::Side, paused: false };
        assert!(f.should_follow());
        f.user_interacted();
        assert!(!f.should_follow());
        f.resume();
        assert!(f.should_follow());
    }
}

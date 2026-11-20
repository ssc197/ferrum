//! Presence and coverage per file: being read / written now, read / edited this turn,
//! counts and line ranges (enough for Explorer and tab badges, an agent cursor in
//! editors, and gutter marks for regions read versus written).
//!
//! Line ranges are 0-based, half-open, in the document's CURRENT coordinates as far as
//! the log knows them: ranges read or written earlier are shifted through the agent's
//! later edits of the same file ([`LineMap`]). Edits by others are not in the log; for
//! exact current ranges of the agent's text use the op log (`ranges_of_group`).

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::PathBuf;

use crate::activity::{ActivityLog, EntryId, Kind, Provenance, Status, TurnId};
use crate::host::EditPiece;
use crate::protocol::ToolKind;

/// Line ranges kept in step with later edits.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineMap {
    pub ranges: Vec<Range<u32>>,
}

impl LineMap {
    pub fn add(&mut self, r: Range<u32>) {
        if r.end > r.start {
            self.ranges.push(r);
            self.normalize();
        }
    }

    /// Shift / clamp through one edit (pieces in the coordinates before it).
    pub fn apply(&mut self, pieces: &[EditPiece]) {
        let mut ps: Vec<&EditPiece> = pieces.iter().collect();
        ps.sort_by_key(|p| std::cmp::Reverse(p.lines_before.start));
        for p in ps {
            let (a, b) = (p.lines_before.start, p.lines_before.end);
            let new_len = p.lines_after.end - p.lines_after.start;
            let delta = new_len as i64 - (b - a) as i64;
            let mut out = Vec::with_capacity(self.ranges.len());
            for r in &self.ranges {
                if r.end <= a {
                    out.push(r.clone());
                } else if r.start >= b {
                    out.push(shift(r.start, delta)..shift(r.end, delta));
                } else if a == b {
                    // an insertion inside the range: the new lines were not read
                    out.push(r.start..a);
                    out.push(a + new_len..shift(r.end, delta));
                } else {
                    // overlaps the replaced lines: keep the parts outside, map the inside to
                    // the replacement
                    if r.start < a {
                        out.push(r.start..a);
                    }
                    if new_len > 0 {
                        out.push(a..a + new_len);
                    }
                    if r.end > b {
                        out.push(shift(b, delta)..shift(r.end, delta));
                    }
                }
            }
            self.ranges = out;
        }
        self.normalize();
    }

    fn normalize(&mut self) {
        self.ranges.retain(|r| r.end > r.start);
        self.ranges.sort_by_key(|r| r.start);
        let mut out: Vec<Range<u32>> = Vec::with_capacity(self.ranges.len());
        for r in self.ranges.drain(..) {
            if let Some(l) = out.last_mut()
                && r.start <= l.end
            {
                l.end = l.end.max(r.end);
                continue;
            }
            out.push(r);
        }
        self.ranges = out;
    }

    /// Lines covered.
    pub fn len(&self) -> u32 {
        self.ranges.iter().map(|r| r.end - r.start).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// Does the union cover `r` (with `slack` lines of tolerance on each side)?
    pub fn covers(&self, r: &Range<u32>, slack: u32) -> bool {
        let r = if r.end > r.start { r.clone() } else { r.start..r.start + 1 };
        self.ranges.iter().any(|x| x.start <= r.start + slack && x.end + slack >= r.end)
    }
}

fn shift(x: u32, d: i64) -> u32 {
    (x as i64 + d).max(0) as u32
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilePresence {
    pub reading_now: bool,
    pub writing_now: bool,
    /// Observed reads (mediated) and claimed ones (agent-reported).
    pub reads: u32,
    pub claimed_reads: u32,
    pub edits: u32,
    pub claimed_edits: u32,
    pub read_lines: LineMap,
    pub claimed_read_lines: LineMap,
    pub written_lines: LineMap,
    pub created: bool,
    pub deleted: bool,
    pub last_entry: Option<EntryId>,
}

/// Presence of every file the agent touched in `turn`.
pub fn presence(log: &ActivityLog, turn: TurnId) -> BTreeMap<PathBuf, FilePresence> {
    let mut out: BTreeMap<PathBuf, FilePresence> = BTreeMap::new();
    for e in log.turn_entries(turn) {
        if e.status == Status::Denied {
            continue;
        }
        let active = e.status.is_active();
        match &e.kind {
            Kind::Read { path, lines, total_lines, .. } => {
                let p = out.entry(path.clone()).or_default();
                p.reads += 1;
                p.read_lines.add(lines.clone().unwrap_or(0..*total_lines));
                p.last_entry = Some(e.id);
            }
            Kind::Edit { path, pieces, created, .. } if e.status != Status::Failed => {
                let p = out.entry(path.clone()).or_default();
                p.edits += 1;
                p.created |= *created;
                p.read_lines.apply(pieces);
                p.claimed_read_lines.apply(pieces);
                p.written_lines.apply(pieces);
                for pc in pieces {
                    p.written_lines.add(pc.lines_after.start..pc.lines_after.end.max(pc.lines_after.start + 1));
                }
                p.last_entry = Some(e.id);
            }
            Kind::Create { path } | Kind::DiskChange { path } => {
                let p = out.entry(path.clone()).or_default();
                if matches!(e.kind, Kind::Create { .. }) {
                    p.created = true;
                } else {
                    p.edits += 1;
                }
                p.last_entry = Some(e.id);
            }
            Kind::Delete { path } => {
                out.entry(path.clone()).or_default().deleted = true;
            }
            Kind::Tool { tool_kind, locations, diffs, .. } if e.provenance == Provenance::Claimed => {
                for l in locations {
                    let p = out.entry(l.path.clone()).or_default();
                    match tool_kind {
                        ToolKind::Read | ToolKind::Search => {
                            p.claimed_reads += 1;
                            if let Some(r) = &l.lines {
                                p.claimed_read_lines.add(r.clone());
                            }
                            p.reading_now |= active;
                        }
                        k if k.writes() => {
                            p.claimed_edits += 1;
                            p.writing_now |= active;
                            p.deleted |= *k == ToolKind::Delete && e.status == Status::Done;
                        }
                        _ => {}
                    }
                    p.last_entry = Some(e.id);
                }
                for (path, _, _) in diffs {
                    if !locations.iter().any(|l| &l.path == path) {
                        let p = out.entry(path.clone()).or_default();
                        p.claimed_edits += 1;
                        p.writing_now |= active;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(lb: Range<u32>, la: Range<u32>) -> EditPiece {
        EditPiece { before: 0..0, after: 0..0, lines_before: lb, lines_after: la }
    }

    #[test]
    fn line_map_shifts_through_edits() {
        let mut m = LineMap::default();
        m.add(10..20);
        m.add(30..40);
        // insert 5 lines at line 0 (before everything)
        m.apply(&[piece(0..0, 0..5)]);
        assert_eq!(m.ranges, vec![15..25, 35..45]);
        // replace lines 20..22 by one line: inside the first range
        m.apply(&[piece(20..22, 20..21)]);
        assert_eq!(m.ranges, vec![15..24, 34..44]);
        // delete lines 40..50
        m.apply(&[piece(40..50, 40..40)]);
        assert_eq!(m.ranges, vec![15..24, 34..40]);
        assert!(m.covers(&(16..18), 0));
        assert!(!m.covers(&(26..27), 0));
        assert!(m.covers(&(26..27), 3));
    }
}

//! Context audit: what the agent READ versus what it EDITED, as deterministic flags with
//! evidence (activity entry ids). Pure function over a finished or running turn. The
//! flags feed the review layer's risk ranking.
//!
//! Observed facts (mediated reads / writes / commands) are preferred; for agents that do
//! their own file access (Claude Code, Codex) the agent's claimed tool calls are used and
//! every flag computed from them says so ([`AuditFlag::claimed`]).

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;

use crate::activity::{ActivityLog, EntryId, Kind, Provenance, Status, TurnId};
use crate::presence::LineMap;
use crate::protocol::ToolKind;

/// Lines of tolerance around read ranges ("edited just next to what it read" is fine).
pub const SLACK_LINES: u32 = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Flag {
    /// Edited an existing file it never read (in this session).
    EditedWithoutRead { path: PathBuf },
    /// Edited lines outside every range it read.
    EditOutsideReadRanges { path: PathBuf, lines: Vec<Range<u32>> },
    /// The file changed (user or anything else) between the agent's read and its edit.
    StaleRead { path: PathBuf, read_version: u64, edit_version: u64, refused: bool },
    /// Read only the first part of a long file, then edited further down.
    PartialReadThenEditBelow { path: PathBuf, read_up_to: u32, total_lines: u32, edit_line: u32 },
    /// A command's output was truncated before the agent got it.
    CommandOutputTruncated { argv: Vec<String> },
    /// A command finished and the agent never fetched its output after it exited.
    CommandOutputIgnored { argv: Vec<String> },
    /// Changed files but ran no test / build / type check after the last change.
    NoVerification { files: u32 },
    /// The user edited the same lines during the turn.
    UserEditedSameLines { path: PathBuf, lines: Vec<Range<u32>> },
    /// The agent reported reading a file but no mediated read happened (agents that use
    /// the client file system only).
    ClaimedReadNotObserved { path: PathBuf, title: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditFlag {
    pub flag: Flag,
    pub evidence: Vec<EntryId>,
    /// Computed from agent-reported (claimed) data, not editor observations.
    pub claimed: bool,
}

/// Inputs that are not in the log.
#[derive(Clone, Debug, Default)]
pub struct AuditInput {
    /// The agent uses the client file system (then claimed-but-unobserved reads are
    /// suspicious; otherwise they are the only data).
    pub client_fs_agent: bool,
    /// Lines (current coordinates) the user changed during the turn that overlap or touch
    /// the agent's changes, per file (from the op log: see [`user_overlaps`]).
    pub user_overlaps: Vec<(PathBuf, Vec<Range<u32>>)>,
}

#[derive(Default)]
struct FileState {
    read: LineMap,
    whole: bool,
    read_up_to: u32,
    known_version: Option<u64>,
    last_read: Option<EntryId>,
    reads: Vec<EntryId>,
}

/// Audit one turn (reads from earlier turns of the session count as context).
pub fn audit(log: &ActivityLog, turn: TurnId, input: &AuditInput) -> Vec<AuditFlag> {
    let mut out = Vec::new();
    let mut files: HashMap<PathBuf, FileState> = HashMap::new();
    let mut edited: Vec<PathBuf> = Vec::new();
    let mut last_change_id: Option<EntryId> = None;
    let mut checked_after_change = false;
    let mut any_change = false;
    let mut claimed_changes = false;
    for e in log.entries() {
        let in_turn = e.turn == turn;
        if e.turn > turn {
            break;
        }
        match &e.kind {
            Kind::Read { path, lines, total_lines, version, .. } if e.status == Status::Done => {
                let f = files.entry(path.clone()).or_default();
                match lines {
                    None => {
                        f.whole = true;
                        f.read.add(0..*total_lines);
                    }
                    Some(r) => {
                        if r.start == 0 && r.end >= *total_lines {
                            f.whole = true;
                        }
                        f.read_up_to = f.read_up_to.max(r.end);
                        f.read.add(r.clone());
                    }
                }
                if version.is_some() {
                    f.known_version = *version;
                }
                f.last_read = Some(e.id);
                f.reads.push(e.id);
            }
            Kind::Tool { tool_kind: ToolKind::Read, locations, title, .. } if e.provenance == Provenance::Claimed => {
                if input.client_fs_agent {
                    if in_turn && e.status == Status::Done && e.confirmed_by.is_empty() {
                        for l in locations {
                            out.push(AuditFlag {
                                flag: Flag::ClaimedReadNotObserved { path: l.path.clone(), title: title.clone() },
                                evidence: vec![e.id],
                                claimed: true,
                            });
                        }
                    }
                } else {
                    for l in locations {
                        let f = files.entry(l.path.clone()).or_default();
                        match &l.lines {
                            Some(r) => f.read.add(r.clone()),
                            None => f.whole = true,
                        }
                        f.reads.push(e.id);
                    }
                }
            }
            Kind::Edit { path, pieces, version_before, created, .. } => {
                let f = files.entry(path.clone()).or_default();
                if e.status == Status::Failed {
                    // refused by the runtime as stale
                    if in_turn {
                        out.push(AuditFlag {
                            flag: Flag::StaleRead { path: path.clone(), read_version: *version_before, edit_version: e.kind_version_after(), refused: true },
                            evidence: f.last_read.into_iter().chain([e.id]).collect(),
                            claimed: false,
                        });
                    }
                    continue;
                }
                if in_turn {
                    any_change = true;
                    if !edited.contains(path) {
                        edited.push(path.clone());
                    }
                    last_change_id = Some(e.id);
                    checked_after_change = false;
                    if f.reads.is_empty() && !*created {
                        out.push(AuditFlag { flag: Flag::EditedWithoutRead { path: path.clone() }, evidence: vec![e.id], claimed: false });
                    } else if !f.reads.is_empty() {
                        if let Some(k) = f.known_version
                            && k != *version_before
                        {
                            out.push(AuditFlag {
                                flag: Flag::StaleRead { path: path.clone(), read_version: k, edit_version: *version_before, refused: false },
                                evidence: f.last_read.into_iter().chain([e.id]).collect(),
                                claimed: false,
                            });
                        }
                        if !f.whole {
                            let outside: Vec<Range<u32>> =
                                pieces.iter().map(|p| p.lines_before.clone()).filter(|r| !f.read.covers(r, SLACK_LINES)).collect();
                            if !outside.is_empty() {
                                let below = outside.iter().map(|r| r.start).filter(|&s| s >= f.read_up_to).min();
                                if let Some(line) = below
                                    && f.read.ranges.first().is_some_and(|r| r.start == 0)
                                {
                                    let total = log.read_coverage(path).iter().map(|s| s.total_lines).max().unwrap_or(0);
                                    out.push(AuditFlag {
                                        flag: Flag::PartialReadThenEditBelow { path: path.clone(), read_up_to: f.read_up_to, total_lines: total, edit_line: line },
                                        evidence: f.reads.iter().copied().chain([e.id]).collect(),
                                        claimed: false,
                                    });
                                }
                                out.push(AuditFlag {
                                    flag: Flag::EditOutsideReadRanges { path: path.clone(), lines: outside },
                                    evidence: f.reads.iter().copied().chain([e.id]).collect(),
                                    claimed: false,
                                });
                            }
                        }
                    }
                }
                // the agent's own edit: shift what it read, and it now knows the new version
                f.read.apply(pieces);
                f.known_version = Some(e.kind_version_after());
                if *created {
                    f.whole = true;
                    f.reads.push(e.id);
                }
            }
            Kind::Tool { tool_kind, locations, diffs, command, .. } if e.provenance == Provenance::Claimed && in_turn => {
                if tool_kind.writes() && e.status != Status::Failed && e.status != Status::Denied {
                    any_change = true;
                    claimed_changes = true;
                    last_change_id = Some(e.id);
                    checked_after_change = false;
                    let paths: Vec<PathBuf> = locations.iter().map(|l| l.path.clone()).chain(diffs.iter().map(|d| d.0.clone())).collect();
                    for p in paths {
                        if !edited.contains(&p) {
                            edited.push(p.clone());
                        }
                        let f = files.entry(p.clone()).or_default();
                        if f.reads.is_empty() && !input.client_fs_agent {
                            out.push(AuditFlag { flag: Flag::EditedWithoutRead { path: p }, evidence: vec![e.id], claimed: true });
                        }
                    }
                }
                if *tool_kind == ToolKind::Execute
                    && let Some(c) = command
                {
                    let argv: Vec<String> = c.split_whitespace().map(str::to_string).collect();
                    if crate::runtime::is_check_command(&argv) {
                        checked_after_change = true;
                    }
                }
            }
            Kind::Command { argv, truncated, output_fetches, fetched_after_exit, is_check, exit, .. } if in_turn => {
                if e.status == Status::Denied {
                    continue;
                }
                if *is_check && exit.is_some() {
                    checked_after_change = true;
                }
                if *truncated {
                    out.push(AuditFlag { flag: Flag::CommandOutputTruncated { argv: argv.clone() }, evidence: vec![e.id], claimed: false });
                }
                if exit.is_some() && (*output_fetches == 0 || !*fetched_after_exit) {
                    out.push(AuditFlag { flag: Flag::CommandOutputIgnored { argv: argv.clone() }, evidence: vec![e.id], claimed: false });
                }
            }
            Kind::DiskChange { path } if in_turn => {
                any_change = true;
                if !edited.contains(path) {
                    edited.push(path.clone());
                }
                last_change_id = Some(e.id);
                checked_after_change = false;
            }
            _ => {}
        }
    }
    if any_change && !checked_after_change {
        out.push(AuditFlag { flag: Flag::NoVerification { files: edited.len() as u32 }, evidence: last_change_id.into_iter().collect(), claimed: claimed_changes });
    }
    for (path, lines) in &input.user_overlaps {
        if !lines.is_empty() {
            let ev = log
                .turn_entries(turn)
                .filter(|e| matches!(&e.kind, Kind::Edit { path: p, .. } if p == path))
                .map(|e| e.id)
                .collect();
            out.push(AuditFlag { flag: Flag::UserEditedSameLines { path: path.clone(), lines: lines.clone() }, evidence: ev, claimed: false });
        }
    }
    out
}

impl crate::activity::Entry {
    fn kind_version_after(&self) -> u64 {
        match &self.kind {
            Kind::Edit { version_after, .. } => *version_after,
            _ => 0,
        }
    }
}

/// Lines (0-based, current coordinates) where text the user typed during
/// `[start_ms, end_ms]` overlaps or touches text of the agent's `group` in `buf` (from
/// the attribution map: deletions by the user leave no attribution and are not seen;
/// this is "detected", not proof of absence).
pub fn user_overlaps(buf: &ferrum_text::Buffer, group: ferrum_text::oplog::GroupId, start_ms: u64, end_ms: u64) -> Vec<Range<u32>> {
    use ferrum_text::oplog::{AttrSource, Author};
    let agent_lines: Vec<Range<u32>> = buf.ranges_of_group(group).iter().map(|r| byte_lines(buf, r)).collect();
    if agent_lines.is_empty() {
        return Vec::new();
    }
    let mut out = LineMap::default();
    for (r, a) in buf.attribution_runs(0..buf.len_bytes()) {
        if let AttrSource::Op { author: Author::Human, time_ms, .. } = a
            && time_ms >= start_ms
            && time_ms <= end_ms
        {
            let l = byte_lines(buf, &r);
            if agent_lines.iter().any(|g| l.start <= g.end && g.start <= l.end) {
                out.add(l);
            }
        }
    }
    out.ranges
}

fn byte_lines(buf: &ferrum_text::Buffer, r: &Range<usize>) -> Range<u32> {
    let a = buf.row_of(r.start);
    let b = if r.end > r.start { buf.row_of(r.end - 1) + 1 } else { a + 1 };
    a..b
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::Location;
    use crate::host::EditPiece;

    fn read(log: &mut ActivityLog, t: TurnId, p: &str, lines: Option<Range<u32>>, total: u32, version: u64) -> EntryId {
        log.push(t, 1, Status::Done, Provenance::Observed, Kind::Read { path: p.into(), lines: lines.clone(), total_lines: total, bytes: 1, source: None, version: Some(version) }, Some(Location { path: p.into(), lines }), None)
    }

    fn edit(log: &mut ActivityLog, t: TurnId, p: &str, lines: Range<u32>, vb: u64, created: bool) -> EntryId {
        log.push(
            t,
            2,
            Status::Done,
            Provenance::Observed,
            Kind::Edit {
                path: p.into(),
                pieces: vec![EditPiece { before: 0..1, after: 0..1, lines_before: lines.clone(), lines_after: lines }],
                lines_added: 1,
                lines_removed: 1,
                group: Default::default(),
                minimal: true,
                version_before: vb,
                version_after: vb + 1,
                created,
                frontier_after: Default::default(),
            },
            None,
            None,
        )
    }

    fn kinds(f: &[AuditFlag]) -> Vec<&'static str> {
        f.iter()
            .map(|f| match f.flag {
                Flag::EditedWithoutRead { .. } => "without-read",
                Flag::EditOutsideReadRanges { .. } => "outside",
                Flag::StaleRead { .. } => "stale",
                Flag::PartialReadThenEditBelow { .. } => "partial",
                Flag::CommandOutputTruncated { .. } => "truncated",
                Flag::CommandOutputIgnored { .. } => "ignored",
                Flag::NoVerification { .. } => "no-verification",
                Flag::UserEditedSameLines { .. } => "user",
                Flag::ClaimedReadNotObserved { .. } => "claimed-not-observed",
            })
            .collect()
    }

    #[test]
    fn flags_with_evidence() {
        let t = TurnId(1);
        // edited without read
        let mut log = ActivityLog::default();
        log.begin_turn(t, 0, 1);
        let e = edit(&mut log, t, "/w/a", 3..4, 0, false);
        let f = audit(&log, t, &AuditInput::default());
        assert_eq!(kinds(&f), vec!["without-read", "no-verification"]);
        assert_eq!(f[0].evidence, vec![e]);
        // created files need no read
        let mut log = ActivityLog::default();
        log.begin_turn(t, 0, 1);
        edit(&mut log, t, "/w/new", 0..1, 0, true);
        assert_eq!(kinds(&audit(&log, t, &AuditInput::default())), vec!["no-verification"]);
        // partial read, then an edit further down; stale read
        let mut log = ActivityLog::default();
        log.begin_turn(t, 0, 1);
        let r = read(&mut log, t, "/w/a", Some(0..50), 500, 4);
        let e = edit(&mut log, t, "/w/a", 300..301, 6, false);
        let f = audit(&log, t, &AuditInput::default());
        assert_eq!(kinds(&f), vec!["stale", "partial", "outside", "no-verification"]);
        assert_eq!(f[0].evidence, vec![r, e]);
        assert_eq!(f[1].flag, Flag::PartialReadThenEditBelow { path: "/w/a".into(), read_up_to: 50, total_lines: 500, edit_line: 300 });
        // reading the right place and verifying: clean
        let mut log = ActivityLog::default();
        log.begin_turn(t, 0, 1);
        read(&mut log, t, "/w/a", Some(290..320), 500, 4);
        edit(&mut log, t, "/w/a", 300..301, 4, false);
        log.push(
            t,
            3,
            Status::Done,
            Provenance::Observed,
            Kind::Command {
                argv: vec!["/usr/bin/cargo".into(), "test".into()],
                cwd: "/w".into(),
                approval: None,
                exit: Some(Default::default()),
                started_ms: 3,
                duration_ms: Some(1),
                output_bytes: 10,
                truncated: true,
                output_fetches: 0,
                fetched_after_exit: false,
                is_check: true,
            },
            None,
            None,
        );
        assert_eq!(kinds(&audit(&log, t, &AuditInput::default())), vec!["truncated", "ignored"]);
        // user overlaps come from the op log
        let overlap: Vec<Range<u32>> = std::iter::once(300..301).collect();
        let input = AuditInput { user_overlaps: vec![("/w/a".into(), overlap)], ..Default::default() };
        assert!(kinds(&audit(&log, t, &input)).contains(&"user"));
    }
}

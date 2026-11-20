//! Catch-up summary: deterministic counts since the user last looked (per turn, or since
//! a timestamp). No model call.

use std::collections::BTreeSet;
use std::path::PathBuf;

use crate::activity::{ActivityLog, Entry, Kind, Provenance, Status, TurnId};
use crate::audit::AuditFlag;
use crate::protocol::ToolKind;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Catchup {
    pub turns: u32,
    pub files_read: u32,
    pub files_edited: u32,
    pub files_created: u32,
    pub files_deleted: u32,
    pub commands_run: u32,
    pub commands_failed: u32,
    pub permissions_asked: u32,
    pub permissions_denied: u32,
    pub flags: u32,
    /// Of the counts above, how many come only from the agent's own reports.
    pub claimed_only: u32,
}

fn add(c: &mut Catchup, sets: &mut [BTreeSet<PathBuf>; 4], turns: &mut BTreeSet<TurnId>, e: &Entry) {
    turns.insert(e.turn);
    let claimed = e.provenance == Provenance::Claimed;
    match &e.kind {
        Kind::Read { path, .. } if e.status == Status::Done => {
            sets[0].insert(path.clone());
        }
        Kind::Coalesced { what: "read", sample, .. } => sets[0].extend(sample.iter().cloned()),
        Kind::Edit { path, created, pieces, .. } if e.status == Status::Done && !pieces.is_empty() => {
            sets[1].insert(path.clone());
            if *created {
                sets[2].insert(path.clone());
            }
        }
        Kind::Create { path } if e.status == Status::Done => {
            sets[2].insert(path.clone());
        }
        Kind::Delete { path } => {
            sets[3].insert(path.clone());
        }
        Kind::DiskChange { path } => {
            sets[1].insert(path.clone());
        }
        Kind::Command { .. } if e.status != Status::Denied => {
            c.commands_run += 1;
            if e.status == Status::Failed {
                c.commands_failed += 1;
            }
        }
        Kind::Tool { tool_kind, locations, .. } if claimed && e.status != Status::Denied => {
            let before = sets.iter().map(BTreeSet::len).sum::<usize>();
            match tool_kind {
                ToolKind::Read => sets[0].extend(locations.iter().map(|l| l.path.clone())),
                ToolKind::Edit | ToolKind::Move => sets[1].extend(locations.iter().map(|l| l.path.clone())),
                ToolKind::Delete => sets[3].extend(locations.iter().map(|l| l.path.clone())),
                ToolKind::Execute => {
                    if e.confirmed_by.is_empty() {
                        c.commands_run += 1;
                        c.claimed_only += 1;
                        if e.status == Status::Failed {
                            c.commands_failed += 1;
                        }
                    }
                }
                _ => {}
            }
            let after = sets.iter().map(BTreeSet::len).sum::<usize>();
            c.claimed_only += (after - before) as u32;
        }
        Kind::Permission { allowed, .. } => {
            c.permissions_asked += 1;
            if *allowed == Some(false) || e.status == Status::Denied {
                c.permissions_denied += 1;
            }
        }
        _ => {}
    }
}

fn finish(mut c: Catchup, sets: [BTreeSet<PathBuf>; 4], turns: BTreeSet<TurnId>, flags: &[AuditFlag]) -> Catchup {
    c.files_read = sets[0].len() as u32;
    c.files_edited = sets[1].len() as u32;
    c.files_created = sets[2].len() as u32;
    c.files_deleted = sets[3].len() as u32;
    c.turns = turns.into_iter().filter(|t| t.0 != 0).count() as u32;
    c.flags = flags.len() as u32;
    c
}

/// Everything after `since_ms` (wall clock).
pub fn since(log: &ActivityLog, since_ms: u64, flags: &[AuditFlag]) -> Catchup {
    let mut c = Catchup::default();
    let mut sets: [BTreeSet<PathBuf>; 4] = Default::default();
    let mut turns = BTreeSet::new();
    for e in log.entries().iter().filter(|e| e.at_ms > since_ms) {
        add(&mut c, &mut sets, &mut turns, e);
    }
    finish(c, sets, turns, flags)
}

/// One turn.
pub fn for_turn(log: &ActivityLog, turn: TurnId, flags: &[AuditFlag]) -> Catchup {
    let mut c = Catchup::default();
    let mut sets: [BTreeSet<PathBuf>; 4] = Default::default();
    let mut turns = BTreeSet::new();
    for e in log.turn_entries(turn) {
        add(&mut c, &mut sets, &mut turns, e);
    }
    finish(c, sets, turns, flags)
}

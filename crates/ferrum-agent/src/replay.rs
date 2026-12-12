//! Replay a turn step by step: for step k, the activity entry plus each touched file's
//! state at that point, rebuilt from the op log (`Buffer::version_at` of the sealed,
//! committed frontier the Host captured when the edit landed: O(1) to capture, O(later
//! ops) to rebuild). When history is no longer in memory (undo budget, compaction) or the
//! document is closed, the step says "not available": never a wrong text.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ferrum_text::Buffer;
use ferrum_text::oplog::{Frontier, LogError};

use crate::activity::{ActivityLog, Entry, Kind, TurnId};
use crate::runtime::TurnFile;

/// Find the buffer of an open document.
pub trait DocLookup {
    fn buffer(&self, path: &Path) -> Option<&Buffer>;
}

/// A file's text at a step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocAt {
    Text(String),
    NotAvailable(&'static str),
}

/// The steps of one turn.
pub struct Replay<'a> {
    steps: Vec<&'a Entry>,
    files: &'a BTreeMap<PathBuf, TurnFile>,
}

impl<'a> Replay<'a> {
    /// `files`: the turn's [`TurnFile`]s (frontier before the first edit of each file).
    pub fn new(log: &'a ActivityLog, turn: TurnId, files: &'a BTreeMap<PathBuf, TurnFile>) -> Replay<'a> {
        Replay { steps: log.turn_entries(turn).collect(), files }
    }

    pub fn len(&self) -> usize {
        self.steps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    pub fn entry(&self, k: usize) -> Option<&'a Entry> {
        self.steps.get(k).copied()
    }

    /// Indices of the steps that changed `path` (observed edits).
    pub fn edit_steps(&self, path: &Path) -> Vec<usize> {
        self.steps.iter().enumerate().filter(|(_, e)| matches!(&e.kind, Kind::Edit { path: p, pieces, .. } if p == path && !pieces.is_empty())).map(|(i, _)| i).collect()
    }

    /// The frontier of `path` right after step `k`: the newest observed edit of it at or
    /// before `k`, else the frontier before the turn's first edit of it.
    pub fn frontier_at(&self, k: usize, path: &Path) -> Option<Frontier> {
        for e in self.steps[..(k + 1).min(self.steps.len())].iter().rev() {
            if let Kind::Edit { path: p, frontier_after, pieces, .. } = &e.kind
                && p == path
                && !pieces.is_empty()
            {
                return Some(frontier_after.clone());
            }
        }
        self.files.get(path).map(|f| f.frontier_before.clone())
    }

    /// The text of `path` right after step `k`.
    pub fn text_at(&self, k: usize, path: &Path, docs: &dyn DocLookup) -> DocAt {
        let Some(f) = self.frontier_at(k, path) else { return DocAt::NotAvailable("the agent did not change this file in this run") };
        let Some(buf) = docs.buffer(path) else { return DocAt::NotAvailable("the document is closed") };
        if self.files.get(path).is_some_and(|tf| tf.created) && f == self.files[path].frontier_before && f.is_empty() {
            return DocAt::Text(String::new());
        }
        match buf.version_at(&f) {
            Ok(rope) => DocAt::Text(rope.to_string()),
            Err(LogError::Evicted) => DocAt::NotAvailable("this part of the history is no longer in memory"),
            Err(_) => DocAt::NotAvailable("this state is not in the document's history"),
        }
    }
}

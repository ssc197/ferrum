//! Changes that did not come from a chat turn in this window — a routine's run, a Codex
//! Cloud task applied here — in the normal Review (`agent::review`), named by their origin
//! ("Routine “Nightly triage” · run Fri 27 Nov 09:00", "Codex Cloud task task_e_1"): the
//! same risk ordering, facts and hunks (`ferrum_agent::review`) from the text before and
//! after that the run kept, Mark Reviewed per hunk, Open, Open Diff and Revert File (only
//! while the file still has the text the run left: never over a later edit).

use std::path::PathBuf;
use std::sync::Arc;

use ferrum_agent::review::{self as rv, FileChange, ReviewInput, TurnReview};
use ferrum_agent::routines::store::FileContent;
use ferrum_gfx::Cx;

use crate::notify::Level;
use crate::workbench::Workbench;

#[derive(Clone)]
pub struct External {
    pub origin: String,
    pub root: PathBuf,
    pub files: Vec<FileContent>,
    pub review: Arc<TurnReview>,
    /// Files listed without content (not text, too large, ...).
    pub omitted: Vec<(String, String)>,
}

pub fn show_external(wb: &mut Workbench, cx: &mut Cx, origin: String, root: PathBuf, files: Vec<FileContent>) {
    let changes: Vec<FileChange> = files
        .iter()
        .filter(|f| f.omitted.is_none())
        .map(|f| FileChange { path: root.join(&f.path), rel: f.path.clone(), before: f.before.clone(), after: f.after.clone(), others_edited: false, binary: false, outside_workspace: false })
        .collect();
    let review = rv::review(&ReviewInput { files: changes, sensitive: wb.agent.settings.sensitive(), ..Default::default() });
    let omitted = files.iter().filter_map(|f| f.omitted.clone().map(|o| (f.path.clone(), o))).collect();
    wb.agent.review.external = Some(External { origin, root, files, review: Arc::new(review), omitted });
    wb.agent.review.last_action = None;
    crate::agent::review::show(wb, cx);
}

/// Review the changes of one routine run.
pub fn show_run(wb: &mut Workbench, cx: &mut Cx, id: &str, run: &str) {
    let Some(r) = super::get(wb, id) else { return };
    let files = super::store().changes(id, run);
    let when = wb.agent.custom.routines.runs.get(id).and_then(|v| v.iter().find(|x| x.id == run)).map(|x| wb.agent.custom.routines.zone.to_local(x.started_ms / 1000).short()).unwrap_or_default();
    if files.is_empty() {
        wb.notify(Level::Info, &format!("This run of \u{201c}{}\u{201d} changed no file Ferrum kept for Review.", r.name));
        return;
    }
    show_external(wb, cx, format!("Routine \u{201c}{}\u{201d} \u{00b7} run {when}", r.name), PathBuf::from(&r.folder), files);
}

fn file<'a>(x: &'a External, rel: &str) -> Option<&'a FileContent> {
    x.files.iter().find(|f| f.path == rel)
}

/// The run's change of one file in a diff view.
pub fn open_diff(wb: &mut Workbench, cx: &mut Cx, rel: &str) {
    let Some(x) = wb.agent.review.external.clone() else { return };
    let Some(f) = file(&x, rel) else { return };
    let name = std::path::Path::new(rel).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| rel.to_string());
    crate::scm::diffdoc::open_titled(wb, cx, &format!("external:{}:{rel}", x.origin), &format!("{name} ({})", x.origin), &name, f.before.as_deref().unwrap_or(""), f.after.as_deref().unwrap_or(""));
}

/// Put the text before back, if the file still has the text the run left.
pub fn revert(wb: &mut Workbench, rel: &str) {
    let Some(x) = wb.agent.review.external.clone() else { return };
    let Some(f) = file(&x, rel) else { return };
    let path = x.root.join(rel);
    let now = std::fs::read_to_string(&path).ok();
    if now != f.after {
        wb.agent.review.last_action = Some(format!("{rel} changed since {}: not reverted (Ferrum never writes over a later change).", x.origin));
        return;
    }
    let r = match &f.before {
        Some(b) => std::fs::write(&path, b),
        None => std::fs::remove_file(&path),
    };
    wb.agent.review.last_action = Some(match r {
        Ok(()) => format!("Reverted {rel} to its text before {}.", x.origin),
        Err(e) => format!("{rel} could not be reverted: {e}"),
    });
}

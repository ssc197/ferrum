//! `@` in Agent Mode: there is no finder, so the pick lists the
//! matcher on a short-lived thread `ferrum-agent-attach` per query (a newer query
//! supersedes; the results arrive through the waker), top 400. While the tracker's first
//! walk runs the pick says "Listing files...".

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{Attachment, ChatView};
use crate::quick_input::{QuickItem, QuickMode};
use crate::workbench::Workbench;

const TOP: usize = 400;
pub const LISTING: &str = "Listing files...";

/// Results of query `gen`: (gen, query, paths).
type Slot = Arc<Mutex<Option<(u64, String, Vec<PathBuf>)>>>;

#[derive(Default)]
pub struct AtSearch {
    /// The pick is open.
    active: bool,
    generation: Arc<AtomicU64>,
    query: Option<String>,
    slot: Slot,
    pub searches: u64,
    pub results: usize,
    pub listing: bool,
    pub source: Option<&'static str>,
}

/// Open the `@` pick over the tracker's files. False when the folder has no local tracker
/// (a remote folder: the caller keeps the IDE's pick).
pub fn open(wb: &mut Workbench) -> bool {
    if super::super::guard::attach_source(wb).is_none() {
        return false;
    }
    wb.agent.at.active = true;
    wb.agent.at.query = None;
    wb.agent.at.source = Some("tracker");
    crate::quick_input::open_pick(wb, "Attach a file to the chat", Vec::new(), |wb, cx, it| {
        wb.agent.at.active = false;
        let p = PathBuf::from(&it.id);
        let label = it.label.clone();
        crate::workbench::views::with_aux_of::<ChatView, _>(wb, super::VIEW_ID, |v, _| {
            if !v.attachments.iter().any(|a| a.path == p && a.lines.is_none()) {
                v.attachments.push(Attachment { label, path: p, ..Default::default() });
            }
        });
        crate::agent::open_chat(wb, cx);
    });
    if let Some(q) = wb.quick.as_mut() {
        q.message = LISTING.into();
        q.hooks.on_change = Some(std::rc::Rc::new(|wb: &mut Workbench, text: &str| search(wb, text)));
        q.hooks.on_cancel = Some(std::rc::Rc::new(|wb: &mut Workbench| wb.agent.at.active = false));
    }
    search(wb, "");
    true
}

/// A query: a thread matches the snapshot's files (a newer query supersedes it).
fn search(wb: &mut Workbench, text: &str) {
    if crate::features::refused(wb, crate::features::Feature::Agents, "search") {
        return;
    }
    let q = text.trim().to_string();
    if !wb.agent.at.active || wb.agent.at.query.as_deref() == Some(q.as_str()) {
        return;
    }
    let Some((tracker, recent)) = super::super::guard::attach_source(wb) else { return };
    let root = crate::agent::root(wb);
    let st = &mut wb.agent.at;
    st.query = Some(q.clone());
    st.searches += 1;
    let generation = st.generation.fetch_add(1, Ordering::AcqRel) + 1;
    let latest = st.generation.clone();
    let slot = st.slot.clone();
    let waker = wb.waker.clone();
    let _ = std::thread::Builder::new().name("ferrum-agent-attach".into()).spawn(move || {
        // the last complete snapshot; else the tracker's own (its first walk, waited for here)
        let snap = recent.lock().unwrap_or_else(|e| e.into_inner()).clone().map(|(m, _)| ferrum_agent::manifest::Paths(m));
        let paths = snap.or_else(|| {
            let mut t = tracker.lock().unwrap_or_else(|e| e.into_inner());
            if t.paths().is_none() {
                let _ = t.snapshot();
            }
            t.paths()
        });
        if latest.load(Ordering::Acquire) != generation {
            return;
        }
        let mut scored: Vec<(i32, usize, PathBuf)> = Vec::new();
        if let Some(paths) = paths {
            for p in paths.files() {
                let name = p.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
                let score = if q.is_empty() { Some(0) } else { crate::fuzzy::fuzzy_match(&q, &name).map(|(s, _)| s) };
                if let Some(s) = score {
                    let depth = root.as_ref().and_then(|r| p.strip_prefix(r).ok()).map_or(usize::MAX, |r| r.components().count());
                    scored.push((s, depth, p.to_path_buf()));
                }
            }
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        scored.truncate(TOP);
        if latest.load(Ordering::Acquire) != generation {
            return;
        }
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some((generation, q, scored.into_iter().map(|x| x.2).collect()));
        waker();
    });
}

/// On wakes: the results of the newest query replace the pick's items.
pub fn poll(wb: &mut Workbench) {
    let Some((generation, q, paths)) = wb.agent.at.slot.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    if !wb.agent.at.active || generation != wb.agent.at.generation.load(Ordering::Acquire) {
        return;
    }
    let root = crate::agent::hostfs::root_display(wb);
    let items: Vec<QuickItem> = paths
        .iter()
        .map(|p| QuickItem {
            label: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            description: p.parent().and_then(|d| root.as_deref().and_then(|r| d.strip_prefix(r).ok())).map(|r| r.to_string_lossy().into_owned()).unwrap_or_default(),
            id: p.display().to_string(),
            ..Default::default()
        })
        .collect();
    wb.agent.at.results = items.len();
    wb.agent.at.listing = false;
    let Some(qi) = wb.quick.as_mut() else { return };
    let QuickMode::Pick { items: cur, .. } = &mut qi.mode else { return };
    *cur = items;
    qi.message.clear();
    qi.computed_for = None;
    let _ = q;
    crate::quick_input::refresh(wb);
}

/// dump-state `/agent/attach`.
pub fn dump(wb: &Workbench) -> Value {
    let a = &wb.agent.at;
    json!({
        "source": a.source,
        "active": a.active,
        "query": a.query,
        "searches": a.searches,
        "results": a.results,
    })
}
/// Test entry (`workbench.test.featureEntry`): the `@` file search, called directly.
pub(crate) fn entry_probe(wb: &mut Workbench) {
    search(wb, "x");
}

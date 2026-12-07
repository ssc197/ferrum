//! `@` in the chat (both modes), like Claude Code and Cursor: it lists the project's files AND
//! folders, narrowed as you type (fuzzy match on the name, else on the path), top 400. The list
//! comes from a bounded walk of the folder on a short-lived thread `ferrum-agent-attach` (the
//! file finder's own ignore-aware walker: `.gitignore` files are honoured, Git is never run, so
//! a folder Git refuses lists like any other); the walk is made once per open of the pick and a
//! newer query supersedes an older one (the results arrive through the waker). While the walk
//! runs the pick says "Still indexing...", an empty answer says why ("No files found in this
//! folder" / "No matching files"). A folder is attached as a folder reference (`@path`).
//! A remote folder has no local walk: the caller keeps the server's pick (`agent_mode::attach`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::ChatView;
use crate::quick_input::{QuickItem, QuickMode};
use crate::workbench::Workbench;

const TOP: usize = 400;
/// Entries the walk keeps (a large repository: the rest is not listed; names still match).
const MAX_ENTRIES: usize = 200_000;
const WALK_BUDGET: Duration = Duration::from_secs(20);
pub const LISTING: &str = "Still indexing...";
pub const NO_FILES: &str = "No files found in this folder";
pub const NO_MATCH: &str = "No matching files";

/// One listed path.
#[derive(Clone)]
struct Hit {
    path: PathBuf,
    dir: bool,
}

/// Results of query `gen`: (gen, query, hits, the walk stopped early).
type Slot = Arc<Mutex<Option<(u64, String, Vec<Hit>, bool)>>>;
type Index = Arc<Mutex<Option<Arc<ferrum_workspace::finder::Tree>>>>;

#[derive(Default)]
pub struct AtSearch {
    /// The pick is open.
    active: bool,
    /// The `@` the user typed is still in the input (a pick takes it out; Esc leaves it).
    pub typed: bool,
    generation: Arc<AtomicU64>,
    query: Option<String>,
    slot: Slot,
    index: Index,
    pub searches: u64,
    pub results: usize,
    pub folders: usize,
    pub truncated: bool,
    pub listing: bool,
    pub source: Option<&'static str>,
    /// The popup at the chat input shows the results (not the centred pick).
    popup: bool,
    /// The popup's rows, what to say when there are none, and the selected row.
    pub items: Vec<QuickItem>,
    pub message: String,
    pub selected: usize,
}

/// Open the `@` pick over the folder's files and folders. False when the window has no local
/// folder (none, or a remote one: the caller keeps its own pick).
pub fn open(wb: &mut Workbench) -> bool {
    if crate::agent::hostfs::folder_is_remote(wb) || crate::agent::root(wb).is_none() {
        return false;
    }
    let st = &mut wb.agent.at;
    st.active = true;
    st.popup = false;
    st.query = None;
    st.listing = true;
    st.index = Arc::default();
    st.source = Some("walk");
    crate::quick_input::open_pick(wb, "Attach a file or folder to the chat", Vec::new(), |wb, cx, it| {
        wb.agent.at.active = false;
        let typed = std::mem::take(&mut wb.agent.at.typed);
        let p = PathBuf::from(&it.id);
        crate::workbench::views::with_aux_of::<ChatView, _>(wb, super::VIEW_ID, |v, wb| {
            if typed {
                v.take_typed_at();
            }
            // the rules of a drop: secrets are refused (with the reason), a folder is a reference
            v.attach_paths(wb, &[p]);
        });
        crate::agent::open_chat(wb, cx);
    });
    if let Some(q) = wb.quick.as_mut() {
        q.message = LISTING.into();
        q.hooks.on_change = Some(std::rc::Rc::new(|wb: &mut Workbench, text: &str| search(wb, text)));
        q.hooks.on_cancel = Some(std::rc::Rc::new(|wb: &mut Workbench| {
            wb.agent.at.active = false;
            // Esc: the `@` stays as typed text
            wb.agent.at.typed = false;
        }));
    }
    search(wb, "");
    true
}

/// Open the `@` popup at the chat input: the same walk and matcher as the pick, the results
/// go to the popup's rows. False when the window has no local folder.
pub fn open_popup(wb: &mut Workbench) -> bool {
    if crate::agent::hostfs::folder_is_remote(wb) || crate::agent::root(wb).is_none() {
        return false;
    }
    let st = &mut wb.agent.at;
    st.active = true;
    st.popup = true;
    st.query = None;
    st.listing = true;
    st.index = Arc::default();
    st.source = Some("walk");
    st.items.clear();
    st.selected = 0;
    st.message = LISTING.into();
    search(wb, "");
    true
}

/// The popup's query changed (the text between the `@` and the caret).
pub fn query_popup(wb: &mut Workbench, q: &str) {
    search(wb, q);
}

pub fn close_popup(wb: &mut Workbench) {
    let st = &mut wb.agent.at;
    st.active = false;
    st.popup = false;
    st.items.clear();
}

/// The query the popup last asked for.
pub fn asked(wb: &Workbench) -> Option<&str> {
    wb.agent.at.query.as_deref()
}

/// A query: a thread matches the folder's entries (a newer query supersedes it).
fn search(wb: &mut Workbench, text: &str) {
    if crate::features::refused(wb, crate::features::Feature::Agents, "search") {
        return;
    }
    let q = text.trim().to_string();
    if !wb.agent.at.active || wb.agent.at.query.as_deref() == Some(q.as_str()) {
        return;
    }
    let Some(root) = crate::agent::root(wb) else { return };
    let st = &mut wb.agent.at;
    st.query = Some(q.clone());
    st.searches += 1;
    let generation = st.generation.fetch_add(1, Ordering::AcqRel) + 1;
    let latest = st.generation.clone();
    let slot = st.slot.clone();
    let index = st.index.clone();
    let waker = wb.waker.clone();
    let _ = std::thread::Builder::new().name("ferrum-agent-attach".into()).spawn(move || {
        // the walk is made once per open (a later query finds it done)
        let tree = {
            let mut g = index.lock().unwrap_or_else(|e| e.into_inner());
            g.get_or_insert_with(|| Arc::new(ferrum_workspace::finder::list_tree(&root, MAX_ENTRIES, Instant::now() + WALK_BUDGET, &|| false))).clone()
        };
        if latest.load(Ordering::Acquire) != generation {
            return;
        }
        let mut scored: Vec<(i32, usize, Hit)> = Vec::new();
        let all = tree.files.iter().map(|p| (p, false)).chain(tree.dirs.iter().map(|p| (p, true)));
        for (p, dir) in all {
            let rel = p.strip_prefix(&root).unwrap_or(p);
            let name = p.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
            let score = if q.is_empty() {
                Some(0)
            } else {
                // the name first; a query with a path in it (or no name match) the whole path
                crate::fuzzy::fuzzy_match(&q, &name).map(|(s, _)| s + 20).or_else(|| crate::fuzzy::fuzzy_match(&q, &rel.to_string_lossy()).map(|(s, _)| s))
            };
            if let Some(s) = score {
                scored.push((s, rel.components().count(), Hit { path: p.to_path_buf(), dir }));
            }
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.path.cmp(&b.2.path)));
        scored.truncate(TOP);
        if latest.load(Ordering::Acquire) != generation {
            return;
        }
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some((generation, q, scored.into_iter().map(|x| x.2).collect(), tree.truncated));
        waker();
    });
}

/// On wakes: the results of the newest query replace the popup's (or the pick's) items.
/// True when the popup changed.
pub fn poll(wb: &mut Workbench) -> bool {
    let Some((generation, q, hits, truncated)) = wb.agent.at.slot.lock().unwrap_or_else(|e| e.into_inner()).take() else { return false };
    if !wb.agent.at.active || generation != wb.agent.at.generation.load(Ordering::Acquire) {
        return false;
    }
    let root = crate::agent::hostfs::root_display(wb);
    let items: Vec<QuickItem> = hits
        .iter()
        .map(|h| {
            let name = h.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            QuickItem {
                label: if h.dir { format!("{name}/") } else { name },
                description: h.path.parent().and_then(|d| root.as_deref().and_then(|r| d.strip_prefix(r).ok())).map(|r| r.to_string_lossy().into_owned()).unwrap_or_default(),
                id: h.path.display().to_string(),
                ..Default::default()
            }
        })
        .collect();
    wb.agent.at.results = items.len();
    wb.agent.at.folders = hits.iter().filter(|h| h.dir).count();
    wb.agent.at.truncated = truncated;
    wb.agent.at.listing = false;
    // an empty list says why, never an empty box
    let message = if !items.is_empty() { String::new() } else if q.is_empty() { NO_FILES.into() } else { NO_MATCH.into() };
    if wb.agent.at.popup {
        wb.agent.at.items = items;
        wb.agent.at.message = message;
        wb.agent.at.selected = 0;
        return true;
    }
    let Some(qi) = wb.quick.as_mut() else { return false };
    let QuickMode::Pick { items: cur, .. } = &mut qi.mode else { return false };
    *cur = items;
    qi.message = message;
    qi.computed_for = None;
    crate::quick_input::refresh(wb);
    true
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
        "folders": a.folders,
        "truncated": a.truncated,
        "listing": a.listing,
    })
}
/// Test entry (`workbench.test.featureEntry`): the `@` file search, called directly.
pub(crate) fn entry_probe(wb: &mut Workbench) {
    search(wb, "x");
}

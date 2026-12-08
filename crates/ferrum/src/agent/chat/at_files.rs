//! `@` in the chat (both modes), like Claude Code and Cursor: it lists the project's files AND
//! folders, narrowed as you type (fuzzy match on the name, else on the path), top 400. The list
//! comes from a bounded walk of the folder on a short-lived thread `ferrum-agent-attach` (the
//! file finder's own ignore-aware walker: `.gitignore` files are honoured, Git is never run, so
//! a folder Git refuses lists like any other), or, in a remote window, from the server's list
//! (`AgentPaths`). The listing is made once per opening, taken from the last finished one while
//! that is fresh (an age check when the popup opens, no timer), and stopped when the popup
//! closes; its first rows show while it goes on ("Still indexing..." under them). A newer query
//! supersedes an older one (the results arrive through the waker). An empty answer says why ("No
//! files found in this folder" / "No matching files"), a cut list says so ("Showing the first N;
//! type to narrow"), a failure is stated. A folder is attached as a folder reference (`@path`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ferrum_agent::pathrules::PathRules;
use serde_json::{Value, json};

use super::ChatView;
use crate::quick_input::{QuickItem, QuickMode};
use crate::workbench::Workbench;

const TOP: usize = 400;
/// Entries the walk keeps (a large repository: the rest is not listed; names still match).
const MAX_ENTRIES: usize = 200_000;
const WALK_BUDGET: Duration = Duration::from_secs(20);
/// A finished list is reused for this long (an age check when the popup opens, no timer); an older
/// one is shown at once and a walk refreshes it in the background.
const FRESH: Duration = Duration::from_secs(5);
pub const LISTING: &str = "Still indexing...";
pub const NO_FILES: &str = "No files found in this folder";
pub const NO_MATCH: &str = "No matching files";
pub const NO_FOLDER: &str = "Open a folder to mention files";

/// One listed path.
#[derive(Clone)]
struct Hit {
    path: PathBuf,
    dir: bool,
}

/// The answer to query `generation`.
struct Answer {
    generation: u64,
    query: String,
    hits: Vec<Hit>,
    /// Entries that matched (the popup shows the best [`TOP`]).
    total: usize,
    /// The list the query ran over is not the whole folder (the walk was cut short, or the
    /// server's list was).
    cut: bool,
    /// The walk is still going: the rows are those found so far.
    indexing: bool,
    /// Why nothing could be listed.
    error: Option<String>,
    /// Something the popup says under the rows (the server could not narrow the search).
    note: Option<String>,
}

type Slot = Arc<Mutex<Option<Answer>>>;

/// The folder's entries, listed once per opening of the popup (or taken from the last finished
/// listing): by a walk of this machine's folder, or by the server (`AgentPaths`) for a remote
/// one. `complete`: the whole folder is here and every query is matched locally (else the server
/// is asked per query as well). `partial`: the walk is still going and these are the first entries.
struct Indexed {
    tree: ferrum_workspace::finder::Tree,
    complete: bool,
    partial: bool,
    error: Option<String>,
    root: PathBuf,
    remote: bool,
    at: Instant,
}

type Index = Arc<Mutex<Option<Arc<Indexed>>>>;

/// Files the first (empty-query) question of a remote folder asks for; a longer list is
/// narrowed by the server per query.
const REMOTE_ALL: u32 = 20_000;
const REMOTE_QUERY: u32 = 400;

/// A server's answer (relative paths) as entries under `root`: the files, and the folders
/// that hold them. `rules` are the host's (`Posix` for a Linux remote: `std::path` would put a
/// `\` in the path on Windows).
fn remote_tree(rules: PathRules, root: &std::path::Path, rels: &[String], more: bool) -> ferrum_workspace::finder::Tree {
    let files: Vec<PathBuf> = rels.iter().map(|r| rules.join(root, r)).collect();
    let dirs = crate::agent_mode::attach::parent_dirs(rules, root, &files);
    ferrum_workspace::finder::Tree { files, dirs, truncated: more }
}

/// At most one question to the server in flight; the newest asked meanwhile is the next one (the
/// ones between are dropped): a popup typed into quickly sends a few questions, not one per key.
#[derive(Default)]
pub(crate) struct Flight {
    pending: Mutex<Option<(u64, String)>>,
    busy: AtomicBool,
}

impl Flight {
    /// Note the newest question; true when the caller must run [`Flight::run`] (none is running).
    pub(crate) fn push(&self, generation: u64, query: String) -> bool {
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some((generation, query));
        !self.busy.swap(true, Ordering::AcqRel)
    }

    /// Answer the pending question until none is left.
    pub(crate) fn run(&self, mut ask: impl FnMut(u64, String)) {
        loop {
            loop {
                // (taken first: the lock is not held while a question is answered)
                let next = self.pending.lock().unwrap_or_else(|e| e.into_inner()).take();
                let Some((g, q)) = next else { break };
                ask(g, q);
            }
            self.busy.store(false, Ordering::Release);
            // a question that arrived between the last take and the release
            if self.pending.lock().unwrap_or_else(|e| e.into_inner()).is_none() || self.busy.swap(true, Ordering::AcqRel) {
                return;
            }
        }
    }
}

/// A remote first list for `root` already on its way: its landing place (the caller shares it);
/// else this one (`mine`) is noted as the one on its way and `None` says to ask.
fn join_flight(flying: &Mutex<Option<(PathBuf, Index)>>, root: &std::path::Path, mine: &Index) -> Option<Index> {
    let mut g = flying.lock().unwrap_or_else(|e| e.into_inner());
    match g.as_ref() {
        Some((r, idx)) if r == root => Some(idx.clone()),
        _ => {
            *g = Some((root.to_path_buf(), mine.clone()));
            None
        }
    }
}

/// The last finished listing when it is of this folder and host, and whether it is fresh.
fn reusable(last: Option<Arc<Indexed>>, root: &std::path::Path, remote: bool, fresh_for: Duration) -> (Option<Arc<Indexed>>, bool) {
    let last = last.filter(|ix| ix.root == root && ix.remote == remote && !ix.partial);
    let fresh = last.as_ref().is_some_and(|ix| ix.at.elapsed() < fresh_for);
    (last, fresh)
}

#[derive(Default)]
pub struct AtSearch {
    /// The popup at the chat input shows the results (not the centred pick).
    popup: bool,
    /// The server that lists a remote folder (`None`: this machine's folder is walked).
    remote: Option<ferrum_remote::RemoteAgentHost>,
    /// The popup's rows, what to say when there are none (or under them), and the selected row.
    pub items: Vec<QuickItem>,
    pub message: String,
    pub selected: usize,
    /// Set when the popup closes: the walk in progress stops.
    cancel: Arc<AtomicBool>,
    /// The last finished listing (reused while fresh) and the count of listings made (walks and
    /// server lists, tests).
    last: Index,
    /// The remote first list being asked for (its folder and where it lands): a popup opened
    /// meanwhile joins it instead of asking again (a request cannot be cancelled, and the server
    /// would hold a request slot per question).
    flying: Arc<Mutex<Option<(PathBuf, Index)>>>,
    pub walks: u64,
    /// Bumped by a walk when a listing (or its first rows) is ready; `poll` then asks again.
    version: Arc<AtomicU64>,
    seen_version: u64,
    flight: Arc<Flight>,
    /// Questions the server was asked for a query (tests).
    asks: Arc<AtomicU64>,
    /// Entries the first remote list asks for (0: [`REMOTE_ALL`]) and how long a finished list
    /// is reused in ms (0: [`FRESH`]): test hooks set them.
    cap: u32,
    fresh_ms: u64,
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
    st.remote = None;
    st.query = None;
    st.listing = true;
    st.source = Some("walk");
    begin(wb);
    crate::quick_input::open_pick(wb, "Attach a file or folder to the chat", Vec::new(), |wb, cx, it| {
        wb.agent.at.active = false;
        wb.agent.at.cancel.store(true, Ordering::Release);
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
            wb.agent.at.cancel.store(true, Ordering::Release);
            // Esc: the `@` stays as typed text
            wb.agent.at.typed = false;
        }));
    }
    search(wb, "");
    true
}

/// Open the `@` popup at the chat input: the same walk and matcher as the pick, the results
/// go to the popup's rows. A window without a folder opens it too, saying so. False only when a
/// remote folder's server cannot list (an old build): the caller keeps the centred pick.
pub fn open_popup(wb: &mut Workbench) -> bool {
    if crate::agent::root(wb).is_none() {
        let st = &mut wb.agent.at;
        st.active = true;
        st.popup = true;
        st.query = None;
        st.listing = false;
        st.items.clear();
        st.selected = 0;
        st.message = NO_FOLDER.into();
        return true;
    }
    let remote = if crate::agent::hostfs::folder_is_remote(wb) {
        // the server lists the folder; one that cannot (an old build) keeps the centred pick
        if !wb.host.conn().is_some_and(|c| c.server_has(ferrum_remote::version::CAP_AGENT_PATHS)) {
            return false;
        }
        let Some(agents) = crate::agent::ensure_remote(wb) else { return false };
        Some(agents.host.clone())
    } else {
        None
    };
    // test hooks: a short first list (a small folder is then "too long to list whole") and how long
    // a finished list is reused
    let hook = |name: &str| if wb.commands.test_mode { std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(0) } else { 0 };
    let (cap, fresh_ms) = (hook("FERRUM_TEST_AT_LIST_CAP") as u32, hook("FERRUM_TEST_AT_FRESH_MS"));
    let st = &mut wb.agent.at;
    st.active = true;
    st.popup = true;
    st.query = None;
    st.listing = true;
    st.source = Some(if remote.is_some() { "remote" } else { "walk" });
    st.remote = remote;
    st.cap = cap;
    st.fresh_ms = fresh_ms;
    st.items.clear();
    st.selected = 0;
    st.message = LISTING.into();
    begin(wb);
    search(wb, "");
    true
}

/// The popup's query changed (the text between the `@` and the caret).
pub fn query_popup(wb: &mut Workbench, q: &str) {
    search(wb, q);
}

/// The popup closes: its walk (if still running) stops.
pub fn close_popup(wb: &mut Workbench) {
    let st = &mut wb.agent.at;
    st.cancel.store(true, Ordering::Release);
    st.active = false;
    st.popup = false;
    st.items.clear();
    st.message.clear();
}

/// The query the popup last asked for.
pub fn asked(wb: &Workbench) -> Option<&str> {
    wb.agent.at.query.as_deref()
}

/// The folder's listing for this opening: the last finished one when it is fresh (no walk); an
/// older one is shown while a walk replaces it; none: a walk (or the server's list) whose first
/// rows appear as soon as they are found. A walk stops when the popup closes.
fn begin(wb: &mut Workbench) {
    let Some(root) = crate::agent::root(wb) else { return };
    let rules = crate::agent::hostfs::rules(wb);
    let waker = wb.waker.clone();
    let st = &mut wb.agent.at;
    // an earlier walk of this popup stops (it would only compete)
    st.cancel.store(true, Ordering::Release);
    let cancel = Arc::new(AtomicBool::new(false));
    st.cancel = cancel.clone();
    let remote = st.remote.clone();
    let (last, fresh) = reusable(st.last.lock().unwrap_or_else(|e| e.into_inner()).clone(), &root, remote.is_some(), if st.fresh_ms == 0 { FRESH } else { Duration::from_millis(st.fresh_ms) });
    let refresh = last.is_some();
    st.index = Arc::new(Mutex::new(last));
    if fresh {
        return;
    }
    let flying = st.flying.clone();
    if remote.is_some()
        && let Some(on_its_way) = join_flight(&flying, &root, &st.index)
    {
        st.index = on_its_way;
        return;
    }
    st.walks += 1;
    let (index, keep, version, cap) = (st.index.clone(), st.last.clone(), st.version.clone(), if st.cap == 0 { REMOTE_ALL } else { st.cap });
    let _ = std::thread::Builder::new().name("ferrum-agent-attach".into()).spawn(move || {
        let publish = |ix: Indexed, finished: bool| {
            let ix = Arc::new(ix);
            if finished && ix.error.is_none() {
                *keep.lock().unwrap_or_else(|e| e.into_inner()) = Some(ix.clone());
            }
            *index.lock().unwrap_or_else(|e| e.into_inner()) = Some(ix);
            version.fetch_add(1, Ordering::AcqRel);
            waker();
        };
        let made = |tree, complete, partial, error| Indexed { tree, complete, partial, error, root: root.clone(), remote: remote.is_some(), at: Instant::now() };
        match &remote {
            None => {
                let mut early = |t: &ferrum_workspace::finder::Tree| {
                    // the first rows while the walk goes on (not over the older list a refresh shows)
                    if !refresh && !cancel.load(Ordering::Acquire) {
                        publish(made(ferrum_workspace::finder::Tree { files: t.files.clone(), dirs: t.dirs.clone(), truncated: true }, true, true, None), false);
                    }
                };
                let tree = ferrum_workspace::finder::list_tree_progress(&root, MAX_ENTRIES, Instant::now() + WALK_BUDGET, &|| cancel.load(Ordering::Acquire), &mut early);
                if !cancel.load(Ordering::Acquire) {
                    publish(made(tree, true, false, None), true);
                }
            }
            Some(h) => {
                let ix = match h.paths("", cap) {
                    Ok((rels, more)) => made(remote_tree(rules, &root, &rels, more), !more, false, None),
                    Err(e) => made(ferrum_workspace::finder::Tree { files: Vec::new(), dirs: Vec::new(), truncated: false }, true, false, Some(e)),
                };
                // (a remote answer is kept whoever still wants it: it cost the server a walk, and a
                // popup opened meanwhile has joined it)
                *flying.lock().unwrap_or_else(|e| e.into_inner()) = None;
                publish(ix, true);
            }
        }
    });
}

/// The best [`TOP`] entries of `tree` for query `q` (and how many matched): fuzzy match on the
/// name, else on the path below `root`; shallower and then alphabetical on a tie.
fn rank(rules: PathRules, root: &std::path::Path, tree: &ferrum_workspace::finder::Tree, q: &str) -> (Vec<Hit>, usize) {
    let mut scored: Vec<(i32, usize, Hit)> = Vec::new();
    let all = tree.files.iter().map(|p| (p, false)).chain(tree.dirs.iter().map(|p| (p, true)));
    for (p, dir) in all {
        let rel = crate::agent_mode::attach::rel_text(rules, root, p);
        let name = rules.file_name(p).unwrap_or_default();
        let score = if q.is_empty() {
            Some(0)
        } else {
            // the name first; a query with a path in it (or no name match) the whole path
            crate::fuzzy::fuzzy_match(q, &name).map(|(s, _)| s + 20).or_else(|| crate::fuzzy::fuzzy_match(q, &rel).map(|(s, _)| s))
        };
        if let Some(s) = score {
            scored.push((s, rel.matches('/').count(), Hit { path: p.to_path_buf(), dir }));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.path.cmp(&b.2.path)));
    let total = scored.len();
    scored.truncate(TOP);
    (scored.into_iter().map(|x| x.2).collect(), total)
}

/// A query: a thread matches the folder's entries (a newer query supersedes it). While the
/// listing is not there yet nothing runs: the walk's first rows (or its end) ask again.
fn search(wb: &mut Workbench, text: &str) {
    if crate::features::refused(wb, crate::features::Feature::Agents, "search") {
        return;
    }
    let q = text.trim().to_string();
    if !wb.agent.at.active || wb.agent.at.query.as_deref() == Some(q.as_str()) {
        return;
    }
    let Some(root) = crate::agent::root(wb) else { return };
    let rules = crate::agent::hostfs::rules(wb);
    let st = &mut wb.agent.at;
    st.query = Some(q.clone());
    st.searches += 1;
    let generation = st.generation.fetch_add(1, Ordering::AcqRel) + 1;
    let latest = st.generation.clone();
    let slot = st.slot.clone();
    let index = st.index.clone();
    let remote = if st.popup { st.remote.clone() } else { None };
    let (flight, asks) = (st.flight.clone(), st.asks.clone());
    let waker = wb.waker.clone();
    let _ = std::thread::Builder::new().name("ferrum-agent-attach".into()).spawn(move || {
        let Some(ix) = index.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return };
        let deliver = |generation: u64, q: String, tree: &ferrum_workspace::finder::Tree, note: Option<String>| {
            if latest.load(Ordering::Acquire) != generation {
                return;
            }
            let (hits, total) = rank(rules, &root, tree, &q);
            if latest.load(Ordering::Acquire) != generation {
                return;
            }
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Answer { generation, query: q, hits, total, cut: tree.truncated, indexing: ix.partial, error: ix.error.clone(), note });
            waker();
        };
        match &remote {
            // a remote folder too long to list whole: the server narrows it for this query, one
            // question at a time (the newest typed meanwhile is the next)
            Some(h) if !ix.complete && !q.is_empty() => {
                if !flight.push(generation, q) {
                    return;
                }
                flight.run(|g, q| {
                    if latest.load(Ordering::Acquire) != g {
                        return;
                    }
                    asks.fetch_add(1, Ordering::AcqRel);
                    match h.paths(&q, REMOTE_QUERY) {
                        Ok((rels, more)) => deliver(g, q, &remote_tree(rules, &root, &rels, more), None),
                        // never silent: the popup says it, over the list that is here
                        Err(e) => deliver(g, q, &ix.tree, Some(format!("The server could not search the whole folder: {e}"))),
                    }
                });
            }
            _ => deliver(generation, q, &ix.tree, None),
        }
    });
}

/// On wakes: a listing (or its first rows) that arrived asks the current query again; the results
/// of the newest query replace the popup's (or the pick's) items. True when the popup changed.
pub fn poll(wb: &mut Workbench) -> bool {
    let version = wb.agent.at.version.load(Ordering::Acquire);
    if version != wb.agent.at.seen_version {
        wb.agent.at.seen_version = version;
        if wb.agent.at.active
            && let Some(q) = wb.agent.at.query.take()
        {
            search(wb, &q);
        }
    }
    let Some(ans) = wb.agent.at.slot.lock().unwrap_or_else(|e| e.into_inner()).take() else { return false };
    if !wb.agent.at.active || ans.generation != wb.agent.at.generation.load(Ordering::Acquire) {
        return false;
    }
    let rules = crate::agent::hostfs::rules(wb);
    let root = crate::agent::root(wb);
    let items: Vec<QuickItem> = ans
        .hits
        .iter()
        .map(|h| {
            let name = rules.file_name(&h.path).unwrap_or_default();
            QuickItem {
                label: if h.dir { format!("{name}/") } else { name },
                description: root.as_deref().map(|r| crate::agent_mode::attach::rel_text(rules, r, &h.path)).and_then(|rel| rel.rsplit_once('/').map(|(d, _)| d.to_string())).unwrap_or_default(),
                id: h.path.display().to_string(),
                ..Default::default()
            }
        })
        .collect();
    wb.agent.at.results = items.len();
    wb.agent.at.folders = ans.hits.iter().filter(|h| h.dir).count();
    wb.agent.at.truncated = ans.cut || ans.total > items.len();
    wb.agent.at.listing = ans.indexing;
    let message = message_for(&ans, items.len());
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

/// What the popup says with (or instead of) its rows: why it is empty, that the walk is still
/// going, that the list is cut, a failure. Never silent.
fn message_for(a: &Answer, shown: usize) -> String {
    if let Some(e) = &a.error {
        return format!("The files could not be listed: {e}");
    }
    let note = a.note.clone();
    if shown == 0 {
        let base = if a.indexing {
            LISTING
        } else if a.query.is_empty() {
            NO_FILES
        } else {
            NO_MATCH
        };
        return match note {
            Some(n) => format!("{base}. {n}"),
            None => base.into(),
        };
    }
    if let Some(n) = note {
        n
    } else if a.indexing {
        LISTING.into()
    } else if a.cut {
        format!("Showing the first {shown}; type to narrow")
    } else if a.total > shown {
        format!("Showing the first {shown} of {}; type to narrow", a.total)
    } else {
        String::new()
    }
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
        "walks": a.walks,
        "asks": a.asks.load(Ordering::Acquire),
        "cancelled": a.cancel.load(Ordering::Acquire),
    })
}
/// Test entry (`workbench.test.featureEntry`): the `@` file search, called directly.
pub(crate) fn entry_probe(wb: &mut Workbench) {
    search(wb, "x");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The popup's remote tree (a server's relative paths under a Linux folder) is built by
    /// the host's rules: no `\`, the folders marked, whatever machine runs the editor.
    #[test]
    fn a_remote_tree_has_posix_paths_and_folders() {
        let root = std::path::Path::new("/home/me/proj");
        let rels = vec!["src/main.rs".to_string(), "src/ui/view.rs".into(), "Cargo.toml".into()];
        let t = remote_tree(PathRules::Posix, root, &rels, false);
        let s = |v: &[PathBuf]| v.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(s(&t.files), ["/home/me/proj/src/main.rs", "/home/me/proj/src/ui/view.rs", "/home/me/proj/Cargo.toml"]);
        assert_eq!(s(&t.dirs), ["/home/me/proj/src", "/home/me/proj/src/ui"]);
        assert!(s(&t.files).iter().chain(&s(&t.dirs)).all(|x| !x.contains('\\')));
    }

    fn indexed(root: &str, remote: bool, partial: bool, age: Duration) -> Arc<Indexed> {
        Arc::new(Indexed { tree: ferrum_workspace::finder::Tree { files: Vec::new(), dirs: Vec::new(), truncated: false }, complete: true, partial, error: None, root: PathBuf::from(root), remote, at: Instant::now() - age })
    }

    /// A finished listing is reused for its folder and host while fresh; an older one is shown
    /// (a refresh walks); another folder's, another host's and an unfinished one never are.
    #[test]
    fn a_finished_listing_is_reused_only_for_its_folder_while_fresh() {
        let f = Duration::from_secs(5);
        let new = indexed("/p", false, false, Duration::from_secs(1));
        let (l, fresh) = reusable(Some(new.clone()), std::path::Path::new("/p"), false, f);
        assert!(l.is_some() && fresh);
        let old = indexed("/p", false, false, Duration::from_secs(60));
        let (l, fresh) = reusable(Some(old), std::path::Path::new("/p"), false, f);
        assert!(l.is_some() && !fresh, "an old list is shown while a walk refreshes it");
        assert!(reusable(Some(new.clone()), std::path::Path::new("/other"), false, f).0.is_none(), "another folder");
        assert!(reusable(Some(new), std::path::Path::new("/p"), true, f).0.is_none(), "another host");
        assert!(reusable(Some(indexed("/p", false, true, Duration::ZERO)), std::path::Path::new("/p"), false, f).0.is_none(), "an unfinished list");
        assert!(reusable(None, std::path::Path::new("/p"), false, f).0.is_none());
    }

    /// Questions pushed while one is being answered are not run side by side: the newest is the
    /// next, the ones between are dropped; a question that comes after the last is run too.
    #[test]
    fn the_server_is_asked_one_question_at_a_time_and_the_newest_wins() {
        let fl = Flight::default();
        assert!(fl.push(1, "a".into()), "the first runs");
        let (mut asked, mut inflight, mut peak) = (Vec::new(), 0, 0);
        fl.run(|g, q| {
            inflight += 1;
            peak = peak.max(inflight);
            asked.push((g, q));
            if g == 1 {
                // typed meanwhile: not run now, only the newest later
                assert!(!fl.push(2, "ab".into()));
                assert!(!fl.push(3, "abc".into()));
                assert!(!fl.push(4, "abcd".into()));
            }
            inflight -= 1;
        });
        assert_eq!(asked, vec![(1, "a".to_string()), (4, "abcd".to_string())], "latest wins, the middle ones are dropped");
        assert_eq!(peak, 1);
        assert!(fl.push(5, "x".into()), "idle again: the next question runs");
    }

    /// The popup says what the list is: still indexing, cut short, more matches than rows, a
    /// failure, or why it is empty.
    #[test]
    fn the_popup_always_says_what_it_shows() {
        let ans = |query: &str, total: usize, cut: bool, indexing: bool, error: Option<&str>, note: Option<&str>| Answer {
            generation: 1,
            query: query.into(),
            hits: Vec::new(),
            total,
            cut,
            indexing,
            error: error.map(Into::into),
            note: note.map(Into::into),
        };
        assert_eq!(message_for(&ans("", 0, false, true, None, None), 0), LISTING);
        assert_eq!(message_for(&ans("", 0, false, false, None, None), 0), NO_FILES);
        assert_eq!(message_for(&ans("q", 0, false, false, None, None), 0), NO_MATCH);
        assert_eq!(message_for(&ans("", 3, false, true, None, None), 3), LISTING, "rows and a line: still indexing");
        assert_eq!(message_for(&ans("", 3, false, false, None, None), 3), "");
        assert_eq!(message_for(&ans("", 3000, false, false, None, None), 400), "Showing the first 400 of 3000; type to narrow");
        assert_eq!(message_for(&ans("", 400, true, false, None, None), 400), "Showing the first 400; type to narrow");
        assert!(message_for(&ans("", 0, false, false, Some("no route"), None), 0).contains("could not be listed: no route"));
        let n = message_for(&ans("q", 2, true, false, None, Some("The server could not search the whole folder: busy")), 2);
        assert!(n.contains("could not search the whole folder: busy"), "{n}");
    }

    /// More matches than rows: the best [`TOP`], and how many matched.
    #[test]
    fn the_list_keeps_the_best_four_hundred_and_counts_the_rest() {
        let root = std::path::Path::new("/p");
        let files: Vec<PathBuf> = (0..1000).map(|i| PathBuf::from(format!("/p/d/f{i:04}.rs"))).collect();
        let tree = ferrum_workspace::finder::Tree { files, dirs: Vec::new(), truncated: false };
        let (hits, total) = rank(PathRules::Posix, root, &tree, "");
        assert_eq!((hits.len(), total), (TOP, 1000));
        let (hits, total) = rank(PathRules::Posix, root, &tree, "f0999");
        assert_eq!((hits.len(), total), (1, 1));
    }

    /// A popup opened while the remote first list is on its way joins it (one question to the
    /// server, not one per opening); another folder does not.
    #[test]
    fn a_popup_opened_during_the_first_remote_list_joins_it() {
        let flying: Mutex<Option<(PathBuf, Index)>> = Mutex::new(None);
        let (first, second, other): (Index, Index, Index) = Default::default();
        assert!(join_flight(&flying, std::path::Path::new("/p"), &first).is_none(), "the first asks");
        let joined = join_flight(&flying, std::path::Path::new("/p"), &second).expect("the second joins");
        assert!(Arc::ptr_eq(&joined, &first), "it lands where the first one's answer lands");
        assert!(join_flight(&flying, std::path::Path::new("/q"), &other).is_none(), "another folder asks");
    }

    /// A tripwire for a Windows-only bug (a Linux folder's paths built with `std::path`:
    /// `/home/me/proj\src` on Windows), which no Linux run can show: the code that makes, splits and
    /// compares the paths of a window's folder (which may be remote) never calls `std::path`'s
    /// `join`, `parent`, `file_name`, `components` or `strip_prefix`; it goes through `PathRules`.
    /// If a call is truly about this machine's own path, move it out of these files or name it here.
    #[test]
    fn the_paths_of_a_window_folder_are_never_built_with_std_path() {
        let files = [("at_files.rs", include_str!("at_files.rs")), ("agent_mode/attach.rs", include_str!("../../agent_mode/attach.rs"))];
        let banned = [".join(", ".parent()", ".file_name()", ".components()", ".strip_prefix("];
        for (name, src) in files {
            let code = src.split("#[cfg(test)]").next().unwrap();
            for (n, line) in code.lines().enumerate() {
                let l = line.trim();
                if l.starts_with("//") {
                    continue;
                }
                // the rules' own calls are the point; `.join` of words is text, not a path
                let l = l.replace("rules.join(", "").replace("rules.parent(", "").replace("rules.file_name(", "").replace("rules.components(", "").replace("rules.rel(", "");
                for b in banned {
                    assert!(!l.contains(b) || l.contains("\" \"") || l.contains("\"\\n\""), "{name}:{}: `{b}` builds a path with std::path: use PathRules (hostfs::rules(wb)): {line}", n + 1);
                }
            }
        }
    }
}

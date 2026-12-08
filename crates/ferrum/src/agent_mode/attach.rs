//! The remote `@` of Agent Mode. In a remote project the
//! window's finder is dormant (no walk of the folder on the server either), so "Attach
//! File" asks the server instead: `AgentPaths` on the agent host channel (protocol 15,
//! capability `agent-paths`), answered from the server's snapshot tracker of the folder with
//! the same fuzzy matcher (`ferrum_agent::fuzzy`), top 400, only files inside the folder.
//! Each query runs on a short-lived thread `ferrum-agent-attach`; a newer query supersedes
//! (its answer is the only one shown); answers arrive through the waker.
//!
//! A server without the capability (an older build): the pick lists the files the chat has
//! named so far (the documents the agent service holds) and says "Reconnect to update the
//! Ferrum server to search all files".

use crate::agent::chat::{Attachment, ChatView};
use crate::quick_input::{QuickItem, QuickMode};
use crate::workbench::Workbench;
use serde_json::{Value, json};
use ferrum_agent::pathrules::PathRules;
use std::path::PathBuf;

/// What the pick says while the server answers.
pub const LISTING: &str = "Listing files\u{2026}";
/// The pick's line on a server without `agent-paths`.
pub const OLD_SERVER: &str = "Reconnect to update the Ferrum server to search all files";
const LIMIT: u32 = 400;
/// The first (empty) question asks for the whole list; the pick then narrows it itself and the
/// server is not asked again (a longer folder: per query, one question at a time).
const ALL: u32 = 20_000;
const PLACEHOLDER: &str = "Attach a file to the chat";

type Answer = (u64, Result<(Vec<String>, bool), String>);

/// The pick's state (`wb.am.attach`).
#[derive(Default)]
pub struct Attach {
    /// The pick is on screen (opened here).
    open: bool,
    /// The newest query (answers of older ones are dropped).
    seq: u64,
    /// The query of `seq`, and the last one answered.
    asked: String,
    /// The whole folder is in the pick: typing asks the server nothing more.
    complete: bool,
    /// One question to the server at a time; the newest asked meanwhile is the next.
    flight: std::sync::Arc<crate::agent::chat::at_files::Flight>,
    answered: Option<String>,
    rx: Option<crossbeam_channel::Receiver<Answer>>,
    tx: Option<crossbeam_channel::Sender<Answer>>,
    /// Queries sent to the server (tests).
    pub queries: u64,
    /// Whether the last pick was the old-server fallback.
    pub fallback: bool,
}

/// `@` / Attach File in Agent Mode on a remote project: handled here (true), else the
/// caller's pick.
pub fn remote_pick(wb: &mut Workbench) -> bool {
    if wb.mode != super::WindowMode::Agent || !crate::agent::hostfs::folder_is_remote(wb) {
        return false;
    }
    if !wb.workspace.as_ref().is_some_and(|w| w.finder.is_dormant()) {
        return false;
    }
    let Some(root) = crate::agent::hostfs::root_display(wb) else { return false };
    let has = wb.host.conn().is_some_and(|c| c.server_has(ferrum_remote::version::CAP_AGENT_PATHS));
    let host = if has { crate::agent::ensure_remote(wb) } else { None };
    let rules = crate::agent::hostfs::rules(wb);
    let st = &mut wb.am.attach;
    st.open = true;
    st.answered = None;
    st.asked = String::new();
    st.complete = false;
    st.flight = Default::default();
    st.fallback = host.is_none();
    match host {
        Some(agents) => {
            let (tx, rx) = crossbeam_channel::unbounded();
            st.tx = Some(tx);
            st.rx = Some(rx);
            open(wb, Vec::new(), LISTING);
            let hooks = crate::quick_input::QuickHooks {
                on_change: Some(std::rc::Rc::new(move |wb: &mut Workbench, text: &str| query(wb, &agents, text))),
                ..Default::default()
            };
            if let Some(q) = wb.quick.as_mut() {
                q.hooks = hooks;
            }
            // the first (empty) query
            crate::quick_input::refresh(wb);
        }
        None => {
            // the files the chat has named so far: the documents the agent service holds
            let mut seen = std::collections::HashSet::new();
            let paths: Vec<PathBuf> = wb.docs.iter().filter_map(crate::agent::hostfs::doc_path).filter(|p| crate::agent::hostfs::within(wb, p, &root) && seen.insert(p.clone())).collect();
            let items = paths.iter().map(|p| item(rules, &root, p)).collect();
            open(wb, items, OLD_SERVER);
        }
    }
    true
}

/// The folders (below `root`) that hold the given files, shallowest first: the server answers
/// with files, a folder to attach is one of their parents.
///
/// The paths are the folder's host's: `rules` are that host's (`PathRules::Posix` for a Linux
/// remote, whatever this machine is; `std::path` would join with `\` on Windows).
pub fn parent_dirs(rules: PathRules, root: &std::path::Path, files: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen = std::collections::BTreeSet::new();
    for f in files {
        let mut d = rules.parent(f);
        while let Some(p) = d.filter(|p| rules.rel(p, root).is_some_and(|r| !r.is_empty())) {
            if !seen.insert(p.clone()) {
                break;
            }
            d = rules.parent(&p);
        }
    }
    let mut v: Vec<PathBuf> = seen.into_iter().collect();
    v.sort_by_key(|p| rules.components(p).len());
    v
}

/// `p` below `root` as `/`-separated text (the whole path when it is not below).
pub fn rel_text(rules: PathRules, root: &std::path::Path, p: &std::path::Path) -> String {
    rules.rel(p, root).unwrap_or_else(|| p.to_string_lossy().into_owned())
}

fn item(rules: PathRules, root: &std::path::Path, p: &std::path::Path) -> QuickItem {
    let rel = rel_text(rules, root, p);
    QuickItem {
        label: rules.file_name(p).unwrap_or_default(),
        description: rel.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default(),
        id: p.display().to_string(),
        ..Default::default()
    }
}

fn open(wb: &mut Workbench, items: Vec<QuickItem>, message: &str) {
    crate::quick_input::open_pick(wb, PLACEHOLDER, items, |wb, cx, it| {
        let p = PathBuf::from(&it.id);
        let label = it.label.clone();
        let typed = std::mem::take(&mut wb.agent.at.typed);
        crate::workbench::views::with_aux_of::<ChatView, _>(wb, crate::agent::VIEW_ID, |v, _| {
            if typed {
                v.take_typed_at();
            }
            if !v.attachments.iter().any(|a| a.path == p && a.lines.is_none()) {
                v.attachments.push(Attachment { dir: label.ends_with('/'), label, path: p, ..Default::default() });
            }
        });
        crate::agent::open_chat(wb, cx);
    });
    if let Some(q) = wb.quick.as_mut() {
        q.message = message.to_string();
    }
}

/// The text changed: ask the server (a newer query supersedes).
fn query(wb: &mut Workbench, agents: &std::sync::Arc<crate::agent::remote::RemoteAgents>, text: &str) {
    if crate::features::refused(wb, crate::features::Feature::Agents, "query") {
        return;
    }
    let st = &mut wb.am.attach;
    if (st.asked == text && st.seq > 0) || st.complete {
        return;
    }
    let Some(tx) = st.tx.clone() else { return };
    st.seq += 1;
    st.queries += 1;
    st.asked = text.to_string();
    let (seq, q, host, w) = (st.seq, text.to_string(), agents.host.clone(), wb.waker.clone());
    let flight = st.flight.clone();
    if !flight.push(seq, q) {
        // a question is on its way: the newest is asked when it is answered
        return;
    }
    let _ = std::thread::Builder::new().name("ferrum-agent-attach".into()).spawn(move || {
        flight.run(|seq, q| {
            let _ = tx.send((seq, host.paths(&q, if q.is_empty() { ALL } else { LIMIT })));
            w();
        });
    });
}

/// Wake: the server's answer to the newest query becomes the pick's items.
pub fn on_wake(wb: &mut Workbench) -> bool {
    let st = &mut wb.am.attach;
    if !st.open {
        return false;
    }
    if wb.quick.is_none() {
        // the pick closed: nothing more to show
        *st = Attach { queries: st.queries, fallback: st.fallback, ..Default::default() };
        return false;
    }
    let Some(rx) = st.rx.as_ref() else { return false };
    let mut newest = None;
    for (seq, r) in rx.try_iter() {
        if seq == st.seq {
            newest = Some(r);
        }
    }
    let Some(r) = newest else { return false };
    st.answered = Some(st.asked.clone());
    let asked_empty = st.asked.is_empty();
    let Some(root) = crate::agent::hostfs::root_display(wb) else { return false };
    let mut complete = false;
    let (items, message) = match r {
        Ok((paths, more)) => {
            // the whole folder came for the empty question: the pick narrows it from here
            complete = asked_empty && !more;
            let rules = crate::agent::hostfs::rules(wb);
            let files: Vec<PathBuf> = paths.iter().map(|rel| rules.join(&root, rel)).collect();
            let mut items: Vec<QuickItem> = files.iter().map(|f| item(rules, &root, f)).collect();
            // the folders of those files (the server lists files; a folder is one of their parents)
            for d in parent_dirs(rules, &root, &files) {
                let mut it = item(rules, &root, &d);
                it.label.push('/');
                items.push(it);
            }
            let msg = if items.is_empty() { "No files match.".to_string() } else if more { format!("The best {} matches", items.len()) } else { String::new() };
            (items, msg)
        }
        Err(e) => (Vec::new(), format!("The files could not be listed: {e}")),
    };
    wb.am.attach.complete = complete;
    if let Some(q) = wb.quick.as_mut()
        && let QuickMode::Pick { items: it, .. } = &mut q.mode
    {
        *it = items;
        q.message = message;
        q.computed_for = None;
    }
    // the pick filters the same query again (the server's matcher is the same one); the
    // hook sees an unchanged query and asks nothing
    crate::quick_input::refresh(wb);
    true
}

/// dump-state `/agentMode/attach`.
pub fn dump(wb: &Workbench) -> Value {
    let st = &wb.am.attach;
    json!({ "open": st.open, "queries": st.queries, "fallback": st.fallback, "answered": st.answered })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    /// A Linux folder judged on a Windows machine: the paths are built by the host's rules
    /// (`Posix`), so none holds a `\` whatever the build target is. These run on Linux, where
    /// nobody builds for Windows.
    #[test]
    fn remote_paths_keep_posix_separators_and_folders_are_found() {
        let root = p("/home/me/proj");
        let rels = ["src/main.rs", "src/deep/er/x.rs", "README.md", "a b/c.txt"];
        let files: Vec<PathBuf> = rels.iter().map(|r| PathRules::Posix.join(&root, r)).collect();
        assert_eq!(files[0], p("/home/me/proj/src/main.rs"));
        let dirs = parent_dirs(PathRules::Posix, &root, &files);
        let want: Vec<PathBuf> = ["/home/me/proj/a b", "/home/me/proj/src", "/home/me/proj/src/deep", "/home/me/proj/src/deep/er"].map(p).to_vec();
        assert_eq!(dirs, want, "every folder below the root, shallowest first, the root itself not");
        for x in files.iter().chain(&dirs) {
            assert!(!x.to_string_lossy().contains('\\'), "a Linux path never holds a backslash: {x:?}");
            assert!(PathRules::Posix.is_within(x, &root), "{x:?} lies inside the folder");
        }
        let it = item(PathRules::Posix, &root, &files[1]);
        assert_eq!((it.label.as_str(), it.description.as_str(), it.id.as_str()), ("x.rs", "src/deep/er", "/home/me/proj/src/deep/er/x.rs"));
    }

    /// A file name with a backslash is one name on Linux (`std::path` on Windows would split it).
    #[test]
    fn a_backslash_in_a_linux_name_is_part_of_the_name() {
        let root = p("/home/me/proj");
        let f = PathRules::Posix.join(&root, "odd\\name.rs");
        assert_eq!(item(PathRules::Posix, &root, &f).label, "odd\\name.rs");
        assert!(parent_dirs(PathRules::Posix, &root, &[f]).is_empty(), "no folder is made out of it");
    }

    /// The same functions follow the rules they are given: a Windows folder keeps `\`.
    #[test]
    fn a_windows_folder_keeps_windows_paths() {
        let root = p("C:\\w");
        let f = PathRules::Windows.join(&root, "src/main.rs");
        assert!(f.to_string_lossy().starts_with("C:\\w\\src"), "{f:?}");
        assert_eq!(parent_dirs(PathRules::Windows, &root, std::slice::from_ref(&f)), vec![p("C:\\w\\src")]);
        assert_eq!(item(PathRules::Windows, &root, &f).description, "src");
    }
}

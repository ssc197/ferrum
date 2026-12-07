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
use std::path::PathBuf;

/// What the pick says while the server answers.
pub const LISTING: &str = "Listing files\u{2026}";
/// The pick's line on a server without `agent-paths`.
pub const OLD_SERVER: &str = "Reconnect to update the Ferrum server to search all files";
const LIMIT: u32 = 400;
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
    let st = &mut wb.am.attach;
    st.open = true;
    st.answered = None;
    st.asked = String::new();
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
            let items = paths.iter().map(|p| item(&root, p)).collect();
            open(wb, items, OLD_SERVER);
        }
    }
    true
}

/// The folders (below `root`) that hold the given files, shallowest first: the server answers
/// with files, a folder to attach is one of their parents.
pub fn parent_dirs(root: &std::path::Path, files: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen = std::collections::BTreeSet::new();
    for f in files {
        let mut d = f.parent();
        while let Some(p) = d.filter(|p| *p != root && p.starts_with(root)) {
            if !seen.insert(p.to_path_buf()) {
                break;
            }
            d = p.parent();
        }
    }
    let mut v: Vec<PathBuf> = seen.into_iter().collect();
    v.sort_by_key(|p| p.components().count());
    v
}

fn item(root: &std::path::Path, p: &std::path::Path) -> QuickItem {
    let rel = p.strip_prefix(root).unwrap_or(p);
    QuickItem {
        label: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        description: rel.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default(),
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
    if st.asked == text && st.seq > 0 {
        return;
    }
    let Some(tx) = st.tx.clone() else { return };
    st.seq += 1;
    st.queries += 1;
    st.asked = text.to_string();
    let (seq, q, host, w) = (st.seq, text.to_string(), agents.host.clone(), wb.waker.clone());
    let _ = std::thread::Builder::new().name("ferrum-agent-attach".into()).spawn(move || {
        let _ = tx.send((seq, host.paths(&q, LIMIT)));
        w();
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
    let Some(root) = crate::agent::hostfs::root_display(wb) else { return false };
    let (items, message) = match r {
        Ok((paths, more)) => {
            let files: Vec<PathBuf> = paths.iter().map(|rel| root.join(rel)).collect();
            let mut items: Vec<QuickItem> = files.iter().map(|f| item(&root, f)).collect();
            // the folders of those files (the server lists files; a folder is one of their parents)
            for d in parent_dirs(&root, &files) {
                let mut it = item(&root, &d);
                it.label.push('/');
                items.push(it);
            }
            let msg = if items.is_empty() { "No files match.".to_string() } else if more { format!("The best {} matches", items.len()) } else { String::new() };
            (items, msg)
        }
        Err(e) => (Vec::new(), format!("The files could not be listed: {e}")),
    };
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

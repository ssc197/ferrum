//! Remote file reads that are not documents: the working text of an SCM diff and the disk
//! side of "Compare with Saved" for a remote document. (Remote files themselves open as real
//! documents through `DocStore::open_remote`; the 2a read-only views are gone.)

use super::HostPath;
use crate::docs::DocId;
use crate::notify::Level;
use crate::workbench::{OpenOptions, Workbench};
use ferrum_gfx::Cx;
use ferrum_remote::{DocEvent, RemoteDocs, RemotePath};
use std::collections::HashMap;

/// What a load is for.
#[derive(Clone, Debug)]
enum Purpose {
    /// The working text of an SCM diff of this path.
    Diff(RemotePath),
    /// The disk text for "Compare" of this document.
    Compare(DocId),
}

#[derive(Default)]
pub struct Previews {
    docs: Option<(u64, RemoteDocs)>,
    loads: HashMap<u64, Purpose>,
}

/// The documents channel of the current connection (made on first use, again after a
/// reconnect).
fn channel<'a>(p: &'a mut Previews, conn: &ferrum_remote::Connection, generation: u64, waker: &crate::workbench::Waker) -> &'a RemoteDocs {
    if p.docs.as_ref().is_none_or(|(g, d)| *g != generation || d.dead().is_some()) {
        p.docs = Some((generation, RemoteDocs::new(conn, waker.clone())));
    }
    &p.docs.as_ref().expect("just set").1
}

fn start(wb: &mut Workbench, path: &RemotePath, purpose: Purpose) -> bool {
    let Some(conn) = wb.host.conn().cloned() else { return false };
    let generation = wb.host.generation();
    let waker = wb.waker.clone();
    let id = channel(&mut wb.remote_ui.previews, &conn, generation, &waker).load(path);
    wb.remote_ui.previews.loads.insert(id, purpose);
    true
}

/// Load the working text of `path` for the SCM diff view (`scm::remote_diff_work`).
pub fn load_for_diff(wb: &mut Workbench, path: &RemotePath) {
    start(wb, path, Purpose::Diff(path.clone()));
}

/// Load the disk text of remote document `doc` and open the comparison view.
pub fn load_for_compare(wb: &mut Workbench, doc: DocId, path: &RemotePath) {
    if !start(wb, path, Purpose::Compare(doc)) {
        let why = wb.host.offline().unwrap_or_default();
        wb.notify(Level::Info, &format!("Cannot compare: {why}"));
    }
}

/// Drain finished loads (from `Workbench::on_wake`).
pub fn on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let Some((_, d)) = wb.remote_ui.previews.docs.as_mut() else { return false };
    let events = d.poll();
    if events.is_empty() {
        return false;
    }
    for ev in events {
        let purpose = wb.remote_ui.previews.loads.remove(&ev.id());
        match (purpose, ev) {
            (Some(Purpose::Diff(p)), DocEvent::Loaded { text, .. }) => crate::scm::remote_diff_work(wb, &p, Some(text.text)),
            // A deleted (or unreadable) file's diff: everything removed.
            (Some(Purpose::Diff(p)), DocEvent::LoadFailed { .. }) => crate::scm::remote_diff_work(wb, &p, None),
            (Some(Purpose::Compare(doc)), ev) => {
                let disk = match ev {
                    DocEvent::Loaded { text, .. } => text.text,
                    DocEvent::LoadFailed { code, .. } if code == ferrum_remote::code::NOT_FOUND => String::new(),
                    DocEvent::LoadFailed { message, .. } => {
                        wb.notify(Level::Info, &format!("Cannot compare: {message}"));
                        continue;
                    }
                    _ => continue,
                };
                let Some(d) = wb.docs.get(doc) else { continue };
                let (mine, lang, title) = (d.buffer.text(), d.language, d.title());
                let key = format!("compare:{}", d.host_path().map(|p| p.display()).unwrap_or_default());
                wb.show_compare(cx, &key, &title, &disk, &mine, lang);
            }
            _ => {}
        }
    }
    true
}

/// Loads still running (scripted `settle`).
pub fn busy(wb: &Workbench) -> bool {
    !wb.remote_ui.previews.loads.is_empty() && wb.host.conn().is_some()
}

impl Workbench {
    /// Open a file on the window's host in an editor (local file, or a remote document
    /// loaded through the server). Explorer, Ctrl+P, search, SCM, LSP navigation and session
    /// restore all come through here.
    pub fn open_host_file(&mut self, cx: &mut Cx, path: &HostPath, opts: OpenOptions) {
        match path {
            HostPath::Local(p) => {
                self.open_file(cx, p, opts);
            }
            HostPath::Remote(p) => {
                if !self.host.is_remote() {
                    log::warn!("a remote path in a local window: {}", p.display());
                    return;
                }
                let doc = self.docs.open_remote(p);
                self.open_doc(cx, doc, opts);
                let hp = HostPath::Remote(p.clone());
                super::super::workbench::views::with_sidebar_of::<crate::explorer::Explorer, _>(self, crate::explorer::ID, |e, wb| e.reveal(wb, &hp));
            }
        }
    }
}

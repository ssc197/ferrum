//!
//! Editing, saving, external-change detection, journals and language servers for remote
//! files need `DocStore` on `RemoteDocs`. Until then a remote file opens as a
//! VIRTUAL, read-only document (`DocStore::open_virtual`, public API only): it is never
//! dirty, never saved, never journaled and no language server sees it, so nothing can be
//! written to the wrong place. The text is loaded through the server (`RemoteDocs`) and
//! decoded like a local load; the read-only reason says why it cannot be edited yet.

use super::HostPath;
use crate::docs::DocId;
use crate::docs::bus::EditOrigin;
use crate::notify::Level;
use crate::workbench::{OpenOptions, Workbench};
use ferrum_gfx::Cx;
use ferrum_remote::{DocEvent, RemoteDocs, RemotePath};
use std::collections::HashMap;

pub const READ_ONLY_REASON: &str = "files in WSL open read-only in this version (editing arrives with remote documents)";

/// What a load is for.
#[derive(Clone, Debug)]
enum Purpose {
    /// A read-only view (document, goto).
    View(DocId, Option<(u32, u32)>),
    /// The working text of an SCM diff of this path.
    Diff(RemotePath),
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

/// Load the working text of `path` for the SCM diff view (`scm::remote_diff_work`).
pub fn load_for_diff(wb: &mut Workbench, path: &RemotePath) {
    let Some(conn) = wb.host.conn().cloned() else { return };
    let generation = wb.host.generation();
    let waker = wb.waker.clone();
    let id = channel(&mut wb.remote_ui.previews, &conn, generation, &waker).load(path);
    wb.remote_ui.previews.loads.insert(id, Purpose::Diff(path.clone()));
}

/// Open `path` (remote) as a read-only view; focus it if it is already open.
pub fn open(wb: &mut Workbench, cx: &mut Cx, path: &RemotePath, opts: OpenOptions) {
    let Some(r) = wb.host.remote() else { return };
    let key = format!("remote-preview:{}", r.key_of(path));
    let title = path.file_name().map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or_else(|| path.display().into_owned());
    let generation = r.generation;
    let Some(conn) = wb.host.conn().cloned() else {
        let why = wb.host.offline().unwrap_or_default();
        wb.notify(Level::Warning, &format!("Cannot open '{}': {why}", crate::pathfmt::escape(&path.display())));
        return;
    };
    let doc = wb.docs.open_virtual(&key, &title, READ_ONLY_REASON);
    let lang = wb.docs.registry.detect(Some(std::path::Path::new(&title)), None);
    wb.docs.set_language(doc, lang);
    let goto = opts.goto;
    wb.open_doc(cx, doc, OpenOptions { goto: None, ..opts });
    // Every open reloads it (it may have changed); the old text stays until the new arrives.
    let waker = wb.waker.clone();
    let id = channel(&mut wb.remote_ui.previews, &conn, generation, &waker).load(path);
    wb.remote_ui.previews.loads.insert(id, Purpose::View(doc, goto));
}

/// Drain finished loads (from `Workbench::on_wake`).
pub fn on_wake(wb: &mut Workbench) -> bool {
    let Some((_, d)) = wb.remote_ui.previews.docs.as_mut() else { return false };
    let events = d.poll();
    if events.is_empty() {
        return false;
    }
    for ev in events {
        match ev {
            DocEvent::Loaded { id, text, .. } => {
                let (doc, goto) = match wb.remote_ui.previews.loads.remove(&id) {
                    Some(Purpose::View(d, g)) => (d, g),
                    Some(Purpose::Diff(p)) => {
                        crate::scm::remote_diff_work(wb, &p, Some(text.text));
                        continue;
                    }
                    None => continue,
                };
                if wb.docs.get(doc).is_none() {
                    continue;
                }
                let rope = ferrum_text::Rope::from_str(&text.text);
                if let Err(e) = wb.replace_text(doc, &rope, EditOrigin::Virtual) {
                    log::warn!("remote preview: {e}");
                }
                if let Some((line, col)) = goto
                    && wb.active_doc_id() == Some(doc)
                {
                    wb.goto_line_col(line, col);
                }
            }
            DocEvent::LoadFailed { id, path, message, .. } => {
                match wb.remote_ui.previews.loads.remove(&id) {
                    // A deleted (or unreadable) file's diff: everything removed.
                    Some(Purpose::Diff(p)) => crate::scm::remote_diff_work(wb, &p, None),
                    _ => wb.notify(Level::Error, &format!("Cannot open '{}': {message}", crate::pathfmt::escape(&path.display()))),
                }
            }
            _ => {}
        }
    }
    true
}

/// Previews still loading (scripted `settle`).
pub fn busy(wb: &Workbench) -> bool {
    !wb.remote_ui.previews.loads.is_empty() && wb.host.conn().is_some()
}

impl Workbench {
    /// Open a file on the window's host: a local file in an editor; a remote file in a
    /// read-only view.
    pub fn open_host_file(&mut self, cx: &mut Cx, path: &HostPath, opts: OpenOptions) {
        match path {
            HostPath::Local(p) => {
                self.open_file(cx, p, opts);
            }
            HostPath::Remote(p) => open(self, cx, p, opts),
        }
    }
}

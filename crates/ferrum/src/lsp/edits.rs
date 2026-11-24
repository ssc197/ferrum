//! Edits from the server: workspace edits (rename, code actions, `workspace/applyEdit`)
//! across open and unopened files with ordered resource operations, formatting
//! (document / selection / on save with a bounded wait), code actions with the
//! lightbulb, and the inline rename box.
//!
//! Every server-computed edit goes through `Workbench::apply_edits` with the buffer
//! version it was computed against: a reply for an older version is dropped (requests)
//! or answered `applied: false` (`workspace/applyEdit`). `documentChanges` wins over
//! `changes`; its per-document versions must match the version the server has seen.
//! Resource operations (create / rename / delete) run in order on a worker thread,
//! only inside the workspace folder, deletes go to the trash, renames rebind open
//! documents, and an edit that deletes or overwrites across several files asks first.

#[allow(unused_imports)]
use ferrum_lsp::Requests as _;
use super::state::{LspState, Pending, PendingSave, TIMER_EDIT_JOB, TIMER_FORMAT_SAVE, TIMER_LIGHTBULB};
use crate::commands::Provenance;
use crate::docs::DocId;
use crate::docs::bus::EditOrigin;
use crate::editor::ext::EditorOverlay;
use crate::keymap::ContextKeys;
use crate::menu::MenuEntry;
use crate::notify::Level;
use crate::theme::UiTheme;
use crate::workbench::{Metrics, OpenOptions, UndoGroup, Workbench};
use crossbeam_channel::Receiver;
use ferrum_gfx::ui::TextInput;
use ferrum_gfx::{Cx, Event, FontId, Key, MouseButton, Point, Rect, Scene, Size};
use ferrum_lsp::lsp_types::{
    Command, DocumentChangeOperation, DocumentChanges, FormattingOptions, OneOf, Range, ResourceOp, TextEdit as LspEdit, WorkspaceEdit,
};
use super::backend::ServerKey;
use crate::host::HostPath;
use ferrum_lsp::ServerRequestId;
use ferrum_workspace::fsops;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

pub const FORMAT_ON_SAVE_WAIT: Duration = Duration::from_millis(750);
pub const LIGHTBULB_DELAY: Duration = Duration::from_millis(250);
/// How long a workspace edit waits for a file it edits to load.
const OPEN_WAIT: Duration = Duration::from_secs(10);
/// How long a workspace edit waits for one resource operation (create / rename / delete).
const OP_WAIT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------- text edits

/// LSP text edits -> byte replacements for `doc`'s current buffer.
fn convert(wb: &Workbench, doc: DocId, edits: &[LspEdit]) -> Option<Vec<(std::ops::Range<usize>, String)>> {
    let b = &wb.docs.get(doc)?.buffer;
    Some(
        edits
            .iter()
            .map(|e| {
                let a = b.lsp_to_offset(e.range.start.line, e.range.start.character);
                let z = b.lsp_to_offset(e.range.end.line, e.range.end.character);
                (a.min(z)..a.max(z), e.new_text.clone())
            })
            .collect(),
    )
}

/// Apply LSP text edits to an open document as one undo step, through the workbench edit
/// path. `expected`: the buffer version the edits were computed against.
pub fn apply_text_edits(wb: &mut Workbench, doc: DocId, edits: &[LspEdit], expected: Option<u64>) -> Result<(), String> {
    let conv = convert(wb, doc, edits).ok_or_else(|| "document is not open".to_string())?;
    if conv.is_empty() {
        return Ok(());
    }
    wb.apply_edits(doc, &conv, EditOrigin::Lsp, expected, UndoGroup::Separate).map(|_| ()).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------- workspace edits

/// One step of a workspace edit, in the order the server listed them.
#[derive(Clone, Debug)]
enum Step {
    /// `version`: from `documentChanges` (must equal the version the server saw).
    Text { path: HostPath, edits: Vec<LspEdit>, version: Option<i32> },
    Res(HostOp),
}

/// A resource operation on the window's host: run locally by `fsops` on a worker, or by the
/// remote server (`ResourceOpReq`, the same `fsops` there, contained in the same roots).
#[derive(Clone, Debug)]
enum HostOp {
    Local(fsops::ResourceOp),
    Remote(ferrum_remote::RemoteResourceOp),
}

impl HostOp {
    fn paths(&self) -> Vec<HostPath> {
        use ferrum_remote::RemoteResourceOp as R;
        match self {
            HostOp::Local(op) => op.paths().into_iter().map(|p| HostPath::Local(p.to_path_buf())).collect(),
            HostOp::Remote(R::Create { path, .. } | R::Delete { path, .. }) => vec![HostPath::Remote(path.clone())],
            HostOp::Remote(R::Rename { from, to, .. }) => vec![HostPath::Remote(from.clone()), HostPath::Remote(to.clone())],
        }
    }

    /// Deletes something, or may replace an existing file (remote: an overwrite counts,
    /// whether or not the target exists: it cannot be checked here without a round trip).
    fn is_destructive(&self) -> bool {
        use ferrum_remote::RemoteResourceOp as R;
        match self {
            HostOp::Local(op) => op.is_destructive(),
            HostOp::Remote(R::Delete { .. }) => true,
            HostOp::Remote(R::Create { overwrite, .. } | R::Rename { overwrite, .. }) => *overwrite,
        }
    }
}

/// Buffer version of every open file document when the request that produced an edit
/// was made (rename, code actions): a document named in the edit that moved on since is
/// stale, and the whole edit is refused.
pub type Snapshot = HashMap<DocId, u64>;

/// The current versions of every open, loaded file document.
pub fn snapshot(wb: &Workbench) -> Snapshot {
    wb.docs.iter().filter(|d| d.is_ready() && !d.is_virtual() && d.is_file()).map(|d| (d.id, d.buffer.version())).collect()
}

/// Byte replacements for one document.
type Replacements = Vec<(std::ops::Range<usize>, String)>;

/// The answer of a resource operation: a local worker's channel, or the remote request id.
enum OpReply {
    Local(Receiver<Result<fsops::Applied, String>>),
    Remote(u64),
}

/// A text edit this job applied (kept for the rollback).
struct AppliedText {
    doc: DocId,
    /// Everything about the document before the job touched it (rollback restores it).
    before: crate::workbench::edit::DocSnapshot,
    after_version: u64,
    title: String,
}

/// A workspace edit in progress.
///
/// Text steps before the first resource operation (the *head*: every rename and almost
/// every code action) are all-or-nothing: every document they name is opened (loaded in a
/// background tab if needed), then ALL are validated (version snapshot, documentChanges
/// version, containment, edit validity), then all are applied in one synchronous pass — no
/// input can interleave. Any failure applies nothing; a failure after something was applied
/// rolls back (documents unchanged since), and documents opened only for the edit are
/// closed again. Resource operations and the text steps after them (the *tail*) run in
/// order on a worker; a failure there stops the job, rolls back the head where possible and
/// the message says exactly what was and was not applied.
pub struct EditJob {
    pub id: u64,
    head: Vec<(HostPath, Vec<LspEdit>, Option<i32>)>,
    head_done: bool,
    tail: VecDeque<Step>,
    /// Who to answer (`workspace/applyEdit`).
    reply: Option<(ServerKey, ServerRequestId)>,
    /// The requesting document and the buffer version the edit was computed for.
    primary: Option<(DocId, u64)>,
    snapshot: Option<Snapshot>,
    label: String,
    /// Author and group of every text edit of the job (one group across all its files).
    ctx: ferrum_text::oplog::EditContext,
    /// The workspace (or, without a folder, the server root) edits must stay inside.
    roots: Vec<HostPath>,
    /// Files outside `roots` / outside a trusted folder the user confirmed.
    allowed_outside: Vec<HostPath>,
    /// Documents this job opened, and their buffer version once loaded.
    opened: Vec<DocId>,
    loaded_at: HashMap<DocId, u64>,
    load_deadline: Instant,
    /// A tail file this job waits to load: (path, deadline).
    waiting_open: Option<(HostPath, Instant)>,
    /// A resource operation running on a worker (and its description).
    waiting_op: Option<(OpReply, String, Instant)>,
    /// A rename waiting for the lanes of the documents it moves (its move-book ticket, the
    /// deadline): the file is renamed only once a save of it that is being written is done.
    move_wait: Option<(u64, Instant)>,
    applied_texts: Vec<AppliedText>,
    done_ops: Vec<String>,
    errors: Vec<String>,
}

fn res_op(op: &ResourceOp, remote: bool) -> Option<HostOp> {
    if remote {
        return remote_res_op(op).map(HostOp::Remote);
    }
    let uri_to_path = |u: &ferrum_lsp::lsp_types::Uri| ferrum_lsp::uri::uri_to_path(u);
    Some(HostOp::Local(match op {
        ResourceOp::Create(c) => {
            let o = c.options.as_ref();
            fsops::ResourceOp::Create {
                path: uri_to_path(&c.uri)?,
                overwrite: o.and_then(|o| o.overwrite).unwrap_or(false),
                ignore_if_exists: o.and_then(|o| o.ignore_if_exists).unwrap_or(false),
            }
        }
        ResourceOp::Rename(r) => {
            let o = r.options.as_ref();
            fsops::ResourceOp::Rename {
                from: uri_to_path(&r.old_uri)?,
                to: uri_to_path(&r.new_uri)?,
                overwrite: o.and_then(|o| o.overwrite).unwrap_or(false),
                ignore_if_exists: o.and_then(|o| o.ignore_if_exists).unwrap_or(false),
            }
        }
        ResourceOp::Delete(d) => {
            let o = d.options.as_ref();
            fsops::ResourceOp::Delete {
                path: uri_to_path(&d.uri)?,
                recursive: o.and_then(|o| o.recursive).unwrap_or(false),
                ignore_if_not_exists: o.and_then(|o| o.ignore_if_not_exists).unwrap_or(false),
            }
        }
    }))
}

/// The same operation on remote paths (the server's file URIs).
fn remote_res_op(op: &ResourceOp) -> Option<ferrum_remote::RemoteResourceOp> {
    use ferrum_remote::RemoteResourceOp as R;
    let rp = |u: &ferrum_lsp::lsp_types::Uri| super::backend::host_path_of(u, true).and_then(|p| p.as_remote().cloned());
    Some(match op {
        ResourceOp::Create(c) => {
            let o = c.options.as_ref();
            R::Create { path: rp(&c.uri)?, overwrite: o.and_then(|o| o.overwrite).unwrap_or(false), ignore_if_exists: o.and_then(|o| o.ignore_if_exists).unwrap_or(false) }
        }
        ResourceOp::Rename(r) => {
            let o = r.options.as_ref();
            R::Rename {
                from: rp(&r.old_uri)?,
                to: rp(&r.new_uri)?,
                overwrite: o.and_then(|o| o.overwrite).unwrap_or(false),
                ignore_if_exists: o.and_then(|o| o.ignore_if_exists).unwrap_or(false),
            }
        }
        ResourceOp::Delete(d) => {
            let o = d.options.as_ref();
            R::Delete { path: rp(&d.uri)?, recursive: o.and_then(|o| o.recursive).unwrap_or(false), ignore_if_not_exists: o.and_then(|o| o.ignore_if_not_exists).unwrap_or(false) }
        }
    })
}

fn describe_op(op: &HostOp) -> String {
    let p = op.paths();
    let n = |i: usize| p.get(i).map(|p| p.file_name().unwrap_or_else(|| p.display())).unwrap_or_default();
    use ferrum_remote::RemoteResourceOp as R;
    match op {
        HostOp::Local(fsops::ResourceOp::Create { .. }) | HostOp::Remote(R::Create { .. }) => format!("create {}", n(0)),
        HostOp::Local(fsops::ResourceOp::Rename { .. }) | HostOp::Remote(R::Rename { .. }) => format!("rename {} to {}", n(0), n(1)),
        HostOp::Local(fsops::ResourceOp::Delete { .. }) | HostOp::Remote(R::Delete { .. }) => format!("delete {}", n(0)),
    }
}

/// Display strings of host paths (dialogs list them).
fn shown(p: &[HostPath]) -> Vec<String> {
    p.iter().map(HostPath::display).collect()
}

/// Steps of `edit` in order. `documentChanges` wins over `changes` (LSP spec). `remote`: the
/// URIs are the remote host's (see `backend`).
fn steps_of(edit: &WorkspaceEdit, remote: bool) -> Result<Vec<Step>, String> {
    let uri_to_path = |u: &ferrum_lsp::lsp_types::Uri| super::backend::host_path_of(u, remote);
    let edits_of = |v: &[OneOf<LspEdit, ferrum_lsp::lsp_types::AnnotatedTextEdit>]| -> Vec<LspEdit> {
        v.iter()
            .map(|x| match x {
                OneOf::Left(e) => e.clone(),
                OneOf::Right(a) => a.text_edit.clone(),
            })
            .collect()
    };
    let mut out = Vec::new();
    let text = |e: &ferrum_lsp::lsp_types::TextDocumentEdit| -> Result<Step, String> {
        let path = uri_to_path(&e.text_document.uri).ok_or_else(|| format!("unsupported URI {}", e.text_document.uri.as_str()))?;
        Ok(Step::Text { path, edits: edits_of(&e.edits), version: e.text_document.version })
    };
    match &edit.document_changes {
        Some(DocumentChanges::Edits(list)) => {
            for e in list {
                out.push(text(e)?);
            }
        }
        Some(DocumentChanges::Operations(ops)) => {
            for op in ops {
                match op {
                    DocumentChangeOperation::Edit(e) => out.push(text(e)?),
                    DocumentChangeOperation::Op(r) => out.push(Step::Res(res_op(r, remote).ok_or("unsupported URI in a resource operation")?)),
                }
            }
        }
        None => {
            if let Some(ch) = &edit.changes {
                let mut v: Vec<_> = ch.iter().collect();
                v.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
                for (uri, e) in v {
                    let path = uri_to_path(uri).ok_or_else(|| format!("unsupported URI {}", uri.as_str()))?;
                    out.push(Step::Text { path, edits: e.clone(), version: None });
                }
            }
        }
    }
    Ok(out)
}

/// The open, loaded document for `path`.
fn open_doc(wb: &Workbench, path: &HostPath) -> Option<DocId> {
    wb.docs.by_host_path(path).filter(|id| wb.docs.get(*id).is_some_and(|d| d.is_ready() && !d.is_virtual()))
}

/// Buffer version an edit for `doc` must match for a `documentChanges` entry with a
/// version: the buffer version the server's copy reflects (if the server saw exactly that
/// version). `Ok(None)`: no version constraint from the entry.
fn expected_for(wb: &Workbench, doc: DocId, version: Option<i32>) -> Result<Option<u64>, String> {
    if let Some(v) = version {
        let s = wb.lsp.0.borrow();
        let t = s.docs.get(&doc).ok_or("the edit names a document version, but the document is not open on the server")?;
        let cur = wb.docs.get(doc).map(|d| d.buffer.version());
        if t.version != v || cur != Some(t.synced) {
            return Err(format!("version mismatch for {} (edit is for version {v}, document is at {})", t.path.display(), t.version));
        }
        return Ok(cur);
    }
    Ok(None)
}

/// The roots a server's edit must stay inside: the open folder, else the root of the
/// server that produced it.
fn edit_roots(wb: &Workbench, primary: Option<(DocId, u64)>, reply: Option<&(ServerKey, ServerRequestId)>) -> Vec<HostPath> {
    if let Some(root) = wb.workspace.as_ref().map(|w| w.root.clone()) {
        return vec![root];
    }
    if let Some((k, _)) = reply {
        return vec![k.root.clone()];
    }
    primary.and_then(|(d, _)| wb.lsp.0.borrow().docs.get(&d).map(|t| t.server.root.clone())).into_iter().collect()
}

/// THE containment check for everything a server's edit touches (text edits and resource
/// operations alike): `path` is fully resolved (`..`, symlinks of existing components —
/// the final one included for text edits: they write through it) at the time of the
/// operation and must lie inside `roots` and in a trusted location. Returns the resolved
/// path or why not.
fn contained(path: &HostPath, roots: &[HostPath]) -> Result<HostPath, String> {
    match path {
        HostPath::Local(p) => {
            let roots: Vec<PathBuf> = roots.iter().filter_map(|r| r.as_local().map(Path::to_path_buf)).collect();
            contained_local(p, &roots).map(HostPath::Local)
        }
        // A remote path is decided on its normalized text (the server resolves symlinks when
        // a document loads: its canonical path is what is checked once open; resource
        // operations are checked again, resolved, by `fsops` on the server). Remote roots
        // exist only for a trusted folder (no language server runs otherwise).
        HostPath::Remote(r) => {
            let n = HostPath::Remote(crate::host::path::normalize_remote(r));
            if roots.iter().any(|root| root.is_remote() && n.starts_with(root) && n != *root) {
                Ok(n)
            } else {
                Err(format!("{} is outside the workspace", n.display()))
            }
        }
    }
}

/// The local containment check (see [`contained`]).
pub fn contained_local(path: &Path, roots: &[PathBuf]) -> Result<PathBuf, String> {
    // Windows: decided on the text first: a device / stream path is never a file, and a
    // path on another drive or share is not touched at all (resolving a UNC path would
    // authenticate to that server).
    if let Some(why) = ferrum_platform::paths::io_refusal(path) {
        return Err(why);
    }
    if !ferrum_platform::paths::same_volume_as_any(path, roots) {
        return Err(format!("{} is outside the workspace", path.display()));
    }
    let real = match ferrum_platform::paths::canonicalize(path) {
        Ok(r) => r,
        Err(_) => fsops::resolve(path)?,
    };
    fsops::inside_roots(&real, roots)?;
    if !crate::trust::code_allowed(&real) {
        return Err(format!("{} is not in a trusted folder", real.display()));
    }
    Ok(real)
}

fn outside_ok(job: &EditJob, path: &HostPath) -> Result<(), String> {
    match contained(path, &job.roots) {
        Ok(_) => Ok(()),
        Err(e) => {
            let n = path.normalized();
            if job.allowed_outside.contains(&n) { Ok(()) } else { Err(e) }
        }
    }
}

/// Apply a `WorkspaceEdit`. `primary`: the document (and buffer version) the request that
/// produced it was computed for (rename, code action); `snapshot`: every open document's
/// version at request time; `reply`: answer this `workspace/applyEdit` request when done.
/// Returns false if the edit was refused or failed right away (the reason was shown /
/// answered).
pub fn apply_workspace_edit(
    wb: &mut Workbench,
    cx: &mut Cx,
    edit: &WorkspaceEdit,
    label: Option<&str>,
    primary: Option<(DocId, u64)>,
    reply: Option<(ServerKey, ServerRequestId)>,
) -> bool {
    apply_workspace_edit_at(wb, cx, edit, label, primary, None, reply)
}

/// [`apply_workspace_edit`] with the request-time [`Snapshot`].
pub fn apply_workspace_edit_at(
    wb: &mut Workbench,
    cx: &mut Cx,
    edit: &WorkspaceEdit,
    label: Option<&str>,
    primary: Option<(DocId, u64)>,
    snapshot: Option<Snapshot>,
    reply: Option<(ServerKey, ServerRequestId)>,
) -> bool {
    let label = label.unwrap_or("edit").to_string();
    let refuse = |wb: &mut Workbench, reply: Option<(ServerKey, ServerRequestId)>, why: String| {
        answer(wb, reply.as_ref(), Err(why.clone()));
        wb.notify(Level::Warning, &format!("Could not apply {label}: {why}. Nothing was changed."));
        false
    };
    let steps = match steps_of(edit, wb.host.is_remote()) {
        Ok(s) => s,
        Err(e) => return refuse(wb, reply, e),
    };
    // Up-front checks: resource operations stay inside the workspace (they are checked again
    // at the time they run); text edits outside it need the user's confirmation.
    let roots = edit_roots(wb, primary, reply.as_ref());
    let mut files: Vec<HostPath> = Vec::new();
    let mut outside: Vec<HostPath> = Vec::new();
    let mut sensitive: Vec<HostPath> = Vec::new();
    let mut linked: Vec<HostPath> = Vec::new();
    // Open documents with unsaved changes that a delete removes the file of.
    let mut unsaved_deleted: Vec<HostPath> = Vec::new();
    let mut destructive = false;
    let mut first_res = None;
    for (i, st) in steps.iter().enumerate() {
        match st {
            Step::Res(op) => {
                first_res.get_or_insert(i);
                // The same containment check as text edits (fully resolved, trusted, inside
                // the roots); `fsops::apply` checks again when the operation runs.
                for p in op.paths() {
                    if let Err(e) = contained(&p, &roots) {
                        return refuse(wb, reply, e);
                    }
                    files.push(p);
                }
                if let Some(why) = removes_repository(op, &roots) {
                    return refuse(wb, reply, why);
                }
                for p in op.paths() {
                    if in_sensitive_dir(&p, &roots) {
                        sensitive.push(p.normalized());
                    }
                }
                destructive |= op.is_destructive();
                if matches!(op, HostOp::Local(fsops::ResourceOp::Delete { .. }) | HostOp::Remote(ferrum_remote::RemoteResourceOp::Delete { .. })) {
                    for p in op.paths() {
                        let p = p.normalized();
                        for d in wb.docs.iter().filter(|d| d.is_dirty()) {
                            if let Some(h) = d.host_path().filter(|h| h.starts_with(&p)) {
                                unsaved_deleted.push(h);
                            }
                        }
                    }
                }
            }
            Step::Text { path, version, .. } => {
                files.push(path.clone());
                if contained(path, &roots).is_err() {
                    outside.push(path.normalized());
                }
                if in_sensitive_dir(path, &roots) {
                    sensitive.push(path.normalized());
                }
                if path.as_local().is_some_and(hard_linked) {
                    linked.push(path.normalized());
                }
                if first_res.is_none() && version.is_some_and(|v| v >= 0) && open_doc(wb, path).is_none() {
                    return refuse(wb, reply, format!("{} is not open (the edit names a version)", path.display()));
                }
            }
        }
    }
    files.sort();
    files.dedup();
    for l in [&mut outside, &mut sensitive, &mut linked, &mut unsaved_deleted] {
        l.sort();
        l.dedup();
    }
    let split = first_res.unwrap_or(steps.len());
    let mut head = Vec::new();
    let mut tail = VecDeque::new();
    for (i, st) in steps.into_iter().enumerate() {
        match st {
            Step::Text { path, edits, version } if i < split => head.push((path, edits, version)),
            other => tail.push_back(other),
        }
    }
    let id = {
        let mut s = wb.lsp.0.borrow_mut();
        s.next_job += 1;
        s.next_job
    };
    // Server-initiated edits, renames and code actions are told apart in the op log.
    let tool = if reply.is_some() {
        ferrum_text::oplog::ToolKind::LspOther
    } else if label == "rename" {
        ferrum_text::oplog::ToolKind::LspRename
    } else {
        ferrum_text::oplog::ToolKind::LspCodeAction
    };
    let job = EditJob {
        id,
        head,
        head_done: false,
        tail,
        reply,
        primary,
        snapshot,
        label: label.clone(),
        ctx: ferrum_text::oplog::EditContext::new(ferrum_text::oplog::Author::Tool(tool), ferrum_text::oplog::GroupId::fresh()),
        roots,
        allowed_outside: Vec::new(),
        opened: Vec::new(),
        loaded_at: HashMap::new(),
        load_deadline: Instant::now() + OPEN_WAIT,
        waiting_open: None,
        waiting_op: None,
        move_wait: None,
        applied_texts: Vec::new(),
        done_ops: Vec::new(),
        errors: Vec::new(),
    };
    let multi_destructive = destructive && files.len() > 1;
    let mut asks = Vec::new();
    if !outside.is_empty() {
        asks.push(Ask::Outside(outside));
    }
    if !sensitive.is_empty() {
        asks.push(Ask::Sensitive(sensitive));
    }
    if !linked.is_empty() {
        asks.push(Ask::HardLinked(linked));
    }
    if multi_destructive {
        asks.push(Ask::Destructive(files));
    }
    // A delete of a file whose editor has unsaved changes is never done without telling
    // (one file or several; the editors keep their text, marked deleted).
    if !unsaved_deleted.is_empty() {
        asks.push(Ask::DeletesUnsaved(unsaved_deleted));
    }
    if asks.is_empty() {
        return start_job(wb, cx, job);
    }
    confirm_job(wb, cx, job, asks);
    true
}

/// Is `name` a `.git` / `.vscode` directory name? Case-insensitive: on a case-insensitive
/// file system `.GIT` is the repository too. Windows also: `.git.` / `.git ` (Win32 strips
/// trailing dots and spaces), 8.3 aliases (`GIT~1`) and stream suffixes.
fn sensitive_name(c: &std::ffi::OsStr) -> bool {
    c.to_str().is_some_and(|n| {
        n.eq_ignore_ascii_case(".git")
            || n.eq_ignore_ascii_case(".vscode")
            || (cfg!(windows) && (ferrum_platform::winpath::ntfs_name_is(n, ".git") || ferrum_platform::winpath::ntfs_name_is(n, ".vscode")))
    })
}

/// `core.hooksPath` of a git config file's text (`[core]` section only).
fn hooks_path_of(config: &str) -> Option<String> {
    let mut in_core = false;
    let mut found = None;
    for line in config.lines() {
        let l = line.trim();
        if let Some(inner) = l.strip_prefix('[') {
            let name = inner.split([']', ' ', '"']).next().unwrap_or("");
            in_core = name.eq_ignore_ascii_case("core") && l.contains(']') && !inner.contains('"');
        } else if in_core && let Some((k, v)) = l.split_once('=') && k.trim().eq_ignore_ascii_case("hookspath") {
            let v = v.trim().trim_matches('"').trim();
            if !v.is_empty() {
                found = Some(v.to_string());
            }
        }
    }
    found
}

/// Small text file next to a repository (a `.git` file, a config): `None` when it is not a
/// regular file or too big.
fn small_text(p: &Path) -> Option<String> {
    std::fs::metadata(p).ok().filter(|m| m.is_file() && m.len() <= 256 * 1024)?;
    std::fs::read_to_string(p).ok()
}

/// Directories besides `.git` / `.vscode` where a write runs code or changes what runs:
/// the real git directory a `.git` FILE names (`gitdir: ...`, worktrees and submodules) and
/// its common directory, and a configured `core.hooksPath` that lies inside a root.
fn extra_sensitive_dirs(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for r in roots {
        let dot_git = r.join(".git");
        let mut git_dirs: Vec<PathBuf> = Vec::new();
        if dot_git.is_dir() {
            git_dirs.push(dot_git.clone());
        } else if let Some(t) = small_text(&dot_git)
            && let Some(rest) = t.lines().next().and_then(|l| l.strip_prefix("gitdir:"))
        {
            let g = r.join(rest.trim());
            out.push(crate::docs::normalize_path(&g));
            git_dirs.push(g);
        }
        for g in git_dirs.clone() {
            if let Some(c) = small_text(&g.join("commondir")) {
                let c = g.join(c.trim());
                out.push(crate::docs::normalize_path(&c));
                git_dirs.push(c);
            }
        }
        for g in git_dirs {
            if let Some(h) = small_text(&g.join("config")).and_then(|t| hooks_path_of(&t)) {
                let h = if h.starts_with('~') { continue } else { r.join(&h) };
                let h = crate::docs::normalize_path(&h);
                if ferrum_platform::paths::starts_with(&h, r) {
                    out.push(h);
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Is `path` inside a `.git` or `.vscode` directory below one of `roots` (repository
/// internals, hooks; workspace configuration), the real git directory a `.git` file names,
/// or a configured hooks directory? Names compare case-insensitively. Compared lexically
/// AND on the resolved path.
fn in_sensitive_dir(path: &HostPath, roots: &[HostPath]) -> bool {
    match path {
        HostPath::Local(p) => {
            let roots: Vec<PathBuf> = roots.iter().filter_map(|r| r.as_local().map(Path::to_path_buf)).collect();
            in_sensitive_dir_local(p, &roots)
        }
        // Remote: lexically (names compared case-insensitively, like local).
        HostPath::Remote(_) => {
            let n = path.normalized();
            roots.iter().any(|r| n.relative_to(r).is_some_and(|rel| rel.split('/').any(|c| c.eq_ignore_ascii_case(".git") || c.eq_ignore_ascii_case(".vscode"))))
        }
    }
}

fn in_sensitive_dir_local(path: &Path, roots: &[PathBuf]) -> bool {
    let extra = extra_sensitive_dirs(roots);
    let check = |p: &Path| {
        use ferrum_platform::paths::{starts_with, strip_prefix};
        roots.iter().any(|r| strip_prefix(p, r).is_some_and(|rel| rel.components().any(|c| sensitive_name(c.as_os_str()))))
            || extra.iter().any(|e| starts_with(p, e) || fsops::resolve(e).is_ok_and(|e| starts_with(p, &e)))
    };
    let norm = crate::docs::normalize_path(path);
    check(&norm) || fsops::resolve(path).is_ok_and(|r| check(&r))
}

/// A resource operation that would delete (or move away) a workspace root's `.git`, or a
/// folder containing it, or replace it (a Rename / Create with `overwrite` whose target is
/// `.git`, or a folder containing it): refused outright.
fn removes_repository(op: &HostOp, roots: &[HostPath]) -> Option<String> {
    let op = match op {
        HostOp::Local(op) => op,
        HostOp::Remote(r) => return removes_remote_repository(r, roots),
    };
    let roots: Vec<PathBuf> = roots.iter().filter_map(|r| r.as_local().map(Path::to_path_buf)).collect();
    let roots = &roots[..];
    let mut targets: Vec<(&PathBuf, &str)> = Vec::new();
    match op {
        fsops::ResourceOp::Delete { path, .. } => targets.push((path, "remove")),
        fsops::ResourceOp::Rename { from, to, overwrite, .. } => {
            targets.push((from, "remove"));
            if *overwrite {
                targets.push((to, "replace"));
            }
        }
        fsops::ResourceOp::Create { path, overwrite, .. } => {
            if *overwrite {
                targets.push((path, "replace"));
            }
        }
    }
    targets.into_iter().find_map(|(target, verb)| {
        let norm = crate::docs::normalize_path(target);
        let real = fsops::resolve(target).unwrap_or_else(|_| norm.clone());
        roots.iter().find_map(|r| {
            let git = r.join(".git");
            // Case-insensitive name: a `.GIT` target is the same directory on such systems.
            use ferrum_platform::paths::{eq, starts_with};
            let named = |p: &Path| p.parent().is_some_and(|par| eq(par, r)) && p.file_name().is_some_and(sensitive_git_name);
            ((git.exists() && (starts_with(&git, &norm) || starts_with(&git, &real))) || named(&norm) || named(&real))
                .then(|| format!("it would {verb} the repository {} (refused)", crate::pathfmt::path(&git)))
        })
    })
}

#[cfg(test)]
fn removes_repository_local(op: &fsops::ResourceOp, roots: &[PathBuf]) -> Option<String> {
    let roots: Vec<HostPath> = roots.iter().cloned().map(HostPath::Local).collect();
    removes_repository(&HostOp::Local(op.clone()), &roots)
}

/// [`removes_repository`] for a remote operation: lexical (the target is `<root>/.git`, in
/// any letter case, or a folder containing it).
fn removes_remote_repository(op: &ferrum_remote::RemoteResourceOp, roots: &[HostPath]) -> Option<String> {
    use ferrum_remote::RemoteResourceOp as R;
    let mut targets: Vec<(&ferrum_remote::RemotePath, &str)> = Vec::new();
    match op {
        R::Delete { path, .. } => targets.push((path, "remove")),
        R::Rename { from, to, overwrite, .. } => {
            targets.push((from, "remove"));
            if *overwrite {
                targets.push((to, "replace"));
            }
        }
        R::Create { path, overwrite, .. } => {
            if *overwrite {
                targets.push((path, "replace"));
            }
        }
    }
    targets.into_iter().find_map(|(t, verb)| {
        let t = HostPath::Remote(crate::host::path::normalize_remote(t));
        roots.iter().find_map(|r| {
            let git = r.join(".git");
            let named = t.parent().as_ref() == Some(r) && t.file_name().is_some_and(|n| n.eq_ignore_ascii_case(".git"));
            (git.starts_with(&t) || named).then(|| format!("it would {verb} the repository {} (refused)", crate::pathfmt::escape(&git.display())))
        })
    })
}

/// An existing file with more than one hard link: writing it changes the other names too
/// (possibly outside the workspace).
fn hard_linked(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file()) && ferrum_platform::fsid::link_count(path).is_ok_and(|n| n > 1)
}

/// `.git` as a file name (case-insensitive; Windows: NTFS aliases too, see [`sensitive_name`]).
fn sensitive_git_name(n: &std::ffi::OsStr) -> bool {
    n.to_str().is_some_and(|n| n.eq_ignore_ascii_case(".git") || (cfg!(windows) && ferrum_platform::winpath::ntfs_name_is(n, ".git")))
}

/// One confirmation a workspace edit needs before it runs.
enum Ask {
    /// Text edits outside the workspace.
    Outside(Vec<HostPath>),
    /// Anything under `.git/**` or `.vscode/**`.
    Sensitive(Vec<HostPath>),
    /// Text edits of files with several hard links.
    HardLinked(Vec<HostPath>),
    /// Deletes / overwrites across several files.
    Destructive(Vec<HostPath>),
    /// Deletes files open with unsaved changes.
    DeletesUnsaved(Vec<HostPath>),
}

/// Ask the `asks` one after another (each lists its paths: escaped, middle-truncated,
/// "… and N more"); Cancel is the default of every dialog and "Apply" is irreversible.
/// Any Cancel answers the server "cancelled by the user" and applies nothing.
fn confirm_job(wb: &mut Workbench, cx: &mut Cx, mut job: EditJob, mut asks: Vec<Ask>) {
    if asks.is_empty() {
        start_job(wb, cx, job);
        return;
    }
    let ask = asks.remove(0);
    let label = crate::pathfmt::escape(&job.label);
    let plural = |n: usize| if n == 1 { "" } else { "s" };
    let (message, detail) = match &ask {
        Ask::Outside(p) => (
            format!("'{label}' changes {} file{} outside the workspace. Apply it?", p.len(), plural(p.len())),
            format!("{}\nThese files are not in a trusted workspace folder.", crate::pathfmt::path_lines(&shown(p), 6)),
        ),
        Ask::Sensitive(p) => (
            format!("'{label}' changes {} file{} in .git or .vscode. Apply it?", p.len(), plural(p.len())),
            format!(
                "{}\nRepository internals (hooks, config) and workspace settings can make programs run.",
                crate::pathfmt::path_lines(&shown(p), 6)
            ),
        ),
        Ask::HardLinked(p) => (
            format!("'{label}' changes {} file{} with other hard links. Apply it?", p.len(), plural(p.len())),
            format!(
                "{}\nThe same file is also reachable under another name (possibly outside the workspace); that copy changes too.",
                crate::pathfmt::path_lines(&shown(p), 6)
            ),
        ),
        Ask::Destructive(p) => (
            format!("'{label}' deletes or overwrites files across {} files. Apply it?", p.len()),
            format!("{}\nDeleted and overwritten files go to the trash.", crate::pathfmt::path_lines(&shown(p), 6)),
        ),
        Ask::DeletesUnsaved(p) => (
            format!("'{label}' deletes {} file{} with unsaved changes. Apply it?", p.len(), plural(p.len())),
            format!("{}\nThe files go to the trash; their editors keep your unsaved changes, marked deleted.", crate::pathfmt::path_lines(&shown(p), 6)),
        ),

    };
    if let Ask::Outside(p) = &ask {
        job.allowed_outside = p.clone();
        job.allowed_outside.sort();
    }
    let job = RefCell::new(Some((job, asks)));
    wb.show_modal(
        crate::modal::Modal::new(&message, &detail, &["Apply", "Cancel"], 1, move |wb, cx, c| {
            let Some((mut job, asks)) = job.borrow_mut().take() else { return };
            if c == 0 {
                confirm_job(wb, cx, job, asks);
            } else {
                job.allowed_outside.clear();
                answer(wb, job.reply.as_ref(), Err("cancelled by the user".into()));
            }
        })
        .irreversible(0),
    );
    cx.request_redraw();
}

/// Queue `job` and advance it; false if it already finished with an error.
fn start_job(wb: &mut Workbench, cx: &mut Cx, job: EditJob) -> bool {
    let id = job.id;
    wb.lsp.0.borrow_mut().edit_jobs.push(job);
    let finished = drive_jobs(wb, cx);
    !finished.iter().any(|(j, ok)| *j == id && !ok)
}

/// Answer a `workspace/applyEdit` request.
fn answer(wb: &Workbench, reply: Option<&(ServerKey, ServerRequestId)>, res: Result<(), String>) {
    let Some((server, req)) = reply else { return };
    let s = wb.lsp.0.borrow();
    if let Some(c) = s.manager.as_ref().and_then(|m| m.client(server)) {
        match &res {
            Ok(()) => c.respond_apply_edit(req, true, None),
            Err(e) => c.respond_apply_edit(req, false, Some(e)),
        }
    }
}

/// Advance every workspace edit job as far as possible (called after starting one and on
/// every wake: files finished loading, resource operations finished). Returns the jobs
/// that finished: (id, succeeded).
pub fn drive_jobs(wb: &mut Workbench, cx: &mut Cx) -> Vec<(u64, bool)> {
    let jobs = std::mem::take(&mut wb.lsp.0.borrow_mut().edit_jobs);
    let mut keep = Vec::new();
    let mut finished = Vec::new();
    for mut job in jobs {
        if advance(wb, cx, &mut job) {
            finish(wb, &mut job);
            finished.push((job.id, job.errors.is_empty()));
        } else {
            keep.push(job);
        }
    }
    // A waiting job is driven again by a wake (load finished, worker done) or, if none
    // comes, by a timer at its earliest deadline: no job waits unbounded.
    let next = keep
        .iter()
        .filter_map(|j| {
            [j.waiting_op.as_ref().map(|w| w.2), j.waiting_open.as_ref().map(|w| w.1), (!j.head_done).then_some(j.load_deadline)]
                .into_iter()
                .flatten()
                .min()
        })
        .min();
    if let Some(t) = next {
        wb.timers.request(cx, t.saturating_duration_since(Instant::now()) + Duration::from_millis(10), TIMER_EDIT_JOB);
    }
    // Jobs started while we ran (none normally) are kept too.
    let mut s = wb.lsp.0.borrow_mut();
    keep.append(&mut s.edit_jobs);
    s.edit_jobs = keep;
    finished
}

/// Tell the user / the server how a finished job went.
fn finish(wb: &mut Workbench, job: &mut EditJob) {
    // What stays applied is final: its ops become committed history.
    for a in &job.applied_texts {
        wb.commit_doc(&a.before);
    }
    if job.errors.is_empty() {
        answer(wb, job.reply.as_ref(), Ok(()));
        return;
    }
    let why = job.errors.join("; ");
    let applied: Vec<String> = job.applied_texts.iter().map(|a| format!("edits in {}", a.title)).chain(job.done_ops.iter().cloned()).collect();
    let msg = if applied.is_empty() {
        format!("Could not apply {}: {why}. Nothing was changed.", job.label)
    } else {
        let not: Vec<String> = job.tail.iter().map(|s| match s {
            Step::Res(op) => describe_op(op),
            Step::Text { path, .. } => format!("edits in {}", path.file_name().unwrap_or_default()),
        }).collect();
        partial_message(&job.label, &why, &applied, &not)
    };
    wb.notify(Level::Warning, &msg);
    answer(wb, job.reply.as_ref(), Err(why));
}

/// The message of a partly applied edit: what was applied and, when known, what was not
/// (the clause is dropped when nothing is left to list).
fn partial_message(label: &str, why: &str, applied: &[String], not: &[String]) -> String {
    format!(
        "{label} was only partly applied: {why}. Applied: {}.{}",
        applied.join(", "),
        if not.is_empty() { String::new() } else { format!(" Not applied: {}.", not.join(", ")) }
    )
}

/// Roll back the text edits this job applied (documents unchanged since) and close
/// documents it opened.
///
/// **Invariant**: after a failed edit every participating document is byte-identical AND
/// state-identical to before — text, dirty flag / saved state, undo / redo stacks (the
/// server's edit is not in the history: Ctrl+Z cannot bring it back), every view's
/// selections, scroll and preview flag — and the LSP mirror sees one more change with a
/// newer version. This is a snapshot restore (`Workbench::restore_doc` over
/// `Buffer::restore`), never a second edit: while the snapshot's hold is open the ops are
/// dropped; once committed (the head commits before the tail waits) they are compensated
/// by `Rollback` ops. Edits that cannot be rolled back (the user typed since, or the
/// restore refused with `HistoryChanged`) stay in `applied_texts` so the message names them.
fn roll_back(wb: &mut Workbench, job: &mut EditJob) {
    let mut kept = Vec::new();
    while let Some(a) = job.applied_texts.pop() {
        let same = wb.docs.get(a.doc).is_some_and(|d| d.buffer.version() == a.after_version);
        if !(same && wb.restore_doc(&a.before, EditOrigin::Lsp).is_ok()) {
            kept.push(a);
        }
    }
    kept.reverse();
    job.applied_texts = kept;
    for d in std::mem::take(&mut job.opened) {
        let untouched = !job.applied_texts.iter().any(|a| a.doc == d);
        if untouched && wb.docs.get(d).is_some_and(|x| !x.is_dirty()) {
            wb.close_doc_views(d);
        }
    }
}

/// The job's rename is over (performed, skipped, failed, given up): its move-book entry goes
/// and the lanes that waited for it go on.
fn end_move(wb: &mut Workbench, job: &mut EditJob) {
    if let Some((t, _)) = job.move_wait.take() {
        wb.cancel_move(t);
    }
}

/// Stop the job with `why`: roll back what it applied. Returns true (finished).
fn fail(wb: &mut Workbench, job: &mut EditJob, why: String) -> bool {
    end_move(wb, job);
    job.errors.push(why);
    roll_back(wb, job);
    true
}

/// The head (see [`EditJob`]): open every document, validate everything, apply in one pass.
/// Returns Some(finished) when it settled, None while waiting for loads.
fn advance_head(wb: &mut Workbench, cx: &mut Cx, job: &mut EditJob) -> Option<bool> {
    // 1. Every named document open and loaded.
    let mut waiting = false;
    let paths: Vec<HostPath> = job.head.iter().map(|(p, ..)| p.normalized()).collect();
    for p in &paths {
        match wb.docs.by_host_path(p).and_then(|id| wb.docs.get(id).map(|d| (id, d.load.clone()))) {
            Some((id, crate::docs::LoadState::Ready)) => {
                // A remote file opened for the edit that turned out not to exist.
                if job.opened.contains(&id) && wb.docs.get(id).is_some_and(|d| d.is_remote() && d.disk.is_none() && !d.is_dirty()) {
                    return Some(fail(wb, job, format!("{} does not exist", p.display())));
                }
                if job.opened.contains(&id) && !job.loaded_at.contains_key(&id) {
                    let v = wb.docs.get(id).map(|d| d.buffer.version()).unwrap_or(0);
                    job.loaded_at.insert(id, v);
                }
            }
            Some((_, crate::docs::LoadState::Loading)) => waiting = true,
            Some((_, crate::docs::LoadState::Failed(e))) => return Some(fail(wb, job, format!("could not open {}: {e}", p.display()))),
            None => {
                if let Err(e) = outside_ok(job, p) {
                    return Some(fail(wb, job, e));
                }
                if p.as_local().is_some_and(|l| !l.is_file()) {
                    return Some(fail(wb, job, format!("{} does not exist", p.display())));
                }
                open_in_background(wb, cx, p);
                match wb.docs.by_host_path(p) {
                    Some(id) => {
                        job.opened.push(id);
                        waiting = true;
                    }
                    None => return Some(fail(wb, job, format!("could not open {}", p.display()))),
                }
            }
        }
    }
    if waiting {
        if Instant::now() > job.load_deadline {
            return Some(fail(wb, job, "timed out opening the files it changes".into()));
        }
        return None;
    }
    // 2. Validate ALL before touching any.
    let mut plan: Vec<(DocId, Replacements, u64)> = Vec::new();
    let mut stale: Vec<String> = Vec::new();
    for ((path, edits, version), norm) in job.head.iter().zip(&paths) {
        let Some(doc) = open_doc(wb, norm) else {
            return Some(fail(wb, job, format!("could not open {}", path.display())));
        };
        let (cur, title, dirty, real) = match wb.docs.get(doc) {
            Some(d) => (d.buffer.version(), d.title(), d.is_dirty(), d.host_path().unwrap_or_else(|| norm.clone())),
            None => continue,
        };
        // Containment on the resolved real path, now.
        if let Err(e) = outside_ok(job, &real) {
            return Some(fail(wb, job, e));
        }
        let mut is_stale = match (job.snapshot.as_ref().and_then(|s| s.get(&doc)), job.loaded_at.get(&doc)) {
            (Some(v), _) => *v != cur,
            (None, Some(v)) => *v != cur,
            // Opened by the user after the request: only an unmodified buffer matches what
            // the server computed against.
            (None, None) => job.snapshot.is_some() && dirty,
        };
        if let Some((pd, pv)) = job.primary
            && pd == doc
            && pv != cur
        {
            is_stale = true;
        }
        // `workspace/applyEdit` with plain `changes`: the server must have seen the buffer
        // as it is now (its copy is what it computed against).
        if job.snapshot.is_none()
            && job.reply.is_some()
            && version.is_none()
            && wb.lsp.0.borrow().docs.get(&doc).is_some_and(|t| t.synced != cur)
        {
            is_stale = true;
        }
        match expected_for(wb, doc, *version) {
            Ok(Some(v)) if v != cur => is_stale = true,
            Ok(_) => {}
            Err(e) => return Some(fail(wb, job, e)),
        }
        if is_stale {
            stale.push(title);
            continue;
        }
        let Some(conv) = convert(wb, doc, edits) else { continue };
        if let Some(d) = wb.docs.get(doc) {
            if let Some(r) = &d.read_only {
                return Some(fail(wb, job, format!("{title} is read-only ({r})")));
            }
            if let Err(e) = d.buffer.validate_edits(&conv) {
                return Some(fail(wb, job, format!("invalid edit for {}: {e:?}", path.display())));
            }
        }
        plan.push((doc, conv, cur));
    }
    if !stale.is_empty() {
        return Some(fail(wb, job, format!("{} changed while the language server computed it", stale.join(", "))));
    }
    // 3. Apply all in one pass (no input can interleave).
    for (doc, conv, cur) in plan {
        if conv.is_empty() {
            continue;
        }
        let (Some(before), Some(title)) = (wb.snapshot_doc(doc), wb.docs.get(doc).map(|d| d.title())) else { continue };
        let ctx = job.ctx;
        match wb.with_edit_context(ctx, |wb| wb.apply_edits(doc, &conv, EditOrigin::Lsp, Some(cur), UndoGroup::Separate)) {
            Ok(_) => {
                let after_version = wb.docs.get(doc).map(|d| d.buffer.version()).unwrap_or(0);
                job.applied_texts.push(AppliedText { doc, before, after_version, title });
            }
            Err(e) => return Some(fail(wb, job, format!("{title}: {e}"))),
        }
    }
    // 4. Commit before anything can wait: the holds cover only this synchronous pass, so
    // the user's typing while the tail waits (loads, file operations) is journaled and
    // budgeted as usual. A later failure still rolls the head back (compensating ops).
    for a in &job.applied_texts {
        wb.commit_doc(&a.before);
    }
    job.head_done = true;
    Some(false)
}

/// Run `job` until it has to wait. Returns true when it is finished.
fn advance(wb: &mut Workbench, cx: &mut Cx, job: &mut EditJob) -> bool {
    if !job.head_done {
        match advance_head(wb, cx, job) {
            None => return false,
            Some(true) => return true,
            Some(false) => {}
        }
    }
    // A resource operation in flight.
    if let Some((reply, what, deadline)) = &job.waiting_op {
        let got = match reply {
            OpReply::Local(rx) => rx.try_recv().map(|r| {
                r.map(|a| match a {
                    fsops::Applied::Renamed { from, to } => Some((HostPath::Local(from), Some(HostPath::Local(to)))),
                    fsops::Applied::Deleted(p) => Some((HostPath::Local(p), None)),
                    fsops::Applied::Created(_) | fsops::Applied::Skipped => None,
                })
            }),
            OpReply::Remote(id) => match wb.docs.take_remote_resource_result(*id) {
                Some(r) => Ok(r.map(|a| match a {
                    ferrum_remote::ResourceApplied::Renamed { from, to } => Some((HostPath::Remote(from), Some(HostPath::Remote(to)))),
                    ferrum_remote::ResourceApplied::Deleted(p) => Some((HostPath::Remote(p), None)),
                    _ => None,
                })),
                None if wb.docs.remote_generation().is_none() => Err(crossbeam_channel::TryRecvError::Disconnected),
                None => Err(crossbeam_channel::TryRecvError::Empty),
            },
        };
        match got {
            Ok(Ok(applied)) => {
                job.done_ops.push(what.clone());
                job.waiting_op = None;
                match applied {
                    Some((from, Some(to))) => wb.host_files_moved(&from, &to),
                    Some((p, None)) => wb.host_files_deleted(&p),
                    None => {}
                }
                end_move(wb, job);
            }
            Ok(Err(e)) => {
                job.waiting_op = None;
                return fail(wb, job, e); // later steps depend on this one
            }
            Err(crossbeam_channel::TryRecvError::Empty) if Instant::now() <= *deadline => return false,
            Err(crossbeam_channel::TryRecvError::Empty) => {
                // A file operation that never returns (a hung network mount) must not keep
                // the job — and the edits it applied — waiting for the whole session.
                let why = format!("{what} did not finish within {} s", OP_WAIT.as_secs());
                job.waiting_op = None;
                return fail(wb, job, why);
            }
            Err(crossbeam_channel::TryRecvError::Disconnected) => {
                job.waiting_op = None;
                return fail(wb, job, "resource operation worker died".into());
            }
        }
    }
    while let Some(step) = job.tail.front().cloned() {
        match step {
            Step::Res(op) => {
                // A rename goes through the move book: it waits for the lanes of the open
                // documents it moves (a save being written finishes first), bounded.
                let renames = matches!(op, HostOp::Local(fsops::ResourceOp::Rename { .. }) | HostOp::Remote(ferrum_remote::RemoteResourceOp::Rename { .. }));
                // A delete too: the saves of the documents it removes that
                // are waiting are cancelled (they would create the file again), one being
                // written finishes first, and the documents are marked deleted after it.
                let deletes = matches!(op, HostOp::Local(fsops::ResourceOp::Delete { .. }) | HostOp::Remote(ferrum_remote::RemoteResourceOp::Delete { .. }));
                let paths = op.paths();
                let through_lane = match paths.as_slice() {
                    [from, to, ..] if renames => Some((from.clone(), Some(to.clone()))),
                    [p] if deletes => Some((p.clone(), None)),
                    _ => None,
                };
                if let Some((from, to)) = through_lane {
                    let (t, deadline) = match job.move_wait {
                        Some(w) => w,
                        None => {
                            let t = match &to {
                                Some(to) => wb.request_move(cx, &from, to, crate::docs::lane::MoveExec::Lsp),
                                None => wb.request_delete(cx, &from, crate::docs::lane::MoveExec::Lsp),
                            };
                            let Some(t) = t else {
                                return fail(wb, job, format!("{} overlaps a rename or delete that is still waiting", describe_op(&op)));
                            };
                            let w = (t, Instant::now() + OP_WAIT);
                            job.move_wait = Some(w);
                            w
                        }
                    };
                    if !wb.move_started(t) {
                        if Instant::now() > deadline {
                            let why = format!("{} did not start within {} s (the file is being saved)", describe_op(&op), OP_WAIT.as_secs());
                            return fail(wb, job, why);
                        }
                        return false;
                    }
                }
                job.tail.pop_front();
                let what = describe_op(&op);
                match op {
                    HostOp::Local(op) => {
                        let roots: Vec<PathBuf> = job.roots.iter().filter_map(|r| r.as_local().map(Path::to_path_buf)).collect();
                        let (tx, rx) = crossbeam_channel::bounded(1);
                        let waker = wb.waker.clone();
                        let spawned = std::thread::Builder::new().name("ferrum-lsp-fsop".into()).spawn(move || {
                            let _ = tx.send(fsops::apply(&op, &roots));
                            waker();
                        });
                        if spawned.is_err() {
                            return fail(wb, job, "cannot start a worker thread".into());
                        }
                        job.waiting_op = Some((OpReply::Local(rx), what, Instant::now() + OP_WAIT));
                    }
                    // Executed by the server (contained in the same roots, checked again there
                    // at the moment of the operation; deletes to the distro's trash).
                    HostOp::Remote(op) => {
                        let roots: Vec<ferrum_remote::RemotePath> = job.roots.iter().filter_map(|r| r.as_remote().cloned()).collect();
                        match wb.docs.remote_resource_op(&op, &roots) {
                            Some(id) => job.waiting_op = Some((OpReply::Remote(id), what, Instant::now() + OP_WAIT)),
                            None => return fail(wb, job, format!("not connected to {}", wb.host.label())),
                        }
                    }
                }
                return false;
            }
            Step::Text { path, edits, version } => {
                let norm = path.normalized();
                if let Err(e) = outside_ok(job, &norm) {
                    return fail(wb, job, e);
                }
                match open_doc(wb, &norm) {
                    Some(doc) => {
                        job.tail.pop_front();
                        job.waiting_open = None;
                        let res = expected_for(wb, doc, version).and_then(|exp| {
                            let before = wb.snapshot_doc(doc).zip(wb.docs.get(doc).map(|d| d.title()));
                            let ctx = job.ctx;
                            wb.with_edit_context(ctx, |wb| apply_text_edits(wb, doc, &edits, exp)).map(|()| before)
                        });
                        match res {
                            Ok(Some((before, title))) => {
                                let after_version = wb.docs.get(doc).map(|d| d.buffer.version()).unwrap_or(0);
                                // Applied in one synchronous step: no hold outlives it.
                                wb.commit_doc(&before);
                                job.applied_texts.push(AppliedText { doc, before, after_version, title });
                            }
                            Ok(None) => {}
                            Err(e) => return fail(wb, job, format!("{}: {e}", path.display())),
                        }
                    }
                    None => match &job.waiting_open {
                        Some((p, deadline)) if *p == norm => {
                            if Instant::now() > *deadline || wb.docs.by_host_path(&norm).and_then(|id| wb.docs.get(id)).is_some_and(|d| !d.is_ready() && d.load != crate::docs::LoadState::Loading) {
                                job.waiting_open = None;
                                return fail(wb, job, format!("could not open {}", path.display()));
                            }
                            return false;
                        }
                        _ => {
                            open_in_background(wb, cx, &norm);
                            job.waiting_open = Some((norm, Instant::now() + OPEN_WAIT));
                            if wb.docs.by_host_path(&path).is_none_or(|id| wb.docs.get(id).is_none_or(|d| !d.is_ready())) {
                                return false;
                            }
                        }
                    },
                }
            }
        }
    }
    true
}

/// Open `path` in a tab without moving focus or the active editor.
fn open_in_background(wb: &mut Workbench, cx: &mut Cx, path: &HostPath) {
    let g = wb.active_group;
    let prev = wb.active_view().map(|v| v.id);
    let focus = wb.focus;
    wb.lsp.0.borrow_mut().nav.suppress = true;
    wb.open_host_file(cx, path, OpenOptions { preview: false, focus: false, ..Default::default() });
    wb.lsp.0.borrow_mut().nav.suppress = false;
    if let Some(v) = prev
        && let Some(i) = wb.groups.get(g).and_then(|gr| gr.index_of_view(v))
    {
        wb.groups[g].activate(i);
    }
    wb.active_group = g;
    wb.focus = focus;
}

// ---------------------------------------------------------------------------- formatting

fn formatting_options(wb: &Workbench, doc: DocId) -> FormattingOptions {
    let (tab, spaces) = wb
        .docs
        .get(doc)
        .map(|d| match d.buffer.indent {
            ferrum_text::IndentStyle::Spaces(n) => (n, true),
            ferrum_text::IndentStyle::Tabs => (d.buffer.tab_width, false),
        })
        .unwrap_or((4, true));
    FormattingOptions {
        tab_size: tab,
        insert_spaces: spaces,
        trim_trailing_whitespace: Some(wb.editor.trim_trailing_whitespace),
        insert_final_newline: Some(wb.editor.insert_final_newline),
        ..Default::default()
    }
}

fn buf_version(wb: &Workbench, doc: DocId) -> u64 {
    wb.docs.get(doc).map(|d| d.buffer.version()).unwrap_or(0)
}

pub fn format_document(wb: &mut Workbench, selection: bool) {
    let Some((doc, uri, version, _)) = super::active_tracked(wb) else {
        super::no_provider(wb, "formatting");
        return;
    };
    let opts = formatting_options(wb, doc);
    let buf = buf_version(wb, doc);
    if selection {
        if !super::has_cap(wb, doc, |c| c.document_range_formatting_provider.is_some()) {
            super::no_provider(wb, "range formatting");
            return;
        }
        let Some(range) = selection_range(wb, doc) else { return };
        super::request(wb, doc, Pending::Format { doc, version, buf, save_after: false }, |c| c.range_formatting(&uri, range, &opts));
    } else {
        if !super::has_cap(wb, doc, |c| c.document_formatting_provider.is_some()) {
            super::no_provider(wb, "formatting");
            return;
        }
        super::request(wb, doc, Pending::Format { doc, version, buf, save_after: false }, |c| c.formatting(&uri, &opts));
    }
}

fn selection_range(wb: &Workbench, doc: DocId) -> Option<Range> {
    let (d, v) = wb.active_doc_view()?;
    if d.id != doc {
        return None;
    }
    let s = v.sels.primary();
    let (a, b) = (d.buffer.offset_to_lsp(s.start()), d.buffer.offset_to_lsp(s.end()));
    Some(Range::new(ferrum_lsp::lsp_types::Position::new(a.0, a.1), ferrum_lsp::lsp_types::Position::new(b.0, b.1)))
}

/// Save pipeline `will_save` hook: with `editor.formatOnSave`, format `doc` first; the
/// save resumes when the edits arrive or after a bounded wait. Returns true if the save
/// was deferred.
pub fn format_before_save(wb: &mut Workbench, cx: &mut Cx, doc: DocId) -> bool {
    if !wb.is_trusted() || !wb.settings.get_bool("editor.formatOnSave") {
        return false;
    }
    let Some((uri, version)) = wb.lsp.0.borrow().docs.get(&doc).map(|t| (t.uri.clone(), t.version)) else { return false };
    if !super::has_cap(wb, doc, |c| c.document_formatting_provider.is_some()) {
        return false;
    }
    if wb.lsp.0.borrow().pending_saves.iter().any(|p| p.doc == doc) {
        return true;
    }
    let opts = formatting_options(wb, doc);
    let buf = buf_version(wb, doc);
    let id = super::request(wb, doc, Pending::Format { doc, version, buf, save_after: true }, |c| c.formatting(&uri, &opts));
    if id.is_none() {
        return false;
    }
    wb.lsp.0.borrow_mut().pending_saves.push(PendingSave { doc, request: id, deadline: Instant::now() + FORMAT_ON_SAVE_WAIT });
    wb.timers.request(cx, FORMAT_ON_SAVE_WAIT, TIMER_FORMAT_SAVE);
    true
}

/// Resume the save of a document whose format-on-save finished (or timed out).
pub fn finish_pending_save(wb: &mut Workbench, cx: &mut Cx, doc: DocId) {
    let had = {
        let mut s = wb.lsp.0.borrow_mut();
        let before = s.pending_saves.len();
        let mut cancel = Vec::new();
        s.pending_saves.retain(|p| {
            if p.doc == doc {
                cancel.extend(p.request);
                false
            } else {
                true
            }
        });
        for id in cancel {
            if s.pending.remove(&id).is_some()
                && let Some(c) = s.client_for_doc(doc)
            {
                c.cancel(id);
            }
        }
        before != s.pending_saves.len()
    };
    if had {
        wb.resume_save(cx, doc);
    }
}

// ---------------------------------------------------------------------------- code actions

pub fn code_actions(wb: &mut Workbench, menu: bool, only: Option<&[&str]>, apply_first: bool) {
    let Some((doc, uri, version, _)) = super::active_tracked(wb) else {
        if menu {
            super::no_provider(wb, "code action");
        }
        return;
    };
    if !super::has_cap(wb, doc, |c| c.code_action_provider.is_some()) {
        if menu {
            super::no_provider(wb, "code action");
        }
        return;
    }
    let Some(range) = selection_range(wb, doc) else { return };
    let Some((head, a, b)) = wb.active_view().map(|v| (v.sels.primary().head, v.sels.primary().start(), v.sels.primary().end())) else { return };
    let row = wb.docs.get(doc).map(|d| d.buffer.row_of(head)).unwrap_or(0);
    let diags: Vec<ferrum_lsp::lsp_types::Diagnostic> = {
        let s = wb.lsp.0.borrow();
        let line_range = wb.docs.get(doc).map(|d| (d.buffer.line_start(row), d.buffer.line_end(row))).unwrap_or((a, b));
        s.docs
            .get(&doc)
            .map(|t| {
                t.diags
                    .iter()
                    .filter(|d| d.range.start <= b.max(line_range.1) && d.range.end >= a.min(line_range.0))
                    .map(|d| d.lsp.clone())
                    .collect()
            })
            .unwrap_or_default()
    };
    let only: Option<Vec<String>> = only.map(|o| o.iter().map(|s| s.to_string()).collect());
    let buf = buf_version(wb, doc);
    let snapshot = snapshot(wb);
    let id = super::request(wb, doc, Pending::CodeActions { doc, version, buf, menu, only_apply_first: apply_first, row, snapshot }, |c| {
        let o: Option<Vec<&str>> = only.as_ref().map(|v| v.iter().map(|s| s.as_str()).collect());
        c.code_action(&uri, range, &diags, o.as_deref())
    });
    if !menu {
        wb.lsp.0.borrow_mut().lightbulb_req = id;
    }
}

/// Caret position on screen (for menus).
fn caret_point(wb: &Workbench) -> Option<Point> {
    let (d, v) = wb.active_doc_view()?;
    let head = v.sels.primary().head;
    let row = d.buffer.row_of(head);
    let l = v.lines.iter().find(|l| l.row == row)?;
    let x = v.geo.text.x - v.scroll_x + l.x_of(head - l.line_start);
    let y = v.geo.text.y + row as f32 * v.geo.line_h - v.scroll.value() + v.geo.line_h;
    Some(Point::new(x, y))
}

fn show_menu(wb: &mut Workbench, actions: &[Value]) {
    let mut order: Vec<usize> = (0..actions.len()).collect();
    order.sort_by_key(|&i| if actions[i]["isPreferred"].as_bool() == Some(true) { 0 } else { 1 });
    let entries: Vec<MenuEntry> = order
        .iter()
        .map(|&i| MenuEntry::with_args(actions[i]["title"].as_str().unwrap_or("?"), "ferrum.lsp.applyCodeAction", json!({ "index": i })))
        .collect();
    let p = caret_point(wb).unwrap_or(Point::new(wb.size.w * 0.4, wb.size.h * 0.4));
    wb.open_context_menu(p, entries);
}

pub fn apply_code_action(wb: &mut Workbench, cx: &mut Cx, index: usize) {
    let (action, ctx) = {
        let s = wb.lsp.0.borrow();
        (s.code_actions.get(index).cloned(), s.code_action_ctx)
    };
    let (Some(a), Some((doc, _, buf))) = (action, ctx) else { return };
    // A bare Command.
    if a.get("command").and_then(Value::as_str).is_some() {
        if let Ok(c) = serde_json::from_value::<Command>(a.clone()) {
            execute_command(wb, cx, doc, &c);
        }
        return;
    }
    let needs_resolve = a.get("edit").is_none()
        && a.get("command").is_none()
        && wb
            .lsp
            .0
            .borrow()
            .caps_for_doc(doc)
            .and_then(|c| match &c.code_action_provider {
                Some(ferrum_lsp::lsp_types::CodeActionProviderCapability::Options(o)) => o.resolve_provider,
                _ => None,
            })
            .unwrap_or(false);
    if needs_resolve {
        if let Ok(ca) = serde_json::from_value::<ferrum_lsp::lsp_types::CodeAction>(a.clone()) {
            super::request(wb, doc, Pending::CodeActionResolve { index }, |c| c.code_action_resolve(&ca));
        }
        return;
    }
    run_code_action(wb, cx, doc, buf, &a);
}

fn run_code_action(wb: &mut Workbench, cx: &mut Cx, doc: DocId, buf: u64, a: &Value) {
    let snap = wb.lsp.0.borrow().code_action_snapshot.clone();
    if let Some(e) = a.get("edit")
        && let Ok(we) = serde_json::from_value::<WorkspaceEdit>(e.clone())
        && !apply_workspace_edit_at(wb, cx, &we, a["title"].as_str(), Some((doc, buf)), snap, None)
    {
        return; // refused (stale / invalid): do not run its command either
    }
    if let Some(c) = a.get("command")
        && let Ok(cmd) = serde_json::from_value::<Command>(c.clone())
    {
        execute_command(wb, cx, doc, &cmd);
    }
}

/// Run an LSP `Command` (from a code action, completion item, code lens...). It has
/// external provenance: only the UI commands on `commands::EXTERNAL_ALLOWLIST` run
/// locally; anything the server advertises in `executeCommandProvider` goes back to it
/// (`workspace/executeCommand`); everything else is ignored.
pub fn execute_command(wb: &mut Workbench, cx: &mut Cx, doc: DocId, cmd: &Command) {
    if crate::commands::externally_allowed(&cmd.command) && wb.commands.get(&cmd.command).is_some() {
        let args = cmd.arguments.as_ref().and_then(|a| a.first().cloned()).unwrap_or(Value::Null);
        wb.run_command_from(cx, &cmd.command, &args, Provenance::External);
        return;
    }
    let advertised = super::has_cap(wb, doc, |c| {
        c.execute_command_provider.as_ref().is_some_and(|p| p.commands.contains(&cmd.command))
    });
    if !advertised {
        let line = format!("ignored command `{}` requested by the server (not a server command, not allowed locally)", cmd.command);
        log::warn!("{line}");
        wb.lsp.0.borrow_mut().log_line(line);
        return;
    }
    let args = cmd.arguments.clone().unwrap_or_default();
    let name = cmd.command.clone();
    super::request(wb, doc, Pending::ExecuteCommand, |c| c.execute_command(&name, args));
}

pub fn lightbulb_after_input(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let Some((doc, row)) = wb.active_doc_view().map(|(d, v)| (d.id, d.buffer.row_of(v.sels.primary().head))) else {
        return false;
    };
    let bulb_before = wb.lsp.0.borrow().lightbulb;
    let tracked_version = wb.lsp.0.borrow().docs.get(&doc).map(|t| t.version);
    let Some(tv) = tracked_version else { return false };
    let mut s = wb.lsp.0.borrow_mut();
    if s.lightbulb_key == Some((doc, row, tv)) {
        return false;
    }
    if s.lightbulb.is_some_and(|(d, r, _)| d != doc || r != row) {
        s.lightbulb = None;
    }
    let cleared = s.lightbulb != bulb_before;
    if s.caps_for_doc(doc).is_none_or(|c| c.code_action_provider.is_none()) {
        return cleared;
    }
    s.lightbulb_key = Some((doc, row, tv));
    s.lightbulb_due = Some(Instant::now() + LIGHTBULB_DELAY);
    drop(s);
    wb.timers.request(cx, LIGHTBULB_DELAY, TIMER_LIGHTBULB);
    cleared
}

// ---------------------------------------------------------------------------- rename

pub struct RenameState {
    pub doc: DocId,
    pub epoch: u64,
    pub offset: usize,
    pub anchor: usize,
    pub input: TextInput,
    pub original: String,
}

pub fn rename(wb: &mut Workbench) {
    let Some((doc, uri, version, _)) = super::active_tracked(wb) else {
        super::no_provider(wb, "rename");
        return;
    };
    if !super::has_cap(wb, doc, |c| c.rename_provider.is_some()) {
        super::no_provider(wb, "rename");
        return;
    }
    let Some(head) = wb.active_view().map(|v| v.sels.primary().head) else { return };
    let prepare = super::has_cap(wb, doc, |c| matches!(&c.rename_provider, Some(OneOf::Right(o)) if o.prepare_provider == Some(true)));
    if prepare {
        let Some(pos) = super::lsp_pos(wb, doc, head) else { return };
        super::request(wb, doc, Pending::PrepareRename { doc, version, offset: head }, |c| c.prepare_rename(&uri, pos));
    } else {
        let range = wb.docs.get(doc).and_then(|d| d.buffer.word_range_at(head)).unwrap_or(head..head);
        open_rename(wb, doc, head, range, None);
    }
}

fn open_rename(wb: &mut Workbench, doc: DocId, offset: usize, range: std::ops::Range<usize>, placeholder: Option<String>) {
    let Some(d) = wb.docs.get(doc) else { return };
    let text = placeholder.unwrap_or_else(|| d.buffer.slice(range.clone()).into_owned());
    if text.is_empty() {
        wb.notify(Level::Info, "The element can't be renamed.");
        return;
    }
    let mut input = TextInput::new();
    input.set_text(text.clone());
    input.select_all();
    input.set_focused(true);
    let rc = super::rc(wb);
    let epoch = {
        let mut s = rc.borrow_mut();
        let epoch = s.next_epoch();
        s.rename = Some(RenameState { doc, epoch, offset, anchor: range.start, input, original: text });
        epoch
    };
    wb.show_overlay(Box::new(RenameOverlay { lsp: rc, epoch }));
}

fn submit_rename(wb: &mut Workbench) {
    let Some(r) = wb.lsp.0.borrow_mut().rename.take() else { return };
    let name = r.input.text().trim().to_string();
    if name.is_empty() || name == r.original {
        return;
    }
    let Some(uri) = wb.lsp.0.borrow().docs.get(&r.doc).map(|t| t.uri.clone()) else { return };
    let Some(pos) = super::lsp_pos(wb, r.doc, r.offset) else { return };
    let n2 = name.clone();
    let buf = buf_version(wb, r.doc);
    // Every open document's version now: the reply may edit any of them.
    let snapshot = snapshot(wb);
    super::request(wb, r.doc, Pending::Rename { name, doc: r.doc, buf, snapshot }, |c| c.rename(&uri, pos, &n2));
}

/// Chords a single-line text box handles itself (everything else with ctrl / alt / meta is a
/// workbench chord).
fn is_text_edit_chord(key: Key, mods: ferrum_gfx::Modifiers) -> bool {
    if mods.alt || mods.meta {
        return false;
    }
    match key {
        Key::Char('a' | 'c' | 'v' | 'x' | 'z' | 'y') => mods.ctrl,
        Key::Left | Key::Right | Key::Backspace | Key::Delete | Key::Home | Key::End | Key::Insert => true,
        _ => false,
    }
}

pub struct RenameOverlay {
    pub lsp: Rc<RefCell<LspState>>,
    pub epoch: u64,
}

impl EditorOverlay for RenameOverlay {
    fn doc(&self) -> DocId {
        self.lsp.try_borrow().ok().and_then(|s| s.rename.as_ref().map(|r| r.doc)).unwrap_or(DocId::MAX)
    }
    fn anchor(&self) -> usize {
        self.lsp.try_borrow().ok().and_then(|s| s.rename.as_ref().map(|r| r.anchor)).unwrap_or(0)
    }
    fn is_closed(&self) -> bool {
        self.lsp.try_borrow().map(|s| !s.rename.as_ref().is_some_and(|r| r.epoch == self.epoch)).unwrap_or(false)
    }
    fn context_keys(&self, keys: &mut ContextKeys) {
        keys.set("renameInputVisible", true);
    }
    fn size(&self, _cx: &mut Cx, _th: &UiTheme, m: &Metrics) -> Size {
        Size::new(m.px(260.0), m.px(48.0))
    }
    fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, rect: Rect, th: &UiTheme, m: &Metrics) {
        let Ok(mut s) = self.lsp.try_borrow_mut() else { return };
        let Some(r) = s.rename.as_mut() else { return };
        let rect = Rect::new(rect.x - m.px(4.0), rect.y + 2.0, rect.w, rect.h);
        super::markdown::frame(scene, rect, th);
        let input = Rect::new(rect.x + m.px(6.0), rect.y + m.px(6.0), rect.w - m.px(12.0), m.px(22.0));
        r.input.style.font = FontId::MONO;
        r.input.style.font_size = m.editor_font;
        r.input.style.text = th.input_fg;
        r.input.style.background = th.input_bg;
        r.input.style.border = th.focus_border;
        r.input.style.focus_border = th.focus_border;
        r.input.style.selection = th.selection;
        r.input.style.caret = th.cursor;
        r.input.paint(scene, cx, input);
        let hint = cx.text().shape("Enter to Rename, Escape to Cancel", FontId::UI, m.ui_small, th.desc_fg);
        scene.draw_text_line(&hint, Point::new(input.x + 2.0, input.bottom() + m.px(1.0)), m.px(18.0));
    }
    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, _rect: Rect) -> bool {
        if !self.lsp.borrow().rename.as_ref().is_some_and(|r| r.epoch == self.epoch) {
            return false;
        }
        // Workbench chords (ctrl+s, ctrl+w, ctrl+p, ctrl+shift+p, f1 ...) are not the box's:
        // only text-editing chords stay with the input.
        if let Event::KeyDown { key, mods, .. } = ev
            && (mods.ctrl || mods.alt || mods.meta || matches!(key, Key::F(_)))
            && !is_text_edit_chord(*key, *mods)
        {
            return false;
        }
        match ev {
            Event::KeyDown { key: Key::Enter, .. } => {
                submit_rename(wb);
                true
            }
            Event::KeyDown { key: Key::Escape, .. } => {
                self.lsp.borrow_mut().rename = None;
                true
            }
            Event::KeyDown { .. } | Event::TextInput(_) | Event::ImePreedit { .. } => {
                if let Some(r) = self.lsp.borrow_mut().rename.as_mut() {
                    let _ = r.input.event(ev, cx);
                }
                true
            }
            _ => false,
        }
    }
}

// ---------------------------------------------------------------------------- responses

pub fn on_response(wb: &mut Workbench, cx: &mut Cx, p: Pending, result: Value) {
    match p {
        Pending::PrepareRename { doc, version, offset } => {
            if wb.lsp.0.borrow().docs.get(&doc).map(|t| t.version) != Some(version) {
                return;
            }
            let Some(d) = wb.docs.get(doc) else { return };
            let conv = |r: &Value| -> Option<std::ops::Range<usize>> {
                let r: Range = serde_json::from_value(r.clone()).ok()?;
                let a = d.buffer.lsp_to_offset(r.start.line, r.start.character);
                let b = d.buffer.lsp_to_offset(r.end.line, r.end.character);
                Some(a.min(b)..a.max(b))
            };
            let word = d.buffer.word_range_at(offset);
            let (range, placeholder) = if result.is_null() {
                wb.notify(Level::Info, "The element can't be renamed.");
                return;
            } else if result.get("start").is_some() {
                (conv(&result), None)
            } else if let Some(r) = result.get("range") {
                (conv(r), result["placeholder"].as_str().map(str::to_owned))
            } else {
                (word, None)
            };
            match range {
                Some(r) => open_rename(wb, doc, offset, r, placeholder),
                None => wb.notify(Level::Info, "The element can't be renamed."),
            }
        }
        Pending::Rename { doc, buf, snapshot, .. } => {
            if result.is_null() {
                wb.notify(Level::Info, "No result.");
                return;
            }
            if buf_version(wb, doc) != buf {
                wb.notify(Level::Info, "Rename was not applied: the document changed while the language server computed it. Try again.");
                return;
            }
            match serde_json::from_value::<WorkspaceEdit>(result) {
                Ok(we) => {
                    apply_workspace_edit_at(wb, cx, &we, Some("rename"), Some((doc, buf)), Some(snapshot), None);
                }
                Err(e) => wb.notify(Level::Warning, &format!("Rename failed: {e}")),
            }
        }
        Pending::Format { doc, version, buf, save_after } => {
            let current = wb.lsp.0.borrow().docs.get(&doc).map(|t| t.version);
            if current == Some(version) && buf_version(wb, doc) == buf {
                let edits: Vec<LspEdit> = serde_json::from_value(result).ok().unwrap_or_default();
                let ctx = ferrum_text::oplog::EditContext::new(
                    ferrum_text::oplog::Author::Tool(ferrum_text::oplog::ToolKind::LspFormat),
                    ferrum_text::oplog::GroupId::fresh(),
                );
                if let Err(e) = wb.with_edit_context(ctx, |wb| apply_text_edits(wb, doc, &edits, Some(buf))) {
                    wb.notify(Level::Warning, &format!("Formatting failed: {e}"));
                }
            } else {
                wb.lsp.0.borrow_mut().log_line("formatting: stale response ignored".into());
            }
            if save_after {
                finish_pending_save(wb, cx, doc);
            }
        }
        Pending::CodeActions { doc, version, buf, menu, only_apply_first, row, snapshot } => {
            let actions: Vec<Value> = match result {
                Value::Array(a) => a.into_iter().filter(|x| x.get("disabled").is_none()).collect(),
                _ => Vec::new(),
            };
            if menu || only_apply_first {
                {
                    let mut s = wb.lsp.0.borrow_mut();
                    s.code_actions = actions.clone();
                    s.code_action_ctx = Some((doc, version, buf));
                    s.code_action_snapshot = Some(snapshot);
                }
                if actions.is_empty() {
                    wb.notify(Level::Info, if only_apply_first { "No organize imports action available" } else { "No code actions available" });
                } else if only_apply_first {
                    apply_code_action(wb, cx, 0);
                } else {
                    show_menu(wb, &actions);
                }
            } else {
                let mut s = wb.lsp.0.borrow_mut();
                let cur_row = wb.active_doc_view().filter(|(d, _)| d.id == doc).map(|(d, v)| d.buffer.row_of(v.sels.primary().head));
                if cur_row == Some(row) && !actions.is_empty() {
                    s.lightbulb = Some((doc, row, version));
                } else if cur_row == Some(row) {
                    s.lightbulb = None;
                }
            }
        }
        Pending::CodeActionResolve { index } => {
            let ctx = wb.lsp.0.borrow().code_action_ctx;
            if let Some((doc, _, buf)) = ctx {
                run_code_action(wb, cx, doc, buf, &result);
            }
            let _ = index;
        }
        Pending::ExecuteCommand => {}
        _ => {}
    }
}

pub fn run_due(wb: &mut Workbench, cx: &mut Cx, now: Instant) -> bool {
    let mut did = false;
    // Format-on-save timeouts: save anyway.
    let expired: Vec<DocId> = wb.lsp.0.borrow().pending_saves.iter().filter(|p| p.deadline <= now).map(|p| p.doc).collect();
    for d in expired {
        did = true;
        wb.lsp.0.borrow_mut().log_line("formatOnSave: server too slow, saving without formatting".into());
        finish_pending_save(wb, cx, d);
    }
    let bulb = wb.lsp.0.borrow().lightbulb_due.is_some_and(|t| t <= now);
    if bulb {
        // Only a request goes out; the bulb itself changes when the answer arrives. Asking
        // is not a visible change (a stale timer, e.g. after the last editor closed, must not
        // cost a frame).
        let before = wb.lsp.0.borrow().lightbulb;
        wb.lsp.0.borrow_mut().lightbulb_due = None;
        code_actions(wb, false, None, false);
        did |= wb.lsp.0.borrow().lightbulb != before;
    }
    if !wb.lsp.0.borrow().edit_jobs.is_empty() {
        did = true;
        drive_jobs(wb, cx);
    }
    did
}

/// Click on the lightbulb opens the code action menu.
pub fn mouse_event(wb: &mut Workbench, ev: &Event, _cx: &mut Cx) -> bool {
    let Event::MouseDown { button: MouseButton::Left, pos, .. } = ev else { return false };
    let bulb = wb.lsp.0.borrow().lightbulb;
    let Some((doc, row, _)) = bulb else { return false };
    let hit = (|| {
        let g = wb.groups.get(wb.active_group)?;
        let v = g.active_view()?;
        if v.doc != doc {
            return None;
        }
        let lane_w = wb.m.px(18.0);
        if pos.x < v.geo.rect.x || pos.x > v.geo.rect.x + lane_w || pos.y < v.geo.text.y {
            return None;
        }
        let r = ((pos.y - v.geo.text.y + v.scroll.value()) / v.geo.line_h.max(1.0)).floor() as u32;
        (r == row).then_some(())
    })();
    if hit.is_some() {
        code_actions(wb, true, None, false);
        return true;
    }
    false
}

pub fn dump(s: &LspState) -> Value {
    json!({ "pendingSaves": s.pending_saves.len() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fsops::ResourceOp;

    fn rename(from: &Path, to: &Path, overwrite: bool) -> ResourceOp {
        ResourceOp::Rename { from: from.to_path_buf(), to: to.to_path_buf(), overwrite, ignore_if_exists: false }
    }

    /// Review rb5: no "Not applied: ." with an empty list; a non-empty list is shown.
    #[test]
    fn partial_message_lists_the_unapplied_steps_or_drops_the_clause() {
        let a = vec!["create new.txt".to_string()];
        let m = partial_message("rb", "boom", &a, &[]);
        assert_eq!(m, "rb was only partly applied: boom. Applied: create new.txt.");
        let m = partial_message("rb", "boom", &a, &["edits in c.rs".to_string(), "delete x".to_string()]);
        assert_eq!(m, "rb was only partly applied: boom. Applied: create new.txt. Not applied: edits in c.rs, delete x.");
    }

    /// Review ce_j / ce_j2: a Rename / Create with overwrite onto a workspace root's `.git`
    /// is refused outright (any case of the name); without overwrite or elsewhere it is not.
    #[test]
    fn overwriting_the_repository_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let root = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("evil")).unwrap();
        let roots = vec![root.clone()];
        assert!(removes_repository_local(&rename(&root.join("evil"), &root.join(".git"), true), &roots).is_some());
        assert!(removes_repository_local(&rename(&root.join("evil"), &root.join(".GIT"), true), &roots).is_some());
        let create = |p: PathBuf, overwrite| ResourceOp::Create { path: p, overwrite, ignore_if_exists: false };
        assert!(removes_repository_local(&create(root.join(".git"), true), &roots).is_some());
        assert!(removes_repository_local(&create(root.join(".Git"), true), &roots).is_some());
        // Replacing a folder that contains the repository.
        assert!(removes_repository_local(&rename(&root.join("evil"), &root, true), &roots).is_some());
        // Not refused: no overwrite, other targets, a file inside .git (that one is confirmed).
        assert!(removes_repository_local(&rename(&root.join("evil"), &root.join("other"), true), &roots).is_none());
        assert!(removes_repository_local(&create(root.join(".git/hooks/pre-commit"), true), &roots).is_none());
        assert!(removes_repository_local(&create(root.join("a.rs"), true), &roots).is_none());
        assert!(removes_repository_local(&create(root.join(".gitignore"), true), &roots).is_none());
        // Moving the repository away stays refused.
        assert!(removes_repository_local(&rename(&root.join(".git"), &root.join("moved"), false), &roots).is_some());
    }

    /// Review ce_h: the git directory a `.git` file names and a configured `core.hooksPath`
    /// inside the workspace need confirmation; `.git` / `.vscode` names compare
    /// case-insensitively.
    #[test]
    fn real_git_dir_hooks_path_and_case_are_sensitive() {
        let d = tempfile::tempdir().unwrap();
        let root = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let roots = vec![root.clone()];
        // Plain directory: any case.
        assert!(in_sensitive_dir_local(&root.join(".GIT/hooks/pre-commit"), &roots));
        assert!(in_sensitive_dir_local(&root.join(".VsCode/settings.json"), &roots));
        assert!(!in_sensitive_dir_local(&root.join("src/.github/x"), &roots));
        // `.git` is a FILE naming the real directory (worktree / submodule layout).
        std::fs::create_dir_all(root.join("gd/hooks")).unwrap();
        std::fs::write(root.join(".git"), "gitdir: gd\n").unwrap();
        assert!(in_sensitive_dir_local(&root.join("gd/hooks/pre-commit"), &roots), "the real git dir");
        assert!(in_sensitive_dir_local(&root.join("gd/config"), &roots));
        assert!(!in_sensitive_dir_local(&root.join("src/main.rs"), &roots));
        // core.hooksPath inside the workspace (in the real git dir's config).
        std::fs::create_dir_all(root.join("tools/hooks")).unwrap();
        std::fs::write(root.join("gd/config"), "[core]\n\thooksPath = tools/hooks\n").unwrap();
        assert!(in_sensitive_dir_local(&root.join("tools/hooks/pre-commit"), &roots), "configured hooks dir");
        assert!(!in_sensitive_dir_local(&root.join("tools/other.sh"), &roots));
        // Same through a normal `.git` directory's config.
        let d2 = tempfile::tempdir().unwrap();
        let r2 = ferrum_platform::paths::canonicalize(d2.path()).unwrap();
        std::fs::create_dir_all(r2.join(".git")).unwrap();
        std::fs::write(r2.join(".git/config"), "[core]\n\trepositoryformatversion = 0\n[core]\n\thookspath = \"ci/hooks\"\n").unwrap();
        assert!(in_sensitive_dir_local(&r2.join("ci/hooks/post-merge"), std::slice::from_ref(&r2)));
        assert_eq!(hooks_path_of("[remote \"core\"]\n\thooksPath = x\n"), None);
        assert_eq!(hooks_path_of("[core]\n\thooksPath = a\n"), Some("a".to_string()));
    }
}

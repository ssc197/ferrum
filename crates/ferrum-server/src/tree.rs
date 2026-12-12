//! File tree channel: directory listings (the explorer model itself lives in the client)
//! and file operations.
//!
//! Listing follows `ferrum_workspace::tree`'s loader exactly (same exclude globs relative
//! to the root, same ignore-file safety check, same "ignored" marking through a depth-1
//! ignore walk, same order: directories first, natural order, then raw name; at most
//! `limit` entries held, the rest counted). File operations are delegated to a hosted
//! `FileTree`, so create / rename / delete (trash) / copy / move behave as locally.

use crate::conv::{np, rp};
use crate::host::{Cx, Outbox, Service};
use ferrum_remote_proto::msg::{self, EntryKindW, FileOpKind, ListEntry, Msg, code};
use ferrum_remote_proto::wire::Bytes;
use ferrum_workspace::tree::{FileOp, FileTree, FileTreeConfig};
use ferrum_workspace::util::natural_cmp;
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub fn build_globs(globs: &[String]) -> GlobSet {
    let mut b = GlobSetBuilder::new();
    for g in globs {
        match Glob::new(g) {
            Ok(g) => {
                b.add(g);
            }
            Err(e) => log::warn!("bad exclude glob {g:?}: {e}"),
        }
    }
    b.build().unwrap_or_else(|_| GlobSet::empty())
}

struct Raw {
    os_name: OsString,
    name: String,
    kind: EntryKindW,
    is_dir: bool,
    ignored: bool,
}

pub fn list_dir(root: &Path, dir: &Path, excludes: &GlobSet, parent_ignored: bool, limit: usize) -> Result<(Vec<ListEntry>, u64), String> {
    use std::os::unix::ffi::OsStrExt;
    let rd = std::fs::read_dir(dir).map_err(|e| e.to_string())?;
    let mut all: Vec<Raw> = Vec::new();
    let mut more = 0u64;
    for e in rd.flatten() {
        if all.len() >= limit {
            more += 1;
            continue;
        }
        let os_name = e.file_name();
        let name = os_name.to_string_lossy().into_owned();
        let path = e.path();
        let rel = path.strip_prefix(root).unwrap_or(&path);
        if excludes.is_match(rel) {
            continue;
        }
        let Ok(ft) = e.file_type() else { continue };
        let (kind, is_dir) = if ft.is_symlink() {
            (EntryKindW::Symlink, std::fs::metadata(&path).map(|m| m.is_dir()).unwrap_or(false))
        } else if ft.is_dir() {
            (EntryKindW::Dir, true)
        } else {
            (EntryKindW::File, false)
        };
        all.push(Raw { os_name, name, kind, is_dir, ignored: parent_ignored });
    }
    let ignore_safe = dir.ancestors().take_while(|a| a.starts_with(root)).all(ferrum_workspace::safe_read::ignore_files_ok);
    if !parent_ignored && !all.is_empty() && ignore_safe {
        let mut visible: HashSet<OsString> = HashSet::new();
        let walker = ignore::WalkBuilder::new(dir).max_depth(Some(1)).hidden(false).require_git(false).build();
        let listed: HashSet<&std::ffi::OsStr> = all.iter().map(|r| r.os_name.as_os_str()).collect();
        for ent in walker.flatten() {
            if ent.depth() == 1 && listed.contains(ent.file_name()) {
                visible.insert(ent.file_name().to_os_string());
            }
        }
        for r in &mut all {
            r.ignored = !visible.contains(&r.os_name);
        }
    }
    all.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| natural_cmp(&a.name, &b.name)).then_with(|| a.os_name.cmp(&b.os_name)));
    let entries = all
        .into_iter()
        .map(|r| ListEntry { name: Bytes(r.os_name.as_bytes().to_vec()), kind: r.kind, is_dir: r.is_dir, ignored: r.ignored })
        .collect();
    Ok((entries, more))
}

pub struct Tree {
    root: PathBuf,
    excludes: GlobSet,
    ops: FileTree,
    /// Server op id -> client op id.
    ids: HashMap<u64, u64>,
    out: Outbox,
}

impl Tree {
    pub fn open(cx: &Cx, o: msg::OpenTree) -> Result<Tree, (u16, String)> {
        let root = np(&o.root);
        if !root.is_dir() {
            return Err((code::NOT_FOUND, format!("{} is not a folder", o.root.display())));
        }
        let config = FileTreeConfig { exclude_globs: o.excludes.clone(), use_trash: o.use_trash };
        let ops = FileTree::new(root.clone(), config, cx.waker.clone());
        Ok(Tree { root, excludes: build_globs(&o.excludes), ops, ids: HashMap::new(), out: Outbox::default() })
    }
}

fn op_kind(op: FileOp) -> FileOpKind {
    match op {
        FileOp::CreateFile => FileOpKind::CreateFile,
        FileOp::CreateDir => FileOpKind::CreateDir,
        FileOp::Rename => FileOpKind::Rename,
        FileOp::Delete => FileOpKind::Delete,
        FileOp::Copy => FileOpKind::Copy,
        FileOp::Move => FileOpKind::Move,
    }
}

impl Service for Tree {
    fn on_msg(&mut self, cx: &Cx, m: Msg) {
        match m {
            Msg::ListDir(q) => {
                let dir = np(&q.dir);
                let limit = (q.limit as usize).clamp(1, 1_000_000);
                let reply = match list_dir(&self.root, &dir, &self.excludes, q.parent_ignored, limit) {
                    Ok((entries, more)) => msg::Listing { id: q.id, dir: q.dir, entries, more, error: None },
                    Err(e) => msg::Listing { id: q.id, dir: q.dir, entries: vec![], more: 0, error: Some(e) },
                };
                self.out.push(reply);
            }
            Msg::SetExcludes(s) => {
                self.excludes = build_globs(&s.globs);
                self.ops.set_exclude_globs(s.globs);
            }
            Msg::SetUseTrash(s) => self.ops.set_use_trash(s.on),
            Msg::FileOp(f) => {
                let path = np(&f.path);
                let dest = f.dest.as_ref().map(np);
                let sid = match f.op {
                    FileOpKind::CreateFile => self.ops.create_file(&path),
                    FileOpKind::CreateDir => self.ops.create_dir(&path),
                    FileOpKind::Rename => self.ops.rename(&path, f.new_name.as_deref().unwrap_or("")),
                    FileOpKind::Delete if f.permanent => self.ops.delete_permanently(&path),
                    FileOpKind::Delete => self.ops.delete(&path),
                    FileOpKind::Copy | FileOpKind::Move => {
                        let Some(d) = dest else {
                            return cx.error(f.id, code::INVALID, "copy / move needs a destination folder");
                        };
                        if f.op == FileOpKind::Copy { self.ops.copy(&path, &d) } else { self.ops.move_to(&path, &d) }
                    }
                };
                self.ids.insert(sid, f.id);
            }
            other => {
                if let Some(id) = other.request_id() {
                    cx.error(id, code::UNSUPPORTED, format!("{} is not a tree request", other.name()));
                }
            }
        }
        self.out.flush(cx);
    }

    fn on_wake(&mut self, cx: &Cx) {
        self.ops.poll();
        for o in self.ops.take_outcomes() {
            let Some(id) = self.ids.remove(&o.id) else { continue };
            self.out.push(msg::FileOpDone {
                id,
                op: op_kind(o.op),
                path: rp(&o.path),
                dest: o.dest.as_deref().map(rp),
                error: o.result.err(),
                trashed: o.trashed,
                skipped: o.skipped.iter().map(|p| rp(p)).collect(),
            });
        }
        self.out.flush(cx);
    }
}

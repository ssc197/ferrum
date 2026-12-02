//! The destructive worktree actions: remove one worktree, and clean up the
//! Safe ones. Each re-lists and re-classifies the row first and refuses it unless it is still
//! what the user saw; a check that cannot be completed refuses. Git runs with hooks off, also
//! in a trusted workspace ([`crate::git::exec_no_hooks`]). Blocking: run on a worker.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::disk_usage::{self, Budget};

use super::{Badge, Context, ListEntry, Row};

/// What the user saw of a row when they asked for the action.
///
/// `badge` and `note` are required and compared too, not only `head` and `digest`: a row that
/// was Not checked ("cancelled", a git error) has the same digest as the Safe row it may be
/// now, and must not be removed as Safe on that confirmation. Build it with
/// [`Expect::from_row`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expect {
    pub path: PathBuf,
    pub head: Option<String>,
    /// [`Row::digest`].
    pub digest: u64,
    pub badge: Badge,
    pub note: Option<String>,
    /// The total size the user saw.
    pub size: Option<u64>,
}

impl Expect {
    pub fn from_row(row: &Row, size: Option<u64>) -> Expect {
        Expect {
            path: row.path.clone(),
            head: row.head.clone(),
            digest: row.digest(),
            badge: row.badge,
            note: row.note.clone(),
            size,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removed {
    pub path: PathBuf,
    pub name: String,
    /// [`Expect::size`] when given, else measured just before removal with the caller's
    /// budget. A budget already spent on sizing other worktrees makes that measurement partial:
    /// then this is a lower bound (never an error).
    pub freed: u64,
    /// The deleted branch and the 7-character oid it was at.
    pub branch: Option<(String, String)>,
}

fn same_path(a: &Path, b: &Path) -> bool {
    use ferrum_platform::paths;
    if paths::eq(a, b) {
        return true;
    }
    match (paths::canonicalize(a), paths::canonicalize(b)) {
        (Ok(ac), Ok(bc)) => paths::eq(&ac, &bc),
        _ => false,
    }
}

/// `inner` is `outer` or lies inside it (as spelled or canonicalised).
fn within(inner: &Path, outer: &Path) -> bool {
    use ferrum_platform::paths;
    if paths::starts_with(inner, outer) {
        return true;
    }
    match (paths::canonicalize(inner), paths::canonicalize(outer)) {
        (Ok(ic), Ok(oc)) => paths::starts_with(&ic, &oc),
        _ => false,
    }
}

/// The shared re-check: re-list, require `want.path` in the list, re-classify; refuse a
/// protected row (main, the window's folder, or the folder `repo` names), one that contains
/// another worktree, a Missing one and one In use; then compare head, digest, badge and note
/// with `want`. Returns the fresh row. Blocking: runs git.
pub fn recheck(repo: &Path, cx: &Context, want: &Expect) -> Result<Row, String> {
    let all = super::list(repo)?;
    let Some(i) = all.iter().position(|e| same_path(&e.path, &want.path)) else {
        return Err(format!("'{}' is not a worktree of this repository.", want.path.display()));
    };
    let lazy_off = super::lazy_fetch_off(repo);
    let row = super::classify_with(&all[i], i == 0, &all, cx, lazy_off, &AtomicBool::new(false));
    let name = &row.name;
    // The folder git runs in is never removed from under it: like the window's folder.
    if row.main || row.protected || within(repo, &row.path) {
        return Err(format!("'{name}' is the main worktree or this window's folder and is never deleted."));
    }
    if row.contains_worktree {
        return Err(format!("'{name}' contains another worktree."));
    }
    // Holders: only the fresh classification's In use counts; an empty holder list is no
    // evidence that nothing uses the folder, and is never read as such here.
    match row.badge {
        Badge::Missing => return Err(format!("'{name}' is missing; use Prune Stale Entries.")),
        Badge::InUse => return Err(format!("'{name}' is in use.")),
        _ => {}
    }
    if row.head != want.head || row.digest() != want.digest || row.badge != want.badge || row.note != want.note {
        return Err(format!("'{name}' changed since it was checked; look at it again."));
    }
    Ok(row)
}

/// [`recheck`]; with `require_safe`, refuse anything but Safe; list again and refuse if a
/// worktree now lies inside the row; `git worktree remove --force -- <path>`; then the branch
/// step: the row's branch is deleted at the checked oid only when it is not the
/// default branch (nor `main`, nor `master`), no worktree listed after the removal has it
/// checked out (a bare repository's HEAD counts), and it still points at the checked head.
/// Any doubt keeps the branch (`Removed::branch` is None). Blocking: runs git.
pub fn remove(repo: &Path, cx: &Context, want: &Expect, require_safe: bool, budget: &mut Budget) -> Result<Removed, String> {
    // Measured first (read only): the walk may take up to the budget's 120 s and must not
    // widen the window between the re-check and the removal.
    let freed = match want.size {
        Some(s) => s,
        None => disk_usage::measure(&want.path, &[], &[], budget, &AtomicBool::new(false)).total(),
    };
    let row = recheck(repo, cx, want)?;
    if require_safe && row.badge != Badge::Safe {
        return Err(format!("'{}' is no longer safe to delete.", row.name));
    }
    let branch = branch_candidate(repo, &row);
    run_before_remove();
    // Listed again just before the removal: `--force` would delete a worktree added inside
    // since the re-check, unchecked, with its files.
    let now = super::list(repo)?;
    if now.iter().any(|e| super::strictly_inside(&e.path, &row.path)) {
        return Err(format!("'{}' contains another worktree.", row.name));
    }
    // `--force` once: git still refuses a locked worktree (a second guard).
    let args = [os("worktree"), os("remove"), os("--force"), os("--"), row.path.clone().into_os_string()];
    crate::git::exec_no_hooks(repo, &args)?;
    // Listed again after the removal: `update-ref -d` does not look at worktrees, and would
    // leave one that checked the branch out since on an unborn branch. A failed listing keeps it.
    let branch = branch.filter(|(b, _)| super::list(repo).is_ok_and(|after| !checked_out(&after, b)));
    let branch = branch.and_then(|(b, oid)| delete_branch(repo, &b, &oid).then(|| (b, oid[..7].to_string())));
    Ok(Removed { path: row.path, name: row.name, freed, branch })
}

/// The row's branch and the oid to delete it at, unless it is the default branch, `main` or
/// `master`; an unknown default branch keeps it.
fn branch_candidate(repo: &Path, row: &Row) -> Option<(String, String)> {
    let b = row.branch.as_deref()?;
    let head = row.head.as_deref().filter(|h| super::is_oid(h))?;
    if b == "main" || b == "master" {
        return None;
    }
    match super::default_branch(repo) {
        Ok(Some(d)) if d != b => Some((b.to_string(), head.to_string())),
        _ => None,
    }
}

/// A listed worktree has `b` checked out; a bare repository's HEAD naming `b` counts (and an
/// unreadable one is taken to).
fn checked_out(entries: &[ListEntry], b: &str) -> bool {
    entries.iter().any(|e| {
        if e.bare {
            match std::fs::read_to_string(e.path.join("HEAD")) {
                Ok(t) => t.trim().strip_prefix("ref:").map(str::trim) == Some(&format!("refs/heads/{b}")),
                Err(_) => true,
            }
        } else {
            e.branch.as_deref() == Some(b)
        }
    })
}

/// `git update-ref -d refs/heads/<b> <oid>` when the branch is still at `oid`, then `git config
/// --remove-section branch.<b>` (its failure ignored). True when the branch was deleted.
fn delete_branch(repo: &Path, b: &str, oid: &str) -> bool {
    let full = format!("refs/heads/{b}");
    let at = crate::git::exec_no_hooks(repo, &[os("rev-parse"), os("--verify"), os("--quiet"), os(&format!("{full}^{{commit}}"))]);
    if !at.is_ok_and(|o| String::from_utf8_lossy(&o).trim() == oid) {
        return false;
    }
    // `update-ref` with the old value deletes nothing if the branch moved since.
    if crate::git::exec_no_hooks(repo, &[os("update-ref"), os("-d"), os(&full), os(oid)]).is_err() {
        return false;
    }
    let _ = crate::git::exec_no_hooks(repo, &[os("config"), os("--remove-section"), os(&format!("branch.{b}"))]);
    true
}

thread_local! {
    static BEFORE_REMOVE: std::cell::RefCell<Option<Box<dyn FnMut()>>> = const { std::cell::RefCell::new(None) };
}

/// Test seam: run `f` with `hook` called by [`remove`] (on this thread) after its re-check and
/// before it lists the worktrees again and removes the folder, to simulate a change made in
/// that window. Not for production use.
#[doc(hidden)]
pub fn with_before_remove<R>(hook: impl FnMut() + 'static, f: impl FnOnce() -> R) -> R {
    let prev = BEFORE_REMOVE.with(|h| h.replace(Some(Box::new(hook))));
    let r = f();
    BEFORE_REMOVE.with(|h| *h.borrow_mut() = prev);
    r
}

fn run_before_remove() {
    let hook = BEFORE_REMOVE.with(|h| h.borrow_mut().take());
    if let Some(mut hook) = hook {
        hook();
        BEFORE_REMOVE.with(|h| {
            h.borrow_mut().get_or_insert(hook);
        });
    }
}

fn os(s: &str) -> OsString {
    OsString::from(s)
}

/// [`remove`] with `require_safe` for each of `wants`, in order; one row's refusal does not
/// stop the others. Once `cancel` is set the remaining rows are not touched.
pub fn clean_safe(
    repo: &Path,
    cx: &Context,
    wants: &[Expect],
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Vec<(PathBuf, Result<Removed, String>)> {
    wants
        .iter()
        .map(|w| {
            let r = if cancel.load(Ordering::Relaxed) {
                let name = w.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                Err(format!("'{name}' was not removed: cancelled."))
            } else {
                remove(repo, cx, w, true, budget)
            };
            (w.path.clone(), r)
        })
        .collect()
}

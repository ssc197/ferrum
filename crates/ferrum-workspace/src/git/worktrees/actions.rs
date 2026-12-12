//! The destructive worktree actions: remove one worktree, clean up the Safe
//! ones, delete a worktree's build caches, prune stale records and unlock stale locks. Each re-lists and re-classifies the row first and refuses it unless it is still
//! what the user saw; a check that cannot be completed refuses. Git runs with hooks off, also
//! in a trusted workspace ([`crate::git::exec_no_hooks`]). Blocking: run on a worker.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::disk_usage::{self, Budget, Limits};

use super::{Badge, Context, ListEntry, Row};

/// What the user saw of a row when they asked for the action.
///
/// `badge` and `note` are required and compared too, not only `head` and `digest`: a row that
/// was Not checked ("cancelled", a git error) has the same digest as the Safe row it may be
/// now, and must not be removed as Safe on that confirmation. Build it with
/// [`Expect::from_row`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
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
/// unreadable one is taken to), and so does a worktree rebasing or bisecting `b`
/// ([`rebasing_or_bisecting`]), which git lists as detached.
fn checked_out(entries: &[ListEntry], b: &str) -> bool {
    entries.iter().any(|e| {
        if e.bare {
            match std::fs::read_to_string(e.path.join("HEAD")) {
                Ok(t) => t.trim().strip_prefix("ref:").map(str::trim) == Some(&format!("refs/heads/{b}")),
                Err(_) => true,
            }
        } else {
            e.branch.as_deref() == Some(b) || rebasing_or_bisecting(e, b)
        }
    })
}

/// The worktree's git directory names `b` in `rebase-merge/head-name`, `rebase-apply/head-name`
/// (`refs/heads/<b>`) or `BISECT_START` (`<b>` or `refs/heads/<b>`): a rebase or bisect started
/// on `b` and not finished, during which git lists the worktree as detached. For a detached
/// worktree any doubt counts as yes: its git directory cannot be found (the folder or its
/// `.git` is gone), or a state file exists but cannot be read.
fn rebasing_or_bisecting(e: &ListEntry, b: &str) -> bool {
    let Some(gd) = super::git_dir_of(&e.path) else { return e.detached };
    let full = format!("refs/heads/{b}");
    ["rebase-merge/head-name", "rebase-apply/head-name", "BISECT_START"].iter().any(|rel| {
        match std::fs::read_to_string(gd.join(rel)) {
            Ok(t) => {
                let t = t.trim();
                t == full || (*rel == "BISECT_START" && t == b)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
            Err(_) => e.detached,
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

/// Test seam: run `f` with `hook` called by [`remove`] and [`delete_caches`] (on this thread)
/// after their re-check and before they list the worktrees again and delete anything, to
/// simulate a change made in that window. Not for production use.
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

fn folder_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

/// `(bytes freed, caches deleted, caches skipped with their reasons)`.
pub type CacheOutcome = (u64, usize, Vec<(PathBuf, String)>);

/// Delete Build Cache. [`recheck`] (so a protected row, one containing another worktree, a
/// Missing and an In use row are refused), then [`disk_usage::delete_dir_inside`] for
/// each of [`super::cache_dirs`] listed now, at action time (stricter than "the caches the user
/// saw": `build`, `out`, `dist` and `coverage` only when git ignores the folder itself). Right before each deletion the worktrees are listed again; a cache that holds
/// another listed worktree, or lies inside one, is skipped. A failed listing skips the cache.
///
/// Budget: the caller's request budget is used; one already exhausted (spent on sizing) is
/// replaced by a fresh `Budget::new(Limits::default())` for these deletions, else every cache
/// would be refused as "could not be checked completely".
///
/// Returns the bytes freed (a lower bound, see `delete_dir_inside`), the number of caches
/// deleted (0 bytes measured still counts) and the skipped caches
/// with their reasons (full path, reason). Blocking: runs git and walks the caches.
pub fn delete_caches(repo: &Path, cx: &Context, want: &Expect, budget: &mut Budget) -> Result<CacheOutcome, String> {
    let row = recheck(repo, cx, want)?;
    let rels = super::cache_dirs(&row.path, cx.trusted)?;
    run_before_remove();
    let mut fresh;
    let budget = if budget.exhausted() {
        fresh = Budget::new(Limits::default());
        &mut fresh
    } else {
        budget
    };
    let mut freed = 0u64;
    let mut deleted = 0usize;
    let mut skipped = Vec::new();
    for rel in rels {
        let abs = rel.split('/').fold(row.path.clone(), |p, c| p.join(c));
        let nested = match super::list(repo) {
            Ok(now) => now.iter().any(|e| {
                !same_path(&e.path, &row.path) && (within(&e.path, &abs) || (within(&abs, &e.path) && within(&e.path, &row.path)))
            }),
            Err(e) => {
                skipped.push((abs, format!("'{rel}' could not be checked: {e}")));
                continue;
            }
        };
        if nested {
            skipped.push((abs, format!("'{rel}' holds another worktree, left alone")));
            continue;
        }
        match disk_usage::delete_dir_inside(&row.path, &rel, budget) {
            Ok(n) => {
                freed += n;
                deleted += 1;
            }
            Err(e) => skipped.push((abs, e)),
        }
    }
    Ok((freed, deleted, skipped))
}

/// Prune Stale Entries: list again and judge every stale entry git would forget (a Missing,
/// unlocked row: its folder or `.git` is gone) from its admin directory; refuse when one of
/// them would lose commits or could not be judged ([`super::prune_blocker`], naming the rows),
/// or when one is not among `expect` (the entries the user confirmed); then `git worktree
/// prune --verbose` (hooks off; git keeps locked records). Returns the names git reports (the
/// admin directory names, `worktrees/<name>`). Blocking: runs git.
pub fn prune(repo: &Path, cx: &Context, expect: &[PathBuf]) -> Result<Vec<String>, String> {
    let all = super::list(repo)?;
    let lazy_off = super::lazy_fetch_off(repo);
    let mut blockers: Vec<String> = Vec::new();
    let mut unconfirmed: Vec<String> = Vec::new();
    for (i, e) in all.iter().enumerate() {
        if i == 0 || e.bare || e.locked.is_some() {
            continue;
        }
        // Cheap pre-check: a present worktree with its git directory is not stale.
        if super::folder_gone(&e.path) == Ok(false) && super::git_dir_of(&e.path).is_some_and(|g| g.is_dir()) {
            continue;
        }
        let row = super::classify_with(e, false, &all, cx, lazy_off, &AtomicBool::new(false));
        if row.badge != Badge::Missing {
            continue;
        }
        if let Some(b) = super::prune_blocker(&row) {
            blockers.push(b);
        } else if !expect.iter().any(|p| same_path(p, &row.path) || ferrum_platform::paths::eq(p, &row.path)) {
            unconfirmed.push(row.name);
        }
    }
    if !blockers.is_empty() {
        return Err(format!("Prune Stale Entries was not run: {}.", blockers.join("; ")));
    }
    if let Some(n) = unconfirmed.first() {
        return Err(format!("'{n}' became a stale entry after the confirmation; look at it again."));
    }
    let out = crate::git::exec_no_hooks_output(repo, &[os("worktree"), os("prune"), os("--verbose")])?;
    // `LC_ALL=C`: "Removing worktrees/<name>: <reason>", on stderr (stdout read too).
    let text = [String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout)].concat();
    Ok(text
        .lines()
        .filter_map(|l| l.strip_prefix("Removing worktrees/"))
        .filter_map(|l| l.split_once(": ").map(|(n, _)| n.to_string()))
        .collect())
}

/// Unlock: the lock is read again from a fresh listing and must still have the reason the user
/// saw (`seen`), else it is refused as changed. A pid named in the reason that is alive refuses; no pid, or a pid whose liveness is unknown, refuses unless `allow_unknown`
/// (the user confirmed that Ferrum cannot tell); then `git worktree unlock -- <path>` (hooks
/// off). A path that is not listed or not locked is refused. Unlocking deletes nothing, so the
/// protection rule (`cx`) does not apply. Blocking: runs git.
pub fn unlock(repo: &Path, _cx: &Context, path: &Path, seen: &str, allow_unknown: bool) -> Result<(), String> {
    let all = super::list(repo)?;
    let Some(e) = all.iter().find(|e| same_path(&e.path, path)) else {
        return Err(format!("'{}' is not a worktree of this repository.", path.display()));
    };
    let name = folder_name(&e.path);
    let Some(reason) = e.locked.as_deref() else {
        return Err(format!("'{name}' is not locked."));
    };
    if reason != seen {
        return Err(format!("The lock on '{name}' changed since it was checked; look at it again."));
    }
    let pid = super::lock_pid(reason);
    match (pid, pid.and_then(ferrum_platform::process::pid_alive)) {
        (Some(p), Some(true)) => return Err(format!("The lock on '{name}' is held by a running process (pid {p}).")),
        (Some(_), Some(false)) => {}
        _ if allow_unknown => {}
        _ => return Err(format!("Ferrum cannot tell whether a program still uses '{name}'.")),
    }
    crate::git::exec_no_hooks(repo, &[os("worktree"), os("unlock"), os("--"), e.path.clone().into_os_string()])?;
    Ok(())
}

//! One JSON request/response pair for the worktree section that the local host and the remote
//! server both handle ([`handle`]), dispatching to the scan ([`super::scan`], sizing) and the
//! actions ([`super::actions`]). Blocking: run on a worker.
//!
//! Paths travel as JSON strings. serde refuses a non-UTF-8 path (it does not convert it
//! lossily), and nothing here converts one: [`Request::to_json`] of such a request yields a
//! document [`Request::from_json`] rejects, so the request is answered `Failed` and never acts
//! on a changed path; a [`Response`] holding a non-UTF-8 path is sent as a `Failed` that says
//! so. A path that is not valid UTF-8 can therefore not be managed through a remote host (the
//! local host calls [`handle`] directly and is not affected). `Row::digest` is a `u64`: it
//! is exact in JSON text, but a consumer that reads numbers as doubles must not be used.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use super::actions::{self, Expect, Removed};
use super::{Context, Creator, Row};
use crate::disk_usage::{self, Budget, Limits, Sizes};

/// Sorted, without duplicates (compared with `paths::eq`).
fn union_paths(it: impl Iterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = it.collect();
    v.sort();
    v.dedup_by(|a, b| ferrum_platform::paths::eq(a, b));
    v
}

/// Which rows a scan measures.
///
/// `Changed`: agent rows whose fresh `stamp_ms` differs from `known[path]`, or whose path is not
/// in `known` (the incremental turn-end sizing; the comparison happens where the fresh stamps
/// are).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum SizeWhat {
    None,
    Agent,
    All,
    Only { paths: Vec<PathBuf> },
    /// `also`: paths measured whatever their creator (an `Only` merged in).
    Changed { known: BTreeMap<PathBuf, Option<u64>>, #[serde(default)] also: Vec<PathBuf> },
}

impl SizeWhat {
    /// The union: All > Agent > Only and Changed (Only ∪ Only = the paths merged, sorted;
    /// Changed ∪ Changed = `known` entries kept only where both agree; Only ∪ Changed =
    /// Changed with the Only paths moved from `known` into `also`, so they are measured whatever
    /// their creator; `also` is unioned) > None.
    pub fn merge(self, other: SizeWhat) -> SizeWhat {
        use SizeWhat::*;
        match (self, other) {
            (All, _) | (_, All) => All,
            (Agent, _) | (_, Agent) => Agent,
            (None, x) | (x, None) => x,
            (Only { paths: a }, Only { paths: b }) => {
                let set: BTreeSet<PathBuf> = a.into_iter().chain(b).collect();
                Only { paths: set.into_iter().collect() }
            }
            (Changed { known: a, also: x }, Changed { known: b, also: y }) => Changed {
                known: a.into_iter().filter(|(p, v)| b.get(p) == Some(v)).collect(),
                also: union_paths(x.into_iter().chain(y)),
            },
            (Only { paths }, Changed { mut known, also }) | (Changed { mut known, also }, Only { paths }) => {
                known.retain(|k, _| !paths.iter().any(|p| ferrum_platform::paths::eq(p, k)));
                Changed { known, also: union_paths(also.into_iter().chain(paths)) }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Request {
    /// `light`: list and size only, judge no row ([`super::scan_light`]): the repository-open
    /// and turn-end scans of a collapsed section.
    Scan {
        protect: Vec<PathBuf>,
        sizes: SizeWhat,
        #[serde(default)]
        light: bool,
    },
    CleanSafe { protect: Vec<PathBuf>, want: Vec<Expect> },
    DeleteCaches { protect: Vec<PathBuf>, want: Expect },
    Delete { protect: Vec<PathBuf>, want: Expect },
    /// `paths`: the stale entries the user confirmed; the worker refuses any other one.
    Prune {
        #[serde(default)]
        paths: Vec<PathBuf>,
    },
    /// `reason`: the lock reason the user saw; a lock that changed since is refused.
    Unlock { protect: Vec<PathBuf>, path: PathBuf, reason: String, allow_unknown: bool },
}

impl Request {
    /// Scans may be coalesced or replaced; every other request is queued, never dropped.
    pub fn is_scan(&self) -> bool {
        matches!(self, Request::Scan { .. })
    }

    /// The JSON text. A request that cannot be encoded (a non-UTF-8 path) gives a document
    /// that [`Request::from_json`] rejects.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|e| serde_json::json!({ "op": "unencodable", "error": e.to_string() }).to_string())
    }

    pub fn from_json(s: &str) -> Result<Request, String> {
        serde_json::from_str(s).map_err(|e| e.to_string())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanResult {
    pub rows: Vec<Row>,
    pub sizes: BTreeMap<PathBuf, Sizes>,
    /// The rows are of a light scan: not judged.
    #[serde(default)]
    pub light: bool,
    /// How many rows were classified (commits, changes, holders): 0 for a light scan.
    #[serde(default)]
    pub judged: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Response {
    Scanned(ScanResult),
    Done { message: String, removed: Vec<Removed>, failed: Vec<(PathBuf, String)>, freed: u64 },
    Failed { message: String },
}

impl Response {
    /// The JSON text; a response that cannot be encoded (a non-UTF-8 path) becomes `Failed`.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|e| {
            let f = Response::Failed { message: format!("The answer could not be sent: {e}.") };
            serde_json::to_string(&f).unwrap_or_default()
        })
    }

    pub fn from_json(s: &str) -> Result<Response, String> {
        serde_json::from_str(s).map_err(|e| e.to_string())
    }
}

/// What a host knows about its side of the request.
#[derive(Clone, Debug)]
pub struct Env {
    pub repo: PathBuf,
    pub trusted: bool,
    pub own_folder: Option<PathBuf>,
    pub codex_home: Option<PathBuf>,
    pub limits: Limits,
}

fn failed(message: impl Into<String>) -> Response {
    Response::Failed { message: message.into() }
}

fn folder_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// `own_folder` is always added to every protect list. One [`Budget`] from `env.limits` per
/// request, shared by sizing and by the actions. Scan: rows (cancel semantics of
/// [`super::scan`]), then sizes of the chosen rows (`skip` = every other listed worktree;
/// skipped entirely once cancelled), `last_activity_ms` raised to `newest_ms`. DeleteCaches:
/// each skipped cache becomes an entry of `failed` (its full path, its reason). A request that
/// does nothing at all answers `Failed` with its reason(s).
pub fn handle(env: &Env, req: Request, cancel: &AtomicBool) -> Response {
    let cx = |mut protect: Vec<PathBuf>| {
        protect.extend(env.own_folder.clone());
        Context { trusted: env.trusted, protect, codex_home: env.codex_home.clone() }
    };
    let mut budget = Budget::new(env.limits);
    match req {
        Request::Scan { protect, sizes, light } => scan(env, &cx(protect), sizes, light, &mut budget, cancel),
        Request::CleanSafe { protect, want } => {
            let results = actions::clean_safe(&env.repo, &cx(protect), &want, &mut budget, cancel);
            let mut removed = Vec::new();
            let mut failures = Vec::new();
            for (path, r) in results {
                match r {
                    Ok(x) => removed.push(x),
                    Err(e) => failures.push((path, e)),
                }
            }
            done_removed(removed, failures)
        }
        Request::Delete { protect, want } => match actions::remove(&env.repo, &cx(protect), &want, false, &mut budget) {
            Ok(x) => done_removed(vec![x], Vec::new()),
            Err(e) => failed(e),
        },
        Request::DeleteCaches { protect, want } => {
            // Sizing never ran in this request, so the budget would be untouched anyway; a fresh
            // one keeps it that way whatever `budget` held (delete_caches also replaces an
            // exhausted one).
            let mut fresh = Budget::new(env.limits);
            match actions::delete_caches(&env.repo, &cx(protect), &want, &mut fresh) {
                Err(e) => failed(e),
                Ok((freed, deleted, skipped)) => {
                    let name = folder_name(&want.path);
                    // Decided on what happened, not on the bytes: a deleted cache that measured
                    // 0 bytes is still a change on disk and answers Done.
                    if deleted == 0 {
                        return match skipped.len() {
                            0 => failed(format!("'{name}' has no build caches to delete.")),
                            _ => failed(skipped.iter().map(|(_, r)| r.as_str()).collect::<Vec<_>>().join(" ")),
                        };
                    }
                    let mut message = format!("Deleted build caches of '{name}', freed {}.", disk_usage::human_bytes(freed));
                    for (path, reason) in &skipped {
                        message.push_str(&format!(" Left alone: {} ({reason}).", path.display()));
                    }
                    Response::Done { message, removed: Vec::new(), failed: skipped, freed }
                }
            }
        }
        Request::Prune { paths } => match actions::prune(&env.repo, &cx(Vec::new()), &paths) {
            Err(e) => failed(e),
            Ok(names) => {
                let message = if names.is_empty() {
                    "Nothing to prune.".to_string()
                } else {
                    format!("Pruned {}.", plural(names.len(), "stale entry", "stale entries"))
                };
                Response::Done { message, removed: Vec::new(), failed: Vec::new(), freed: 0 }
            }
        },
        Request::Unlock { protect, path, reason, allow_unknown } => match actions::unlock(&env.repo, &cx(protect), &path, &reason, allow_unknown) {
            Err(e) => failed(e),
            Ok(()) => Response::Done {
                message: format!("Unlocked '{}'.", folder_name(&path)),
                removed: Vec::new(),
                failed: Vec::new(),
                freed: 0,
            },
        },
    }
}

fn done_removed(removed: Vec<Removed>, failures: Vec<(PathBuf, String)>) -> Response {
    if removed.is_empty() {
        return match failures.len() {
            0 => failed("Nothing to remove."),
            _ => failed(failures.iter().map(|(_, r)| r.as_str()).collect::<Vec<_>>().join(" ")),
        };
    }
    let freed: u64 = removed.iter().map(|r| r.freed).sum();
    let mut message = format!("Removed {}, freed {}.", plural(removed.len(), "worktree", "worktrees"), disk_usage::human_bytes(freed));
    let branches: Vec<String> = removed.iter().filter_map(|r| r.branch.as_ref()).map(|(b, oid)| format!("{b} (was {oid})")).collect();
    if !branches.is_empty() {
        message.push_str(&format!(" Deleted branches: {}.", branches.join(", ")));
    }
    for (path, reason) in &failures {
        message.push_str(&format!(" Not removed: '{}' ({reason}).", folder_name(path)));
    }
    Response::Done { message, removed, failed: failures, freed }
}

fn is_agent(r: &Row) -> bool {
    !r.main && matches!(r.creator, Creator::ClaudeCode | Creator::Codex)
}

fn chosen(row: &Row, what: &SizeWhat) -> bool {
    use ferrum_platform::paths;
    match what {
        SizeWhat::None => false,
        SizeWhat::All => true,
        SizeWhat::Agent => is_agent(row),
        SizeWhat::Only { paths: only } => only.iter().any(|p| paths::eq(p, &row.path)),
        SizeWhat::Changed { known, also } => {
            also.iter().any(|p| paths::eq(p, &row.path)) || (is_agent(row) && known.get(&row.path) != Some(&row.stamp_ms))
        }
    }
}

fn scan(env: &Env, cx: &Context, what: SizeWhat, light: bool, budget: &mut Budget, cancel: &AtomicBool) -> Response {
    let listed = if light { super::scan_light(&env.repo, cx) } else { super::scan(&env.repo, cx, cancel) };
    let mut rows = match listed {
        Ok(r) => r,
        Err(e) => return failed(e),
    };
    let judged = if light { 0 } else { rows.len() };
    let mut sizes = BTreeMap::new();
    let all: Vec<PathBuf> = rows.iter().map(|r| r.path.clone()).collect();
    for row in rows.iter_mut() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        // A Missing row has no folder to walk.
        if row.badge == super::Badge::Missing || !chosen(row, &what) {
            continue;
        }
        let skip: Vec<PathBuf> = all.iter().filter(|p| !ferrum_platform::paths::eq(p, &row.path)).cloned().collect();
        let (caches, cache_err) = match super::cache_dirs(&row.path, env.trusted) {
            Ok(c) => (c, false),
            Err(_) => (Vec::new(), true),
        };
        let mut s = disk_usage::measure(&row.path, &caches, &skip, budget, cancel);
        // Without the cache list the caches were counted as code: a lower bound on neither
        // side is claimed, so it is marked partial.
        s.partial |= cache_err;
        if let Some(n) = s.newest_ms {
            row.last_activity_ms = Some(row.last_activity_ms.map_or(n, |a| a.max(n)));
        }
        sizes.insert(row.path.clone(), s);
    }
    Response::Scanned(ScanResult { rows, sizes, light, judged })
}

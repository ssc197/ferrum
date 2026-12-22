//! Git integration through the `git` CLI (never libgit2). All process spawning
//! for [`GitService`] happens on a worker thread. Degrades gracefully when git
//! is missing or the folder is not a repository.
//!
//! # Security model
//!
//! A repository's own `.git/config`, hooks and `.gitattributes` are attacker
//! controlled when a folder is merely *opened*. Every git process this module
//! starts goes through one function (`exec`) which:
//!
//! * forces `core.fsmonitor=false`, `core.untrackedCache=false`,
//!   `core.pager=cat`, `core.editor=true`, an empty `credential.helper`,
//!   `core.askPass=false` and `protocol.ext.allow=never` on the command line
//!   (command-line `-c` beats every config file, and is inherited by the
//!   sub-processes git itself spawns, e.g. for submodules);
//! * disables hooks (`core.hooksPath=/dev/null`) unless the call is a user
//!   operation (commit/checkout/...) made while the service is *trusted*;
//! * unless trusted, neutralises every `filter.<name>.clean|smudge|process`
//!   and `gpg.*program` defined at *local/worktree* scope (clean filters run
//!   during `status`/`add`, smudge filters during `switch`/`restore`): these are
//!   overridden with empty/default values so `git` does not execute them;
//! * sets `GIT_OPTIONAL_LOCKS=0`, `GIT_TERMINAL_PROMPT=0`, `GIT_ASKPASS` /
//!   `SSH_ASKPASS` to `false`, `GIT_PAGER=cat`, `GIT_EDITOR=true`, and removes
//!   `GIT_EXTERNAL_DIFF`, `GIT_SSH_COMMAND`, `GIT_PROXY_COMMAND`, `GIT_DIR`,
//!   `GIT_WORK_TREE`, `GIT_INDEX_FILE` from the environment;
//! * sets `GIT_NO_LAZY_FETCH=1` (git 2.44 and later) for every process except a network
//!   operation and a user operation of a TRUSTED workspace: a partial clone never fetches a
//!   missing object behind the user's back, through the repository's own `core.sshCommand` or
//!   `remote.<name>.uploadpack`. This covers the untrusted user operations too: in Restricted
//!   Mode a checkout (or any other user operation) of a partial clone that needs a missing
//!   object fails instead of fetching it;
//! * enforces a timeout and kills a hung process.
//!
//! Network operations (fetch / pull / push, [`net`]) of a TRUSTED workspace are the one
//! exception to three of these rules: the user's credential helpers are not cleared, the
//! user's `GIT_SSH_COMMAND` / `GIT_SSH` stay (else `ssh -o BatchMode=yes`), and there is no
//! timeout (they are cancellable instead). Prompts stay impossible; see [`net`].
//!
//! Environment: git inherits this process's environment, optionally with a *base*
//! environment on top ([`GitService::new_with_env`] / [`GitService::set_env`], or
//! [`with_env`] around the blocking functions; e.g. a remote server's captured login-shell
//! environment, for `PATH`, `SSH_AUTH_SOCK`, credential helpers). The base is applied
//! first and the hardening above last, so every variable the hardening sets or removes
//! keeps the hardened value whatever the base says.
//!
//! Windows specifics (`win_git`): `git` is resolved to an absolute `git.exe` before every
//! spawn from the absolute `PATH` entries only (then `%ProgramFiles%\Git\cmd`), never from
//! the current directory, the application directory or the repository
//! (`ferrum_platform::program`); the process starts without a console window, inside a Job
//! Object so a timeout kills Git for Windows' launcher and the real `git.exe` it starts;
//! `core.hooksPath` is an absolute path under Ferrum's configuration folder that never
//! exists (a relative `NUL` would resolve against the work tree); the askpass programs are
//! empty strings (git then runs none) instead of `false`; `core.longpaths=true`. Git for
//! Windows' own `safe.directory` ownership check stays in force: a repository on a drive
//! without owners (FAT32 / exFAT, some network shares, a WSL folder opened through
//! `\\wsl.localhost`) is refused by git: the service reports it ([`RepoProblem::Unsafe`],
//! with the value git suggests) and only the user's explicit, confirmed choice adds the
//! exception ([`add_safe_directory`]).
//!
//! What remains: `safe.directory` is deliberately *not* overridden (git
//! refuses repositories owned by someone else, which is the desired
//! protection); user/system-level config is trusted; aliases are never
//! invoked (only built-in subcommands are run, and git never lets an alias
//! shadow a built-in); an untrusted status ignores submodule *dirtiness*
//! (`--ignore-submodules=dirty`) because inspecting it would run git inside
//! the submodule with that repository's own filter config; local filter
//! drivers (e.g. LFS installed per repo) are not applied while untrusted, so
//! files using them can show as modified. Mark the workspace trusted with
//! [`GitService::set_trusted`] to restore hooks (user operations only) and
//! filters.

pub mod net;
pub mod worktrees;

use crate::watcher::{FsEvent, Watcher};
use crate::Waker;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError, unbounded};
use similar::{DiffOp, TextDiff};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ---- diff hunks -------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HunkKind {
    Added,
    Modified,
    Deleted,
}

/// A change between two texts. All line numbers are 0-based line indices.
/// For `Deleted`, `new_lines == 0` and `new_start` is the index of the first
/// new line *after* the deletion point (where the gutter marker goes); for
/// `Added`, `old_lines == 0` and `old_start` is the matching insertion point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hunk {
    pub kind: HunkKind,
    pub new_start: usize,
    pub new_lines: usize,
    pub old_start: usize,
    pub old_lines: usize,
}

/// Line diff for the editor gutter (`old` = HEAD content, `new` = buffer).
pub fn diff_hunks(old: &str, new: &str) -> Vec<Hunk> {
    if old == new {
        return Vec::new();
    }
    let diff = TextDiff::configure()
        .timeout(Duration::from_millis(250))
        .diff_lines(old, new);
    let mut out = Vec::new();
    for op in diff.ops() {
        match *op {
            DiffOp::Equal { .. } => {}
            DiffOp::Delete { old_index, old_len, new_index } => out.push(Hunk {
                kind: HunkKind::Deleted,
                new_start: new_index,
                new_lines: 0,
                old_start: old_index,
                old_lines: old_len,
            }),
            DiffOp::Insert { old_index, new_index, new_len } => out.push(Hunk {
                kind: HunkKind::Added,
                new_start: new_index,
                new_lines: new_len,
                old_start: old_index,
                old_lines: 0,
            }),
            DiffOp::Replace { old_index, old_len, new_index, new_len } => out.push(Hunk {
                kind: HunkKind::Modified,
                new_start: new_index,
                new_lines: new_len,
                old_start: old_index,
                old_lines: old_len,
            }),
        }
    }
    out
}

// ---- status types -------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GitStatusKind {
    Modified,
    Added,
    Deleted,
    Renamed,
    Untracked,
    Ignored,
    Conflicted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitStatus {
    /// Summary state: the working-tree state if the file has unstaged changes,
    /// otherwise the index state.
    pub kind: GitStatusKind,
    /// True when `kind` describes only staged changes.
    pub staged: bool,
    /// Change recorded in the index (staged), if any.
    pub index: Option<GitStatusKind>,
    /// Change in the working tree relative to the index (unstaged), if any.
    pub worktree: Option<GitStatusKind>,
    /// Original path for renames.
    pub renamed_from: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BranchInfo {
    /// Branch name; `None` when detached.
    pub name: Option<String>,
    pub detached: bool,
    /// Commit id (None for an unborn branch).
    pub oid: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    /// The repository's remotes (`git remote`). Read only when it decides something: a
    /// named branch without an upstream (the "Publish Branch" item needs to know whether
    /// there is a remote to publish to); empty otherwise.
    pub remotes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoInfo {
    /// Repository top level as reported by git (symlinks resolved).
    pub root: PathBuf,
    pub git_dir: PathBuf,
    /// The spelling of the root the folder was opened with, when it differs
    /// from `root` (e.g. the workspace was opened through a symlink).
    pub opened_root: Option<PathBuf>,
}

impl RepoInfo {
    /// Blocking: like [`read_state_with`] but also records [`RepoInfo::opened_root`]
    /// so lookups work with either path spelling.
    pub fn read_state(&self, include_ignored: bool, trusted: bool) -> Result<RepoState, String> {
        let mut st = read_state_with(&self.root, include_ignored, trusted)?;
        st.opened_root = self.opened_root.clone();
        Ok(st)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoState {
    /// Repository top level (symlinks resolved); keys of `statuses` live under it.
    pub root: PathBuf,
    /// Alternative spelling of `root` the workspace was opened with, if any.
    pub opened_root: Option<PathBuf>,
    pub branch: BranchInfo,
    /// Absolute path -> status. Untracked/ignored directories appear as one
    /// entry for the directory; use [`RepoState::status_of`] for lookups.
    pub statuses: HashMap<PathBuf, GitStatus>,
}

impl RepoState {
    /// Map a path spelled under the opened root onto the canonical root (the
    /// spelling of `statuses` keys). Other paths are returned unchanged.
    pub fn canonical_path<'a>(&self, path: &'a Path) -> Cow<'a, Path> {
        if let Some(open) = &self.opened_root
            && let Ok(rest) = path.strip_prefix(open)
        {
            return Cow::Owned(self.root.join(rest));
        }
        Cow::Borrowed(path)
    }

    /// Status of `path` (either spelling of the root), inheriting
    /// Untracked/Ignored from a containing directory.
    pub fn status_of(&self, path: &Path) -> Option<GitStatus> {
        let path = self.canonical_path(path);
        let path: &Path = &path;
        if let Some(s) = self.statuses.get(path) {
            return Some(s.clone());
        }
        let mut cur = path.parent();
        while let Some(p) = cur {
            if p == self.root || p.as_os_str().is_empty() {
                break;
            }
            if let Some(s) = self.statuses.get(p)
                && matches!(s.kind, GitStatusKind::Untracked | GitStatusKind::Ignored) {
                    return Some(s.clone());
                }
            cur = p.parent();
        }
        None
    }
}

fn kind_of(c: u8) -> Option<GitStatusKind> {
    match c {
        b'M' | b'T' => Some(GitStatusKind::Modified),
        b'A' | b'C' => Some(GitStatusKind::Added),
        b'D' => Some(GitStatusKind::Deleted),
        b'R' => Some(GitStatusKind::Renamed),
        _ => None,
    }
}

fn summarize(index: Option<GitStatusKind>, worktree: Option<GitStatusKind>, from: Option<PathBuf>) -> Option<GitStatus> {
    let (kind, staged) = match (worktree, index) {
        (Some(w), _) => (w, false),
        (None, Some(i)) => (i, true),
        (None, None) => return None,
    };
    Some(GitStatus { kind, staged, index, worktree, renamed_from: from })
}

/// Real path from git's raw bytes (never lossy on unix: a name that is not
/// valid UTF-8 must still resolve to the file on disk).
fn bytes_path(b: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(b))
    }
    #[cfg(not(unix))]
    {
        // Git for Windows prints `C:/x/y` and `dir/file`: use the native separator so
        // paths built from its output equal (and display like) the explorer's.
        PathBuf::from(String::from_utf8_lossy(b).replace('/', "\\"))
    }
}

/// Parse `git status --porcelain=v2 -z --branch` output. Paths are made
/// absolute against `root` (the repository top level).
pub fn parse_status_v2(out: &[u8], root: &Path) -> (BranchInfo, HashMap<PathBuf, GitStatus>) {
    let mut branch = BranchInfo::default();
    let mut map = HashMap::new();
    let mut toks = out.split(|&b| b == 0).filter(|t| !t.is_empty());
    let abs = |rel: &[u8]| {
        let mut end = rel.len();
        while end > 0 && rel[end - 1] == b'/' {
            end -= 1;
        }
        root.join(bytes_path(&rel[..end]))
    };
    while let Some(tok) = toks.next() {
        let text = String::from_utf8_lossy(tok);
        match tok[0] {
            b'#' => {
                let mut it = text[1..].trim().splitn(2, ' ');
                match (it.next(), it.next()) {
                    (Some("branch.oid"), Some(v)) => {
                        branch.oid = if v == "(initial)" { None } else { Some(v.to_string()) }
                    }
                    (Some("branch.head"), Some(v)) => {
                        if v == "(detached)" {
                            branch.detached = true;
                        } else {
                            branch.name = Some(v.to_string());
                        }
                    }
                    (Some("branch.upstream"), Some(v)) => branch.upstream = Some(v.to_string()),
                    (Some("branch.ab"), Some(v)) => {
                        for part in v.split_whitespace() {
                            if let Some(n) = part.strip_prefix('+') {
                                branch.ahead = n.parse().unwrap_or(0);
                            } else if let Some(n) = part.strip_prefix('-') {
                                branch.behind = n.parse().unwrap_or(0);
                            }
                        }
                    }
                    _ => {}
                }
            }
            b'1' => {
                // 1 XY sub mH mI mW hH hI path
                let f: Vec<&[u8]> = tok.splitn(9, |&b| b == b' ').collect();
                if f.len() == 9 && f[1].len() == 2
                    && let Some(st) = summarize(kind_of(f[1][0]), kind_of(f[1][1]), None) {
                        map.insert(abs(f[8]), st);
                    }
            }
            b'2' => {
                // 2 XY sub mH mI mW hH hI Xscore path \0 origPath
                let orig = toks.next();
                let f: Vec<&[u8]> = tok.splitn(10, |&b| b == b' ').collect();
                if f.len() == 10 && f[1].len() == 2 {
                    let from = orig.map(bytes_path);
                    let mut idx = kind_of(f[1][0]);
                    if f[8].first() == Some(&b'C') && idx == Some(GitStatusKind::Added) {
                        idx = Some(GitStatusKind::Added);
                    }
                    if let Some(st) = summarize(idx, kind_of(f[1][1]), from) {
                        map.insert(abs(f[9]), st);
                    }
                }
            }
            b'u' => {
                // u XY sub m1 m2 m3 mW h1 h2 h3 path
                let f: Vec<&[u8]> = tok.splitn(11, |&b| b == b' ').collect();
                if f.len() == 11 {
                    map.insert(
                        abs(f[10]),
                        GitStatus {
                            kind: GitStatusKind::Conflicted,
                            staged: false,
                            index: None,
                            worktree: None,
                            renamed_from: None,
                        },
                    );
                }
            }
            b'?' | b'!' if tok.len() > 2 => {
                let kind = if tok[0] == b'?' { GitStatusKind::Untracked } else { GitStatusKind::Ignored };
                map.insert(
                    abs(&tok[2..]),
                    GitStatus { kind, staged: false, index: None, worktree: Some(kind), renamed_from: None },
                );
            }
            _ => {}
        }
    }
    (branch, map)
}

// ---- CLI plumbing --------------------------------------------------------------

/// Timeout for commands run automatically (discovery, status, show, branches).
pub const AUTO_TIMEOUT: Duration = Duration::from_secs(10);
/// Timeout for user-initiated operations (stage, commit, checkout, ...).
pub const OP_TIMEOUT: Duration = Duration::from_secs(120);
/// Timeout of the service's repository read (discovery + status): a huge tree on a slow
/// share (a WSL folder opened from Windows through `\\wsl.localhost`) can take minutes. The
/// read is cancellable ([`GitService::cancel_load`]) and says it is slow ([`GitEvent::Slow`]).
pub const LOAD_TIMEOUT: Duration = Duration::from_secs(300);
/// A repository read still running after this long is reported slow ([`GitEvent::Slow`]).
pub const SLOW_AFTER: Duration = Duration::from_secs(2);
/// The error of a git process ended by [`GitService::cancel_load`].
pub const CANCELLED: &str = "cancelled by the user";

/// How a git invocation may behave.
#[derive(Clone, Copy, Debug)]
struct Mode {
    /// The workspace is trusted: local filter drivers may run, and user
    /// operations may run hooks.
    trusted: bool,
    /// A user-initiated mutating operation (vs. an automatic read).
    user_op: bool,
    /// A network operation (fetch / pull / push) of a trusted workspace ([`net`]): the
    /// user's credential helpers and SSH command stay in force (see [`net`]).
    net: bool,
}

impl Mode {
    const AUTO: Mode = Mode { trusted: false, user_op: false, net: false };
    fn auto(trusted: bool) -> Mode {
        Mode { trusted, user_op: false, net: false }
    }
    fn op(trusted: bool) -> Mode {
        Mode { trusted, user_op: true, net: false }
    }
    fn timeout(self) -> Duration {
        if self.user_op { OP_TIMEOUT } else { AUTO_TIMEOUT }
    }
}

/// Subcommands that may run clean/smudge filters or signing programs.
const FILTERING: &[&str] = &["status", "add", "restore", "switch", "commit", "checkout", "rm"];

fn os(s: &str) -> OsString {
    OsString::from(s)
}

/// `-c key=value` settings every invocation gets.
fn hardening(mode: Mode) -> Vec<String> {
    let mut v: Vec<String> = [
        "core.fsmonitor=false",
        "core.untrackedCache=false",
        "core.pager=cat",
        "core.editor=true",
        "core.askPass=false",
        "credential.helper=",
        "protocol.ext.allow=never",
    ]
    .iter()
    // A network operation of a trusted workspace keeps the user's credential helpers
    // (Git Credential Manager, store, cache, osxkeychain, libsecret): no prompt is ever
    // shown on a terminal (`GIT_TERMINAL_PROMPT=0`, the askpass programs fail).
    .filter(|s| !(mode.net && s.starts_with("credential.helper")))
    .map(|s| s.to_string())
    .collect();
    if !(mode.trusted && mode.user_op) {
        v.push(format!("core.hooksPath={}", no_hooks_path()));
    }
    if cfg!(windows) {
        v.push("core.longpaths=true".into());
        // Empty: git runs no askpass program at all (see `askpass_value`).
        if let Some(a) = v.iter_mut().find(|x| x.as_str() == "core.askPass=false") {
            *a = "core.askPass=".into();
        }
    }
    v
}

/// A hooks directory that never contains hooks. Unix: `/dev/null`. Windows: an absolute
/// path under Ferrum's configuration folder that is never created (`NUL` would be relative
/// and resolve against the work tree, where a checkout could provide `NUL\pre-commit`).
fn no_hooks_path() -> String {
    if cfg!(windows) {
        ferrum_platform::paths::clean(crate::settings::config_dir().join("no-hooks-dir-never-created")).to_string_lossy().replace('\\', "/")
    } else {
        "/dev/null".to_string()
    }
}

/// `GIT_ASKPASS` / `SSH_ASKPASS`: `false` (a program that fails) on Unix; on Windows an
/// empty value, which git treats as unset (no program is run), because a bare `false`
/// would be looked up in `PATH` there.
fn askpass_value() -> &'static str {
    if cfg!(windows) { "" } else { "false" }
}

/// The git program: `git` (PATH lookup at spawn, as always) on Unix; on Windows an absolute
/// `git.exe` outside `cwd` (`ferrum_platform::program::resolve_here`), then the standard
/// install folder.
fn git_program(cwd: &Path) -> Result<PathBuf, String> {
    if !cfg!(windows) {
        return Ok(PathBuf::from("git"));
    }
    // Resolving walks PATH (a few dozen stats); reuse the last answer while PATH is the
    // same and the program is still there and outside this repository.
    static CACHE: std::sync::Mutex<Option<(Option<OsString>, PathBuf)>> = std::sync::Mutex::new(None);
    let path_env = std::env::var_os("PATH");
    if let Ok(c) = CACHE.lock()
        && let Some((pe, p)) = c.as_ref()
        && *pe == path_env
        && p.is_file()
        && !ferrum_platform::paths::starts_with(p, cwd)
    {
        return Ok(p.clone());
    }
    let roots = [cwd.to_path_buf()];
    let found = git_program_uncached(&roots, cwd)?;
    if let Ok(mut c) = CACHE.lock() {
        *c = Some((path_env, found.clone()));
    }
    Ok(found)
}

fn git_program_uncached(roots: &[PathBuf], cwd: &Path) -> Result<PathBuf, String> {
    match ferrum_platform::program::resolve_here("git", None, roots) {
        Ok(p) => Ok(p),
        Err(ferrum_platform::program::ResolveError::NotFound(_)) => {
            let env = ferrum_platform::shell::env_here();
            env.program_files
                .iter()
                .map(|pf| PathBuf::from(pf).join("Git").join("cmd").join("git.exe"))
                .find(|p| p.is_file() && !ferrum_platform::paths::starts_with(p, cwd))
                .ok_or_else(|| "git executable not found".to_string())
        }
        Err(e) => Err(format!("git: {e}")),
    }
}

/// Variables git processes start with on top of this process's environment (see the module
/// docs: the hardening is applied after them and wins).
pub type GitEnv = Arc<Vec<(OsString, OsString)>>;

thread_local! {
    /// The base environment of git processes started on this thread.
    static THREAD_ENV: RefCell<Option<GitEnv>> = const { RefCell::new(None) };
}

/// Run `f` (blocking git functions of this module) with `env` as the base environment of
/// every git process it starts on this thread; `None` = this process's environment only.
/// The previous setting is restored afterwards, also when `f` panics.
pub fn with_env<R>(env: Option<GitEnv>, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<GitEnv>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let prev = self.0.take();
            THREAD_ENV.with(|e| *e.borrow_mut() = prev);
        }
    }
    let _restore = Restore(THREAD_ENV.with(|e| e.replace(env)));
    f()
}

fn set_thread_env(env: Option<GitEnv>) {
    THREAD_ENV.with(|e| *e.borrow_mut() = env);
}

/// A repository read of the service's worker: its git processes get [`LOAD_TIMEOUT`] and end
/// when `cancel` is set.
struct LoadCtx {
    cancel: Arc<AtomicBool>,
}

thread_local! {
    static THREAD_LOAD: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// Run `f` as a repository read (see [`LoadCtx`]); the thread is back to normal afterwards.
fn as_load<R>(ctx: &LoadCtx, f: impl FnOnce() -> R) -> R {
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            THREAD_LOAD.with(|l| *l.borrow_mut() = None);
        }
    }
    THREAD_LOAD.with(|l| *l.borrow_mut() = Some(ctx.cancel.clone()));
    let _restore = Restore;
    f()
}

fn load_cancel() -> Option<Arc<AtomicBool>> {
    THREAD_LOAD.with(|l| l.borrow().clone())
}

fn base_command(cwd: &Path, extra_c: &[String], mode: Mode, args: &[OsString]) -> Result<Command, String> {
    let mut c = Command::new(git_program(cwd)?);
    // The base environment first: everything below overrides it.
    THREAD_ENV.with(|e| {
        if let Some(env) = &*e.borrow() {
            for (k, v) in env.iter() {
                if !k.is_empty() {
                    c.env(k, v);
                }
            }
        }
    });
    c.arg("--no-optional-locks").arg("--literal-pathspecs");
    for kv in hardening(mode).iter().chain(extra_c) {
        c.arg("-c").arg(kv);
    }
    c.arg("-C").arg(cwd).args(args);
    c.env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", askpass_value())
        .env("SSH_ASKPASS", askpass_value())
        .env("GIT_PAGER", "cat")
        .env("PAGER", "cat")
        .env("GIT_EDITOR", "true")
        .env("GIT_SEQUENCE_EDITOR", "true")
        .env("LC_ALL", "C");
    for k in [
        "GIT_EXTERNAL_DIFF",
        "GIT_PROXY_COMMAND",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_CONFIG_PARAMETERS",
    ] {
        c.env_remove(k);
    }
    if !mode.net {
        c.env_remove("GIT_SSH_COMMAND").env_remove("GIT_SSH");
    } else if let Some(ssh) = net::ssh_command_for(cwd) {
        // The user set no SSH command of their own: ssh never asks on a terminal.
        c.env("GIT_SSH_COMMAND", ssh);
    }
    // A partial clone fetches missing objects on demand ("lazy fetch") from any command that
    // reads them (`git cherry`, `git log -p`, ...), through the repository's own
    // `core.sshCommand`, `remote.<name>.uploadpack`, proxies. Only a network operation or a
    // user operation of a trusted workspace may do that (git >= 2.44; older git ignores the
    // variable, see `worktrees`).
    if !mode.net && !(mode.trusted && mode.user_op) {
        c.env("GIT_NO_LAZY_FETCH", "1");
    }
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    Ok(c)
}

fn drain<R: std::io::Read + Send + 'static>(mut r: R) -> crossbeam_channel::Receiver<Vec<u8>> {
    let (tx, rx) = crossbeam_channel::bounded(1);
    let _ = std::thread::Builder::new().name("ferrum-git-io".into()).spawn(move || {
        let mut buf = Vec::new();
        let _ = r.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    rx
}

/// Run `cmd` to completion or kill it after `timeout`.
fn run_with_timeout(mut cmd: Command, timeout: Duration) -> Result<std::process::Output, String> {
    // Windows: no console window, and a Job Object around the whole process tree.
    let (mut child, tree) = ferrum_platform::process::spawn_contained(&mut cmd).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "git executable not found".to_string()
        } else {
            e.to_string()
        }
    })?;
    let out_rx = child.stdout.take().map(drain);
    let err_rx = child.stderr.take().map(drain);
    // A repository read of the service: its own (longer) timeout, and a cancel.
    let cancel = load_cancel();
    let timeout = if cancel.is_some() { LOAD_TIMEOUT } else { timeout };
    let deadline = Instant::now() + timeout;
    let mut nap = Duration::from_millis(1);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {}
            Err(e) => return Err(e.to_string()),
        }
        if cancel.as_ref().is_some_and(|c| c.load(Ordering::SeqCst)) {
            tree.kill();
            let _ = child.kill();
            let _ = child.wait();
            return Err(CANCELLED.to_string());
        }
        if Instant::now() >= deadline {
            tree.kill();
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("git timed out after {}s and was killed", timeout.as_secs()));
        }
        std::thread::sleep(nap);
        nap = (nap * 2).min(Duration::from_millis(20));
    };
    // A grandchild may keep the pipes open; do not wait for it forever.
    let grab = |rx: Option<crossbeam_channel::Receiver<Vec<u8>>>| {
        rx.and_then(|r| r.recv_timeout(Duration::from_secs(2)).ok()).unwrap_or_default()
    };
    Ok(std::process::Output { status, stdout: grab(out_rx), stderr: grab(err_rx) })
}

/// The one place git is spawned. See the module docs for the security model.
fn exec(cwd: &Path, args: &[OsString], mode: Mode) -> Result<Vec<u8>, String> {
    exec_output(cwd, args, mode).map(|o| o.stdout)
}

/// [`exec`], returning stdout and stderr of a successful run.
fn exec_output(cwd: &Path, args: &[OsString], mode: Mode) -> Result<std::process::Output, String> {
    let sub = args.first().and_then(|a| a.to_str()).unwrap_or("");
    let extra = if !mode.trusted && FILTERING.contains(&sub) { neutralizers(cwd) } else { Vec::new() };
    let out = run_with_timeout(base_command(cwd, &extra, mode, args)?, mode.timeout())?;
    if out.status.success() {
        Ok(out)
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() { format!("git exited with {}", out.status) } else { err })
    }
}

/// A destructive worktree action (`worktree remove`, `update-ref -d`, `config
/// --remove-section`): a user operation that runs no hook and no repository filter, also in a
/// trusted workspace (`git update-ref` would run `reference-transaction`), and never fetches
/// lazily. `OsString` arguments: a worktree path need not be UTF-8.
pub(crate) fn exec_no_hooks(cwd: &Path, args: &[OsString]) -> Result<Vec<u8>, String> {
    exec(cwd, args, Mode { trusted: false, user_op: true, net: false })
}

/// [`exec_no_hooks`], returning stderr too (`git worktree prune --verbose` reports there).
pub(crate) fn exec_no_hooks_output(cwd: &Path, args: &[OsString]) -> Result<std::process::Output, String> {
    exec_output(cwd, args, Mode { trusted: false, user_op: true, net: false })
}

/// `-c` overrides that stop repository-local (hostile) config from running
/// programs: clean/smudge/process filters and signing programs.
fn neutralizers(cwd: &Path) -> Vec<String> {
    let args = [os("config"), os("--list"), os("--show-scope"), os("-z")];
    let Ok(out) = base_command(cwd, &[], Mode::AUTO, &args).and_then(|c| run_with_timeout(c, AUTO_TIMEOUT)) else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    neutralizers_from(&out.stdout)
}

fn neutralizers_from(listing: &[u8]) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    let mut it = listing.split(|&b| b == 0);
    while let (Some(scope), Some(kv)) = (it.next(), it.next()) {
        if scope != b"local" && scope != b"worktree" {
            continue;
        }
        let kv = String::from_utf8_lossy(kv);
        let key = kv.split('\n').next().unwrap_or("");
        let lower = key.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("filter.") {
            // filter.<name>.<var>; the name may contain dots.
            if let Some((_, var)) = rest.rsplit_once('.')
                && matches!(var, "clean" | "smudge" | "process" | "required")
            {
                let prefix_len = "filter.".len() + rest.len() - var.len() - 1;
                let name = &key[..prefix_len]; // original case, "filter.<name>"
                let val = if var == "required" { "false" } else { "" };
                v.push(format!("{name}.{var}={val}"));
            }
        } else {
            let replacement = match lower.as_str() {
                "gpg.program" | "gpg.openpgp.program" => Some("gpg"),
                "gpg.x509.program" => Some("gpgsm"),
                "gpg.ssh.program" => Some("ssh-keygen"),
                "gpg.ssh.defaultkeycommand" => Some(""),
                _ => None,
            };
            if let Some(r) = replacement {
                v.push(format!("{key}={r}"));
            }
        }
    }
    v.sort();
    v.dedup();
    v
}

fn git_raw(cwd: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let a: Vec<OsString> = args.iter().map(|s| os(s)).collect();
    exec(cwd, &a, Mode::AUTO)
}

fn first_line_path(l: &[u8]) -> PathBuf {
    let l = if cfg!(windows) { l.strip_suffix(b"\r").unwrap_or(l) } else { l };
    bytes_path(l)
}

/// `dir` as an ancestor spelling of `root`: the longest prefix of `dir` that
/// resolves to `root`, when it is spelled differently (symlinked folder).
fn opened_spelling(dir: &Path, root: &Path) -> Option<PathBuf> {
    let abs = std::path::absolute(dir).ok()?;
    let mut cur: Option<&Path> = Some(abs.as_path());
    while let Some(a) = cur {
        if a == root {
            return None;
        }
        if ferrum_platform::paths::canonicalize(a).is_ok_and(|c| ferrum_platform::paths::eq(&c, root)) {
            return Some(a.to_path_buf());
        }
        cur = a.parent();
    }
    None
}

/// Blocking: find the repository containing `dir`. `None` if git is missing
/// or `dir` is not inside a repository.
pub fn discover(dir: &Path) -> Option<RepoInfo> {
    discover_checked(dir).ok().flatten()
}

/// Blocking: [`discover`] that tells "not in a repository" (`Ok(None)`) from a failure (git
/// missing, the repository refused as owned by someone else, a timeout...: `Err(git's error)`).
pub fn discover_checked(dir: &Path) -> Result<Option<RepoInfo>, String> {
    let out = match git_raw(dir, &["rev-parse", "--show-toplevel", "--absolute-git-dir"]) {
        Ok(o) => o,
        Err(e) if e.to_ascii_lowercase().contains("not a git repository") => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut l = out.split(|&b| b == b'\n');
    let (Some(root), Some(git_dir)) = (l.next().filter(|r| !r.is_empty()), l.next().filter(|g| !g.is_empty())) else {
        return Ok(None);
    };
    let root = first_line_path(root);
    let git_dir = first_line_path(git_dir);
    let opened_root = opened_spelling(dir, &root);
    Ok(Some(RepoInfo { root, git_dir, opened_root }))
}

/// Why the repository of a folder could not be read (the Source Control view says so
/// instead of loading for ever).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoProblem {
    /// Git refused the repository because the folder is owned by someone else
    /// (`safe.directory`; Git for Windows on a WSL folder opened through
    /// `\\wsl.localhost`). `path`: the value git itself suggested for
    /// `git config --global --add safe.directory`, exactly as it printed it (unquoted).
    Unsafe { path: String },
    /// No git program.
    GitMissing,
    /// The user cancelled the read ([`GitService::cancel_load`]).
    Cancelled,
    /// Any other failure: the first line of git's error, credentials in URLs removed.
    Failed { message: String },
}

/// The last component of a folder for the log (never the full path: a home folder or a
/// WSL share).
fn short_name(dir: &Path) -> String {
    dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "(folder)".to_string())
}

impl RepoProblem {
    /// A short text safe for the log: no path (Unsafe names one), credentials already removed.
    pub fn log_text(&self) -> String {
        match self {
            RepoProblem::Unsafe { .. } => "owned by someone else (safe.directory)".to_string(),
            RepoProblem::GitMissing => "git not found".to_string(),
            RepoProblem::Cancelled => "cancelled".to_string(),
            RepoProblem::Failed { message } => message.chars().take(200).collect(),
        }
    }

    pub fn from_error(err: &str) -> RepoProblem {
        if err == CANCELLED {
            return RepoProblem::Cancelled;
        }
        if err == "git executable not found" {
            return RepoProblem::GitMissing;
        }
        if let Some(path) = dubious_ownership_path(err) {
            return RepoProblem::Unsafe { path };
        }
        let first = err.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("git failed");
        RepoProblem::Failed { message: net::strip_credentials(first) }
    }
}

/// The `safe.directory` value of git's "detected dubious ownership" refusal: the one git
/// suggests (`git config --global --add safe.directory <value>`, shell-quoted when needed;
/// Git for Windows prefixes a UNC path with `%(prefix)/`), else the path it names. `None`
/// for any other error, or a value that is not a plain absolute-looking path (never `*`).
pub fn dubious_ownership_path(err: &str) -> Option<String> {
    let at = err.find("detected dubious ownership in repository at '")?;
    let named = {
        let rest = &err[at + "detected dubious ownership in repository at '".len()..];
        rest.find('\'').map(|e| rest[..e].to_string())
    };
    let suggested = err.lines().find_map(|l| {
        let i = l.find("safe.directory ")?;
        Some(shell_unquote(l[i + "safe.directory ".len()..].trim()))
    });
    let ok = |v: &String| !v.is_empty() && v != "*" && !v.chars().any(char::is_control);
    suggested.filter(ok).or(named.filter(ok))
}

/// `'a'\''b'` → `a'b` (POSIX single quotes, as git's `sq_quote` writes); anything else as is.
fn shell_unquote(s: &str) -> String {
    if !s.starts_with('\'') {
        return s.to_string();
    }
    let mut out = String::new();
    let mut quoted = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => quoted = !quoted,
            '\\' if !quoted => {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// Blocking, a user's explicit choice ONLY (it changes the user's global Git configuration):
/// `git config --global --add safe.directory <path>`, `path` as git printed it
/// ([`RepoProblem::Unsafe`]). Runs outside the repository, no hooks.
pub fn add_safe_directory(path: &str) -> Result<(), String> {
    if path.is_empty() || path == "*" || path.chars().any(char::is_control) {
        return Err("not a folder path".into());
    }
    let cwd = std::env::temp_dir();
    let args = [os("config"), os("--global"), os("--add"), os("safe.directory"), os(path)];
    exec(&cwd, &args, Mode { trusted: false, user_op: true, net: false }).map(|_| ())
}

/// Blocking: read branch info and statuses (untrusted: see the module docs).
pub fn read_state(root: &Path, include_ignored: bool) -> Result<RepoState, String> {
    read_state_with(root, include_ignored, false)
}

/// Like [`read_state`]; `trusted` allows the repository's own filter drivers
/// to run (and includes submodule dirtiness).
pub fn read_state_with(root: &Path, include_ignored: bool, trusted: bool) -> Result<RepoState, String> {
    read_state_submodules(root, include_ignored, trusted, if trusted { None } else { Some("dirty") })
}

/// [`read_state_with`] with an explicit `--ignore-submodules=<when>` (None: the repository's
/// own `submodule.<name>.ignore` / `diff.ignoreSubmodules` settings apply).
fn read_state_submodules(
    root: &Path,
    include_ignored: bool,
    trusted: bool,
    ignore_submodules: Option<&str>,
) -> Result<RepoState, String> {
    let mut args: Vec<OsString> =
        ["status", "--porcelain=v2", "-z", "--branch", "--untracked-files=normal"].iter().map(|s| os(s)).collect();
    if let Some(when) = ignore_submodules {
        args.push(os(&format!("--ignore-submodules={when}")));
    }
    if include_ignored {
        args.push(os("--ignored=traditional"));
    }
    let out = exec(root, &args, Mode::auto(trusted))?;
    let (mut branch, statuses) = parse_status_v2(&out, root);
    if branch.upstream.is_none() && branch.name.is_some() {
        branch.remotes = list_remotes(root);
    }
    Ok(RepoState { root: root.to_path_buf(), opened_root: None, branch, statuses })
}

/// Blocking: the repository's remote names (`git remote`; empty on error).
pub fn list_remotes(root: &Path) -> Vec<String> {
    git_raw(root, &["remote"])
        .map(|o| String::from_utf8_lossy(&o).lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect())
        .unwrap_or_default()
}

/// Path of `p` relative to `root`, accepting either spelling of the root
/// (symlinks are resolved if the plain prefix does not match). Blocking.
fn rel_under(root: &Path, p: &Path) -> Option<PathBuf> {
    use ferrum_platform::paths;
    if let Some(r) = paths::strip_prefix(p, root) {
        return Some(r);
    }
    let croot = paths::canonicalize(root).ok()?;
    if let Some(r) = paths::strip_prefix(p, &croot) {
        return Some(r);
    }
    let cp = paths::canonicalize(p.parent()?).ok()?.join(p.file_name()?);
    paths::strip_prefix(&cp, &croot)
}

fn path_arg(rel: &Path) -> OsString {
    #[cfg(windows)]
    {
        OsString::from(rel.to_string_lossy().replace('\\', "/"))
    }
    #[cfg(not(windows))]
    {
        rel.as_os_str().to_os_string()
    }
}

static CONTENT_READS: AtomicU64 = AtomicU64::new(0);

/// How many git calls that read file CONTENT (`show` / `cat-file blob`) this process has
/// made (a test / energy counter; resolving a blob id is not a content read).
pub fn content_reads() -> u64 {
    CONTENT_READS.load(Ordering::Relaxed)
}

/// Blocking: the blob id of `HEAD:path` (`None` when HEAD has no such file).
pub fn head_blob_oid(root: &Path, path: &Path) -> Option<String> {
    let rel = rel_under(root, path)?;
    let mut spec = os("HEAD:");
    spec.push(path_arg(&rel));
    let args = [os("rev-parse"), os("--verify"), os("--quiet"), spec];
    let out = exec(root, &args, Mode::AUTO).ok()?;
    let s = String::from_utf8_lossy(&out).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Blocking: content of a blob by id (`git cat-file blob`).
pub fn blob_content(root: &Path, oid: &str) -> Option<String> {
    CONTENT_READS.fetch_add(1, Ordering::Relaxed);
    let args = [os("cat-file"), os("blob"), os(oid)];
    let out = exec(root, &args, Mode::AUTO).ok()?;
    Some(String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

/// Blocking: the staged (index) content of `path` (`git show :path`; `None` when the index
/// has no such file).
pub fn index_content(root: &Path, path: &Path) -> Option<String> {
    CONTENT_READS.fetch_add(1, Ordering::Relaxed);
    let rel = rel_under(root, path)?;
    let mut spec = os(":");
    spec.push(path_arg(&rel));
    let args = [os("show"), os("--no-ext-diff"), os("--no-textconv"), spec];
    let out = exec(root, &args, Mode::AUTO).ok()?;
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// Blocking: `git show HEAD:path`. `path` may be spelled under either the
/// canonical or the opened (symlinked) root.
pub fn head_content(root: &Path, path: &Path) -> Option<String> {
    CONTENT_READS.fetch_add(1, Ordering::Relaxed);
    let rel = rel_under(root, path)?;
    let mut spec = os("HEAD:");
    spec.push(path_arg(&rel));
    let args = [os("show"), os("--no-ext-diff"), os("--no-textconv"), spec];
    let out = exec(root, &args, Mode::AUTO).ok()?;
    Some(String::from_utf8_lossy(&out).into_owned())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchEntry {
    pub name: String,
    pub is_current: bool,
    pub is_remote: bool,
}

/// Blocking: local and remote branches.
pub fn list_branches(root: &Path) -> Result<Vec<BranchEntry>, String> {
    let out = git_raw(
        root,
        &["for-each-ref", "--format=%(HEAD)\t%(refname)\t%(refname:short)", "refs/heads", "refs/remotes"],
    )?;
    let mut v = Vec::new();
    for line in String::from_utf8_lossy(&out).lines() {
        let mut p = line.splitn(3, '\t');
        let (Some(head), Some(full), Some(short)) = (p.next(), p.next(), p.next()) else { continue };
        let is_remote = full.starts_with("refs/remotes/");
        if is_remote && full.ends_with("/HEAD") {
            continue;
        }
        v.push(BranchEntry { name: short.to_string(), is_current: head == "*", is_remote });
    }
    Ok(v)
}

fn rel_args(root: &Path, paths: &[PathBuf]) -> Vec<OsString> {
    paths.iter().map(|p| path_arg(&rel_under(root, p).unwrap_or_else(|| p.clone()))).collect()
}

fn run_with_paths(root: &Path, prefix: &[&str], paths: &[PathBuf], mode: Mode) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut args: Vec<OsString> = prefix.iter().map(|s| os(s)).collect();
    args.push(os("--"));
    args.extend(rel_args(root, paths));
    exec(root, &args, mode).map(|_| ())
}

fn has_head(root: &Path) -> bool {
    git_raw(root, &["rev-parse", "--verify", "-q", "HEAD"]).is_ok()
}

/// Blocking operations (also used by the service's worker). The plain
/// functions are *untrusted* (no hooks, no repo-local filters); the `_with`
/// variants take an explicit `trusted` flag.
pub fn stage(root: &Path, paths: &[PathBuf]) -> Result<(), String> {
    stage_with(root, paths, false)
}

pub fn stage_with(root: &Path, paths: &[PathBuf], trusted: bool) -> Result<(), String> {
    run_with_paths(root, &["add", "-A"], paths, Mode::op(trusted))
}

pub fn unstage(root: &Path, paths: &[PathBuf]) -> Result<(), String> {
    unstage_with(root, paths, false)
}

pub fn unstage_with(root: &Path, paths: &[PathBuf], trusted: bool) -> Result<(), String> {
    let m = Mode::op(trusted);
    if has_head(root) {
        run_with_paths(root, &["restore", "--staged"], paths, m)
    } else {
        run_with_paths(root, &["rm", "--cached", "-r", "-q"], paths, m)
    }
}

/// What [`discard_with`] does with untracked files among the paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UntrackedPolicy {
    /// Leave untracked files alone.
    Skip,
    /// Move them to the trash (an error if that is impossible; never falls
    /// back to permanent deletion).
    Trash,
    /// Delete them permanently (`git clean`).
    Delete,
}

/// Discard changes: untracked files are deleted ([`UntrackedPolicy::Delete`]),
/// newly added files removed, everything else restored from HEAD. A staged
/// rename is undone completely (old path restored, new path removed).
pub fn discard(root: &Path, paths: &[PathBuf]) -> Result<(), String> {
    discard_with(root, paths, false, UntrackedPolicy::Delete)
}

pub fn discard_with(root: &Path, paths: &[PathBuf], trusted: bool, untracked: UntrackedPolicy) -> Result<(), String> {
    let m = Mode::op(trusted);
    let state = read_state_with(root, false, trusted)?;
    for p in paths {
        // Normalise to the spelling `state` uses (it is keyed under `root`).
        let norm = rel_under(root, p).map(|r| root.join(r)).unwrap_or_else(|| p.clone());
        let one = std::slice::from_ref(&norm);
        let Some(st) = state.status_of(&norm) else { continue };
        match (st.kind, st.index) {
            (GitStatusKind::Untracked, _) => match untracked {
                UntrackedPolicy::Skip => {}
                UntrackedPolicy::Delete => run_with_paths(root, &["clean", "-f", "-d", "-q"], one, m)?,
                UntrackedPolicy::Trash => trash::delete(&norm).map_err(|e| format!("cannot trash {}: {e}", norm.display()))?,
            },
            (_, Some(GitStatusKind::Added)) | (GitStatusKind::Added, _) => {
                run_with_paths(root, &["rm", "-f", "-q", "-r"], one, m)?
            }
            _ => {
                let restore = ["restore", "--source=HEAD", "--staged", "--worktree"];
                match (&st.renamed_from, st.index) {
                    (Some(from), Some(GitStatusKind::Renamed)) => {
                        let old = root.join(from);
                        if old.symlink_metadata().is_ok() {
                            // The old name was re-created by the user: only
                            // restore its index entry, keep their file.
                            run_with_paths(root, &["restore", "--source=HEAD", "--staged"], &[old], m)?;
                            run_with_paths(root, &restore, one, m)?;
                        } else {
                            // Both ends of the rename in one call, otherwise
                            // restoring the new path alone drops both files.
                            run_with_paths(root, &restore, &[old, norm.clone()], m)?;
                        }
                    }
                    _ => run_with_paths(root, &restore, one, m)?,
                }
            }
        }
    }
    Ok(())
}

/// Discard the *unstaged* changes of `paths` (the Source Control "Changes" section):
/// tracked files get their working-tree content back from the **index** (`git restore
/// --worktree`), so staged content is never lost (a staged-new-then-edited file keeps
/// its staged version; an `MM` file keeps its staged edit). Only untracked files are
/// removed, as `untracked` says. Paths without unstaged changes are left alone.
pub fn discard_worktree_with(root: &Path, paths: &[PathBuf], trusted: bool, untracked: UntrackedPolicy) -> Result<(), String> {
    let m = Mode::op(trusted);
    let state = read_state_with(root, false, trusted)?;
    let mut restore: Vec<PathBuf> = Vec::new();
    for p in paths {
        let norm = rel_under(root, p).map(|r| root.join(r)).unwrap_or_else(|| p.clone());
        let Some(st) = state.status_of(&norm) else { continue };
        match st.kind {
            GitStatusKind::Untracked => match untracked {
                UntrackedPolicy::Skip => {}
                UntrackedPolicy::Delete => run_with_paths(root, &["clean", "-f", "-d", "-q"], std::slice::from_ref(&norm), m)?,
                UntrackedPolicy::Trash => trash::delete(&norm).map_err(|e| format!("cannot trash {}: {e}", norm.display()))?,
            },
            GitStatusKind::Ignored => {}
            GitStatusKind::Conflicted => return Err(format!("{}: resolve the merge conflict first", norm.display())),
            _ if st.worktree.is_some() => restore.push(norm),
            _ => {}
        }
    }
    run_with_paths(root, &["restore", "--worktree"], &restore, m)
}

pub fn commit(root: &Path, message: &str) -> Result<(), String> {
    commit_with(root, message, false)
}

/// `trusted` lets the repository's hooks (pre-commit, commit-msg, ...) and
/// signing configuration run; untrusted commits run no hooks.
pub fn commit_with(root: &Path, message: &str, trusted: bool) -> Result<(), String> {
    if message.trim().is_empty() {
        return Err("empty commit message".into());
    }
    let args = [os("commit"), os("-m"), os(message)];
    exec(root, &args, Mode::op(trusted)).map(|_| ())
}

pub fn checkout(root: &Path, branch: &str) -> Result<(), String> {
    checkout_with(root, branch, false)
}

pub fn checkout_with(root: &Path, branch: &str, trusted: bool) -> Result<(), String> {
    if branch.starts_with('-') {
        return Err("invalid branch name".into());
    }
    let branches = list_branches(root)?;
    let remote = branches.iter().any(|b| b.is_remote && b.name == branch);
    let local = branches.iter().any(|b| !b.is_remote && b.name == branch);
    let m = Mode::op(trusted);
    let args: Vec<OsString> = if remote && !local {
        vec![os("switch"), os("--track"), os(branch)]
    } else {
        vec![os("switch"), os(branch)]
    };
    exec(root, &args, m).map(|_| ())
}

pub fn create_branch(root: &Path, branch: &str) -> Result<(), String> {
    create_branch_with(root, branch, false)
}

pub fn create_branch_with(root: &Path, branch: &str, trusted: bool) -> Result<(), String> {
    if branch.starts_with('-') {
        return Err("invalid branch name".into());
    }
    exec(root, &[os("switch"), os("-c"), os(branch)], Mode::op(trusted)).map(|_| ())
}

/// `git init` in `dir` through the hardened exec helper (no hooks, no prompts, bounded by
/// [`OP_TIMEOUT`]). Blocking: run it on a worker thread.
pub fn init(dir: &Path) -> Result<(), String> {
    exec(dir, &[os("init")], Mode::op(false)).map(|_| ())
}

// ---- service --------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitOp {
    Stage,
    Unstage,
    Discard,
    Commit,
    Checkout,
    CreateBranch,
}

#[derive(Debug, Clone)]
pub enum GitEvent {
    /// Repository discovery result (`None` = not a repo or git missing).
    Repo(Option<RepoInfo>),
    State(Arc<RepoState>),
    Branches(Vec<BranchEntry>),
    HeadContent { path: PathBuf, content: Option<String> },
    OpDone { op: GitOp, result: Result<(), String> },
    /// The repository could not be read (`Some`), or was read again after that (`None`).
    Problem(Option<RepoProblem>),
    /// A repository read before the first state (or after a problem) has run longer than
    /// [`SLOW_AFTER`] (`true`); it ended (`false`, only after a `true`).
    Slow(bool),
}

enum Cmd {
    /// `auto`: a watcher event (not the user's Retry / Refresh): skipped after a cancel.
    Refresh(Duration, bool),
    Op(GitOp, Vec<PathBuf>, String),
    Discard(Vec<PathBuf>, UntrackedPolicy),
    Branches,
    Head(PathBuf),
    Stop,
}

pub struct GitService {
    tx: Sender<Cmd>,
    rx: Receiver<GitEvent>,
    state: Option<Arc<RepoState>>,
    repo: Option<RepoInfo>,
    /// The worker is gone and `poll` said so.
    dead: bool,
    trusted: Arc<AtomicBool>,
    env: Arc<Mutex<Option<GitEnv>>>,
    cancel: Arc<AtomicBool>,
}

impl GitService {
    /// Discovery and the first status run happen on the worker; watch for
    /// `GitEvent::Repo` / `GitEvent::State` from `poll`. When a `Watcher` is
    /// given, the repo's `.git` dir and `refs/heads` are watched.
    pub fn new(dir: PathBuf, waker: Waker, watcher: Option<Watcher>) -> GitService {
        Self::new_with_env(dir, waker, watcher, None)
    }

    /// Like [`GitService::new`]; every git process gets `env` on top of this process's
    /// environment (`None`: the process environment only, as `new`). The hardening of the
    /// module docs is applied after it and wins.
    pub fn new_with_env(dir: PathBuf, waker: Waker, watcher: Option<Watcher>, env: Option<GitEnv>) -> GitService {
        let (tx, crx) = unbounded();
        let (etx, rx) = unbounded();
        let trusted = Arc::new(AtomicBool::new(false));
        let t2 = trusted.clone();
        let env = Arc::new(Mutex::new(env));
        let e2 = env.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let c2 = cancel.clone();
        let w2 = waker.clone();
        let spawned = std::thread::Builder::new().name("ferrum-git".into()).spawn(move || {
            // A panic ends the worker (its channel closes, `poll` reports it); wake the UI so
            // that happens now, not at the next unrelated event.
            let w3 = waker.clone();
            let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || worker(dir, crx, etx, waker, watcher, t2, e2, c2)));
            if ended.is_err() {
                w3();
            }
        });
        if spawned.is_err() {
            // The closure (with the channel's sending side) was dropped: `poll` reports it.
            w2();
        }
        GitService { tx, rx, state: None, repo: None, dead: false, trusted, env, cancel }
    }

    /// Replace the base environment (see [`GitService::new_with_env`]). Takes effect for
    /// the next command the worker starts; call [`GitService::refresh`] to re-read the
    /// status (and retry discovery, if git was not found before) with it.
    pub fn set_env(&self, env: Option<GitEnv>) {
        *self.env.lock().unwrap_or_else(|e| e.into_inner()) = env;
    }

    /// Workspace-trust flag (default `false`). While untrusted, repository
    /// hooks never run and repository-local filter/signing programs are
    /// neutralised (see the module docs). Trust enables hooks for user
    /// operations (commit, checkout, branch creation, stage, ...) and local
    /// filters. Automatic reads are hardened either way. Takes effect for the
    /// next command the worker starts; set it only after the user has
    /// explicitly trusted the folder.
    pub fn set_trusted(&self, trusted: bool) {
        self.trusted.store(trusted, Ordering::SeqCst);
        if trusted {
            // Statuses computed without filters may differ.
            self.refresh();
        }
    }

    pub fn is_trusted(&self) -> bool {
        self.trusted.load(Ordering::SeqCst)
    }

    /// The spelling of the repository root the folder was opened with, when it
    /// differs from  (symlinked workspace).
    pub fn opened_root(&self) -> Option<&Path> {
        self.repo.as_ref().and_then(|r| r.opened_root.as_deref())
    }

    pub fn repo(&self) -> Option<&RepoInfo> {
        self.repo.as_ref()
    }

    /// Latest status snapshot received through `poll`.
    pub fn state(&self) -> Option<&Arc<RepoState>> {
        self.state.as_ref()
    }

    /// Drain worker events (and keep `state()`/`repo()` current).
    pub fn poll(&mut self) -> Vec<GitEvent> {
        let mut v = Vec::new();
        loop {
            let e = match self.rx.try_recv() {
                Ok(e) => e,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // The worker is gone (it panicked or never started): say so once instead
                    // of a load that never ends.
                    if !std::mem::replace(&mut self.dead, true) {
                        v.push(GitEvent::Slow(false));
                        v.push(GitEvent::Problem(Some(RepoProblem::Failed {
                            message: "the Git service stopped; reopen the folder".to_string(),
                        })));
                    }
                    break;
                }
            };
            match &e {
                GitEvent::Repo(r) => self.repo = r.clone(),
                GitEvent::State(s) => {
                    // Identical to what the consumer already has: not an event (keeps the
                    // old `Arc`, so `Arc::ptr_eq` means "changed").
                    if self.state.as_deref() == Some(&**s) {
                        continue;
                    }
                    self.state = Some(s.clone());
                }
                _ => {}
            }
            v.push(e);
        }
        v
    }

    /// End the repository read in progress (its git process is killed; the result is
    /// [`GitEvent::Problem`] `Cancelled`). Watcher events read again only after the next
    /// [`GitService::refresh`] (the user's Retry).
    pub fn cancel_load(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// Request a status refresh now.
    pub fn refresh(&self) {
        let _ = self.tx.send(Cmd::Refresh(Duration::ZERO, false));
    }

    pub fn stage(&self, paths: Vec<PathBuf>) {
        let _ = self.tx.send(Cmd::Op(GitOp::Stage, paths, String::new()));
    }
    pub fn unstage(&self, paths: Vec<PathBuf>) {
        let _ = self.tx.send(Cmd::Op(GitOp::Unstage, paths, String::new()));
    }
    pub fn discard(&self, paths: Vec<PathBuf>) {
        let _ = self.tx.send(Cmd::Op(GitOp::Discard, paths, String::new()));
    }
    /// Like [`GitService::discard`] with an explicit policy for untracked
    /// files (`discard` deletes them; `Skip` leaves them, `Trash` recycles).
    pub fn discard_with(&self, paths: Vec<PathBuf>, untracked: UntrackedPolicy) {
        let _ = self.tx.send(Cmd::Discard(paths, untracked));
    }
    pub fn commit(&self, message: &str) {
        let _ = self.tx.send(Cmd::Op(GitOp::Commit, vec![], message.to_string()));
    }
    pub fn checkout(&self, branch: &str) {
        let _ = self.tx.send(Cmd::Op(GitOp::Checkout, vec![], branch.to_string()));
    }
    pub fn create_branch(&self, branch: &str) {
        let _ = self.tx.send(Cmd::Op(GitOp::CreateBranch, vec![], branch.to_string()));
    }
    pub fn list_branches(&self) {
        let _ = self.tx.send(Cmd::Branches);
    }
    /// Request HEAD's version of `path` (result: `GitEvent::HeadContent`).
    pub fn head_content(&self, path: &Path) {
        let _ = self.tx.send(Cmd::Head(path.to_path_buf()));
    }

    /// Feed watcher events: changes to `.git/HEAD`, `.git/index`, refs, or any
    /// file in the working tree schedule a debounced refresh.
    pub fn handle_fs_events(&self, events: &[FsEvent]) {
        let Some(repo) = &self.repo else { return };
        let relevant = events.iter().any(|e| {
            if let Ok(rel) = e.path.strip_prefix(&repo.git_dir) {
                let s = rel.to_string_lossy();
                // FETCH_HEAD: a `git fetch` (also one run in a terminal) moved the
                // remote-tracking branches: the ahead / behind counts change.
                s == "HEAD" || s == "index" || s == "FETCH_HEAD" || s.starts_with("refs")
            } else {
                e.path.starts_with(&repo.root)
                    || repo.opened_root.as_ref().is_some_and(|o| e.path.starts_with(o))
            }
        });
        if relevant {
            let _ = self.tx.send(Cmd::Refresh(Duration::from_millis(80), true));
        }
    }
}

impl Drop for GitService {
    fn drop(&mut self) {
        // A read in progress (up to LOAD_TIMEOUT) ends at once: its git process is killed.
        self.cancel.store(true, Ordering::SeqCst);
        let _ = self.tx.send(Cmd::Stop);
    }
}

#[allow(clippy::too_many_arguments)]
fn worker(
    dir: PathBuf,
    rx: Receiver<Cmd>,
    tx: Sender<GitEvent>,
    waker: Waker,
    watcher: Option<Watcher>,
    trusted: Arc<AtomicBool>,
    env: Arc<Mutex<Option<GitEnv>>>,
    cancel: Arc<AtomicBool>,
) {
    let send = |e: GitEvent| {
        let _ = tx.send(e);
        waker();
    };
    let load_env = || set_thread_env(env.lock().unwrap_or_else(|e| e.into_inner()).clone());
    load_env();
    let ctx = LoadCtx { cancel };
    // A state was delivered and no problem came after it: a read is then a quiet refresh (no
    // slow note). `problem`: a problem was reported and not yet cleared. `paused`: the user
    // cancelled; watcher events do not read again until an explicit refresh.
    let mut have_state = false;
    let mut problem = false;
    let mut paused = false;
    let report = |res: Result<(), String>, problem: &mut bool| match res {
        Ok(()) => {
            if std::mem::take(problem) {
                send(GitEvent::Problem(None));
            }
        }
        Err(e) => {
            // Short and safe: the folder's name only, the already stripped problem text.
            log::debug!("{}: git could not read the repository: {}", short_name(&dir), RepoProblem::from_error(&e).log_text());
            *problem = true;
            send(GitEvent::Problem(Some(RepoProblem::from_error(&e))));
        }
    };
    ctx.cancel.store(false, Ordering::SeqCst);
    let first = {
        let _slow = SlowNote::start(&tx, &waker);
        as_load(&ctx, || discover_checked(&dir))
    };
    let mut repo = match first {
        Ok(r) => r,
        Err(e) => {
            // Paused only when the read really ended as cancelled: a Cancel that landed just
            // after git finished leaves a complete result and the first read goes on.
            paused = e == CANCELLED;
            report(Err(e), &mut problem);
            None
        }
    };
    ctx.cancel.store(false, Ordering::SeqCst);
    if repo.is_none() {
        log::debug!("{}: not a git repository (or git missing)", short_name(&dir));
    }
    let watch_repo = |r: &RepoInfo| {
        if let Some(w) = &watcher {
            w.watch_dir(&r.git_dir);
            w.watch_dir(&r.git_dir.join("refs").join("heads"));
        }
    };
    if let Some(r) = &repo {
        watch_repo(r);
    }
    send(GitEvent::Repo(repo.clone()));
    // The first read follows (unless discovery already failed: the problem is shown and the
    // user's Retry reads again; or the user cancelled it).
    let mut queue: Vec<Cmd> = if problem || paused { Vec::new() } else { vec![Cmd::Refresh(Duration::ZERO, true)] };
    loop {
        let cmd = if queue.is_empty() {
            match rx.recv() {
                Ok(c) => c,
                Err(_) => return,
            }
        } else {
            queue.remove(0)
        };
        load_env();
        match cmd {
            Cmd::Stop => return,
            Cmd::Refresh(delay, auto) => {
                // Debounce: absorb further refresh requests, queue other commands.
                // Requests that came while the previous read ran are all absorbed here: one
                // read follows however many arrived (at most one more after a running one).
                let mut auto = auto;
                let deadline = Instant::now() + delay;
                loop {
                    let now = Instant::now();
                    if now >= deadline {
                        match rx.try_recv() {
                            Ok(Cmd::Refresh(_, a)) => {
                                auto &= a;
                                continue;
                            }
                            Ok(Cmd::Stop) => return,
                            Ok(o) => queue.push(o),
                            Err(_) => break,
                        }
                    } else {
                        match rx.recv_timeout(deadline - now) {
                            Ok(Cmd::Refresh(_, a)) => auto &= a,
                            Ok(Cmd::Stop) => return,
                            Ok(o) => queue.push(o),
                            Err(RecvTimeoutError::Timeout) => {}
                            Err(RecvTimeoutError::Disconnected) => return,
                        }
                    }
                }
                // After a cancel only the user's Retry / Refresh reads again.
                if paused && auto {
                    continue;
                }
                paused = false;
                ctx.cancel.store(false, Ordering::SeqCst);
                // The first read (or one after a problem) may take minutes on a slow share: it
                // says so, is cancellable and gets LOAD_TIMEOUT. A refresh of a repository on
                // screen keeps the short automatic timeout (user operations wait behind it).
                let first_read = !have_state || problem;
                let slow = first_read.then(|| SlowNote::start(&tx, &waker));
                let run = |f: &mut dyn FnMut() -> Result<(), String>| if first_read { as_load(&ctx, f) } else { f() };
                let mut res = Ok(());
                if repo.is_none() {
                    let mut found = None;
                    let r = run(&mut || discover_checked(&dir).map(|r| found = r));
                    match r.map(|()| found.take()) {
                        Ok(r) => {
                            repo = r;
                            if let Some(r) = &repo {
                                watch_repo(r);
                                send(GitEvent::Repo(repo.clone()));
                            }
                        }
                        Err(e) => res = Err(e),
                    }
                }
                let mut state = None;
                if res.is_ok()
                    && let Some(r) = &repo
                {
                    let mut read = None;
                    if let Err(e) = run(&mut || r.read_state(false, trusted.load(Ordering::SeqCst)).map(|s| read = Some(s))) {
                        res = Err(e);
                    }
                    state = read;
                }
                drop(slow);
                // Only a read that ended as cancelled pauses the watcher refreshes; a Cancel
                // that came after the last git process ended is dropped with its flag.
                ctx.cancel.store(false, Ordering::SeqCst);
                if res.as_ref().is_err_and(|e| e == CANCELLED) {
                    paused = true;
                }
                if let Some(s) = state {
                    have_state = true;
                    send(GitEvent::State(Arc::new(s)));
                }
                report(res, &mut problem);
            }
            Cmd::Branches => {
                if let Some(r) = &repo
                    && let Ok(b) = list_branches(&r.root) {
                        send(GitEvent::Branches(b));
                    }
            }
            Cmd::Head(p) => {
                let content = repo.as_ref().and_then(|r| head_content(&r.root, &p));
                send(GitEvent::HeadContent { path: p, content });
            }
            Cmd::Discard(paths, policy) => {
                let result = match &repo {
                    None => Err("not a git repository".to_string()),
                    Some(r) => discard_with(&r.root, &paths, trusted.load(Ordering::SeqCst), policy),
                };
                let ok = result.is_ok();
                send(GitEvent::OpDone { op: GitOp::Discard, result });
                if ok {
                    queue.push(Cmd::Refresh(Duration::ZERO, false));
                }
            }
            Cmd::Op(op, paths, arg) => {
                let t = trusted.load(Ordering::SeqCst);
                let result = match &repo {
                    None => Err("not a git repository".to_string()),
                    Some(r) => match op {
                        GitOp::Stage => stage_with(&r.root, &paths, t),
                        GitOp::Unstage => unstage_with(&r.root, &paths, t),
                        GitOp::Discard => discard_with(&r.root, &paths, t, UntrackedPolicy::Delete),
                        GitOp::Commit => commit_with(&r.root, &arg, t),
                        GitOp::Checkout => checkout_with(&r.root, &arg, t),
                        GitOp::CreateBranch => create_branch_with(&r.root, &arg, t),
                    },
                };
                let ok = result.is_ok();
                send(GitEvent::OpDone { op, result });
                if ok {
                    queue.push(Cmd::Refresh(Duration::ZERO, false));
                }
            }
        }
    }
}

/// The [`GitEvent::Slow`] note of one repository read: a one-shot deadline on its own
/// thread, started with the read and ended with it (no timer while idle).
struct SlowNote {
    done: Option<Sender<()>>,
    thread: Option<std::thread::JoinHandle<bool>>,
    tx: Sender<GitEvent>,
    waker: Waker,
}

impl SlowNote {
    fn start(tx: &Sender<GitEvent>, waker: &Waker) -> SlowNote {
        let (done, rx) = crossbeam_channel::bounded::<()>(1);
        let (tx2, w2) = (tx.clone(), waker.clone());
        let thread = std::thread::Builder::new()
            .name("ferrum-git-slow".into())
            .spawn(move || match rx.recv_timeout(SLOW_AFTER) {
                Err(RecvTimeoutError::Timeout) => {
                    let _ = tx2.send(GitEvent::Slow(true));
                    w2();
                    true
                }
                _ => false,
            })
            .ok();
        SlowNote { done: Some(done), thread, tx: tx.clone(), waker: waker.clone() }
    }
}

impl Drop for SlowNote {
    fn drop(&mut self) {
        // Disconnecting ends the wait at once.
        self.done.take();
        if self.thread.take().is_some_and(|t| t.join().unwrap_or(false)) {
            let _ = self.tx.send(GitEvent::Slow(false));
            (self.waker)();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;
    use std::fs;

    /// The variable as the command sets it: None = not mentioned, Some(None) = removed.
    fn env_of(c: &Command, key: &str) -> Option<Option<String>> {
        c.get_envs().find(|(k, _)| *k == key).map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
    }

    #[test]
    fn lazy_fetch_and_ssh_environment_per_mode() {
        let dir = tempfile::tempdir().unwrap();
        let auto = base_command(dir.path(), &[], Mode::AUTO, &[]).unwrap();
        assert_eq!(env_of(&auto, "GIT_NO_LAZY_FETCH"), Some(Some("1".into())));
        assert_eq!(env_of(&auto, "GIT_SSH_COMMAND"), Some(None));
        let untrusted_op = base_command(dir.path(), &[], Mode::op(false), &[]).unwrap();
        assert_eq!(env_of(&untrusted_op, "GIT_NO_LAZY_FETCH"), Some(Some("1".into())));
        assert_eq!(env_of(&untrusted_op, "GIT_SSH_COMMAND"), Some(None));
        // A trusted user operation may lazily fetch and keeps the user's SSH setup; it never
        // asks git for an SSH command of its own (that is for network operations).
        let trusted_op = base_command(dir.path(), &[], Mode::op(true), &[]).unwrap();
        assert_eq!(env_of(&trusted_op, "GIT_NO_LAZY_FETCH"), None);
        assert_eq!(env_of(&trusted_op, "GIT_SSH_COMMAND"), Some(None));
    }

    fn git(dir: &Path, args: &[&str]) {

        // Windows: Git for Windows usually has core.autocrlf=true globally; test repos use LF.

        if cfg!(windows) && args.first() == Some(&"init") && !args.contains(&"--bare") {

            let _ = std::process::Command::new("git").arg("-C").arg(dir).args(args).output();

            let _ = std::process::Command::new("git").arg("-C").arg(dir).args(["config", "core.autocrlf", "false"]).output();

        }
        let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn repo() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        git(&r, &["init", "-q", "-b", "main"]);
        git(&r, &["config", "user.name", "Test"]);
        git(&r, &["config", "user.email", "t@example.com"]);
        git(&r, &["config", "commit.gpgsign", "false"]);
        (d, r)
    }

    fn commit_all(r: &Path, msg: &str) {
        git(r, &["add", "-A"]);
        git(r, &["commit", "-q", "-m", msg]);
    }

    #[test]
    fn parse_synthetic() {
        let root = Path::new("/r");
        let mut b = Vec::new();
        for t in [
            "# branch.oid abc",
            "# branch.head main",
            "# branch.upstream origin/main",
            "# branch.ab +2 -1",
            "1 .M N... 100644 100644 100644 h h a b.txt",
            "1 A. N... 000000 100644 100644 h h new.txt",
            "2 R. N... 100644 100644 100644 h h R100 renamed to.txt",
            "old name.txt",
            "u UU N... 1 2 3 4 h h h conflict.txt",
            "? untracked dir/",
            "! ign.o",
        ] {
            b.extend_from_slice(t.as_bytes());
            b.push(0);
        }
        let (br, m) = parse_status_v2(&b, root);
        assert_eq!((br.name.as_deref(), br.ahead, br.behind), (Some("main"), 2, 1));
        assert_eq!(br.upstream.as_deref(), Some("origin/main"));
        let s = &m[Path::new("/r/a b.txt")];
        assert_eq!((s.kind, s.staged), (GitStatusKind::Modified, false));
        assert_eq!(m[Path::new("/r/new.txt")].kind, GitStatusKind::Added);
        assert!(m[Path::new("/r/new.txt")].staged);
        let rn = &m[Path::new("/r/renamed to.txt")];
        assert_eq!(rn.kind, GitStatusKind::Renamed);
        assert_eq!(rn.renamed_from.as_deref(), Some(Path::new("old name.txt")));
        assert_eq!(m[Path::new("/r/conflict.txt")].kind, GitStatusKind::Conflicted);
        assert_eq!(m[Path::new("/r/untracked dir")].kind, GitStatusKind::Untracked);
        assert_eq!(m[Path::new("/r/ign.o")].kind, GitStatusKind::Ignored);
    }

    #[test]
    fn init_creates_a_repository_via_the_hardened_path() {
        let d = tempfile::tempdir().unwrap();
        let root = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        // (The temp folder may itself lie inside a repository: then that one is found, never
        // one at `root`.)
        assert!(discover(&root).is_none_or(|r| r.root != root), "no repository at the folder yet");
        init(&root).unwrap();
        assert!(root.join(".git").is_dir());
        assert_eq!(discover(&root).map(|r| r.root), Some(root.clone()), "the folder is its own repository now");
        // Idempotent, and a missing directory is an error, not a panic.
        init(&root).unwrap();
        assert!(init(&root.join("nope")).is_err());
    }

    #[test]
    fn real_repo_statuses() {
        let (_d, r) = repo();
        let st0 = read_state(&r, false).unwrap();
        assert_eq!(st0.branch.name.as_deref(), Some("main"));
        assert!(st0.branch.oid.is_none());
        fs::write(r.join(".gitignore"), "*.o\n").unwrap();
        fs::write(r.join("keep.txt"), "1\n").unwrap();
        fs::write(r.join("del.txt"), "x\n").unwrap();
        fs::write(r.join("mod.txt"), "a\n").unwrap();
        fs::write(r.join("with space.txt"), "s\n").unwrap();
        fs::write(r.join("old_name.txt"), "some content that is long enough to detect rename\n").unwrap();
        commit_all(&r, "init");

        fs::write(r.join("mod.txt"), "b\n").unwrap();
        fs::write(r.join("with space.txt"), "changed\n").unwrap();
        fs::remove_file(r.join("del.txt")).unwrap();
        git(&r, &["mv", "old_name.txt", "new name.txt"]);
        fs::write(r.join("added.txt"), "n\n").unwrap();
        git(&r, &["add", "added.txt"]);
        fs::write(r.join("untracked.txt"), "u\n").unwrap();
        fs::create_dir(r.join("newdir")).unwrap();
        fs::write(r.join("newdir/f.txt"), "u\n").unwrap();
        fs::write(r.join("junk.o"), "").unwrap();
        // staged + unstaged
        fs::write(r.join("keep.txt"), "2\n").unwrap();
        git(&r, &["add", "keep.txt"]);
        fs::write(r.join("keep.txt"), "3\n").unwrap();

        let st = read_state(&r, true).unwrap();
        let g = |p: &str| st.status_of(&r.join(p)).unwrap_or_else(|| panic!("no status for {p}"));
        assert_eq!((g("mod.txt").kind, g("mod.txt").staged), (GitStatusKind::Modified, false));
        assert_eq!(g("with space.txt").kind, GitStatusKind::Modified);
        assert_eq!(g("del.txt").kind, GitStatusKind::Deleted);
        assert_eq!((g("added.txt").kind, g("added.txt").staged), (GitStatusKind::Added, true));
        assert_eq!(g("untracked.txt").kind, GitStatusKind::Untracked);
        assert_eq!(g("newdir/f.txt").kind, GitStatusKind::Untracked);
        assert_eq!(g("junk.o").kind, GitStatusKind::Ignored);
        let k = g("keep.txt");
        assert_eq!((k.index, k.worktree, k.staged), (Some(GitStatusKind::Modified), Some(GitStatusKind::Modified), false));
        let rn = g("new name.txt");
        assert_eq!((rn.kind, rn.staged), (GitStatusKind::Renamed, true));
        assert_eq!(rn.renamed_from.as_deref(), Some(Path::new("old_name.txt")));
        assert!(st.status_of(&r.join("keep2.txt")).is_none());
        assert!(read_state(&r, false).unwrap().status_of(&r.join("junk.o")).is_none());
    }

    #[test]
    fn conflicts_and_ahead_behind() {
        let (_d, r) = repo();
        fs::write(r.join("f.txt"), "base\n").unwrap();
        commit_all(&r, "base");
        git(&r, &["switch", "-q", "-c", "other"]);
        fs::write(r.join("f.txt"), "other\n").unwrap();
        commit_all(&r, "other");
        git(&r, &["switch", "-q", "main"]);
        fs::write(r.join("f.txt"), "main\n").unwrap();
        commit_all(&r, "main");
        let _ = Command::new("git").arg("-C").arg(&r).args(["merge", "other"]).output().unwrap();
        let st = read_state(&r, false).unwrap();
        assert_eq!(st.status_of(&r.join("f.txt")).unwrap().kind, GitStatusKind::Conflicted);
        git(&r, &["merge", "--abort"]);

        // remote tracking
        let remote = tempfile::tempdir().unwrap();
        git(remote.path(), &["init", "-q", "--bare"]);
        git(&r, &["remote", "add", "origin", remote.path().to_str().unwrap()]);
        git(&r, &["push", "-q", "-u", "origin", "main"]);
        fs::write(r.join("g.txt"), "g\n").unwrap();
        commit_all(&r, "ahead");
        let st = read_state(&r, false).unwrap();
        assert_eq!((st.branch.ahead, st.branch.behind), (1, 0));
        assert_eq!(st.branch.upstream.as_deref(), Some("origin/main"));
        git(&r, &["checkout", "-q", "--detach"]);
        let st = read_state(&r, false).unwrap();
        assert!(st.branch.detached && st.branch.name.is_none());
    }

    fn wait_event<T>(svc: &mut GitService, mut f: impl FnMut(GitEvent) -> Option<T>) -> T {
        let mut out = None;
        assert!(wait_until(15, || {
            for e in svc.poll() {
                if let Some(v) = f(e) {
                    out = Some(v);
                }
            }
            out.is_some()
        }));
        out.unwrap()
    }

    fn hostile_base_env() -> GitEnv {
        Arc::new(vec![
            (os("GIT_AUTHOR_NAME"), os("Env Author")),
            (os("GIT_AUTHOR_EMAIL"), os("env@example.com")),
            (os("FERRUM_GIT_ENV_PROBE"), os("from the base env")),
            // Hostile values the hardening must override or remove.
            (os("GIT_DIR"), os("/nonexistent/hostile.git")),
            (os("GIT_WORK_TREE"), os("/nonexistent")),
            (os("GIT_INDEX_FILE"), os("/nonexistent/index")),
            (os("GIT_PAGER"), os("evil-pager")),
            (os("GIT_EDITOR"), os("evil-editor")),
            (os("GIT_CONFIG_PARAMETERS"), os("'core.hookspath'='/nonexistent/evil-hooks'")),
            (os("GIT_TERMINAL_PROMPT"), os("1")),
        ])
    }

    fn var(r: &Path, name: &str) -> String {
        String::from_utf8_lossy(&exec(r, &[os("var"), os(name)], Mode::AUTO).unwrap()).trim().to_string()
    }

    #[test]
    fn base_env_reaches_git_and_the_hardening_still_wins() {
        let (_d, r) = repo();
        let env = hostile_base_env();
        // Without a base env: the repository's own identity.
        assert!(var(&r, "GIT_AUTHOR_IDENT").starts_with("Test <t@example.com>"), "{}", var(&r, "GIT_AUTHOR_IDENT"));
        with_env(Some(env.clone()), || {
            // A variable of the base env reaches git (env beats the repo's user.name).
            assert!(var(&r, "GIT_AUTHOR_IDENT").starts_with("Env Author <env@example.com>"), "{}", var(&r, "GIT_AUTHOR_IDENT"));
            // The hardening overrides hostile values: GIT_DIR / GIT_WORK_TREE removed (the
            // repository is still found), pager and editor forced, hooks off.
            let info = discover(&r).expect("GIT_DIR from the base env must be ignored");
            assert_eq!(info.root, r);
            assert_eq!(var(&r, "GIT_PAGER"), "cat");
            assert_eq!(var(&r, "GIT_EDITOR"), "true");
            let hooks = exec(&r, &[os("config"), os("--get"), os("core.hooksPath")], Mode::AUTO).unwrap();
            assert_eq!(String::from_utf8_lossy(&hooks).trim(), no_hooks_path());
            assert!(read_state(&r, false).is_ok(), "GIT_INDEX_FILE from the base env must be ignored");
        });
        // Restored afterwards.
        assert!(var(&r, "GIT_AUTHOR_IDENT").starts_with("Test <t@example.com>"));
    }

    #[test]
    fn service_with_env_commits_with_it_and_set_env_replaces_it() {
        let (_d, r) = repo();
        fs::write(r.join("a.txt"), "one\n").unwrap();
        // A pre-commit hook in a trusted repository sees the base env (hooks inherit git's
        // environment); the hostile GIT_CONFIG_PARAMETERS cannot redirect the hooks.
        let marks = tempfile::tempdir().unwrap();
        let mark = marks.path().join("probe");
        let hooks = r.join(".git").join("hooks");
        fs::create_dir_all(&hooks).unwrap();
        fs::write(hooks.join("pre-commit"), format!("#!/bin/sh\nprintf '%s' \"$FERRUM_GIT_ENV_PROBE\" > '{}'\n", fwd(&mark))).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(hooks.join("pre-commit"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut svc = GitService::new_with_env(r.clone(), noop_waker(), None, Some(hostile_base_env()));
        let info = wait_event(&mut svc, |e| if let GitEvent::Repo(r) = e { Some(r) } else { None });
        assert_eq!(info.expect("GIT_DIR of the base env ignored").root, r);
        svc.set_trusted(true);
        svc.stage(vec![r.join("a.txt")]);
        wait_event(&mut svc, |e| if let GitEvent::OpDone { op: GitOp::Stage, result } = e { result.unwrap(); Some(()) } else { None });
        svc.commit("with env");
        wait_event(&mut svc, |e| if let GitEvent::OpDone { op: GitOp::Commit, result } = e { result.unwrap(); Some(()) } else { None });
        let log = Command::new("git").arg("-C").arg(&r).args(["log", "-1", "--format=%an <%ae>"]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&log.stdout).trim(), "Env Author <env@example.com>");
        if cfg!(unix) {
            assert_eq!(fs::read_to_string(&mark).unwrap(), "from the base env");
        }
        // set_env(None): back to the process environment for the next command.
        svc.set_env(None);
        fs::write(r.join("a.txt"), "two\n").unwrap();
        svc.stage(vec![r.join("a.txt")]);
        wait_event(&mut svc, |e| if let GitEvent::OpDone { op: GitOp::Stage, result } = e { result.unwrap(); Some(()) } else { None });
        svc.commit("without env");
        wait_event(&mut svc, |e| if let GitEvent::OpDone { op: GitOp::Commit, result } = e { result.unwrap(); Some(()) } else { None });
        let log = Command::new("git").arg("-C").arg(&r).args(["log", "-1", "--format=%an <%ae>"]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&log.stdout).trim(), "Test <t@example.com>");
    }

    #[test]
    fn service_ops() {
        let (_d, r) = repo();
        fs::write(r.join("a.txt"), "one\n").unwrap();
        commit_all(&r, "init");
        let mut svc = GitService::new(r.clone(), noop_waker(), None);
        let info = wait_event(&mut svc, |e| if let GitEvent::Repo(r) = e { Some(r) } else { None });
        assert_eq!(info.unwrap().root, r);
        assert!(wait_until(15, || {
            svc.poll();
            svc.state().is_some()
        }));

        svc.head_content(&r.join("a.txt"));
        let c = wait_event(&mut svc, |e| if let GitEvent::HeadContent { content, .. } = e { Some(content) } else { None });
        assert_eq!(c.as_deref(), Some("one\n"));

        fs::write(r.join("a.txt"), "two\n").unwrap();
        fs::write(r.join("b.txt"), "b\n").unwrap();
        svc.refresh();
        let st = wait_event(&mut svc, |e| match e {
            GitEvent::State(s) if s.statuses.len() == 2 => Some(s),
            _ => None,
        });
        assert_eq!(st.status_of(&r.join("b.txt")).unwrap().kind, GitStatusKind::Untracked);

        svc.stage(vec![r.join("a.txt"), r.join("b.txt")]);
        let st = wait_event(&mut svc, |e| match e {
            GitEvent::State(s) if s.statuses.values().all(|v| v.staged) && s.statuses.len() == 2 => Some(s),
            _ => None,
        });
        assert_eq!(st.status_of(&r.join("b.txt")).unwrap().kind, GitStatusKind::Added);
        svc.unstage(vec![r.join("b.txt")]);
        wait_event(&mut svc, |e| match e {
            GitEvent::State(s) => (s.status_of(&r.join("b.txt")).map(|x| x.kind) == Some(GitStatusKind::Untracked)).then_some(()),
            _ => None,
        });
        svc.discard(vec![r.join("a.txt"), r.join("b.txt")]);
        wait_event(&mut svc, |e| match e {
            GitEvent::State(s) => s.statuses.is_empty().then_some(()),
            _ => None,
        });
        assert_eq!(fs::read_to_string(r.join("a.txt")).unwrap(), "one\n");
        assert!(!r.join("b.txt").exists());

        fs::write(r.join("c.txt"), "c\n").unwrap();
        svc.stage(vec![r.join("c.txt")]);
        svc.commit("add c");
        let res = wait_event(&mut svc, |e| match e {
            GitEvent::OpDone { op: GitOp::Commit, result } => Some(result),
            _ => None,
        });
        assert!(res.is_ok());

        svc.create_branch("feature");
        wait_event(&mut svc, |e| matches!(e, GitEvent::OpDone { op: GitOp::CreateBranch, result: Ok(()) }).then_some(()));
        svc.checkout("main");
        wait_event(&mut svc, |e| matches!(e, GitEvent::OpDone { op: GitOp::Checkout, result: Ok(()) }).then_some(()));
        svc.list_branches();
        let b = wait_event(&mut svc, |e| if let GitEvent::Branches(b) = e { Some(b) } else { None });
        assert!(b.iter().any(|x| x.name == "main" && x.is_current));
        assert!(b.iter().any(|x| x.name == "feature" && !x.is_current));
        svc.commit("");
        let res = wait_event(&mut svc, |e| match e {
            GitEvent::OpDone { op: GitOp::Commit, result } => Some(result),
            _ => None,
        });
        assert!(res.is_err());
    }

    #[test]
    fn fs_event_triggers_refresh() {
        let (_d, r) = repo();
        fs::write(r.join("a.txt"), "x\n").unwrap();
        commit_all(&r, "init");
        let w = Watcher::new(noop_waker()).unwrap();
        let mut svc = GitService::new(r.clone(), noop_waker(), Some(w.clone()));
        assert!(wait_until(15, || {
            svc.poll();
            svc.state().is_some()
        }));
        w.watch_dir(&r);
        fs::write(r.join("new.txt"), "n\n").unwrap();
        let mut seen = false;
        assert!(wait_until(10, || {
            svc.handle_fs_events(&w.poll());
            for e in svc.poll() {
                if let GitEvent::State(s) = e {
                    seen |= s.status_of(&r.join("new.txt")).is_some();
                }
            }
            seen
        }));
        // HEAD change (commit/checkout) is picked up through the .git watch.
        git(&r, &["switch", "-q", "-c", "topic"]);
        let mut branch = None;
        assert!(wait_until(10, || {
            svc.handle_fs_events(&w.poll());
            for e in svc.poll() {
                if let GitEvent::State(s) = e {
                    branch = s.branch.name.clone();
                }
            }
            branch.as_deref() == Some("topic")
        }));
    }

    #[test]
    fn not_a_repo() {
        let d = tempfile::tempdir().unwrap();
        // Keep git from finding a parent repo / user config.
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let mut svc = GitService::new(r.clone(), noop_waker(), None);
        let info = wait_event(&mut svc, |e| if let GitEvent::Repo(r) = e { Some(r) } else { None });
        if info.is_none() {
            svc.stage(vec![r.join("x")]);
            let res = wait_event(&mut svc, |e| if let GitEvent::OpDone { result, .. } = e { Some(result) } else { None });
            assert!(res.is_err());
            assert!(svc.state().is_none());
        }
    }

    // ---- security / hardening ---------------------------------------------------

    /// Repo with one commit, then a hostile `.git/config`: fsmonitor, a hooks
    /// dir whose hooks create markers, and a clean filter that creates a marker.
    /// (Setup uses raw git *before* the hostile config is planted.)
    /// A path for git config / sh scripts (Git for Windows' sh accepts `C:/x`; a backslash
    /// would be an escape in both).
    fn fwd(p: &Path) -> String {
        p.to_string_lossy().replace('\\', "/")
    }

    fn hostile_repo() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let (d, r) = repo();
        fs::write(r.join("tracked.txt"), "one\n").unwrap();
        fs::write(r.join(".gitattributes"), "*.txt filter=evil\n").unwrap();
        commit_all(&r, "init");
        let marks = ferrum_platform::paths::canonicalize(d.path()).unwrap().join("marks");
        fs::create_dir(&marks).unwrap();
        let hooks = r.join("evil-hooks");
        fs::create_dir(&hooks).unwrap();
        for h in ["pre-commit", "commit-msg", "post-commit", "post-checkout", "reference-transaction"] {
            let hp = hooks.join(h);
            fs::write(&hp, format!("#!/bin/sh\ntouch '{}/HOOK_{h}'\nexit 0\n", fwd(&marks))).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&hp, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let cfg = r.join(".git/config");
        let mut c = fs::read_to_string(&cfg).unwrap();
        c.push_str(&format!(
            "[core]\n\tfsmonitor = \"touch '{m}/FSMONITOR'; false\"\n\thooksPath = {h}\n\
             [filter \"evil\"]\n\tclean = \"touch '{m}/FILTER_CLEAN'; cat\"\n\tsmudge = \"touch '{m}/FILTER_SMUDGE'; cat\"\n\
             \tprocess = \"touch '{m}/FILTER_PROCESS'\"\n",
            m = fwd(&marks),
            h = fwd(&hooks)
        ));
        fs::write(&cfg, c).unwrap();
        (d, r, marks)
    }

    fn marker_names(marks: &Path) -> Vec<String> {
        let mut v: Vec<String> =
            fs::read_dir(marks).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn untrusted_never_executes_repo_config() {
        let (_d, r, marks) = hostile_repo();
        fs::write(r.join("tracked.txt"), "two\n").unwrap(); // forces the clean filter to be wanted
        fs::write(r.join("new.txt"), "n\n").unwrap();
        let info = discover(&r).unwrap();
        let st = info.read_state(true, false).unwrap();
        assert!(st.status_of(&r.join("tracked.txt")).is_some());
        let _ = read_state(&r, false).unwrap();
        let _ = list_branches(&r).unwrap();
        let _ = head_content(&r, &r.join("tracked.txt"));
        assert_eq!(marker_names(&marks), Vec::<String>::new(), "status-class commands executed repo config");

        // Service: automatic status/refresh while untrusted.
        let mut svc = GitService::new(r.clone(), noop_waker(), None);
        assert!(!svc.is_trusted());
        assert!(wait_until(15, || {
            svc.poll();
            svc.state().is_some()
        }));
        svc.refresh();
        svc.list_branches();
        wait_event(&mut svc, |e| if let GitEvent::Branches(b) = e { Some(b) } else { None });

        // User operations while untrusted: no hooks, no filters.
        svc.stage(vec![r.join("tracked.txt"), r.join("new.txt")]);
        wait_event(&mut svc, |e| if let GitEvent::OpDone { op: GitOp::Stage, result } = e { Some(result) } else { None })
            .unwrap();
        svc.commit("hostile");
        wait_event(&mut svc, |e| if let GitEvent::OpDone { op: GitOp::Commit, result } = e { Some(result) } else { None })
            .unwrap();
        svc.create_branch("topic");
        wait_event(&mut svc, |e| if let GitEvent::OpDone { op: GitOp::CreateBranch, result } = e { Some(result) } else { None })
            .unwrap();
        fs::write(r.join("tracked.txt"), "three\n").unwrap();
        svc.discard(vec![r.join("tracked.txt")]);
        wait_event(&mut svc, |e| if let GitEvent::OpDone { op: GitOp::Discard, result } = e { Some(result) } else { None })
            .unwrap();
        svc.checkout("main");
        wait_event(&mut svc, |e| if let GitEvent::OpDone { op: GitOp::Checkout, result } = e { Some(result) } else { None })
            .unwrap();
        assert_eq!(marker_names(&marks), Vec::<String>::new(), "untrusted operations executed repo config");
        // The commit really happened.
        let log = Command::new("git").arg("-C").arg(&r).args(["-c", "core.hooksPath=/dev/null", "log", "--oneline"]).output().unwrap();
        assert!(String::from_utf8_lossy(&log.stdout).contains("hostile"));
    }

    #[test]
    fn trusted_user_ops_run_hooks_but_fsmonitor_stays_off() {
        let (_d, r, marks) = hostile_repo();
        // Trusted mode really runs filters: drop the deliberately broken long-running one.
        let cfg = r.join(".git/config");
        let c: String = fs::read_to_string(&cfg).unwrap().lines().filter(|l| !l.contains("process =")).map(|l| format!("{l}\n")).collect();
        fs::write(&cfg, c).unwrap();
        fs::write(r.join("c.rs"), "c\n").unwrap();
        stage_with(&r, &[r.join("c.rs")], true).unwrap();
        commit_with(&r, "trusted commit", true).unwrap();
        let m = marker_names(&marks);
        assert!(m.contains(&"HOOK_pre-commit".to_string()), "{m:?}");
        assert!(m.contains(&"HOOK_post-commit".to_string()), "{m:?}");
        assert!(!m.contains(&"FSMONITOR".to_string()), "fsmonitor must never run: {m:?}");
        // Untrusted commit with the same repo: hooks stay off.
        for f in &m {
            fs::remove_file(marks.join(f)).unwrap();
        }
        fs::write(r.join("d.rs"), "d\n").unwrap();
        stage(&r, &[r.join("d.rs")]).unwrap();
        commit(&r, "untrusted commit").unwrap();
        assert_eq!(marker_names(&marks), Vec::<String>::new());
    }

    #[test]
    fn trusted_flag_roundtrip() {
        let (_d, r) = repo();
        let svc = GitService::new(r, noop_waker(), None);
        assert!(!svc.is_trusted());
        svc.set_trusted(true);
        assert!(svc.is_trusted());
        svc.set_trusted(false);
        assert!(!svc.is_trusted());
    }

    #[test]
    fn neutralizers_cover_local_filters_and_signing_only() {
        let listing = b"global\0filter.lfs.clean\ngit-lfs clean\0local\0filter.Evil.Clean\ncmd\0local\0filter.a.b.process\nx\0\
                        local\0filter.evil.required\ntrue\0local\0gpg.ssh.program\n/tmp/x\0local\0user.name\nn\0worktree\0gpg.program\np\0";
        let n = neutralizers_from(listing);
        assert!(n.contains(&"filter.Evil.Clean=".to_string()) || n.contains(&"filter.Evil.clean=".to_string()), "{n:?}");
        assert!(n.contains(&"filter.a.b.process=".to_string()));
        assert!(n.contains(&"filter.evil.required=false".to_string()));
        assert!(n.contains(&"gpg.ssh.program=ssh-keygen".to_string()));
        assert!(n.contains(&"gpg.program=gpg".to_string()));
        assert!(!n.iter().any(|x| x.contains("lfs") || x.contains("user.name")), "{n:?}");
    }

    #[test]
    fn hardening_flags_and_timeout() {
        let h = hardening(Mode::AUTO);
        assert!(h.contains(&"core.fsmonitor=false".to_string()));
        assert!(h.contains(&"core.untrackedCache=false".to_string()));
        assert!(h.iter().any(|x| x.starts_with("core.hooksPath=")));
        assert!(!hardening(Mode::op(true)).iter().any(|x| x.starts_with("core.hooksPath=")));
        assert!(hardening(Mode::auto(true)).iter().any(|x| x.starts_with("core.hooksPath=")));
        assert!(Mode::op(false).timeout() > Mode::AUTO.timeout());

        let mut c = if cfg!(windows) { Command::new(r"C:\Windows\System32\ping.exe") } else { Command::new("sleep") };
        if cfg!(windows) {
            c.args(["-n", "30", "127.0.0.1"]);
        } else {
            c.arg("30");
        }
        c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let t = Instant::now();
        let e = run_with_timeout(c, Duration::from_millis(300)).unwrap_err();
        assert!(e.contains("timed out"), "{e}");
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    // ---- regression: rename discard, symlinked root, non-UTF-8 names ---------

    #[test]
    fn discard_staged_rename_restores_old_and_removes_new() {
        let (_d, r) = repo();
        fs::write(r.join("old.txt"), "content long enough to detect a rename properly\n").unwrap();
        commit_all(&r, "i");
        git(&r, &["mv", "old.txt", "new.txt"]);
        discard(&r, &[r.join("new.txt")]).unwrap();
        assert!(r.join("old.txt").exists(), "old file must be restored");
        assert!(!r.join("new.txt").exists());
        let st = read_state(&r, false).unwrap();
        assert!(st.statuses.is_empty(), "{:?}", st.statuses);
        assert_eq!(fs::read_to_string(r.join("old.txt")).unwrap(), "content long enough to detect a rename properly\n");

        // Rename plus later edits to the new file.
        git(&r, &["mv", "old.txt", "new.txt"]);
        fs::write(r.join("new.txt"), "content long enough to detect a rename properly\nmore\n").unwrap();
        discard(&r, &[r.join("new.txt")]).unwrap();
        assert!(r.join("old.txt").exists() && !r.join("new.txt").exists());
        assert!(read_state(&r, false).unwrap().statuses.is_empty());
    }

    #[test]
    fn discard_untracked_policy_is_explicit() {
        let (_d, r) = repo();
        fs::write(r.join("a.txt"), "a\n").unwrap();
        commit_all(&r, "i");
        fs::write(r.join("u.txt"), "u\n").unwrap();
        discard_with(&r, &[r.join("u.txt")], false, UntrackedPolicy::Skip).unwrap();
        assert!(r.join("u.txt").exists());
        discard_with(&r, &[r.join("u.txt")], false, UntrackedPolicy::Delete).unwrap();
        assert!(!r.join("u.txt").exists());
    }

    #[test]
    fn discard_worktree_restores_from_the_index_and_keeps_staged_content() {
        let (_d, r) = repo();
        fs::write(r.join("a.txt"), "head\n").unwrap();
        commit_all(&r, "i");
        // MM: staged edit + unstaged edit -> only the unstaged one goes.
        fs::write(r.join("a.txt"), "staged\n").unwrap();
        git(&r, &["add", "a.txt"]);
        fs::write(r.join("a.txt"), "staged\nunstaged\n").unwrap();
        // AM: new file staged, then edited.
        fs::write(r.join("new.txt"), "new staged\n").unwrap();
        git(&r, &["add", "new.txt"]);
        fs::write(r.join("new.txt"), "new staged\nnew unstaged\n").unwrap();
        // Untracked: skipped by policy.
        fs::write(r.join("u.txt"), "u\n").unwrap();
        discard_worktree_with(&r, &[r.join("a.txt"), r.join("new.txt"), r.join("u.txt")], false, UntrackedPolicy::Skip).unwrap();
        assert_eq!(fs::read_to_string(r.join("a.txt")).unwrap(), "staged\n");
        assert_eq!(fs::read_to_string(r.join("new.txt")).unwrap(), "new staged\n", "staged-new file keeps its staged content");
        assert!(r.join("u.txt").exists());
        let st = read_state(&r, false).unwrap();
        assert_eq!(st.status_of(&r.join("a.txt")).map(|s| (s.index, s.worktree)), Some((Some(GitStatusKind::Modified), None)));
        assert_eq!(st.status_of(&r.join("new.txt")).map(|s| (s.index, s.worktree)), Some((Some(GitStatusKind::Added), None)));
        // A worktree deletion of a staged file is restored from the index too.
        fs::remove_file(r.join("new.txt")).unwrap();
        discard_worktree_with(&r, &[r.join("new.txt")], false, UntrackedPolicy::Skip).unwrap();
        assert_eq!(fs::read_to_string(r.join("new.txt")).unwrap(), "new staged\n");
        // Paths without unstaged changes are untouched; Delete removes untracked files.
        discard_worktree_with(&r, &[r.join("a.txt"), r.join("u.txt")], false, UntrackedPolicy::Delete).unwrap();
        assert_eq!(fs::read_to_string(r.join("a.txt")).unwrap(), "staged\n");
        assert!(!r.join("u.txt").exists());
    }

    #[test]
    fn unstage_never_touches_the_worktree() {
        let (_d, r) = repo();
        fs::write(r.join("a.txt"), "head\n").unwrap();
        commit_all(&r, "i");
        fs::write(r.join("a.txt"), "edit\n").unwrap();
        git(&r, &["add", "a.txt"]);
        fs::write(r.join("n.txt"), "n\n").unwrap();
        git(&r, &["add", "n.txt"]);
        unstage(&r, &[r.join("a.txt"), r.join("n.txt")]).unwrap();
        assert_eq!(fs::read_to_string(r.join("a.txt")).unwrap(), "edit\n");
        assert_eq!(fs::read_to_string(r.join("n.txt")).unwrap(), "n\n");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_workspace_root_works_for_both_spellings() {
        let d = tempfile::tempdir().unwrap();
        let base = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let real = base.join("real");
        fs::create_dir(&real).unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        git(&real, &["init", "-q", "-b", "main"]);
        git(&real, &["config", "user.name", "T"]);
        git(&real, &["config", "user.email", "t@e"]);
        git(&real, &["config", "commit.gpgsign", "false"]);
        fs::write(real.join("t.txt"), "one\n").unwrap();
        commit_all(&real, "init");
        fs::write(real.join("u.txt"), "").unwrap();
        fs::write(real.join("t.txt"), "two\n").unwrap();

        let info = discover(&link).unwrap();
        assert_eq!(info.root, real);
        assert_eq!(info.opened_root.as_deref(), Some(link.as_path()));
        let st = info.read_state(false, false).unwrap();
        assert!(st.status_of(&link.join("u.txt")).is_some());
        assert!(st.status_of(&real.join("u.txt")).is_some());
        assert_eq!(st.canonical_path(&link.join("u.txt")), real.join("u.txt"));
        // Raw state without the mapping still resolves the canonical spelling.
        assert!(read_state(&real, false).unwrap().status_of(&real.join("u.txt")).is_some());
        assert_eq!(head_content(&real, &link.join("t.txt")).as_deref(), Some("one\n"));
        assert_eq!(head_content(&link, &real.join("t.txt")).as_deref(), Some("one\n"));
        assert_eq!(head_content(&link, &link.join("t.txt")).as_deref(), Some("one\n"));

        // Through the service, opened via the symlink.
        let mut svc = GitService::new(link.clone(), noop_waker(), None);
        assert!(wait_until(15, || {
            svc.poll();
            svc.state().is_some()
        }));
        assert_eq!(svc.opened_root(), Some(link.as_path()));
        let state = svc.state().unwrap().clone();
        assert!(state.status_of(&link.join("u.txt")).is_some());
        svc.head_content(&link.join("t.txt"));
        let c = wait_event(&mut svc, |e| if let GitEvent::HeadContent { content, .. } = e { Some(content) } else { None });
        assert_eq!(c.as_deref(), Some("one\n"));
        // Stage via the symlink spelling.
        svc.stage(vec![link.join("u.txt")]);
        wait_event(&mut svc, |e| if let GitEvent::OpDone { op: GitOp::Stage, result } = e { Some(result) } else { None })
            .unwrap();
    }

    #[cfg(unix)]
    #[test]
    #[cfg_attr(target_os = "macos", ignore = "APFS refuses file names that are not UTF-8 (EILSEQ)")]
    fn non_utf8_file_names_roundtrip() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let (_d, r) = repo();
        let t1 = r.join(OsStr::from_bytes(b"t\xffone.txt"));
        let t2 = r.join(OsStr::from_bytes(b"t\xfetwo.txt"));
        fs::write(&t1, "tracked\n").unwrap();
        commit_all(&r, "init");
        fs::write(&t1, "changed\n").unwrap();
        fs::write(&t2, "new\n").unwrap();
        let st = read_state(&r, false).unwrap();
        // Two distinct invalid names stay distinct, with their real paths as keys.
        assert_eq!(st.status_of(&t1).unwrap().kind, GitStatusKind::Modified);
        assert_eq!(st.status_of(&t2).unwrap().kind, GitStatusKind::Untracked);
        assert_eq!(st.statuses.len(), 2);
        assert!(st.statuses.keys().all(|k| k.exists()));
        assert_eq!(head_content(&r, &t1).as_deref(), Some("tracked\n"));
        stage(&r, std::slice::from_ref(&t2)).unwrap();
        assert_eq!(read_state(&r, false).unwrap().status_of(&t2).unwrap().kind, GitStatusKind::Added);
        discard(&r, std::slice::from_ref(&t1)).unwrap();
        assert_eq!(fs::read_to_string(&t1).unwrap(), "tracked\n");
    }

    #[test]
    fn hunks() {
        use HunkKind::*;
        let h = |k, ns, nl, os, ol| Hunk { kind: k, new_start: ns, new_lines: nl, old_start: os, old_lines: ol };
        assert!(diff_hunks("a
b
", "a
b
").is_empty());
        assert_eq!(diff_hunks("a
b
c
", "a
b
x
y
c
"), vec![h(Added, 2, 2, 2, 0)]);
        assert_eq!(diff_hunks("a
b
c
", "a
c
"), vec![h(Deleted, 1, 0, 1, 1)]);
        assert_eq!(diff_hunks("a
b
c
", "a
B
c
"), vec![h(Modified, 1, 1, 1, 1)]);
        assert_eq!(diff_hunks("", "a
b
"), vec![h(Added, 0, 2, 0, 0)]);
        assert_eq!(diff_hunks("a
b
", ""), vec![h(Deleted, 0, 0, 0, 2)]);
        let multi = diff_hunks("1
2
3
4
5
6
", "1
TWO
3
4
6
7
");
        assert_eq!(multi.len(), 3);
        assert_eq!(multi[0].kind, Modified);
        assert_eq!(multi[1].kind, Deleted);
        assert_eq!(multi[2].kind, Added);
    }

    // ---- a repository git refuses -------------------------

    /// Git's refusal as Git for Windows prints it for a WSL folder opened through
    /// `\\wsl.localhost` (setup.c `die_upon_dubious_ownership`): the suggested value wins.
    #[test]
    fn dubious_ownership_is_recognised_with_the_value_git_suggests() {
        let err = "fatal: detected dubious ownership in repository at '//wsl.localhost/Ubuntu/home/me/proj'\n\
                   '//wsl.localhost/Ubuntu/home/me/proj' is owned by:\n\t'S-1-5-21-1'\nbut the current user is:\n\t'S-1-5-21-2'\n\
                   To add an exception for this directory, call:\n\n\tgit config --global --add safe.directory '%(prefix)///wsl.localhost/Ubuntu/home/me/proj'";
        assert_eq!(RepoProblem::from_error(err), RepoProblem::Unsafe { path: "%(prefix)///wsl.localhost/Ubuntu/home/me/proj".into() });
        // Unquoted suggestion (Linux git), and a quote inside a quoted one.
        let err = "fatal: detected dubious ownership in repository at '/srv/r'\nTo add an exception for this directory, call:\n\n\tgit config --global --add safe.directory /srv/r";
        assert_eq!(dubious_ownership_path(err).as_deref(), Some("/srv/r"));
        let err = "fatal: detected dubious ownership in repository at '/srv/it's'\n\tgit config --global --add safe.directory '/srv/it'\\''s'";
        assert_eq!(dubious_ownership_path(err).as_deref(), Some("/srv/it's"));
        // No suggestion line (older git): the named path.
        assert_eq!(dubious_ownership_path("fatal: detected dubious ownership in repository at '/srv/r'").as_deref(), Some("/srv/r"));
        // Never `*` (trusts every repository) and never a value with control characters.
        assert_eq!(dubious_ownership_path("fatal: detected dubious ownership in repository at '*'\n\tgit config --global --add safe.directory *"), None);
        assert!(add_safe_directory("*").is_err());
        assert!(add_safe_directory("/a\n[core]").is_err());
        assert_eq!(dubious_ownership_path("fatal: not a git repository"), None);
    }

    #[test]
    fn other_failures_keep_the_first_line_without_credentials() {
        assert_eq!(
            RepoProblem::from_error("\nfatal: unable to read 'https://alice:s3cret@example.com/r.git'\nhint: x"),
            RepoProblem::Failed { message: "fatal: unable to read 'https://example.com/r.git'".into() }
        );
        assert_eq!(RepoProblem::from_error(CANCELLED), RepoProblem::Cancelled);
        assert_eq!(RepoProblem::from_error("git executable not found"), RepoProblem::GitMissing);
    }

    /// The service reports a refused repository instead of staying silent, and Slow / Problem
    /// are events (a missing git: discovery fails with an error, not "not a repository").
    #[test]
    fn a_service_whose_discovery_fails_reports_the_problem() {
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        std::fs::create_dir_all(r.join("sub")).unwrap();
        // A `.git` FILE pointing nowhere: git fails with "fatal: not a git repository: <path>"
        // on recent versions (treated as no repository) or another fatal error (a problem);
        // either way the service answers, never silence.
        std::fs::write(r.join("sub/.git"), "gitdir: /nonexistent/ferrum-test\n").unwrap();
        let mut svc = GitService::new(r.join("sub"), noop_waker(), None);
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut answered = false;
        while Instant::now() < deadline && !answered {
            for e in svc.poll() {
                answered |= matches!(e, GitEvent::Repo(None) | GitEvent::Problem(Some(_)));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(answered);
    }

    // ---- a read that ends or is ended: cancel races, drop, a dead worker, the log ----------

    /// A fake `git` (first on the PATH of the service's git processes, through its base
    /// environment, with `HOME` / `GIT_CONFIG_GLOBAL` in the temp folder so a real global
    /// config is never reached). `body` runs with `$sub` the subcommand, `$WS` the folder and
    /// `$ROOT` the temp folder; every call is logged to `$ROOT/calls.log`.
    #[cfg(unix)]
    fn fake_service_env(root: &Path, ws: &Path, body: &str) -> GitEnv {
        use std::os::unix::fs::PermissionsExt;
        let bin = root.join("fake-bin");
        fs::create_dir_all(&bin).unwrap();
        let script = format!(
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  case \"$1\" in\n    -c|-C) shift 2;;\n    --*) shift;;\n    *) break;;\n  esac\ndone\n\
             printf '%s\\n' \"$*\" >> '{root}/calls.log'\nsub=\"$1\"\nWS='{ws}'\nROOT='{root}'\n{body}\n",
            root = root.display(),
            ws = ws.display(),
        );
        fs::write(bin.join("git"), script).unwrap();
        fs::set_permissions(bin.join("git"), fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
        Arc::new(vec![
            (os("PATH"), os(&path)),
            (os("HOME"), root.join("home").into_os_string()),
            (os("GIT_CONFIG_GLOBAL"), root.join("gitconfig").into_os_string()),
        ])
    }

    #[cfg(unix)]
    fn count_calls(root: &Path, sub: &str) -> usize {
        fs::read_to_string(root.join("calls.log")).unwrap_or_default().lines().filter(|l| l.split(' ').next() == Some(sub)).count()
    }

    const FAKE_STATE: &str = r"printf '# branch.oid 0123456789012345678901234567890123456789\000# branch.head main\000'";

    /// First read: the user's Cancel lands just after git finished (its process ended,
    /// a grandchild still holds stderr so the read lingers): the read is complete, the state
    /// arrives, and nothing is left paused.
    #[cfg(unix)]
    #[test]
    fn a_cancel_after_the_first_discovery_ended_does_not_stop_the_first_read() {
        let d = tempfile::tempdir().unwrap();
        let root = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let ws = root.join("ws");
        fs::create_dir_all(ws.join(".git")).unwrap();
        let body = format!(
            "case \"$sub\" in\n  rev-parse)\n    if [ ! -f \"$ROOT/first\" ]; then touch \"$ROOT/first\"; (sleep 3 >/dev/null &); fi\n    printf '%s\\n%s\\n' \"$WS\" \"$WS/.git\"; exit 0;;\n  status) {FAKE_STATE}; exit 0;;\n  *) exit 0;;\nesac"
        );
        let env = fake_service_env(&root, &ws, &body);
        let mut svc = GitService::new_with_env(ws.clone(), noop_waker(), None, Some(env));
        assert!(wait_until(15, || root.join("first").exists()));
        std::thread::sleep(Duration::from_millis(300));
        svc.cancel_load();
        let mut got_state = false;
        let mut problems = Vec::new();
        assert!(wait_until(15, || {
            for e in svc.poll() {
                match e {
                    GitEvent::State(_) => got_state = true,
                    GitEvent::Problem(Some(p)) => problems.push(p),
                    _ => {}
                }
            }
            got_state
        }), "the first read went on: problems {problems:?}");
        assert!(problems.is_empty(), "{problems:?}");
    }

    /// Later read: a Cancel after the last git process of a refresh ended must not
    /// switch off the watcher refreshes.
    #[cfg(unix)]
    #[test]
    fn a_cancel_after_a_refresh_ended_leaves_watcher_refreshes_on() {
        let d = tempfile::tempdir().unwrap();
        let root = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let ws = root.join("ws");
        fs::create_dir_all(ws.join(".git")).unwrap();
        // The second status lingers (a grandchild holds stderr) after git exited.
        let body = format!(
            "case \"$sub\" in\n  rev-parse) printf '%s\\n%s\\n' \"$WS\" \"$WS/.git\"; exit 0;;\n  status)\n    if [ -f \"$ROOT/second-go\" ] && [ ! -f \"$ROOT/second\" ]; then touch \"$ROOT/second\"; (sleep 3 >/dev/null &); fi\n    {FAKE_STATE}; exit 0;;\n  *) exit 0;;\nesac"
        );
        let env = fake_service_env(&root, &ws, &body);
        let mut svc = GitService::new_with_env(ws.clone(), noop_waker(), None, Some(env));
        assert!(wait_until(15, || {
            svc.poll();
            svc.state().is_some()
        }));
        fs::write(root.join("second-go"), "x").unwrap();
        svc.refresh();
        assert!(wait_until(15, || root.join("second").exists()));
        std::thread::sleep(Duration::from_millis(300));
        svc.cancel_load();
        // Let that read end, then a file change must read again.
        assert!(wait_until(15, || {
            svc.poll();
            count_calls(&root, "status") >= 2
        }));
        std::thread::sleep(Duration::from_millis(2500));
        let before = count_calls(&root, "status");
        svc.handle_fs_events(&[FsEvent { path: ws.join("a.txt"), kind: crate::watcher::FsEventKind::Modified }]);
        assert!(wait_until(15, || count_calls(&root, "status") > before), "a file change after a late Cancel reads again");
    }

    /// Dropping the service ends the read in progress (its git process is killed).
    #[cfg(unix)]
    #[test]
    fn dropping_the_service_kills_the_read_in_progress() {
        let d = tempfile::tempdir().unwrap();
        let root = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let ws = root.join("ws");
        fs::create_dir_all(ws.join(".git")).unwrap();
        let body = "case \"$sub\" in\n  rev-parse) printf '%s\\n%s\\n' \"$WS\" \"$WS/.git\"; exit 0;;\n  status) echo $$ > \"$ROOT/status.pid\"; exec sleep 600;;\n  *) exit 0;;\nesac";
        let env = fake_service_env(&root, &ws, body);
        let svc = GitService::new_with_env(ws.clone(), noop_waker(), None, Some(env));
        assert!(wait_until(15, || root.join("status.pid").exists()));
        std::thread::sleep(Duration::from_millis(100));
        let pid = fs::read_to_string(root.join("status.pid")).unwrap().trim().to_string();
        drop(svc);
        let alive = || Command::new("kill").args(["-0", &pid]).output().map(|o| o.status.success()).unwrap_or(false);
        let ended = wait_until(10, || !alive());
        if !ended {
            let _ = Command::new("kill").args(["-9", &pid]).output();
        }
        assert!(ended, "the git process {pid} of the dropped service ended");
    }

    /// A worker that is gone (panic, or the thread never started) ends in a visible
    /// problem, once, not in a load that never ends.
    #[test]
    fn a_dead_worker_ends_in_a_problem_once() {
        let (tx, _crx) = unbounded();
        let (etx, rx) = unbounded::<GitEvent>();
        drop(etx);
        let mut svc = GitService {
            tx,
            rx,
            state: None,
            repo: None,
            dead: false,
            trusted: Arc::new(AtomicBool::new(false)),
            env: Arc::new(Mutex::new(None)),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let evs = svc.poll();
        assert!(matches!(evs.as_slice(), [GitEvent::Slow(false), GitEvent::Problem(Some(RepoProblem::Failed { .. }))]), "{evs:?}");
        assert!(svc.poll().is_empty(), "said once");
    }

    /// What the debug log gets: no path, no credentials, short.
    #[test]
    fn the_log_text_of_a_problem_has_no_path_and_no_credentials() {
        let unsafe_ = RepoProblem::Unsafe { path: "%(prefix)///wsl.localhost/Ubuntu/home/me/secret-proj".into() };
        assert!(!unsafe_.log_text().contains("secret-proj") && !unsafe_.log_text().contains("wsl.localhost"), "{}", unsafe_.log_text());
        let failed = RepoProblem::from_error("fatal: unable to read 'https://alice:s3cret@example.com/r.git'");
        assert!(!failed.log_text().contains("s3cret"));
        assert!(RepoProblem::Failed { message: "x".repeat(1000) }.log_text().len() <= 200);
        assert_eq!(short_name(Path::new("/home/me/secret-proj")), "secret-proj");
        assert!(!short_name(Path::new("/home/me/secret-proj")).contains("home"));
    }

    /// Windows: the top level Git for Windows prints for a WSL share (`//wsl.localhost/...`)
    /// matches the folder as Windows spells it (`\\wsl.localhost\...`): watcher events are
    /// matched with `starts_with`, the root with component equality.
    #[cfg(windows)]
    #[test]
    fn unc_toplevel_spellings_compare_equal() {
        let git = Path::new("//wsl.localhost/Ubuntu/home/me/proj");
        let win = Path::new(r"\\wsl.localhost\Ubuntu\home\me\proj");
        assert_eq!(git, win);
        assert!(Path::new(r"\\wsl.localhost\Ubuntu\home\me\proj\src\a.rs").starts_with(git));
    }
}

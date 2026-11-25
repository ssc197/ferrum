//! Git network operations: fetch, pull, push, sync (pull then push) and publish, as VS Code's
//! git extension runs them (`extensions/git`: `Repository.sync` / `pull` / `push` /
//! `fetchDefault` / `publish`).
//!
//! # Rules
//!
//! * **Trusted workspaces only.** [`run`] refuses to start anything while the workspace is
//!   untrusted (VS Code disables its git extension in Restricted Mode).
//! * **User operations.** They go through the module's one spawn path with the hardening of
//!   the parent module, as a *user* operation of a trusted workspace: the repository's hooks
//!   run (pre-push, post-merge, ... as in VS Code); fsmonitor stays off.
//! * **Never a terminal prompt.** `GIT_TERMINAL_PROMPT=0`, the askpass programs fail
//!   (`GIT_ASKPASS` / `SSH_ASKPASS` / `core.askPass` = `false`; empty on Windows), stdin is
//!   `/dev/null`. The user's credential helpers stay in force (the automatic reads of the
//!   parent module clear `credential.helper`; network operations do not): Git Credential
//!   Manager shows its own window, `store` / `cache` / `osxkeychain` / `libsecret` answer
//!   without one. SSH: when the user configured no SSH command of their own (environment
//!   `GIT_SSH_COMMAND` / `GIT_SSH`, the base environment of [`super::with_env`], or
//!   `core.sshCommand`), `GIT_SSH_COMMAND=ssh -o BatchMode=yes` (keys from the agent or
//!   without a passphrase work, nothing asks); with one of their own nothing is added.
//!   Authentication that needs a prompt therefore FAILS quickly, as [`NetErrorKind::Auth`].
//! * **No hard timeout, always cancellable.** A slow push keeps running for as long as it
//!   takes; [`Cancel::cancel`] kills the whole process tree (Unix: git runs in its own
//!   process group, which ssh / `git-remote-https` / hooks inherit, and the group is
//!   killed; Windows: the Job Object of `ferrum_platform::process`). The waiting thread
//!   blocks in `wait` (no polling).
//! * **No credentials in messages or logs.** Every line this module returns or logs goes
//!   through [`strip_credentials`] (`https://user:token@host/x` → `https://host/x`).

use super::{Mode, base_command, drain, os};
use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A network operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetOp {
    /// `git fetch` (the default remote).
    Fetch,
    /// `git pull [--rebase] --tags <remote> <upstream branch>`.
    Pull { rebase: bool },
    /// `git push <remote> <branch>:<upstream branch>`.
    Push,
    /// Pull, then push when the branch was ahead before the pull (VS Code's `git.sync`).
    Sync { rebase: bool },
    /// `git push -u <remote> <branch>` (VS Code's `git.publish`).
    Publish { remote: String },
}

impl NetOp {
    /// The plain command a user would type for it ("Open in Terminal").
    pub fn terminal_command(&self, branch: Option<&str>) -> String {
        match self {
            NetOp::Fetch => "git fetch".into(),
            NetOp::Pull { rebase: true } => "git pull --rebase".into(),
            NetOp::Pull { rebase: false } => "git pull".into(),
            NetOp::Push => "git push".into(),
            NetOp::Sync { rebase } => format!("git pull{} && git push", if *rebase { " --rebase" } else { "" }),
            NetOp::Publish { remote } => match branch {
                Some(b) => format!("git push -u {} {}", shell_word(remote), shell_word(b)),
                None => format!("git push -u {}", shell_word(remote)),
            },
        }
    }
}

/// A word for a POSIX shell / PowerShell command line (only names git accepts as remote /
/// branch names reach this; anything unusual is single-quoted).
fn shell_word(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./@+".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetErrorKind {
    /// Authentication was needed and failed (no credential helper / key could answer).
    Auth,
    /// The pull stopped with merge conflicts.
    Conflict,
    /// Local changes (or unmerged files) stop the pull.
    DirtyWorkTree,
    /// The remote refused the push (non-fast-forward, or a hook on either side).
    PushRejected,
    /// The branch has no upstream (sync / push need one).
    NoUpstream,
    /// The user cancelled.
    Cancelled,
    /// The workspace is not trusted: nothing was run.
    Restricted,
    /// Anything else (`message` is git's first meaningful line).
    Other,
}

/// Why a network operation failed. `message` is what VS Code would show (credentials
/// stripped); `url` the remote URL concerned (credentials stripped), when known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetError {
    pub kind: NetErrorKind,
    pub message: String,
    pub url: Option<String>,
}

impl NetError {
    fn new(kind: NetErrorKind, message: impl Into<String>) -> NetError {
        NetError { kind, message: message.into(), url: None }
    }
}

/// What a network operation did: its result and the lines for the "Git" output channel
/// (commands and their output, credentials stripped).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetOutcome {
    pub result: Result<(), NetError>,
    pub log: Vec<String>,
}

// ---- cancellation ------------------------------------------------------------------------

/// Cancels a running network operation: kills the git process tree it is waiting for and
/// makes it start nothing more. Cheap to clone; usable from any thread.
#[derive(Clone, Default)]
pub struct Cancel(Arc<CancelInner>);

#[derive(Default)]
struct CancelInner {
    cancelled: AtomicBool,
    running: Mutex<Option<Running>>,
}

struct Running {
    pid: u32,
    tree: ferrum_platform::process::ProcessTree,
}

impl Cancel {
    pub fn new() -> Cancel {
        Cancel::default()
    }

    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::SeqCst);
        let g = self.0.running.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = g.as_ref() {
            kill_tree(r);
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::SeqCst)
    }

    /// The process the operation is waiting for (tests).
    pub fn running_pid(&self) -> Option<u32> {
        self.0.running.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|r| r.pid)
    }
}

fn kill_tree(r: &Running) {
    if r.tree.kill() {
        return;
    }
    #[cfg(unix)]
    {
        // The child leads its own process group (`process_group(0)` at spawn); every
        // helper it started (ssh, git-remote-https, hooks) is in it unless it left on
        // purpose. The group exists as long as one member does: no stray pid is hit.
        // SAFETY: plain syscall with a negative pid (a process group).
        unsafe {
            libc::kill(-(r.pid as i32), libc::SIGKILL);
        }
    }
}

// ---- credentials -------------------------------------------------------------------------

/// `scheme://user:password@host/...` → `scheme://host/...` everywhere in `s` (also a bare
/// `user@` / token in a URL with a scheme). SCP-like SSH addresses (`git@host:x`) carry no
/// secret and are left alone.
pub fn strip_credentials(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("://") {
        // Scheme: the letters right before "://".
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        let end = tail.find(|c: char| c.is_whitespace() || c == '/' || c == '\'' || c == '"' || c == '>' || c == ')').unwrap_or(tail.len());
        let authority = &tail[..end];
        match authority.rfind('@') {
            Some(at) => out.push_str(&authority[at + 1..]),
            None => out.push_str(authority),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

// ---- ssh ---------------------------------------------------------------------------------

/// The `GIT_SSH_COMMAND` a network operation in `cwd` gets: `None` when the user configured
/// their own (environment, the base environment, `core.sshCommand`), else the batch-mode
/// default.
pub(super) fn ssh_command_for(cwd: &Path) -> Option<&'static str> {
    let own_env = |k: &str| {
        let in_base = super::THREAD_ENV.with(|e| {
            e.borrow().as_ref().is_some_and(|env| env.iter().any(|(n, v)| n == k && !v.is_empty()))
        });
        in_base || std::env::var_os(k).is_some_and(|v| !v.is_empty())
    };
    if own_env("GIT_SSH_COMMAND") || own_env("GIT_SSH") {
        return None;
    }
    let args = [os("config"), os("--get"), os("core.sshCommand")];
    let configured = base_command(cwd, &[], Mode::AUTO, &args)
        .ok()
        .and_then(|c| super::run_with_timeout(c, super::AUTO_TIMEOUT).ok())
        .is_some_and(|o| o.status.success() && !o.stdout.iter().all(u8::is_ascii_whitespace));
    if configured { None } else { Some(BATCH_SSH) }
}

/// What ssh runs as when the user configured nothing (no prompt, ever).
pub const BATCH_SSH: &str = "ssh -o BatchMode=yes";

// ---- running ---------------------------------------------------------------------------

struct Run<'a> {
    root: &'a Path,
    trusted: bool,
    cancel: &'a Cancel,
    log: Vec<String>,
}

struct Out {
    ok: bool,
    stdout: String,
    stderr: String,
}

impl Run<'_> {
    fn mode(&self) -> Mode {
        Mode { trusted: self.trusted, user_op: true, net: true }
    }

    /// A short local git query (config, rev-list): bounded like every automatic read.
    fn query(&self, args: &[&str]) -> Option<String> {
        let a: Vec<OsString> = args.iter().map(|s| os(s)).collect();
        let c = base_command(self.root, &[], Mode::auto(self.trusted), &a).ok()?;
        let o = super::run_with_timeout(c, super::AUTO_TIMEOUT).ok()?;
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
    }

    /// A network git command: no timeout, cancellable, logged.
    fn git(&mut self, args: &[String]) -> Result<Out, NetError> {
        if self.cancel.is_cancelled() {
            return Err(NetError::new(NetErrorKind::Cancelled, "Cancelled."));
        }
        self.log.push(strip_credentials(&format!("> git {}", args.join(" "))));
        let a: Vec<OsString> = args.iter().map(|s| os(s)).collect();
        let mut cmd = base_command(self.root, &[], self.mode(), &a).map_err(|e| NetError::new(NetErrorKind::Other, e))?;
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let (mut child, tree) = ferrum_platform::process::spawn_contained(&mut cmd).map_err(|e| {
            NetError::new(
                NetErrorKind::Other,
                if e.kind() == std::io::ErrorKind::NotFound { "git executable not found".to_string() } else { e.to_string() },
            )
        })?;
        {
            let mut g = self.cancel.0.running.lock().unwrap_or_else(|e| e.into_inner());
            *g = Some(Running { pid: child.id(), tree });
            // Cancelled between the check above and the registration: kill it now.
            if self.cancel.is_cancelled()
                && let Some(r) = g.as_ref()
            {
                kill_tree(r);
            }
        }
        let out_rx = child.stdout.take().map(drain);
        let err_rx = child.stderr.take().map(drain);
        let status = child.wait();
        // Done: a later Cancel must not signal a process group that no longer is ours.
        self.cancel.0.running.lock().unwrap_or_else(|e| e.into_inner()).take();
        // A helper that outlived git may hold the pipes: do not wait for it forever.
        let grab = |rx: Option<crossbeam_channel::Receiver<Vec<u8>>>| {
            rx.and_then(|r| r.recv_timeout(Duration::from_secs(2)).ok()).unwrap_or_default()
        };
        let stdout = strip_credentials(&String::from_utf8_lossy(&grab(out_rx)));
        let stderr = strip_credentials(&String::from_utf8_lossy(&grab(err_rx)));
        for l in stdout.lines().chain(stderr.lines()).filter(|l| !l.trim().is_empty()) {
            self.log.push(l.trim_end().to_string());
        }
        if self.cancel.is_cancelled() {
            self.log.push("Cancelled.".into());
            return Err(NetError::new(NetErrorKind::Cancelled, "Cancelled."));
        }
        let ok = status.map(|s| s.success()).map_err(|e| NetError::new(NetErrorKind::Other, e.to_string()))?;
        Ok(Out { ok, stdout, stderr })
    }

    fn branch(&self) -> Option<String> {
        self.query(&["symbolic-ref", "--short", "-q", "HEAD"]).filter(|b| !b.is_empty())
    }

    /// (remote, upstream branch name) of `branch`.
    fn upstream(&self, branch: &str) -> Option<(String, String)> {
        let remote = self.query(&["config", "--get", &format!("branch.{branch}.remote")])?;
        let merge = self.query(&["config", "--get", &format!("branch.{branch}.merge")])?;
        let name = merge.strip_prefix("refs/heads/").unwrap_or(&merge).to_string();
        (!remote.is_empty() && !name.is_empty()).then_some((remote, name))
    }

    fn remote_url(&self, remote: &str) -> Option<String> {
        self.query(&["remote", "get-url", remote]).map(|u| strip_credentials(&u))
    }

    fn fail(&self, out: &Out, kind: Kind, remote: Option<&str>) -> NetError {
        let mut e = classify(kind, &out.stdout, &out.stderr);
        if e.kind == NetErrorKind::Auth && e.url.is_none() {
            e.url = remote.and_then(|r| self.remote_url(r));
        }
        if e.kind == NetErrorKind::Auth {
            e.message = auth_message(e.url.as_deref());
        }
        e
    }

    fn pull(&mut self, rebase: bool, branch: &str) -> Result<(), NetError> {
        let up = self.upstream(branch);
        let mut args = vec!["pull".to_string()];
        if rebase {
            args.push("--rebase".into());
        }
        args.push("--tags".into());
        if let Some((remote, name)) = &up {
            args.push(remote.clone());
            args.push(name.clone());
        }
        let out = self.git(&args)?;
        if out.ok { Ok(()) } else { Err(self.fail(&out, Kind::Pull, up.as_ref().map(|u| u.0.as_str()))) }
    }

    fn push(&mut self, branch: &str) -> Result<(), NetError> {
        let Some((remote, name)) = self.upstream(branch) else {
            return Err(NetError::new(NetErrorKind::NoUpstream, format!("The branch '{branch}' has no remote branch.")));
        };
        let out = self.git(&["push".into(), remote.clone(), format!("{branch}:{name}")])?;
        if out.ok { Ok(()) } else { Err(self.fail(&out, Kind::Push, Some(&remote))) }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Fetch,
    Pull,
    Push,
}

/// "Git: Authentication failed for '<url>'. ..." (the remote URL without credentials).
pub fn auth_message(url: Option<&str>) -> String {
    match url {
        Some(u) => format!(
            "Git: Authentication failed for '{u}'. Configure a credential helper or SSH key, or run the command in the terminal."
        ),
        None => "Git: Authentication failed. Configure a credential helper or SSH key, or run the command in the terminal.".into(),
    }
}

/// VS Code's error codes for a failed network command (`extensions/git/src/git.ts`:
/// `pull`, `push`, `exec`), and the message its `handleError` shows (`commands.ts`).
fn classify(kind: Kind, stdout: &str, stderr: &str) -> NetError {
    let both = format!("{stdout}\n{stderr}");
    let lower = both.to_ascii_lowercase();
    let auth = lower.contains("authentication failed")
        || lower.contains("could not read username")
        || lower.contains("could not read password")
        || lower.contains("terminal prompts disabled")
        || lower.contains("permission denied (publickey")
        || lower.contains("invalid username or password")
        || lower.contains("unable to read askpass response");
    if auth {
        let url = quoted_after(&both, "Authentication failed for '")
            .or_else(|| quoted_after(&both, "could not read Username for '"))
            .or_else(|| quoted_after(&both, "could not read Password for '"))
            .map(|u| strip_credentials(&u));
        return NetError { kind: NetErrorKind::Auth, message: auth_message(url.as_deref()), url };
    }
    if kind == Kind::Pull {
        if stdout.lines().any(|l| l.starts_with("CONFLICT (")) || both.contains("Automatic merge failed") || both.contains("could not apply") {
            return NetError::new(NetErrorKind::Conflict, "There are merge conflicts. Resolve them before committing.");
        }
        let dirty = [
            "pulling is not possible because you have unmerged files",
            "cannot pull with rebase: you have unstaged changes",
            "your local changes to the following files would be overwritten",
            "please commit your changes or stash them",
            "cannot rebase: you have unstaged changes",
        ];
        if dirty.iter().any(|d| lower.contains(d)) {
            return NetError::new(NetErrorKind::DirtyWorkTree, "Please clean your repository working tree before checkout.");
        }
    }
    if kind == Kind::Push && (both.lines().any(|l| l.starts_with("error: failed to push some refs to")) || both.contains("! [rejected]")) {
        return NetError::new(NetErrorKind::PushRejected, "Can't push refs to remote. Try running \"Pull\" first to integrate your changes.");
    }
    let _ = Kind::Fetch;
    NetError::new(NetErrorKind::Other, format!("Git: {}", first_hint(stderr).or_else(|| first_hint(stdout)).unwrap_or_else(|| "Git error".into())))
}

fn quoted_after(s: &str, prefix: &str) -> Option<String> {
    let i = s.find(prefix)? + prefix.len();
    let rest = &s[i..];
    let end = rest.find('\'')?;
    Some(rest[..end].to_string())
}

/// VS Code's `handleError` hint: the first non-empty line, `error: ` removed. (Ferrum also
/// skips git's `hint:` lines, which precede the actual error for divergent branches.)
fn first_hint(s: &str) -> Option<String> {
    s.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("hint:"))
        .map(|l| l.strip_prefix("error: ").or_else(|| l.strip_prefix("fatal: ")).unwrap_or(l).to_string())
        .next()
}

/// Blocking: run `op` in the repository at `root` (see the module docs). `trusted` must be
/// the workspace's trust decision: an untrusted workspace runs nothing.
pub fn run(root: &Path, op: &NetOp, trusted: bool, cancel: &Cancel) -> NetOutcome {
    let mut r = Run { root, trusted, cancel, log: Vec::new() };
    let result = if !trusted {
        Err(NetError::new(NetErrorKind::Restricted, "Git network operations are disabled in Restricted Mode."))
    } else {
        run_op(&mut r, op)
    };
    NetOutcome { result, log: r.log }
}

fn run_op(r: &mut Run, op: &NetOp) -> Result<(), NetError> {
    match op {
        NetOp::Fetch => {
            let out = r.git(&["fetch".into()])?;
            if out.ok {
                Ok(())
            } else {
                let remote = r.branch().and_then(|b| r.upstream(&b)).map(|u| u.0).or_else(|| super::list_remotes(r.root).into_iter().next());
                Err(r.fail(&out, Kind::Fetch, remote.as_deref()))
            }
        }
        NetOp::Pull { rebase } => {
            let branch = r.branch().ok_or_else(|| NetError::new(NetErrorKind::Other, "Git: You are not currently on a branch."))?;
            r.pull(*rebase, &branch)
        }
        NetOp::Push => {
            let branch = r.branch().ok_or_else(|| NetError::new(NetErrorKind::Other, "Git: You are not currently on a branch."))?;
            r.push(&branch)
        }
        NetOp::Sync { rebase } => {
            let branch = r.branch().ok_or_else(|| NetError::new(NetErrorKind::Other, "Git: You are not currently on a branch."))?;
            if r.upstream(&branch).is_none() {
                return Err(NetError::new(NetErrorKind::NoUpstream, format!("The branch '{branch}' has no remote branch.")));
            }
            // VS Code pushes when the branch was ahead BEFORE the pull.
            let ahead = r.query(&["rev-list", "--count", "@{upstream}..HEAD"]).and_then(|n| n.parse::<u64>().ok()).unwrap_or(1);
            r.pull(*rebase, &branch)?;
            if ahead > 0 { r.push(&branch) } else { Ok(()) }
        }
        NetOp::Publish { remote } => {
            let branch = r.branch().ok_or_else(|| NetError::new(NetErrorKind::Other, "Git: You are not currently on a branch."))?;
            if remote.starts_with('-') || branch.starts_with('-') {
                return Err(NetError::new(NetErrorKind::Other, "Git: invalid remote or branch name"));
            }
            let out = r.git(&["push".into(), "-u".into(), remote.clone(), branch.clone()])?;
            if out.ok { Ok(()) } else { Err(r.fail(&out, Kind::Push, Some(remote))) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn ident(r: &Path) {
        git(r, &["config", "user.name", "Test"]);
        git(r, &["config", "user.email", "t@example.com"]);
        git(r, &["config", "commit.gpgsign", "false"]);
        git(r, &["config", "core.autocrlf", "false"]);
    }

    /// `origin` (bare), `a` (the user's clone, upstream set) and `b` (another clone that
    /// pushes commits the user does not have yet).
    struct Fx {
        _d: tempfile::TempDir,
        origin: PathBuf,
        a: PathBuf,
        b: PathBuf,
    }

    fn fx() -> Fx {
        let d = tempfile::tempdir().unwrap();
        let root = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let origin = root.join("origin.git");
        git(&root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
        let a = root.join("a");
        fs::create_dir(&a).unwrap();
        git(&a, &["init", "-q", "-b", "main"]);
        ident(&a);
        fs::write(a.join("f.txt"), "base\n").unwrap();
        git(&a, &["add", "-A"]);
        git(&a, &["commit", "-qm", "base"]);
        git(&a, &["remote", "add", "origin", origin.to_str().unwrap()]);
        git(&a, &["push", "-q", "-u", "origin", "main"]);
        git(&root, &["clone", "-q", origin.to_str().unwrap(), "b"]);
        let b = root.join("b");
        ident(&b);
        Fx { _d: d, origin, a, b }
    }

    fn commit(r: &Path, file: &str, text: &str) {
        fs::write(r.join(file), text).unwrap();
        git(r, &["add", "-A"]);
        git(r, &["commit", "-qm", file]);
    }

    fn ab(r: &Path) -> (u32, u32) {
        let st = super::super::read_state(r, false).unwrap();
        (st.branch.ahead, st.branch.behind)
    }

    #[test]
    fn strips_credentials_from_urls_only() {
        assert_eq!(strip_credentials("https://user:pa55@host.example/x.git"), "https://host.example/x.git");
        assert_eq!(strip_credentials("fatal: unable to access 'https://tok3n@github.com/o/r.git/': 403"), "fatal: unable to access 'https://github.com/o/r.git/': 403");
        assert_eq!(strip_credentials("git@github.com:o/r.git and ssh://git@h:22/r"), "git@github.com:o/r.git and ssh://h:22/r");
        assert_eq!(strip_credentials("no url here"), "no url here");
        assert_eq!(strip_credentials("two http://a:b@x/1 http://c@y/2"), "two http://x/1 http://y/2");
    }

    #[test]
    fn classifies_like_vscode() {
        let e = classify(Kind::Push, "", " ! [rejected]        main -> main (fetch first)\nerror: failed to push some refs to '/tmp/o.git'\n");
        assert_eq!(e.kind, NetErrorKind::PushRejected);
        let e = classify(Kind::Pull, "Auto-merging f.txt\nCONFLICT (content): Merge conflict in f.txt\n", "Automatic merge failed; fix conflicts and then commit the result.\n");
        assert_eq!(e.kind, NetErrorKind::Conflict);
        let e = classify(Kind::Pull, "", "error: Your local changes to the following files would be overwritten by merge:\n\tf.txt\n");
        assert_eq!(e.kind, NetErrorKind::DirtyWorkTree);
        let e = classify(Kind::Fetch, "", "fatal: could not read Username for 'https://u:secret@h.example': terminal prompts disabled\n");
        assert_eq!(e.kind, NetErrorKind::Auth);
        assert_eq!(e.url.as_deref(), Some("https://h.example"));
        assert!(!e.message.contains("secret"));
        let e = classify(Kind::Pull, "", "hint: You have divergent branches and need to specify how to reconcile them.\nfatal: Need to specify how to reconcile divergent branches.\n");
        assert_eq!(e.message, "Git: Need to specify how to reconcile divergent branches.");
    }

    #[test]
    fn untrusted_runs_nothing() {
        let f = fx();
        commit(&f.b, "g.txt", "g\n");
        git(&f.b, &["push", "-q"]);
        let out = run(&f.a, &NetOp::Fetch, false, &Cancel::new());
        assert_eq!(out.result.unwrap_err().kind, NetErrorKind::Restricted);
        assert!(out.log.is_empty());
        assert_eq!(ab(&f.a), (0, 0));
    }

    #[test]
    fn fetch_then_sync_pulls_and_pushes() {
        let f = fx();
        commit(&f.b, "g.txt", "g\n");
        commit(&f.b, "h.txt", "h\n");
        git(&f.b, &["push", "-q"]);
        commit(&f.a, "mine.txt", "m\n");
        let out = run(&f.a, &NetOp::Fetch, true, &Cancel::new());
        assert!(out.result.is_ok(), "{out:?}");
        assert_eq!(ab(&f.a), (1, 2));
        // Divergent with no pull.rebase config: like VS Code the pull uses the user's
        // configuration; configure merge for this repository.
        git(&f.a, &["config", "pull.rebase", "false"]);
        let out = run(&f.a, &NetOp::Sync { rebase: false }, true, &Cancel::new());
        assert!(out.result.is_ok(), "{out:?}");
        assert!(out.log.iter().any(|l| l.starts_with("> git pull --tags origin main")), "{:?}", out.log);
        assert!(out.log.iter().any(|l| l.starts_with("> git push origin main:main")), "{:?}", out.log);
        assert_eq!(ab(&f.a), (0, 0));
        assert!(git(&f.origin, &["log", "--oneline", "main"]).contains("mine.txt"));
    }

    #[test]
    fn sync_with_rebase_and_nothing_ahead_does_not_push() {
        let f = fx();
        commit(&f.b, "g.txt", "g\n");
        git(&f.b, &["push", "-q"]);
        let out = run(&f.a, &NetOp::Sync { rebase: true }, true, &Cancel::new());
        assert!(out.result.is_ok(), "{out:?}");
        assert!(out.log.iter().any(|l| l.starts_with("> git pull --rebase --tags origin main")));
        assert!(!out.log.iter().any(|l| l.starts_with("> git push")), "{:?}", out.log);
        assert_eq!(ab(&f.a), (0, 0));
    }

    #[test]
    fn conflicting_pull_stops_and_does_not_push() {
        let f = fx();
        commit(&f.b, "f.txt", "theirs\n");
        git(&f.b, &["push", "-q"]);
        commit(&f.a, "f.txt", "mine\n");
        git(&f.a, &["config", "pull.rebase", "false"]);
        let before = git(&f.origin, &["rev-parse", "main"]);
        let out = run(&f.a, &NetOp::Sync { rebase: false }, true, &Cancel::new());
        let e = out.result.unwrap_err();
        assert_eq!(e.kind, NetErrorKind::Conflict, "{e:?} {:?}", out.log);
        assert!(!out.log.iter().any(|l| l.starts_with("> git push")));
        assert_eq!(git(&f.origin, &["rev-parse", "main"]), before);
    }

    #[test]
    fn dirty_worktree_pull_is_reported() {
        let f = fx();
        commit(&f.b, "f.txt", "theirs\n");
        git(&f.b, &["push", "-q"]);
        fs::write(f.a.join("f.txt"), "local edit\n").unwrap();
        let out = run(&f.a, &NetOp::Pull { rebase: false }, true, &Cancel::new());
        assert_eq!(out.result.unwrap_err().kind, NetErrorKind::DirtyWorkTree, "{:?}", out.log);
    }

    #[test]
    fn rejected_push_is_reported() {
        let f = fx();
        commit(&f.b, "g.txt", "g\n");
        git(&f.b, &["push", "-q"]);
        commit(&f.a, "mine.txt", "m\n");
        let out = run(&f.a, &NetOp::Push, true, &Cancel::new());
        let e = out.result.unwrap_err();
        assert_eq!(e.kind, NetErrorKind::PushRejected, "{e:?} {:?}", out.log);
        assert_eq!(e.message, "Can't push refs to remote. Try running \"Pull\" first to integrate your changes.");
    }

    #[test]
    fn publish_sets_the_upstream() {
        let f = fx();
        git(&f.a, &["switch", "-q", "-c", "feature"]);
        commit(&f.a, "x.txt", "x\n");
        let st = super::super::read_state(&f.a, false).unwrap();
        assert_eq!((st.branch.upstream.clone(), st.branch.remotes.clone()), (None, vec!["origin".to_string()]));
        assert_eq!(run(&f.a, &NetOp::Push, true, &Cancel::new()).result.unwrap_err().kind, NetErrorKind::NoUpstream);
        let out = run(&f.a, &NetOp::Publish { remote: "origin".into() }, true, &Cancel::new());
        assert!(out.result.is_ok(), "{out:?}");
        let st = super::super::read_state(&f.a, false).unwrap();
        assert_eq!(st.branch.upstream.as_deref(), Some("origin/feature"));
        assert!(st.branch.remotes.is_empty());
    }

    #[test]
    fn auth_failure_fails_fast_without_leaking_the_password() {
        // A loopback HTTP server that always wants credentials (no real network).
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                use std::io::{Read, Write};
                let mut s = s;
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                let _ = s.write_all(b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"x\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
        });
        let f = fx();
        git(&f.a, &["remote", "set-url", "origin", &format!("http://alice:s3cret@127.0.0.1:{port}/r.git")]);
        let t = std::time::Instant::now();
        let out = run(&f.a, &NetOp::Fetch, true, &Cancel::new());
        assert!(t.elapsed() < Duration::from_secs(20));
        let e = out.result.unwrap_err();
        assert_eq!(e.kind, NetErrorKind::Auth, "{e:?} {:?}", out.log);
        assert!(e.url.as_deref().is_some_and(|u| u.starts_with(&format!("http://127.0.0.1:{port}/r.git"))), "{e:?}");
        assert!(e.message.starts_with(&format!("Git: Authentication failed for 'http://127.0.0.1:{port}/r.git")), "{}", e.message);
        assert!(!e.message.contains("s3cret") && !e.message.contains("alice"), "{}", e.message);
        assert!(out.log.iter().all(|l| !l.contains("s3cret")), "{:?}", out.log);
    }

    #[cfg(unix)]
    #[test]
    fn cancel_kills_the_process_tree() {
        // A remote whose transport hangs: `ext::` is disabled, so use a fake ssh that sleeps.
        let f = fx();
        let d = tempfile::tempdir().unwrap();
        let marker = d.path().join("pid");
        let fake = d.path().join("fake-ssh");
        fs::write(&fake, format!("#!/bin/sh\necho $$ > {}\nexec sleep 600\n", marker.display())).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        }
        git(&f.a, &["remote", "set-url", "origin", "ssh://example.invalid/r.git"]);
        git(&f.a, &["config", "core.sshCommand", fake.to_str().unwrap()]);
        let cancel = Cancel::new();
        let c2 = cancel.clone();
        let root = f.a.clone();
        let h = std::thread::spawn(move || run(&root, &NetOp::Fetch, true, &c2));
        let t = std::time::Instant::now();
        while !marker.exists() && t.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let ssh_pid: i32 = fs::read_to_string(&marker).unwrap().trim().parse().unwrap();
        cancel.cancel();
        let out = h.join().unwrap();
        assert_eq!(out.result.unwrap_err().kind, NetErrorKind::Cancelled);
        assert!(t.elapsed() < Duration::from_secs(20));
        // The fake ssh (a grandchild of the git we started) is gone too.
        let t = std::time::Instant::now();
        // SAFETY: signal 0 only checks for existence.
        while unsafe { libc::kill(ssh_pid, 0) } == 0 && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_ne!(unsafe { libc::kill(ssh_pid, 0) }, 0, "the ssh helper survived the cancel");
    }

    #[test]
    fn ssh_batch_mode_only_without_a_user_ssh_command() {
        let f = fx();
        assert_eq!(super::super::with_env(None, || ssh_command_for(&f.a)), if std::env::var_os("GIT_SSH_COMMAND").is_some() || std::env::var_os("GIT_SSH").is_some() { None } else { Some(BATCH_SSH) });
        let env: super::super::GitEnv = Arc::new(vec![("GIT_SSH_COMMAND".into(), "my-ssh".into())]);
        assert_eq!(super::super::with_env(Some(env), || ssh_command_for(&f.a)), None);
        git(&f.a, &["config", "core.sshCommand", "ssh -i key"]);
        assert_eq!(super::super::with_env(None, || ssh_command_for(&f.a)), None);
    }

    #[test]
    fn terminal_commands() {
        assert_eq!(NetOp::Push.terminal_command(None), "git push");
        assert_eq!(NetOp::Publish { remote: "origin".into() }.terminal_command(Some("feat/x")), "git push -u origin feat/x");
        assert_eq!(NetOp::Publish { remote: "o r".into() }.terminal_command(Some("b")), "git push -u 'o r' b");
    }
}

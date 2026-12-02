//! Real temporary git repositories for the agent-worktrees tests, fully isolated from the
//! developer's repositories and git configuration.
//!
//! Safety: every git process the fixture starts runs with `GIT_CEILING_DIRECTORIES` set to
//! the fixture's directory, without any inherited `GIT_*` variable, with an isolated `HOME`
//! and global config, and only in a directory that lies inside the fixture (checked after
//! canonicalisation; anything else panics). Code under test runs through [`isolated`], which
//! hands the same variables to `ferrum_workspace::git`.
#![allow(dead_code)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;

pub struct Fixture {
    pub dir: tempfile::TempDir,
    pub main: PathBuf,
    pub origin: PathBuf,
    pub outside: PathBuf,
    pub home: PathBuf,
    children: Vec<Child>,
}

/// The isolated environment for git processes under `base` (see [`Fixture::git_env`]).
fn env_for(base: &Path) -> Vec<(OsString, OsString)> {
    let home = base.join("home");
    let global = if cfg!(windows) { home.join("empty.gitconfig").into_os_string() } else { OsString::from("/dev/null") };
    vec![
        ("HOME".into(), home.clone().into_os_string()),
        ("XDG_CONFIG_HOME".into(), home.join(".config").into_os_string()),
        ("GIT_CONFIG_GLOBAL".into(), global),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ("GIT_CEILING_DIRECTORIES".into(), base.as_os_str().to_owned()),
    ]
}

fn canon(p: &Path) -> PathBuf {
    ferrum_platform::paths::canonicalize(p).unwrap_or_else(|e| panic!("fixture: cannot resolve {}: {e}", p.display()))
}

/// Runs git in `dir` with the isolated environment of `base`, `GIT_CEILING_DIRECTORIES=<base>`,
/// every inherited `GIT_*` variable removed (`GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, ...),
/// fixed author/committer and dates. Panics unless `dir` is absolute and inside `base`, and
/// with git's stderr when git fails. Returns stdout.
pub fn git(base: &Path, dir: &Path, args: &[&str]) -> String {
    assert!(base.is_absolute(), "fixture: base {} is not absolute", base.display());
    assert!(dir.is_absolute(), "fixture: refusing relative directory {}", dir.display());
    let (b, d) = (canon(base), canon(dir));
    assert!(
        ferrum_platform::paths::starts_with(&d, &b),
        "fixture: refusing to run git in {} (outside {})",
        d.display(),
        b.display()
    );
    let mut c = Command::new("git");
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("GIT_") {
            c.env_remove(&k);
        }
    }
    c.envs(env_for(&b))
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .current_dir(&d)
        .args(args)
        .stdin(Stdio::null());
    let out = c.output().expect("fixture: cannot run git");
    assert!(
        out.status.success(),
        "fixture: git {args:?} in {} failed: {}",
        d.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Run `f` with `ferrum_workspace::git::with_env(Some(git_env))`, so the code under test never
/// reads the developer's git config and never discovers a repository above the fixture.
pub fn isolated<R>(fx: &Fixture, f: impl FnOnce() -> R) -> R {
    ferrum_workspace::git::with_env(Some(Arc::new(fx.git_env())), f)
}

fn write(p: &Path, text: &str) {
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(p, text).unwrap();
}

/// Bare `origin`; clone `main` with `.gitignore` "target/\n", `README.md` and `src/lib.rs`,
/// two commits, pushed, `origin/HEAD` set; `outside/keep.txt` (8 MiB) beside the clone.
pub fn repo() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = canon(tmp.path());
    let home = root.join("home");
    std::fs::create_dir_all(home.join(".config")).unwrap();
    if cfg!(windows) {
        std::fs::write(home.join("empty.gitconfig"), "").unwrap();
    }
    let fx = Fixture {
        main: root.join("main"),
        origin: root.join("origin.git"),
        outside: root.join("outside"),
        home,
        dir: tmp,
        children: Vec::new(),
    };
    fx.git(&root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
    fx.git(&root, &["clone", "-q", "origin.git", "main"]);
    let m = &fx.main;
    fx.git(m, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    write(&m.join(".gitignore"), "target/\n");
    write(&m.join("README.md"), "# fixture\n");
    fx.git(m, &["add", "--", ".gitignore", "README.md"]);
    fx.git(m, &["commit", "-q", "-m", "first"]);
    write(&m.join("src/lib.rs"), "pub fn f() {}\n");
    fx.git(m, &["add", "--", "src/lib.rs"]);
    fx.git(m, &["commit", "-q", "-m", "second"]);
    fx.git(m, &["push", "-q", "-u", "origin", "main"]);
    fx.git(m, &["remote", "set-head", "origin", "main"]);
    std::fs::create_dir_all(&fx.outside).unwrap();
    std::fs::write(fx.outside.join("keep.txt"), vec![b'k'; 8 << 20]).unwrap();
    fx
}

impl Fixture {
    pub fn root(&self) -> PathBuf {
        canon(self.dir.path())
    }

    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        git(&self.root(), dir, args)
    }

    /// HOME=<home>, XDG_CONFIG_HOME=<home>/.config, GIT_CONFIG_GLOBAL=/dev/null (Windows: an
    /// empty file), GIT_CONFIG_NOSYSTEM=1, GIT_CEILING_DIRECTORIES=<fixture dir>.
    pub fn git_env(&self) -> Vec<(OsString, OsString)> {
        env_for(&self.root())
    }

    /// `git worktree add .claude/worktrees/<name> -b <branch> main`.
    pub fn add(&self, name: &str, branch: &str) -> PathBuf {
        let rel = format!(".claude/worktrees/{name}");
        self.git(&self.main, &["worktree", "add", "-q", "-b", branch, &rel, "main"]);
        self.main.join(".claude").join("worktrees").join(name)
    }

    /// `git worktree add <fixture>/wt-<name> -b <branch> main` (a "user" worktree).
    pub fn add_outside(&self, name: &str, branch: &str) -> PathBuf {
        let p = self.root().join(format!("wt-{name}"));
        let ps = p.to_str().expect("fixture paths are UTF-8");
        self.git(&self.main, &["worktree", "add", "-q", "-b", branch, ps, "main"]);
        p
    }

    /// Write `file` (relative to `wt`), commit it with `msg`; the full oid.
    pub fn commit(&self, wt: &Path, file: &str, text: &str, msg: &str) -> String {
        write(&wt.join(file), text);
        self.git(wt, &["add", "--", file]);
        self.git(wt, &["commit", "-q", "-m", msg]);
        self.git(wt, &["rev-parse", "HEAD"]).trim().to_string()
    }

    /// Branch `claude/<name>` with one commit, cherry-picked onto main (new oid, same patch)
    /// and pushed.
    pub fn merged(&self, name: &str) -> PathBuf {
        let wt = self.add(name, &format!("claude/{name}"));
        let oid = self.commit(&wt, &format!("src/{name}.rs"), "pub fn g() {}\n", &format!("add {name}"));
        // `-x` changes the message, so the copy gets a new oid even with fixed dates.
        self.git(&self.main, &["cherry-pick", "-x", &oid]);
        let copy = self.git(&self.main, &["rev-parse", "HEAD"]).trim().to_string();
        assert_ne!(copy, oid, "fixture: the cherry-pick must create a new commit");
        self.git(&self.main, &["push", "-q", "origin", "main"]);
        wt
    }

    /// Branch `claude/<name>` with one commit "add parser" (`src/parser.rs`) that is not on main.
    pub fn unmerged(&self, name: &str) -> PathBuf {
        let wt = self.add(name, &format!("claude/{name}"));
        self.commit(&wt, "src/parser.rs", "pub fn parse() {}\n", "add parser");
        wt
    }

    /// Branch `claude/<name>` with two commits; main gets ONE commit with their combined
    /// change (`git merge --squash`), pushed.
    pub fn squashed(&self, name: &str) -> PathBuf {
        let branch = format!("claude/{name}");
        let wt = self.add(name, &branch);
        self.commit(&wt, &format!("src/{name}_a.rs"), "pub fn a() {}\n", &format!("{name}: part one"));
        self.commit(&wt, &format!("src/{name}_b.rs"), "pub fn b() {}\n", &format!("{name}: part two"));
        self.git(&self.main, &["merge", "-q", "--squash", &branch]);
        self.git(&self.main, &["commit", "-q", "-m", &format!("squashed {name}")]);
        self.git(&self.main, &["push", "-q", "origin", "main"]);
        wt
    }

    /// `merged`, then `README.md` modified and `notes.txt` untracked.
    pub fn dirty(&self, name: &str) -> PathBuf {
        let wt = self.merged(name);
        write(&wt.join("README.md"), "# fixture\nedited\n");
        write(&wt.join("notes.txt"), "notes\n");
        wt
    }

    /// `merged`, locked with reason "claude agent pid <pid>" for a live `sleep 600` child.
    #[cfg(unix)]
    pub fn live_locked(&mut self, name: &str) -> (PathBuf, u32) {
        let wt = self.merged(name);
        let child = Command::new("sleep")
            .arg("600")
            .current_dir(self.root())
            .stdin(Stdio::null())
            .spawn()
            .expect("fixture: cannot start sleep");
        let pid = child.id();
        self.children.push(child);
        self.lock(&wt, &format!("claude agent pid {pid}"));
        (wt, pid)
    }

    /// `merged`, locked with reason "claude agent pid <pid>" for a `true` that has exited and
    /// been reaped.
    #[cfg(unix)]
    pub fn dead_locked(&self, name: &str) -> (PathBuf, u32) {
        let wt = self.merged(name);
        let mut child = Command::new("true").current_dir(self.root()).spawn().expect("fixture: cannot start true");
        let pid = child.id();
        child.wait().unwrap();
        self.lock(&wt, &format!("claude agent pid {pid}"));
        (wt, pid)
    }

    /// `<wt>/target/` with three 1 MiB files `a`, `b`, `c`; on Unix also the symlink
    /// `target/escape -> <outside>` (8 MiB behind it). Returns the `target` path.
    pub fn with_target(&self, wt: &Path) -> PathBuf {
        let t = wt.join("target");
        assert!(ferrum_platform::paths::starts_with(&canon(wt), &self.root()), "fixture: {} is outside", wt.display());
        std::fs::create_dir_all(&t).unwrap();
        for n in ["a", "b", "c"] {
            std::fs::write(t.join(n), vec![b't'; 1 << 20]).unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&self.outside, t.join("escape")).unwrap();
        t
    }

    /// `git worktree lock --reason <reason> <wt>` (no reason when empty).
    pub fn lock(&self, wt: &Path, reason: &str) {
        let ps = wt.to_str().expect("fixture paths are UTF-8");
        if reason.is_empty() {
            self.git(&self.main, &["worktree", "lock", ps]);
        } else {
            self.git(&self.main, &["worktree", "lock", "--reason", reason, ps]);
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for c in &mut self.children {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

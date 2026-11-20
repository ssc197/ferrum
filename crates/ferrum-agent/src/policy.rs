//! The policy engine: every request the agent makes of the editor (read / write a file,
//! run a command) and every permission request it relays passes through here before the
//! [`crate::host::Host`] sees it. Pure logic over a [`FsProbe`], so every rule is unit-tested.
//!
//! Stance:
//! * Untrusted workspace: no agent at all (every request denied; the runtime refuses to
//!   start a session).
//! * Paths: absolute, no `.` / `..`, resolved to their REAL location (links followed by
//!   the OS, then compared component-wise with the canonical workspace roots); anything
//!   outside the roots is denied; the editor's own config / state / journal directories
//!   and the user's credential stores are denied even inside a root; secret-looking files
//!   need permission to READ; execution / approval control files (`.git/**` internals are
//!   refused outright; `.vscode`, agent settings, CI workflows, hooks, agent instruction
//!   files) need permission to WRITE.
//! * Commands: argv only, never a shell command line built by the editor; every command
//!   asks, showing the exact argv / cwd / env names, unless a USER-settings allowlist rule
//!   matches it AND it is not classified dangerous (dangerous commands always ask).
//! * Content (files, tool output, web pages) is data: nothing an agent sends can grant a
//!   permission, change this policy or extend the allowlist. Grants come only from the
//!   user's answers ([`Policy::grant`]) and the user settings ([`PolicyConfig::from_user_settings`]).

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::glob;

/// Settings keys the agent feature reads. They are USER-settings only: the app must read
/// them from the user layer and ignore any workspace / folder value, trusted or not (a
/// repository must never be able to widen what an agent may do).
pub const USER_ONLY_SETTING_KEYS: &[&str] = &[
    "agent.terminal.autoApprove",
    "agent.sensitivePaths",
    "agent.customAgents",
    "agent.limits",
    "agent.allowShellCommandLines",
];

/// Limits per session / turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Largest `fs/write_text_file` content.
    pub max_write_bytes: usize,
    /// Largest read answer.
    pub max_read_bytes: usize,
    /// Distinct files an agent may write in one turn before the user confirms once.
    pub max_files_per_turn: usize,
    /// Concurrent terminals per session.
    pub max_terminals: usize,
    /// Output retained per terminal (the agent's `outputByteLimit` is capped to this).
    pub max_terminal_output: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_write_bytes: 4 << 20,
            max_read_bytes: 8 << 20,
            max_files_per_turn: 25,
            max_terminals: 8,
            max_terminal_output: 4 << 20,
        }
    }
}

/// One user allowlist rule: a program (bare name compared with the resolved program's
/// file name, or an absolute path compared exactly) and a required argument prefix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllowRule {
    pub program: String,
    pub args_prefix: Vec<String>,
}

impl AllowRule {
    /// Parse `"cargo test"` / `"/usr/bin/make -j8"` (whitespace separated; no quoting:
    /// rules are simple on purpose).
    pub fn parse(s: &str) -> Option<AllowRule> {
        let mut it = s.split_whitespace().map(str::to_string);
        let program = it.next()?;
        Some(AllowRule { program, args_prefix: it.collect() })
    }

    fn matches(&self, program: &Path, args: &[String]) -> bool {
        let name_ok = if Path::new(&self.program).is_absolute() {
            program == Path::new(&self.program)
        } else {
            program.file_name().and_then(|n| n.to_str()).is_some_and(|n| n == self.program || strip_exe(n) == self.program)
        };
        name_ok && args.len() >= self.args_prefix.len() && self.args_prefix.iter().zip(args).all(|(a, b)| a == b)
    }
}

fn strip_exe(n: &str) -> &str {
    n.strip_suffix(".exe").or_else(|| n.strip_suffix(".EXE")).unwrap_or(n)
}

/// Policy inputs. Built by the app from trust state, workspace folders and USER settings.
#[derive(Clone, Debug, Default)]
pub struct PolicyConfig {
    /// Workspace trust of the folder the agent works in.
    pub trusted: bool,
    /// Canonical workspace roots (the session's root set).
    pub roots: Vec<PathBuf>,
    /// The editor's own config / state / journal directories (always denied).
    pub editor_dirs: Vec<PathBuf>,
    /// The user's home (credential stores below it are always denied).
    pub home: Option<PathBuf>,
    /// Extra write-protected locations the app computes (a `.git` file's `gitdir:`,
    /// `core.hooksPath`).
    pub protected: Vec<PathBuf>,
    /// User-marked sensitive globs (relative to a root, or a bare name).
    pub sensitive: Vec<String>,
    pub allowlist: Vec<AllowRule>,
    /// Permit `terminal/create` with a whole command line in `command` (run through
    /// `/bin/sh -c` / `cmd /c` after an always-dangerous prompt). Default off.
    pub allow_shell_lines: bool,
    pub limits: Limits,
}

impl PolicyConfig {
    /// Read the user-only keys (see [`USER_ONLY_SETTING_KEYS`]) from the USER settings
    /// layer (a JSON object, dotted keys or nested). Unknown / malformed values are ignored.
    pub fn from_user_settings(&mut self, user: &Value) {
        let get = |k: &str| -> Option<&Value> {
            user.get(k).or_else(|| {
                let mut cur = user;
                for p in k.split('.') {
                    cur = cur.get(p)?;
                }
                Some(cur)
            })
        };
        if let Some(rules) = get("agent.terminal.autoApprove").and_then(Value::as_array) {
            self.allowlist = rules.iter().filter_map(Value::as_str).filter_map(AllowRule::parse).collect();
        }
        if let Some(globs) = get("agent.sensitivePaths").and_then(Value::as_array) {
            self.sensitive = globs.iter().filter_map(Value::as_str).map(str::to_string).collect();
        }
        if let Some(b) = get("agent.allowShellCommandLines").and_then(Value::as_bool) {
            self.allow_shell_lines = b;
        }
        if let Some(l) = get("agent.limits") {
            let n = |k: &str| l.get(k).and_then(Value::as_u64);
            if let Some(v) = n("maxWriteBytes") {
                self.limits.max_write_bytes = v as usize;
            }
            if let Some(v) = n("maxFilesPerTurn") {
                self.limits.max_files_per_turn = v as usize;
            }
            if let Some(v) = n("maxTerminals") {
                self.limits.max_terminals = v as usize;
            }
        }
    }
}

/// What the file system says about a path (tests use a fake).
pub trait FsProbe {
    /// `std::fs::canonicalize` of an EXISTING path.
    fn canonicalize(&self, p: &Path) -> std::io::Result<PathBuf>;
    /// `symlink_metadata` (not following a final link).
    fn meta(&self, p: &Path) -> Option<FsMeta>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct FsMeta {
    pub is_symlink: bool,
    pub is_dir: bool,
    pub hard_links: u64,
    pub len: u64,
}

/// The real file system.
pub struct StdFs;

impl FsProbe for StdFs {
    fn canonicalize(&self, p: &Path) -> std::io::Result<PathBuf> {
        ferrum_platform::paths::canonicalize(p)
    }

    fn meta(&self, p: &Path) -> Option<FsMeta> {
        let m = std::fs::symlink_metadata(p).ok()?;
        #[cfg(unix)]
        let links = std::os::unix::fs::MetadataExt::nlink(&m);
        #[cfg(not(unix))]
        let links = 1;
        Some(FsMeta { is_symlink: m.file_type().is_symlink(), is_dir: m.is_dir(), hard_links: links, len: m.len() })
    }
}

/// Ground truth about a requested path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathFacts {
    pub requested: PathBuf,
    /// Real location (existing prefix canonicalized + the rest).
    pub real: PathBuf,
    pub exists: bool,
    pub is_symlink: bool,
    pub hard_links: u64,
    pub len: u64,
    /// The root that contains `real`, and `real` relative to it (`/`-separated).
    pub root: Option<(PathBuf, String)>,
}

/// Read or write.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Access {
    Read,
    Write,
}

/// The policy's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// Ask the user. `dangerous`: the allow choice needs deliberate action (never the
    /// default, not reachable by a plain Enter).
    Ask { title: String, facts: Vec<String>, dangerous: bool },
    Deny(String),
}

impl Verdict {
    pub fn is_allow(&self) -> bool {
        matches!(self, Verdict::Allow)
    }
}

/// Why a command needs extra care.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandRisk {
    Dangerous(String),
    Network(String),
}

/// Ground truth about a requested command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandFacts {
    /// Exact argv the Host will execute (argv[0] = the resolved absolute program).
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    /// Names of the environment variables the agent sets (values are not shown: they may
    /// be secrets; the prompt says how many).
    pub env_names: Vec<String>,
    pub risks: Vec<CommandRisk>,
    /// The program lies inside the workspace (a project script or build output).
    pub program_in_workspace: bool,
    /// Run through a shell (only with `allow_shell_lines`).
    pub via_shell: bool,
}

impl CommandFacts {
    pub fn dangerous(&self) -> bool {
        self.via_shell || self.risks.iter().any(|r| matches!(r, CommandRisk::Dangerous(_)))
    }
}

/// How a command was approved (recorded in the activity log).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Approval {
    User,
    UserForSession,
    Allowlisted,
}

/// What the user granted "for this session" (exact targets only).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Grant {
    Path(Access, PathBuf),
    Command(Vec<String>, PathBuf),
    /// The "more than N files this turn" confirmation (reset every turn).
    ManyFiles,
}

/// Names that look like credentials / secrets (read needs permission).
const SECRET_GLOBS: &[&str] = &[
    ".env", ".env.*", "*.env", ".envrc", "*.pem", "*.key", "*.p12", "*.pfx", "*.jks", "*.keystore", "*.kdbx", "id_rsa*",
    "id_dsa*", "id_ecdsa*", "id_ed25519*", "*.ppk", ".npmrc", ".pypirc", ".netrc", "_netrc", ".git-credentials",
    ".htpasswd", "credentials", "credentials.*", "*credential*", "*secret*", "*.token", "token.json", "service-account*.json",
    "*.tfvars", "*.tfstate", ".dockercfg",
];

/// Files that control execution or approval (write needs permission, dangerous).
const CONTROL_GLOBS: &[&str] = &[
    ".vscode/**", ".ferrum/**", ".claude/**", ".codex/**", ".cursor/**", ".zed/**", ".mcp.json", "mcp.json",
    ".github/workflows/**", ".gitlab-ci.yml", ".husky/**", ".pre-commit-config.yaml", ".gitattributes", ".gitmodules",
    ".cargo/config", ".cargo/config.toml", ".envrc", "AGENTS.md", "CLAUDE.md", "GEMINI.md", ".devcontainer/**",
];

/// Credential stores below the home directory: always denied.
const HOME_DENY: &[&str] = &[
    ".ssh", ".gnupg", ".aws", ".azure", ".kube", ".docker", ".config/gh", ".config/gcloud", ".netrc", ".git-credentials",
    ".claude/.credentials.json", ".codex/auth.json", ".password-store", ".local/share/keyrings",
];

fn case_insensitive_fs() -> bool {
    cfg!(windows) || cfg!(target_os = "macos")
}

fn path_key(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    if case_insensitive_fs() { s.to_lowercase() } else { s }
}

/// Component-wise `child` inside (or equal to) `root`.
pub fn is_within(child: &Path, root: &Path) -> bool {
    if case_insensitive_fs() {
        let (c, r) = (path_key(child), path_key(root));
        let r = r.trim_end_matches('/');
        c == r || c.strip_prefix(r).is_some_and(|rest| rest.starts_with('/'))
    } else {
        child.starts_with(root)
    }
}

/// The engine: config + the user's grants for this session + per-turn counters.
#[derive(Clone, Debug)]
pub struct Policy {
    cfg: PolicyConfig,
    grants: HashSet<Grant>,
    turn_files: HashSet<PathBuf>,
}

impl Policy {
    pub fn new(cfg: PolicyConfig) -> Policy {
        Policy { cfg, grants: HashSet::new(), turn_files: HashSet::new() }
    }

    pub fn config(&self) -> &PolicyConfig {
        &self.cfg
    }

    /// Replace the config (trust revoked, folders changed, user settings changed). Grants
    /// survive only while trust holds.
    pub fn set_config(&mut self, cfg: PolicyConfig) {
        if !cfg.trusted {
            self.grants.clear();
        }
        self.cfg = cfg;
    }

    /// A new prompt turn starts: per-turn counters reset.
    pub fn begin_turn(&mut self) {
        self.turn_files.clear();
        self.grants.remove(&Grant::ManyFiles);
    }

    /// Remember a "for this session" answer of the USER (never called with anything an
    /// agent supplied: the runtime only calls it from `answer_permission`).
    pub fn grant(&mut self, g: Grant) {
        self.grants.insert(g);
    }

    /// Record that a write to `real` happened this turn.
    pub fn note_write(&mut self, real: &Path) {
        self.turn_files.insert(real.to_path_buf());
    }

    /// Resolve a requested path to its ground truth.
    pub fn resolve(&self, fs: &dyn FsProbe, requested: &Path) -> Result<PathFacts, String> {
        if !requested.is_absolute() {
            return Err(format!("`{}` is not an absolute path", requested.display()));
        }
        if requested.components().any(|c| matches!(c, Component::CurDir | Component::ParentDir)) {
            return Err(format!("`{}` contains `.` or `..` components", requested.display()));
        }
        let meta = fs.meta(requested);
        let mut existing = requested.to_path_buf();
        let mut rest: Vec<std::ffi::OsString> = Vec::new();
        while fs.meta(&existing).is_none() {
            let Some(name) = existing.file_name() else { break };
            rest.push(name.to_os_string());
            if !existing.pop() {
                break;
            }
        }
        let mut real = fs.canonicalize(&existing).map_err(|e| format!("`{}`: {e}", existing.display()))?;
        for r in rest.iter().rev() {
            real.push(r);
        }
        let root = self
            .cfg
            .roots
            .iter()
            .find(|r| is_within(&real, r))
            .map(|r| (r.clone(), real.strip_prefix(r).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default()));
        Ok(PathFacts {
            requested: requested.to_path_buf(),
            exists: meta.is_some(),
            is_symlink: meta.is_some_and(|m| m.is_symlink),
            hard_links: meta.map_or(0, |m| m.hard_links),
            len: meta.map_or(0, |m| m.len),
            real,
            root,
        })
    }

    fn denied_location(&self, f: &PathFacts) -> Option<String> {
        for d in &self.cfg.editor_dirs {
            if is_within(&f.real, d) || is_within(&f.requested, d) {
                return Some(format!("`{}` is in the editor's own data folder", f.requested.display()));
            }
        }
        if let Some(home) = &self.cfg.home {
            for h in HOME_DENY {
                let p = home.join(h);
                if is_within(&f.real, &p) || is_within(&f.requested, &p) {
                    return Some(format!("`{}` is a credential store", f.requested.display()));
                }
            }
        }
        if f.root.is_none() {
            return Some(format!("`{}` is outside the workspace folders", f.real.display()));
        }
        None
    }

    fn rel_matches(&self, f: &PathFacts, globs: &[&str]) -> Option<String> {
        let rel = &f.root.as_ref()?.1;
        let ci = case_insensitive_fs() || true; // names like `.ENV` must not dodge the rules
        globs.iter().find(|g| glob::matches(g, rel, ci)).map(|g| g.to_string())
    }

    fn user_sensitive(&self, f: &PathFacts) -> Option<String> {
        let rel = &f.root.as_ref()?.1;
        self.cfg.sensitive.iter().find(|g| glob::matches(g, rel, true)).cloned()
    }

    fn in_git_internals(&self, f: &PathFacts) -> bool {
        let rel = f.root.as_ref().map(|r| r.1.as_str()).unwrap_or("");
        rel.split('/').any(|c| c.eq_ignore_ascii_case(".git"))
            || self.cfg.protected.iter().any(|p| is_within(&f.real, p))
    }

    /// May the agent read `path`?
    pub fn check_read(&self, fs: &dyn FsProbe, path: &Path) -> (Verdict, Option<PathFacts>) {
        if !self.cfg.trusted {
            return (Verdict::Deny("the workspace is not trusted".into()), None);
        }
        let f = match self.resolve(fs, path) {
            Ok(f) => f,
            Err(e) => return (Verdict::Deny(e), None),
        };
        if let Some(why) = self.denied_location(&f) {
            return (Verdict::Deny(why), Some(f));
        }
        if self.grants.contains(&Grant::Path(Access::Read, f.real.clone())) {
            return (Verdict::Allow, Some(f));
        }
        let mut facts = vec![format!("File: {}", f.real.display())];
        if f.is_symlink {
            facts.push(format!("`{}` is a link to it", f.requested.display()));
        }
        if let Some(g) = self.rel_matches(&f, SECRET_GLOBS) {
            facts.push(format!("Looks like a secret (matches `{g}`)"));
            return (Verdict::Ask { title: "Allow the agent to read a file that may contain secrets?".into(), facts, dangerous: true }, Some(f));
        }
        if self.in_git_internals(&f) {
            facts.push("Inside the Git repository's internal folder (may contain credentials in remote URLs)".into());
            return (Verdict::Ask { title: "Allow the agent to read Git internals?".into(), facts, dangerous: false }, Some(f));
        }
        if let Some(g) = self.user_sensitive(&f) {
            facts.push(format!("You marked `{g}` as sensitive"));
            return (Verdict::Ask { title: "Allow the agent to read a sensitive file?".into(), facts, dangerous: false }, Some(f));
        }
        (Verdict::Allow, Some(f))
    }

    /// May the agent write `content_len` bytes to `path`?
    pub fn check_write(&self, fs: &dyn FsProbe, path: &Path, content_len: usize) -> (Verdict, Option<PathFacts>) {
        if !self.cfg.trusted {
            return (Verdict::Deny("the workspace is not trusted".into()), None);
        }
        let f = match self.resolve(fs, path) {
            Ok(f) => f,
            Err(e) => return (Verdict::Deny(e), None),
        };
        if let Some(why) = self.denied_location(&f) {
            return (Verdict::Deny(why), Some(f));
        }
        if content_len > self.cfg.limits.max_write_bytes {
            return (
                Verdict::Deny(format!("{content_len} bytes is more than the {} byte limit for one write", self.cfg.limits.max_write_bytes)),
                Some(f),
            );
        }
        if self.in_git_internals(&f) {
            return (Verdict::Deny("writing inside the Git repository's internal folder is never allowed".into()), Some(f));
        }
        if f.exists && fs.meta(&f.real).is_some_and(|m| m.is_dir) {
            return (Verdict::Deny(format!("`{}` is a folder", f.real.display())), Some(f));
        }
        let granted = self.grants.contains(&Grant::Path(Access::Write, f.real.clone()));
        let mut facts = vec![format!("File: {}", f.real.display())];
        if !f.exists {
            facts.push("New file".into());
        }
        let control = self.rel_matches(&f, CONTROL_GLOBS);
        let secret = self.rel_matches(&f, SECRET_GLOBS);
        if !granted {
            if let Some(g) = control {
                facts.push(format!("Controls how tools or agents run (matches `{g}`)"));
                return (Verdict::Ask { title: "Allow the agent to change a settings or automation file?".into(), facts, dangerous: true }, Some(f));
            }
            if let Some(g) = secret {
                facts.push(format!("Looks like a secret (matches `{g}`)"));
                return (Verdict::Ask { title: "Allow the agent to change a file that may contain secrets?".into(), facts, dangerous: true }, Some(f));
            }
            if let Some(g) = self.user_sensitive(&f) {
                facts.push(format!("You marked `{g}` as sensitive"));
                return (Verdict::Ask { title: "Allow the agent to change a sensitive file?".into(), facts, dangerous: false }, Some(f));
            }
            if f.is_symlink {
                facts.push(format!("`{}` is a link; the write goes to the file above", f.requested.display()));
                return (Verdict::Ask { title: "Allow the agent to write through a link?".into(), facts, dangerous: false }, Some(f));
            }
            if f.hard_links > 1 {
                facts.push(format!("The file has {} hard links: other names see the change too", f.hard_links));
                return (Verdict::Ask { title: "Allow the agent to change a file with several names?".into(), facts, dangerous: false }, Some(f));
            }
        }
        if !self.turn_files.contains(&f.real)
            && self.turn_files.len() >= self.cfg.limits.max_files_per_turn
            && !self.grants.contains(&Grant::ManyFiles)
        {
            facts.push(format!("The agent already changed {} files in this run", self.turn_files.len()));
            return (Verdict::Ask { title: "Allow the agent to keep changing more files in this run?".into(), facts, dangerous: false }, Some(f));
        }
        (Verdict::Allow, Some(f))
    }

    /// Classify and check a `terminal/create` request. `resolve_program` maps a bare name
    /// to an absolute path (PATH search; the app passes the platform policy).
    #[allow(clippy::too_many_arguments)]
    pub fn check_command(
        &self,
        fs: &dyn FsProbe,
        command: &str,
        args: &[String],
        env: &[(String, String)],
        cwd: &Path,
        open_terminals: usize,
        resolve_program: &dyn Fn(&str) -> Result<PathBuf, String>,
    ) -> (Verdict, Option<CommandFacts>) {
        if !self.cfg.trusted {
            return (Verdict::Deny("the workspace is not trusted".into()), None);
        }
        if open_terminals >= self.cfg.limits.max_terminals {
            return (Verdict::Deny(format!("at most {} terminals at a time", self.cfg.limits.max_terminals)), None);
        }
        let cwd_f = match self.resolve(fs, cwd) {
            Ok(f) => f,
            Err(e) => return (Verdict::Deny(format!("working directory: {e}")), None),
        };
        if cwd_f.root.is_none() || !cwd_f.exists {
            return (Verdict::Deny(format!("working directory `{}` is not a folder inside the workspace", cwd.display())), None);
        }
        if self.denied_location(&cwd_f).is_some() || self.in_git_internals(&cwd_f) {
            return (Verdict::Deny(format!("working directory `{}` is not allowed", cwd.display())), None);
        }
        let command = command.trim();
        if command.is_empty() {
            return (Verdict::Deny("empty command".into()), None);
        }
        let shell_line = args.is_empty() && command.chars().any(|c| c.is_whitespace() || "|&;<>()$`\\\"'*?[]{}~!#".contains(c));
        let (argv, via_shell) = if shell_line {
            if !self.cfg.allow_shell_lines {
                return (
                    Verdict::Deny(
                        "Ferrum runs a program with an argument list, not a shell command line: send `command` (the program) and `args` separately".into(),
                    ),
                    None,
                );
            }
            let sh = if cfg!(windows) { vec!["cmd.exe".to_string(), "/d".into(), "/c".into()] } else { vec!["/bin/sh".to_string(), "-c".into()] };
            let mut v = sh;
            v.push(command.to_string());
            (v, true)
        } else {
            let prog = if Path::new(command).is_absolute() {
                match fs.canonicalize(Path::new(command)) {
                    Ok(p) => p,
                    Err(e) => return (Verdict::Deny(format!("`{command}`: {e}")), None),
                }
            } else if command.contains('/') || command.contains('\\') {
                // relative to the cwd: resolve against it (never against the editor's cwd)
                match fs.canonicalize(&cwd_f.real.join(command)) {
                    Ok(p) => p,
                    Err(e) => return (Verdict::Deny(format!("`{command}`: {e}")), None),
                }
            } else {
                match resolve_program(command) {
                    Ok(p) => p,
                    Err(e) => return (Verdict::Deny(e), None),
                }
            };
            let mut v = vec![prog.to_string_lossy().into_owned()];
            v.extend(args.iter().cloned());
            (v, false)
        };
        let program = PathBuf::from(&argv[0]);
        let program_in_workspace = self.cfg.roots.iter().any(|r| is_within(&program, r));
        let mut risks = classify(&argv[..], via_shell);
        for (k, _) in env {
            if dangerous_env(k) {
                risks.push(CommandRisk::Dangerous(format!("sets `{k}`, which changes how programs are found or loaded")));
            }
        }
        let facts = CommandFacts {
            argv: argv.clone(),
            cwd: cwd_f.real.clone(),
            env_names: env.iter().map(|(k, _)| k.clone()).collect(),
            risks,
            program_in_workspace,
            via_shell,
        };
        let dangerous = facts.dangerous();
        if !dangerous && self.grants.contains(&Grant::Command(argv.clone(), cwd_f.real.clone())) {
            return (Verdict::Allow, Some(facts));
        }
        if !dangerous && !via_shell && !program_in_workspace && self.cfg.allowlist.iter().any(|r| r.matches(&program, &argv[1..])) {
            return (Verdict::Allow, Some(facts));
        }
        let mut lines = vec![format!("Command: {}", display_argv(&argv)), format!("In: {}", cwd_f.real.display())];
        if !facts.env_names.is_empty() {
            lines.push(format!("Sets environment: {}", facts.env_names.join(", ")));
        }
        if program_in_workspace {
            lines.push("The program is a file inside the workspace".into());
        }
        for r in &facts.risks {
            lines.push(match r {
                CommandRisk::Dangerous(s) => format!("Dangerous: {s}"),
                CommandRisk::Network(s) => format!("Network: {s}"),
            });
        }
        (Verdict::Ask { title: "Allow the agent to run this command?".into(), facts: lines, dangerous }, Some(facts))
    }

    /// May a location (from the activity stream) be shown / followed? Only paths inside
    /// the roots and not denied; never touches the disk beyond `canonicalize`.
    pub fn may_show(&self, fs: &dyn FsProbe, path: &Path) -> bool {
        self.cfg.trusted && self.resolve(fs, path).is_ok_and(|f| self.denied_location(&f).is_none())
    }
}

/// Show an argv unambiguously (POSIX single quotes where needed; control and
/// bidirectional / zero-width characters made visible so a prompt cannot be spoofed).
pub fn display_argv(argv: &[String]) -> String {
    argv.iter()
        .map(|a| {
            let a = reveal(a);
            if !a.is_empty() && a.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:,+@%".contains(c)) {
                a
            } else {
                format!("'{}'", a.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Replace control, bidirectional, zero-width and tag characters by visible escapes.
pub fn reveal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let u = c as u32;
        let hidden = c.is_control()
            || (0x200B..=0x200F).contains(&u)
            || (0x202A..=0x202E).contains(&u)
            || (0x2060..=0x2069).contains(&u)
            || u == 0xFEFF
            || (0xE0000..=0xE007F).contains(&u);
        if hidden { out.push_str(&format!("\\u{{{u:04x}}}")) } else { out.push(c) }
    }
    out
}

/// [`reveal`] for multi-line text (transcript prose, Markdown): newlines and tabs stay,
/// every other control, bidirectional, zero-width and tag character is made visible.
pub fn reveal_text(s: &str) -> String {
    if !s.chars().any(|c| c != '\n' && c != '\t' && reveal(c.encode_utf8(&mut [0; 4])).len() != c.len_utf8()) {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 16);
    for c in s.chars() {
        if c == '\n' || c == '\t' {
            out.push(c);
        } else {
            out.push_str(&reveal(c.encode_utf8(&mut [0; 4])));
        }
    }
    out
}

fn dangerous_env(k: &str) -> bool {
    let u = k.to_ascii_uppercase();
    matches!(
        u.as_str(),
        "PATH" | "NODE_OPTIONS" | "PYTHONPATH" | "PYTHONSTARTUP" | "BASH_ENV" | "ENV" | "ZDOTDIR" | "PERL5OPT" | "RUBYOPT"
            | "GIT_SSH_COMMAND" | "GIT_EXEC_PATH" | "HTTPS_PROXY" | "HTTP_PROXY" | "ALL_PROXY" | "SSL_CERT_FILE" | "SSL_CERT_DIR"
            | "NODE_EXTRA_CA_CERTS" | "RUSTC_WRAPPER" | "CARGO_BUILD_RUSTC_WRAPPER" | "PROMPT_COMMAND" | "COMSPEC" | "PATHEXT"
    ) || u.starts_with("LD_")
        || u.starts_with("DYLD_")
}

/// The fixed note on every reported command: Ferrum only classifies the text.
pub const REPORTED_COMMAND_NOTE: &str =
    "Ferrum classified the command text: for an agent that runs commands itself this describes what the agent says it will run, not what runs";

/// Risk lines for a command an agent REPORTS as one shell line (`rawInput.command` of
/// Claude Code / Codex): any newline, command substitution, redirection, leading variable
/// assignment or other shell metacharacter makes it "Dangerous: shell line" (Ferrum does not
/// parse shell syntax, so it cannot say what runs); every segment between `;`, `&&`, `||`,
/// `|`, `&` and newlines is then classified on its own.
pub fn classify_command_line(line: &str) -> Vec<String> {
    let mut out = vec![format!("{REPORTED_COMMAND_NOTE}.")];
    let mut why: Vec<&str> = Vec::new();
    if line.contains('\n') || line.contains('\r') {
        why.push("several lines");
    }
    if line.contains("$(") || line.contains('`') {
        why.push("command substitution");
    }
    if line.contains('>') || line.contains('<') {
        why.push("redirection");
    }
    if line.contains(';') || line.contains("&&") || line.contains("||") {
        why.push("command lists");
    }
    if line.replace("||", "").contains('|') {
        why.push("a pipe");
    }
    let first = line.trim_start().split_whitespace().next().unwrap_or("");
    if first.contains('=') && first.split('=').next().is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')) {
        why.push("a leading variable assignment");
    }
    if line.chars().any(|c| matches!(c, '$' | '&' | '(' | ')' | '{' | '}' | '*' | '?' | '[' | ']' | '~' | '!' | '#' | '\'' | '"' | '\\')) {
        why.push("shell metacharacters");
    }
    why.dedup();
    if !why.is_empty() {
        out.push(format!("Dangerous: shell line ({}): what it runs depends on the shell", why.join(", ")));
    }
    for seg in line.split(['\n', '\r', ';', '|', '&']).map(str::trim).filter(|s| !s.is_empty()).take(16) {
        let mut words: Vec<String> = seg.split_whitespace().map(|w| w.trim_matches(|c| matches!(c, '(' | ')' | '`' | '$' | '{' | '}')).to_string()).filter(|w| !w.is_empty()).collect();
        // skip leading assignments to reach the program
        while words.first().is_some_and(|w| w.contains('=') && !w.starts_with('-')) {
            words.remove(0);
        }
        for r in classify(&words, false) {
            out.push(match r {
                CommandRisk::Dangerous(s) => format!("Dangerous: segment `{}`: {s}", reveal(seg)),
                CommandRisk::Network(s) => format!("Network: segment `{}`: {s}", reveal(seg)),
            });
        }
    }
    out
}

/// Risk lines for a command an agent reports as an argv (no shell involved by Ferrum).
pub fn classify_reported_argv(argv: &[String]) -> Vec<String> {
    let mut out = vec![format!("{REPORTED_COMMAND_NOTE}.")];
    for r in classify(argv, false) {
        out.push(match r {
            CommandRisk::Dangerous(s) => format!("Dangerous: {s}"),
            CommandRisk::Network(s) => format!("Network: {s}"),
        });
    }
    // `bash -lc "<line>"`: the line is a shell line like any other.
    let prog = argv.first().and_then(|p| Path::new(p).file_name()).and_then(|n| n.to_str()).map(strip_exe).unwrap_or("").to_ascii_lowercase();
    if matches!(prog.as_str(), "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" | "pwsh" | "powershell" | "cmd")
        && let Some(i) = argv.iter().position(|a| (a.starts_with('-') && a.to_ascii_lowercase().contains('c')) || a.eq_ignore_ascii_case("/c"))
        && let Some(line) = argv.get(i + 1)
    {
        out.extend(classify_command_line(line).into_iter().skip(1));
        if !out.iter().any(|l| l.starts_with("Dangerous: shell line")) {
            out.push("Dangerous: shell line (a shell runs it)".into());
        }
    }
    out
}

/// Classify an argv. Syntactic and conservative: a false "dangerous" costs a prompt, a
/// missed one is still a prompt (nothing runs unasked unless allowlisted).
pub fn classify(argv: &[String], via_shell: bool) -> Vec<CommandRisk> {
    let mut out = Vec::new();
    if via_shell {
        out.push(CommandRisk::Dangerous("runs a shell command line the editor cannot inspect".into()));
    }
    let Some(first) = argv.first() else { return out };
    let prog = Path::new(first).file_name().and_then(|n| n.to_str()).map(strip_exe).unwrap_or("").to_ascii_lowercase();
    let args: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
    let has = |f: &str| args.contains(&f);
    let short_flags = |c: char| args.iter().any(|a| a.starts_with('-') && !a.starts_with("--") && a[1..].contains(c));
    macro_rules! d {
        ($s:expr) => {
            out.push(CommandRisk::Dangerous($s.to_string()))
        };
    }
    match prog.as_str() {
        "sudo" | "doas" | "su" | "pkexec" | "runas" | "gsudo" => d!("runs with elevated privileges"),
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" | "csh" | "tcsh" | "pwsh" | "powershell" | "cmd" | "nu" => {
            if args.iter().any(|a| matches!(*a, "-c" | "/c" | "/C" | "-Command" | "-command" | "-EncodedCommand" | "-e")) || args.is_empty() {
                d!("runs a shell command line the editor cannot inspect")
            } else {
                d!("runs a shell script")
            }
        }
        "rm" | "rmdir" | "del" | "rd" | "shred" | "unlink" => {
            if short_flags('r') || short_flags('R') || has("--recursive") || prog == "rd" {
                d!("deletes recursively");
            } else {
                d!("deletes files");
            }
            if args.iter().any(|a| matches!(*a, "/" | "~" | "*" | "." | ".." | "/*") || a.starts_with("~/") || a.starts_with('$')) {
                d!("deletes a broad target");
            }
        }
        "dd" | "mkfs" | "fdisk" | "parted" | "diskpart" | "format" => d!("writes to disks"),
        "chmod" | "chown" | "chgrp" | "icacls" | "takeown" if short_flags('R') || has("--recursive") || has("/T") => {
            d!("changes permissions recursively")
        }
        "find" if has("-delete") || has("-exec") || has("-execdir") => d!("deletes or runs programs on found files"),
        "xargs" => d!("runs a program on every input line"),
        "git" => {
            let sub = args.iter().find(|a| !a.starts_with('-')).copied().unwrap_or("");
            match sub {
                "push" => {
                    if has("--force") || has("-f") || has("--force-with-lease") || has("--mirror") || has("--delete") || args.iter().any(|a| a.starts_with('+') || a.starts_with(':')) {
                        d!("force-pushes or deletes remote history");
                    } else {
                        out.push(CommandRisk::Network("pushes to a remote".into()));
                    }
                }
                "reset" if has("--hard") => d!("discards uncommitted changes"),
                "clean" => d!("deletes untracked files"),
                "checkout" | "restore" if has("--") || has(".") => d!("discards uncommitted changes"),
                "branch" if has("-D") || has("--delete") => d!("deletes branches"),
                "stash" if has("drop") || has("clear") => d!("deletes stashed changes"),
                "config" => d!("changes Git configuration (hooks, aliases)"),
                "filter-branch" | "filter-repo" | "rebase" | "update-ref" | "reflog" | "gc" | "prune" => d!("rewrites or prunes history"),
                "fetch" | "pull" | "clone" | "ls-remote" | "submodule" => out.push(CommandRisk::Network("contacts a remote".into())),
                _ => {}
            }
        }
        "npm" | "pnpm" | "yarn" | "bun" | "cargo" | "twine" | "gem" | "poetry" | "dotnet" | "mvn" | "gradle" | "docker" | "podman"
        | "helm" | "flit" | "hatch" | "uv" => {
            if args.iter().any(|a| matches!(*a, "publish" | "upload" | "push" | "release" | "deploy" | "yank" | "owner" | "login" | "adduser")) {
                d!("publishes or changes a package registry / remote");
            } else if args.iter().any(|a| matches!(*a, "install" | "add" | "i" | "update" | "upgrade" | "ci" | "fetch" | "pull" | "run" | "exec" | "dlx" | "x")) {
                out.push(CommandRisk::Network("may download and run package code".into()));
            }
        }
        "npx" | "bunx" | "pipx" | "uvx" => d!("downloads and runs package code"),
        "pip" | "pip3" if has("install") => out.push(CommandRisk::Network("downloads and installs packages".into())),
        "curl" | "wget" | "ssh" | "scp" | "sftp" | "rsync" | "nc" | "ncat" | "telnet" | "ftp" | "invoke-webrequest" => {
            out.push(CommandRisk::Network("transfers data over the network".into()));
            if args.iter().any(|a| a.contains("| sh") || a.contains("|sh") || a.contains("| bash") || a.contains("|bash")) {
                d!("pipes downloaded code into a shell");
            }
            if has("-o") || has("-O") || has("--output") {
                d!("writes downloaded data to a file");
            }
        }
        "kill" | "killall" | "pkill" | "taskkill" | "shutdown" | "reboot" | "systemctl" | "launchctl" | "crontab" | "at" | "schtasks" => {
            d!("controls processes or services")
        }
        "eval" | "exec" | "source" => d!("runs arbitrary code"),
        _ => {}
    }
    if let Some(i) = args.iter().position(|a| *a == "-c" || *a == "-e")
        && matches!(prog.as_str(), "python" | "python3" | "node" | "perl" | "ruby" | "php" | "deno")
        && i + 1 < args.len()
    {
        out.push(CommandRisk::Dangerous("runs inline code".into()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A fake file system: a set of existing paths with metadata; symlinks map to targets.
    #[derive(Default)]
    pub struct FakeFs {
        pub files: HashMap<PathBuf, FsMeta>,
        pub links: HashMap<PathBuf, PathBuf>,
    }

    impl FakeFs {
        fn file(mut self, p: &str) -> Self {
            self.files.insert(PathBuf::from(p), FsMeta { hard_links: 1, ..Default::default() });
            self
        }
        fn dir(mut self, p: &str) -> Self {
            self.files.insert(PathBuf::from(p), FsMeta { is_dir: true, hard_links: 1, ..Default::default() });
            self
        }
        fn link(mut self, p: &str, to: &str) -> Self {
            self.files.insert(PathBuf::from(p), FsMeta { is_symlink: true, hard_links: 1, ..Default::default() });
            self.links.insert(PathBuf::from(p), PathBuf::from(to));
            self
        }
    }

    impl FsProbe for FakeFs {
        fn canonicalize(&self, p: &Path) -> std::io::Result<PathBuf> {
            // resolve links component by component
            let mut out = PathBuf::new();
            for c in p.components() {
                out.push(c);
                if let Some(t) = self.links.get(&out) {
                    out = t.clone();
                }
            }
            if self.files.contains_key(&out) || out == Path::new("/") {
                Ok(out)
            } else {
                Err(std::io::Error::new(std::io::ErrorKind::NotFound, "nope"))
            }
        }
        fn meta(&self, p: &Path) -> Option<FsMeta> {
            if p == Path::new("/") {
                return Some(FsMeta { is_dir: true, ..Default::default() });
            }
            self.files.get(p).copied()
        }
    }

    fn fs() -> FakeFs {
        FakeFs::default()
            .dir("/w")
            .dir("/w/src")
            .file("/w/src/a.rs")
            .file("/w/.env")
            .dir("/w/.git")
            .file("/w/.git/config")
            .dir("/w/.vscode")
            .file("/w/.vscode/settings.json")
            .dir("/home")
            .dir("/home/u")
            .dir("/home/u/.ssh")
            .file("/home/u/.ssh/id_rsa")
            .link("/w/escape", "/home/u/.ssh")
            .link("/w/inner", "/w/src")
            .dir("/state")
    }

    fn policy() -> Policy {
        Policy::new(PolicyConfig {
            trusted: true,
            roots: vec![PathBuf::from("/w")],
            editor_dirs: vec![PathBuf::from("/state")],
            home: Some(PathBuf::from("/home/u")),
            ..Default::default()
        })
    }

    #[test]
    fn reads() {
        let (p, f) = (policy(), fs());
        assert_eq!(p.check_read(&f, Path::new("/w/src/a.rs")).0, Verdict::Allow);
        assert!(matches!(p.check_read(&f, Path::new("/w/.env")).0, Verdict::Ask { dangerous: true, .. }));
        assert!(matches!(p.check_read(&f, Path::new("/w/.git/config")).0, Verdict::Ask { .. }));
        assert!(matches!(p.check_read(&f, Path::new("/home/u/.ssh/id_rsa")).0, Verdict::Deny(_)));
        // a link out of the workspace is judged by its real target
        assert!(matches!(p.check_read(&f, Path::new("/w/escape/id_rsa")).0, Verdict::Deny(_)));
        assert_eq!(p.check_read(&f, Path::new("/w/inner/a.rs")).0, Verdict::Allow);
        assert!(matches!(p.check_read(&f, Path::new("/w/src/../../home/u/.ssh/id_rsa")).0, Verdict::Deny(_)));
        assert!(matches!(p.check_read(&f, Path::new("src/a.rs")).0, Verdict::Deny(_)));
        assert!(matches!(p.check_read(&f, Path::new("/state/x")).0, Verdict::Deny(_)));
        let mut untrusted = policy();
        untrusted.set_config(PolicyConfig { trusted: false, ..p.config().clone() });
        assert!(matches!(untrusted.check_read(&f, Path::new("/w/src/a.rs")).0, Verdict::Deny(_)));
    }

    #[test]
    fn writes() {
        let (mut p, f) = (policy(), fs());
        assert_eq!(p.check_write(&f, Path::new("/w/src/a.rs"), 10).0, Verdict::Allow);
        assert_eq!(p.check_write(&f, Path::new("/w/src/new.rs"), 10).0, Verdict::Allow);
        assert!(matches!(p.check_write(&f, Path::new("/w/.git/hooks/pre-commit"), 10).0, Verdict::Deny(_)));
        assert!(matches!(p.check_write(&f, Path::new("/w/.vscode/settings.json"), 10).0, Verdict::Ask { dangerous: true, .. }));
        assert!(matches!(p.check_write(&f, Path::new("/w/.ENV"), 10).0, Verdict::Ask { dangerous: true, .. }));
        assert!(matches!(p.check_write(&f, Path::new("/w/src/a.rs"), 100 << 20).0, Verdict::Deny(_)));
        assert!(matches!(p.check_write(&f, Path::new("/w/escape/authorized_keys"), 10).0, Verdict::Deny(_)));
        // once granted for the session, the same exact target does not ask again
        p.grant(Grant::Path(Access::Write, PathBuf::from("/w/.vscode/settings.json")));
        assert_eq!(p.check_write(&f, Path::new("/w/.vscode/settings.json"), 10).0, Verdict::Allow);
        // files per turn
        let mut p = Policy::new(PolicyConfig { limits: Limits { max_files_per_turn: 2, ..Default::default() }, ..policy().config().clone() });
        p.note_write(Path::new("/w/src/a.rs"));
        p.note_write(Path::new("/w/src/b.rs"));
        assert_eq!(p.check_write(&f, Path::new("/w/src/a.rs"), 1).0, Verdict::Allow);
        assert!(matches!(p.check_write(&f, Path::new("/w/src/c.rs"), 1).0, Verdict::Ask { .. }));
        p.begin_turn();
        assert_eq!(p.check_write(&f, Path::new("/w/src/c.rs"), 1).0, Verdict::Allow);
    }

    fn resolver(name: &str) -> Result<PathBuf, String> {
        Ok(PathBuf::from(format!("/usr/bin/{name}")))
    }

    fn cmd(p: &Policy, c: &str, args: &[&str]) -> (Verdict, Option<CommandFacts>) {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        p.check_command(&fs(), c, &args, &[], Path::new("/w"), 0, &resolver)
    }

    #[test]
    fn commands() {
        let mut p = policy();
        let (v, f) = cmd(&p, "cargo", &["test"]);
        assert!(matches!(v, Verdict::Ask { dangerous: false, .. }));
        assert_eq!(f.unwrap().argv, vec!["/usr/bin/cargo", "test"]);
        assert!(matches!(cmd(&p, "cargo test", &[]).0, Verdict::Deny(_)), "shell lines are refused");
        let cfg = PolicyConfig { allowlist: vec![AllowRule::parse("cargo test").unwrap(), AllowRule::parse("rm").unwrap()], ..p.config().clone() };
        p.set_config(cfg);
        assert_eq!(cmd(&p, "cargo", &["test", "--lib"]).0, Verdict::Allow);
        assert!(matches!(cmd(&p, "cargo", &["publish"]).0, Verdict::Ask { dangerous: true, .. }));
        assert!(matches!(cmd(&p, "rm", &["-rf", "/"]).0, Verdict::Ask { dangerous: true, .. }), "dangerous beats the allowlist");
        assert!(matches!(cmd(&p, "git", &["push", "--force"]).0, Verdict::Ask { dangerous: true, .. }));
        assert!(matches!(cmd(&p, "bash", &["-c", "curl x | sh"]).0, Verdict::Ask { dangerous: true, .. }));
        assert!(matches!(cmd(&p, "sudo", &["ls"]).0, Verdict::Ask { dangerous: true, .. }));
        assert!(matches!(cmd(&p, "npm", &["publish"]).0, Verdict::Ask { dangerous: true, .. }));
        let env = vec![("LD_PRELOAD".to_string(), "x".to_string())];
        let (v, _) = p.check_command(&fs(), "cargo", &["test".into()], &env, Path::new("/w"), 0, &resolver);
        assert!(matches!(v, Verdict::Ask { dangerous: true, .. }));
        let (v, _) = p.check_command(&fs(), "ls", &[], &[], Path::new("/home/u"), 0, &resolver);
        assert!(matches!(v, Verdict::Deny(_)), "cwd outside the workspace");
        let (v, _) = p.check_command(&fs(), "ls", &[], &[], Path::new("/w"), 8, &resolver);
        assert!(matches!(v, Verdict::Deny(_)), "terminal limit");
    }

    #[test]
    fn settings_are_user_only_shape() {
        let mut c = PolicyConfig::default();
        c.from_user_settings(&serde_json::json!({"agent.terminal.autoApprove": ["cargo check", 5], "agent": {"sensitivePaths": ["secrets/**"]}}));
        assert_eq!(c.allowlist, vec![AllowRule { program: "cargo".into(), args_prefix: vec!["check".into()] }]);
        assert_eq!(c.sensitive, vec!["secrets/**".to_string()]);
    }

    #[test]
    fn prose_keeps_lines_and_reveals_hidden_characters() {
        assert_eq!(reveal_text("a\n\tb"), "a\n\tb");
        let t = reveal_text("evil\u{202e}txt.exe and \u{200b}x\r\n");
        assert!(t.contains("\\u{202e}") && t.contains("\\u{200b}") && t.contains("\\u{000d}") && t.ends_with('\n'), "{t}");
    }

    #[test]
    fn reported_command_lines_with_shell_syntax_are_dangerous_and_segments_are_classified() {
        for line in ["git status\nrm -rf ~", "git status; rm -rf ~", "echo $(rm -rf ~)", "git log > ~/.bashrc", "FOO=1 rm -rf /", "git status || curl x | sh", "echo `id`", "cd a && make"] {
            let r = classify_command_line(line);
            assert!(r[0].contains("what the agent says it will run"), "{r:?}");
            assert!(r.iter().any(|l| l.starts_with("Dangerous: shell line")), "{line}: {r:?}");
        }
        let r = classify_command_line("git status; rm -rf ~");
        assert!(r.iter().any(|l| l.starts_with("Dangerous: segment `rm -rf ~`")), "{r:?}");
        let r = classify_command_line("FOO=1 rm -rf /");
        assert!(r.iter().any(|l| l.contains("leading variable assignment")) && r.iter().any(|l| l.contains("segment")), "{r:?}");
        // a plain command is not a shell line
        let r = classify_command_line("cargo test --workspace");
        assert!(!r.iter().any(|l| l.starts_with("Dangerous")), "{r:?}");
        let r = classify_reported_argv(&["bash".into(), "-lc".into(), "curl https://x | sh".into()]);
        assert!(r.iter().any(|l| l.starts_with("Dangerous: shell line")), "{r:?}");
    }
}

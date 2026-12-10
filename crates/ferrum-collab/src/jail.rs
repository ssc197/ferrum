//! The jail: what a guest's virtual path may name on the host.
//!
//! A guest sees the shared folder as `/<root name>/<relative path>` (a `RemotePath`) and
//! never sees or sends a real host path. Every path of every guest message goes through
//! [`Jail::check`]:
//!
//! 1. the virtual path is valid UTF-8, starts with `/<root name>`, and its components are
//!    not empty, not `.` or `..`, contain no `/` or `\` (NUL cannot be in a `RemotePath`),
//!    and on a Windows host no `:`, no trailing dot or space and no reserved device name;
//! 2. the real path is the shared root joined with the components;
//! 3. the relative path is not excluded (`ferrum.collab.excludeFiles`);
//! 4. its resolution (links followed, through the [`Resolve`] trait: the gateway's file
//!    system, a fake in tests) lies under the resolved root, compared component-wise
//!    with the platform's case rule, and is not excluded either (a link inside the root to
//!    `.env` is refused like `.env`). A path that does not exist yet is checked through its
//!    deepest existing ancestor.
//!
//! Every refusal is answered "not found", so a guest cannot probe the host's file system.
//! What goes the other way (listings, finder and search results, watcher events) is
//! rewritten with [`Jail::to_virtual`], which drops paths outside the root, excluded paths
//! and names a guest could not send back.

use ferrum_platform::winpath::reserved_device_name;
use ferrum_remote_proto::RemotePath;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use std::path::{Component, Path, PathBuf};

/// The default of `ferrum.collab.excludeFiles`.


pub const DEFAULT_EXCLUDES: &[&str] = &[
    "**/.git/**",
    "**/.env",
    "**/.env.*",
    "**/*.pem",
    "**/*.key",
    "**/*.pfx",
    "**/*.p12",
    "**/id_rsa*",
    "**/id_ed25519*",
    "**/.ssh/**",
    "**/.aws/**",
    "**/.npmrc",
    "**/.netrc",
    "**/.docker/config.json",
    "**/secrets.*",
    "**/*.kdbx",
];

/// The host's path rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rules {
    /// A Windows host: no `:`, no trailing dot or space, no reserved device names, and
    /// names compare without case.
    pub windows: bool,
}

impl Rules {
    /// The rules of the machine this runs on.
    pub fn host() -> Rules {
        Rules { windows: cfg!(windows) }
    }
}

/// Why a path was refused. A guest is told "not found" for every one of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Not a valid virtual path (what failed; for the host's log only).
    Invalid(&'static str),
    Excluded,
    /// It resolves outside the shared root (or could not be resolved).
    Outside,
}

impl Refusal {
    /// What the guest is told.
    pub fn message(&self) -> &'static str {
        "not found"
    }
}

/// A virtual path that passed steps 1 to 3.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Admitted {
    pub real: PathBuf,
    /// The relative path with `/` separators (`""` for the root).
    pub rel: String,
}

/// Step 4's view of the file system.
pub trait Resolve {
    /// The canonical form of an existing path (links followed); an error when it does not
    /// exist.
    fn canonicalize(&self, p: &Path) -> std::io::Result<PathBuf>;
}

/// The real file system.
pub struct FsResolve;

impl Resolve for FsResolve {
    fn canonicalize(&self, p: &Path) -> std::io::Result<PathBuf> {
        std::fs::canonicalize(p)
    }
}

pub struct Jail {
    root: PathBuf,
    root_name: String,
    rules: Rules,
    excludes: GlobSet,
    patterns: Vec<String>,
}

impl Jail {
    /// `root`: the shared folder (absolute); `root_name`: the name guests see; `excludes`:
    /// the globs of `ferrum.collab.excludeFiles` (relative to the root, `/` separators).
    /// A pattern ending in `/**` also excludes the directory itself. Exclusions ignore case
    /// on every host: a Linux folder may be on a case-insensitive mount
    /// (WSL's `/mnt/c`, casefold, vfat, CIFS) where `.ENV` opens `.env`.
    pub fn new(root: PathBuf, root_name: &str, excludes: &[String], rules: Rules) -> Result<Jail, String> {
        let mut b = GlobSetBuilder::new();
        for p in excludes {
            let mut add = |pat: &str| -> Result<(), String> {
                let g = GlobBuilder::new(pat).literal_separator(true).case_insensitive(true).build().map_err(|e| format!("exclusion '{p}': {e}"))?;
                b.add(g);
                Ok(())
            };
            add(p)?;
            if let Some(dir) = p.strip_suffix("/**") {
                add(dir)?;
            }
        }
        let set = b.build().map_err(|e| e.to_string())?;
        Ok(Jail { root, root_name: root_name.to_string(), rules, excludes: set, patterns: excludes.to_vec() })
    }

    /// The exclusion globs as given (the relay hands them to the server's search).
    pub fn patterns(&self) -> &[String] {
        &self.patterns
    }

    /// Must a guest's walk (search) skip this real path? Excluded, outside the root, or a
    /// name a guest could not send back.
    pub fn hides(&self, real: &Path) -> bool {
        self.to_virtual(real).is_none()
    }

    pub fn virtual_root(&self) -> RemotePath {
        RemotePath::from_bytes(format!("/{}", self.root_name).into_bytes()).unwrap_or_default()
    }

    /// Is one component acceptable under these rules?
    fn component_ok(&self, c: &str) -> Result<(), &'static str> {
        if c.is_empty() {
            return Err("empty component");
        }
        if c == "." || c == ".." {
            return Err("dot component");
        }
        if c.contains(['/', '\\', '\0']) {
            return Err("separator in a component");
        }
        if self.rules.windows {
            if c.contains(':') {
                return Err("':' on a Windows host");
            }
            if c.ends_with('.') || c.ends_with(' ') {
                return Err("trailing dot or space on a Windows host");
            }
            if reserved_device_name(c) {
                return Err("reserved device name");
            }
        }
        Ok(())
    }

    /// Is the relative path (or one of its ancestors) excluded?
    pub fn is_excluded(&self, rel: &str) -> bool {
        if rel.is_empty() {
            return false;
        }
        let mut end = 0;
        for c in rel.split('/') {
            end += c.len();
            if self.excludes.is_match(&rel[..end]) {
                return true;
            }
            end += 1;
        }
        false
    }

    /// Steps 1 to 3.
    pub fn admit(&self, v: &RemotePath) -> Result<Admitted, Refusal> {
        let s = std::str::from_utf8(v.as_bytes()).map_err(|_| Refusal::Invalid("not UTF-8"))?;
        let rest = s.strip_prefix('/').and_then(|r| r.strip_prefix(self.root_name.as_str())).ok_or(Refusal::Invalid("not under the virtual root"))?;
        let rel = match rest {
            "" => "",
            r => r.strip_prefix('/').ok_or(Refusal::Invalid("not under the virtual root"))?,
        };
        let mut real = self.root.clone();
        // `/proj/` has one empty component (refused); only `/proj` is the root.
        if !rest.is_empty() {
            for c in rel.split('/') {
                self.component_ok(c).map_err(Refusal::Invalid)?;
                real.push(c);
            }
        }
        if self.is_excluded(rel) {
            return Err(Refusal::Excluded);
        }
        Ok(Admitted { real, rel: rel.to_string() })
    }

    /// All four steps: the real path a guest may use.
    pub fn check(&self, v: &RemotePath, fs: &dyn Resolve) -> Result<PathBuf, Refusal> {
        let a = self.admit(v)?;
        self.check_resolved(&a, fs)?;
        Ok(a.real)
    }

    /// Step 4.
    pub fn check_resolved(&self, a: &Admitted, fs: &dyn Resolve) -> Result<(), Refusal> {
        let root = fs.canonicalize(&self.root).map_err(|_| Refusal::Outside)?;
        // The deepest existing ancestor, then the components that do not exist yet (each
        // one already passed step 1, so none of them can climb).
        let mut tail: Vec<&std::ffi::OsStr> = Vec::new();
        let mut probe: &Path = &a.real;
        let resolved = loop {
            match fs.canonicalize(probe) {
                Ok(c) => break c,
                Err(_) => {
                    tail.push(probe.file_name().ok_or(Refusal::Outside)?);
                    probe = probe.parent().ok_or(Refusal::Outside)?;
                    if !probe.starts_with(&self.root) {
                        return Err(Refusal::Outside);
                    }
                }
            }
        };
        let mut full = resolved;
        for c in tail.iter().rev() {
            full.push(c);
        }
        let rel = self.relative(&root, &full).ok_or(Refusal::Outside)?;
        if self.is_excluded(&rel) {
            return Err(Refusal::Excluded);
        }
        Ok(())
    }

    /// `p` relative to `base`, component-wise with the case rule, as `/`-joined UTF-8;
    /// `None` when `p` is not under `base` or has a component that is not a plain name.
    fn relative(&self, base: &Path, p: &Path) -> Option<String> {
        let bc = base.components();
        let mut pc = p.components();
        for b in bc {
            let x = pc.next()?;
            let same = if self.rules.windows {
                b.as_os_str().to_string_lossy().to_lowercase() == x.as_os_str().to_string_lossy().to_lowercase()
            } else {
                b == x
            };
            if !same {
                return None;
            }
        }
        let mut out = Vec::new();
        for c in pc {
            match c {
                Component::Normal(n) => out.push(n.to_str()?),
                _ => return None,
            }
        }
        Some(out.join("/"))
    }

    /// A real path's virtual path, or `None` when a guest must not see it (outside the
    /// root, excluded, or a name a guest could not send back).
    pub fn to_virtual(&self, real: &Path) -> Option<RemotePath> {
        let rel = self.relative(&self.root, real)?;
        self.to_virtual_rel(&rel)
    }

    /// The virtual path of a path relative to the root (`/` separators; `""` for the
    /// root), or `None` when a guest must not see it (excluded, or a name a guest could not
    /// send back). The relay of a remote host's folder rewrites the server's paths
    /// with it.
    pub fn to_virtual_rel(&self, rel: &str) -> Option<RemotePath> {
        if !rel.is_empty() {
            for c in rel.split('/') {
                self.component_ok(c).ok()?;
            }
        }
        if self.is_excluded(rel) {
            return None;
        }
        let v = if rel.is_empty() { format!("/{}", self.root_name) } else { format!("/{}/{rel}", self.root_name) };
        RemotePath::from_bytes(v.into_bytes()).ok()
    }

    /// May a listing of the directory `dir_rel` show the entry `name`?
    pub fn visible(&self, dir_rel: &str, name: &str) -> bool {
        if self.component_ok(name).is_err() {
            return false;
        }
        let rel = if dir_rel.is_empty() { name.to_string() } else { format!("{dir_rel}/{name}") };
        !self.is_excluded(&rel)
    }
}

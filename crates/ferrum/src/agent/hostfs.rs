//! The ONE place where the agent layer of the app touches a file system, a watcher or the
//! document store by path.
//!
//! An agent's paths are paths of the agent's host. In a local window that is this machine
//! (`std::fs`, the local watcher, `DocStore::by_path`); in a window on a remote host (a WSL
//! distribution) it is NOT: there every question is answered from what `ferrum-server`
//! reported ([`super::remote::Facts`]; never a blocking request on the UI thread, never
//! `std::fs` with a remote path), documents are the remote documents and the watcher is the
//! remote watcher.
//!
//! No other file of `agent/` may call `std::fs`, `Path::exists` / `is_file` / `is_dir` /
//! `metadata` / `canonicalize`, or `DocStore::by_path` / `open` with an agent path: the test
//! `no_file_system_calls_outside_hostfs` scans the sources for them.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ferrum_agent::manifest::Stamp;
use ferrum_agent::policy::PathRules;

use super::remote::{self, RemoteAgents};
use crate::docs::{DocId, Document};
use crate::host::HostPath;
use crate::workbench::{OpenOptions, Workbench};

/// The agent host of this window when it is remote (and connected, trusted, supported).
pub fn remote(wb: &Workbench) -> Option<&Arc<RemoteAgents>> {
    wb.agent.remote.as_ref()
}

/// Is the open folder on a remote host (whether or not agents are available there)?
pub fn folder_is_remote(wb: &Workbench) -> bool {
    wb.workspace.as_ref().is_some_and(|w| w.root.is_remote())
}

/// This machine's folder is on a network share (a UNC path such as `\\wsl.localhost\...`
/// or a mapped network drive): its changes are not reported, so every Review snapshot walks
/// it (see `guard::send_prompt`).
pub fn on_network_share(wb: &Workbench) -> bool {
    !folder_is_remote(wb) && root(wb).is_some_and(|r| ferrum_platform::fsid::is_remote(&r))
}

/// The path rules of the folder's host.
pub fn rules(wb: &Workbench) -> PathRules {
    if folder_is_remote(wb) { PathRules::Posix } else { PathRules::Host }
}

/// The folder as the agent layer carries it: the canonical local path, or the remote
/// folder in its host's spelling.
pub fn root(wb: &Workbench) -> Option<PathBuf> {
    let ws = wb.workspace.as_ref()?;
    match &ws.root {
        HostPath::Local(r) => Some(ferrum_platform::paths::canonicalize(r).unwrap_or_else(|_| r.clone())),
        HostPath::Remote(r) => Some(remote::from_remote(r)),
    }
}

/// The folder for display.
pub fn root_display(wb: &Workbench) -> Option<PathBuf> {
    let ws = wb.workspace.as_ref()?;
    match &ws.root {
        HostPath::Local(r) => Some(r.clone()),
        HostPath::Remote(r) => Some(remote::from_remote(r)),
    }
}

/// An agent path as a path of the window's host (`None`: a remote window and the path is
/// not one of that host).
pub fn host_path(wb: &Workbench, p: &Path) -> Option<HostPath> {
    if folder_is_remote(wb) { remote::to_remote(p).map(HostPath::Remote) } else { Some(HostPath::Local(p.to_path_buf())) }
}

/// A path of the window's host as the agent layer carries it.
pub fn agent_path(p: &HostPath) -> PathBuf {
    match p {
        HostPath::Local(l) => l.clone(),
        HostPath::Remote(r) => remote::from_remote(r),
    }
}

/// The open document of an agent path.
pub fn doc_of(wb: &Workbench, p: &Path) -> Option<DocId> {
    wb.docs.by_host_path(&host_path(wb, p)?)
}

/// A document's file as an agent path (local path, or the remote path's spelling).
pub fn doc_path(d: &Document) -> Option<PathBuf> {
    match d.host_path()? {
        HostPath::Local(p) => Some(p),
        HostPath::Remote(r) => Some(remote::from_remote(&r)),
    }
}

/// Open (without a tab) the document of an agent path; loading runs in the background.
pub fn open_background(wb: &mut Workbench, p: &Path) -> Option<DocId> {
    match host_path(wb, p)? {
        HostPath::Local(l) => Some(wb.docs.open(&l)),
        HostPath::Remote(r) => Some(wb.docs.open_remote(&r)),
    }
}

/// Open an agent path in an editor.
pub fn open_in_editor(wb: &mut Workbench, cx: &mut ferrum_gfx::Cx, p: &Path, opts: OpenOptions) {
    if let Some(hp) = host_path(wb, p) {
        wb.open_host_file(cx, &hp, opts);
    }
}

/// This machine's file at `real` is one of the vault's own files under another name (a hard
/// link; the agents' `open_file` never shows it): only asked when the file has more than one
/// name, then compared by identity with each file of the vault's directories (the current one
/// and the one before the rename). A local window only.
pub fn is_vault_file(real: &Path) -> bool {
    use ferrum_platform::fsid;
    if fsid::link_count(real).unwrap_or(1) <= 1 {
        return false;
    }
    let Ok(id) = fsid::path_id(real) else { return true };
    let config = ferrum_workspace::settings::config_dir();
    [ferrum_vault::store::DIR_NAME, ferrum_vault::store::LEGACY_DIR_NAME].iter().any(|d| {
        std::fs::read_dir(config.join(d)).into_iter().flatten().flatten().take(256).any(|e| fsid::path_id(&e.path()).is_ok_and(|v| v == id))
    })
}

/// What is at a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    pub exists: bool,
    /// A regular file (local: following links; remote: the entry itself).
    pub is_file: bool,
    pub is_dir: bool,
    pub len: u64,
}

/// What is at `p` on the folder's host. `None` in a remote window while the server has not
/// reported the path yet (it is asked for; the caller treats it as unknown and is woken).
pub fn info(wb: &Workbench, p: &Path) -> Option<Info> {
    if folder_is_remote(wb) {
        let r = remote(wb)?;
        return match r.facts.get(p) {
            Some(f) => Some(Info { exists: f.present(), is_file: f.regular(), is_dir: f.dir(), len: f.size() }),
            None => {
                r.want(std::slice::from_ref(&p.to_path_buf()));
                None
            }
        };
    }
    Some(match std::fs::metadata(p) {
        Ok(m) => Info { exists: true, is_file: m.is_file(), is_dir: m.is_dir(), len: m.len() },
        Err(_) => Info { exists: std::fs::symlink_metadata(p).is_ok(), is_file: false, is_dir: false, len: 0 },
    })
}

/// [`info`] `exists`, an unknown path counting as `unknown`.
pub fn exists_or(wb: &Workbench, p: &Path, unknown: bool) -> bool {
    info(wb, p).map_or(unknown, |i| i.exists)
}

/// The `lstat` identity of `p` (Review's "saved by you" attribution).
pub fn stamp(wb: &Workbench, p: &Path) -> Option<Stamp> {
    if folder_is_remote(wb) {
        return remote(wb)?.facts.get(p)?.stamp;
    }
    ferrum_agent::manifest::stamp_of(p)
}

/// The text of a small file that is not open, for the attribution's content check.
/// Local: read now (at most `max` bytes). Remote: what the server sent with the facts
/// fetched after the watcher event (`None` until then).
pub fn small_text(wb: &Workbench, p: &Path, max: u64) -> Option<String> {
    if folder_is_remote(wb) {
        return remote(wb)?.facts.get(p)?.text?.ok();
    }
    std::fs::metadata(p).ok().filter(|m| m.len() <= max).and_then(|_| std::fs::read_to_string(p).ok())
}

/// Read a file that is not open, for a client-fs agent's read (at most `max` bytes).
/// `Err`: why not. Remote: only what is already here (the document is opened in the
/// background so that the agent's next read finds it).
pub fn read_file(wb: &mut Workbench, p: &Path, max: u64) -> Result<String, String> {
    if folder_is_remote(wb) {
        if let Some(Ok(t)) = remote(wb).and_then(|r| r.facts.get(p)).and_then(|f| f.text) {
            return Ok(t);
        }
        open_background(wb, p);
        return Err(format!("`{}` is being loaded from the remote host; read it again in a moment", p.display()));
    }
    let m = std::fs::metadata(p).map_err(|e| e.to_string())?;
    if m.len() > max {
        return Err(format!("`{}` is too large ({} bytes)", p.display(), m.len()));
    }
    let policy = ferrum_workspace::safe_read::ReadPolicy { max_bytes: max, symlinks: ferrum_workspace::safe_read::Symlinks::Follow };
    ferrum_workspace::safe_read::read_to_string(p, &policy).map_err(|e| e.to_string())
}

/// Watch a file (and so learn about the agent's writes to it).
pub fn watch_file(wb: &Workbench, p: &Path) {
    match host_path(wb, p) {
        Some(HostPath::Local(l)) => {
            if let Some(w) = &wb.watcher {
                w.watch_file(&l);
            }
        }
        Some(HostPath::Remote(r)) => {
            if let Some(w) = wb.workspace.as_ref().and_then(|ws| ws.remote_watcher.as_ref()) {
                w.watch_file(&r);
            }
        }
        None => {}
    }
}

/// Watch a directory (a file the agent announced does not exist yet).
pub fn watch_dir(wb: &Workbench, p: &Path) {
    match host_path(wb, p) {
        Some(HostPath::Local(l)) => {
            if let Some(w) = &wb.watcher {
                w.watch_dir(&l);
            }
        }
        Some(HostPath::Remote(r)) => {
            if let Some(w) = wb.workspace.as_ref().and_then(|ws| ws.remote_watcher.as_ref()) {
                w.watch_dir(&r);
            }
        }
        None => {}
    }
}

/// The parent of an agent path, by the host's rules.
pub fn parent(wb: &Workbench, p: &Path) -> Option<PathBuf> {
    rules(wb).parent(p)
}

/// Is `p` inside (or equal to) `root`, by the host's rules?
pub fn within(wb: &Workbench, p: &Path, root: &Path) -> bool {
    rules(wb).is_within(p, root)
}

/// `p` relative to `root` (`/`-separated), by the host's rules.
pub fn rel(wb: &Workbench, p: &Path, root: &Path) -> Option<String> {
    rules(wb).rel(p, root)
}

/// The directories the policy always denies, and the home, of the folder's host.
pub fn policy_places(wb: &Workbench) -> (Vec<PathBuf>, Option<PathBuf>) {
    match remote(wb) {
        Some(r) if folder_is_remote(wb) => {
            // the server's own install folder; the editor's config lives on another machine
            let own = r.home.as_ref().map(|h| PathRules::Posix.join(h, ".ferrum-server"));
            (own.into_iter().collect(), r.home.clone())
        }
        _ => (vec![ferrum_workspace::settings::config_dir(), crate::journal::state_dir()], dirs::home_dir()),
    }
}

/// The branch named by `<root>/.git/HEAD` (at most 256 bytes read): `ref: refs/heads/<name>`
/// gives the name; a `.git` file with `gitdir:` is followed once; anything else: none. For
/// this machine's folder only (Agent Mode's dormant Git service knows no branch, and no
/// process is started for the handoff's Facts).
pub fn git_head_branch(wb: &Workbench, root: &Path) -> Option<String> {
    if folder_is_remote(wb) {
        return None;
    }
    fn read_small(p: &Path) -> Option<String> {
        use std::io::Read;
        let mut buf = [0u8; 256];
        let n = std::fs::File::open(p).ok()?.read(&mut buf).ok()?;
        Some(String::from_utf8_lossy(&buf[..n]).into_owned())
    }
    let dot = root.join(".git");
    let git_dir = if dot.is_dir() {
        dot
    } else {
        let t = read_small(&dot)?;
        let d = PathBuf::from(t.trim().strip_prefix("gitdir:")?.trim());
        if d.is_absolute() { d } else { root.join(d) }
    };
    let head = read_small(&git_dir.join("HEAD"))?;
    let name = head.trim().strip_prefix("ref: refs/heads/")?.trim();
    (!name.is_empty() && !name.contains(['\n', '\0'])).then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    /// The agent layer reaches a file system only through this module (a remote path in a
    /// `PathBuf` must never get to `std::fs` on the editor's machine).
    #[test]
    fn no_file_system_calls_outside_hostfs() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/agent");
        // what a file may still do, with the reason
        let allowed: &[(&str, &str, &str)] = &[
            ("guard.rs", "std::fs::", "the decisions file in the EDITOR's config folder (store_decision)"),
            // (the Codex configuration look: local windows only, Codex gets no address in a remote window (guard.rs: `look` is None there), and it
            // runs on the project scan's own thread, never the UI thread; it walks the EDITOR's parent folders, so a facts-based answer does not exist)
            ("guard.rs", "d.join(\".git\").symlink_metadata()", "codex_config_near: is a parent the repository's root (local windows only, scan thread)"),
            ("guard.rs", "d.join(\".codex\").symlink_metadata()", "codex_entry_in: fail closed on an unlistable folder (local windows only, scan thread)"),
            ("attach.rs", "std::fs::", "files the user dropped from the system's file manager live on the EDITOR's machine (also in a WSL window)"),
            ("modes.rs", "std::fs::", "the per-folder default modes in the EDITOR's config folder (set_folder_mode)"),
            ("handoff.rs", "std::fs::", "handoff documents in the EDITOR's state folder (also in a WSL window; Save to Project goes through the editor)"),
            ("history.rs", "std::fs::metadata(", "the chat index's modification time, in the EDITOR's state folder (Agent Mode's list, another window's writes)"),
            ("remote.rs", "fn canonicalize(&self","the policy's probe, answered from the server's facts"),
            ("mod.rs", "std::fs::read_to_string(\"/proc/self/status\")", "dump-state: this process"),
            ("mod.rs", "std::fs::read_dir(\"/proc/self/task\")", "dump-state: this process"),
            ("mod.rs", "std::fs::read_to_string(t.path().join(\"comm\"))", "dump-state: this process"),
        ];
        let forbidden = ["std::fs::", ".exists()", ".is_file()", ".is_dir()", "canonicalize(", "symlink_metadata(", "docs.by_path(", "docs.open(", "local_root()", "stamp_of("];
        let mut bad = Vec::new();
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".rs") || name == "hostfs.rs" {
                continue;
            }
            let text = std::fs::read_to_string(e.path()).unwrap();
            // unit tests of a file may use the local file system
            let code = text.split("#[cfg(test)]").next().unwrap_or("");
            for (n, line) in code.lines().enumerate() {
                let t = line.trim_start();
                if t.starts_with("//") {
                    continue;
                }
                for f in forbidden {
                    if line.contains(f) && !allowed.iter().any(|(file, what, _)| *file == name && line.contains(what)) {
                        bad.push(format!("{name}:{}: `{f}` in: {}", n + 1, t));
                    }
                }
            }
        }
        assert!(bad.is_empty(), "file-system access outside agent/hostfs.rs:\n{}", bad.join("\n"));
    }
}

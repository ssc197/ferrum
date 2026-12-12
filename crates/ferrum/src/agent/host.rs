//! The phase-1 `ferrum_agent::host::Host` trait over the real app, for agents that use the
//! ACP client methods (`fs/*`, `terminal/*`) and for phase 3 (Ferrum's own tools served
//! to Claude Code / Codex). Claude Code and Codex do not call these today; their writes
//! are observed on disk instead (see `attribution.rs`).
//!
//! * Reads return the live buffer when the document is open (dirty or not), else the file
//!   on disk (bounded: larger files must be opened first, the UI thread never reads big
//!   files).
//! * Writes go through `wb.apply_edits` as MINIMAL edits under
//!   `EditContext::new(Author::Agent(agent), turn group)` with the version check, never to
//!   disk. A missing file becomes an unsaved document with that path; an existing file
//!   that is not open yet is opened (in the background) and the write is refused with a
//!   "send it again" error (the Host contract is synchronous and the loader is not).
//! * Terminals run exactly the approved argv in the approved cwd, no shell, output capped,
//!   each in its own process tree; the reader threads wake the UI when a command exits.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use ferrum_agent::host::*;
use ferrum_text::oplog::{AgentId, Author, EditContext};

use crate::docs::bus::EditOrigin;
use crate::workbench::{UndoGroup, Workbench};

/// Files read from disk on the UI thread for an agent are at most this big.
pub const MAX_SYNC_READ: u64 = 2 << 20;

pub struct AppHost<'a> {
    pub wb: &'a mut Workbench,
}

/// One command started for an agent.
pub struct Term {
    child: Child,
    tree: ferrum_platform::process::ProcessTree,
    out: Arc<Mutex<(Vec<u8>, bool)>>,
    exit: Option<TermExit>,
}

/// Terminals of every agent (owned by the service).
#[derive(Default)]
pub struct Terminals {
    next: u64,
    list: std::collections::HashMap<u64, Term>,
}

impl Terminals {
    pub fn len(&self) -> usize {
        self.list.len()
    }
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
    /// Kill everything (agent exit, window close).
    pub fn kill_all(&mut self) {
        for (_, mut t) in self.list.drain() {
            t.tree.kill();
            let _ = t.child.kill();
            let _ = t.child.wait();
        }
    }
}

pub(crate) fn line_range(text: &str, r: &std::ops::Range<usize>) -> std::ops::Range<u32> {
    let a = ferrum_agent::util::line_of(text, r.start) as u32;
    let b = if r.end > r.start { ferrum_agent::util::line_of(text, r.end - 1) as u32 + 1 } else { a };
    a..b
}

/// Pieces / line counts of turning `old` into `new` (the minimal edits the edit path
/// applies are equivalent; these are for the activity log and presence).
pub(crate) fn pieces_of(old: &str, new: &str) -> (Vec<EditPiece>, u32, u32) {
    let edits = ferrum_agent::diff::minimal_edits(old, new);
    let mut pieces = Vec::new();
    let mut delta: isize = 0;
    for (r, t) in &edits {
        let start_after = (r.start as isize + delta) as usize;
        let after = start_after..start_after + t.len();
        let lb = line_range(old, r);
        let la = line_range(new, &after);
        pieces.push(EditPiece { before: r.clone(), after, lines_before: lb, lines_after: la });
        delta += t.len() as isize - r.len() as isize;
    }
    // Line counts as a diff shows them (a changed line is -1 +1), not per piece.
    let (mut added, mut removed) = (0u32, 0u32);
    for h in ferrum_agent::diff::line_hunks(old, new) {
        added += h.new.len() as u32;
        removed += h.old.len() as u32;
    }
    (pieces, added, removed)
}

impl AppHost<'_> {
    fn doc_of(&self, path: &Path) -> Option<crate::docs::DocId> {
        super::hostfs::doc_of(self.wb, path)
    }
}

impl Host for AppHost<'_> {
    fn read_text(&mut self, path: &Path) -> Result<HostRead, HostError> {
        if let Some(id) = self.doc_of(path)
            && let Some(d) = self.wb.docs.get(id)
            && d.is_ready()
        {
            return Ok(HostRead { text: d.buffer.text(), source: ReadSource::Buffer { dirty: d.is_dirty() }, version: Some(d.buffer.version()) });
        }
        if super::hostfs::folder_is_remote(self.wb) {
            // a file on the remote host that is not open: never read on the UI thread; it is
            // opened in the background and the agent reads it again
            return match super::hostfs::read_file(self.wb, path, MAX_SYNC_READ) {
                Ok(text) => Ok(HostRead { text: text.replace("\r\n", "\n"), source: ReadSource::Disk, version: None }),
                Err(e) => Err(HostError::Io(e)),
            };
        }
        let policy = ferrum_workspace::safe_read::ReadPolicy { max_bytes: MAX_SYNC_READ, symlinks: ferrum_workspace::safe_read::Symlinks::Follow };
        match ferrum_workspace::safe_read::read_to_string(path, &policy) {
            Ok(text) => Ok(HostRead { text: text.replace("\r\n", "\n"), source: ReadSource::Disk, version: None }),
            Err(ferrum_workspace::safe_read::ReadError::NotFound) => Err(HostError::NotFound(path.display().to_string())),
            Err(ferrum_workspace::safe_read::ReadError::InvalidUtf8) => Err(HostError::NotText(path.display().to_string())),
            Err(e) => Err(HostError::Io(format!("{e} (open the file in the editor to let the agent read it)"))),
        }
    }

    fn write_text(&mut self, w: HostWrite) -> Result<HostWriteOutcome, HostError> {
        let wb = &mut *self.wb;
        // does the file exist on the folder's host? (a remote host: as it last reported; a
        // path it has not reported yet is treated as existing: opened, then written again)
        let exists = super::hostfs::exists_or(wb, &w.path, true);
        let (id, opened, created) = match super::hostfs::doc_of(wb, &w.path) {
            Some(id) => (id, false, false),
            None if exists => {
                let Some(id) = super::hostfs::open_background(wb, &w.path) else { return Err(HostError::NotFound(w.path.display().to_string())) };
                super::keep_doc(wb, id, &w.path);
                return Err(HostError::Io(format!(
                    "{} was not open in the editor; Ferrum is opening it now. Read it and send the write again.",
                    w.path.display()
                )));
            }
            None => {
                let Some(id) = super::hostfs::open_background(wb, &w.path) else { return Err(HostError::NotFound(w.path.display().to_string())) };
                super::keep_doc(wb, id, &w.path);
                (id, true, true)
            }
        };
        let d = wb.docs.get_mut(id).ok_or_else(|| HostError::NotFound(w.path.display().to_string()))?;
        if !d.is_ready() {
            return Err(HostError::Io(format!("{} is still loading in the editor; send the write again", w.path.display())));
        }
        if let Some(r) = &d.read_only {
            return Err(HostError::ReadOnly(r.clone()));
        }
        if let Some(v) = w.expected_version
            && v != d.buffer.version()
        {
            return Err(HostError::Stale { expected: v, actual: d.buffer.version() });
        }
        d.buffer.flush_ops();
        let frontier_before = d.buffer.committed_frontier();
        let version_before = d.buffer.version();
        let old = d.buffer.text();
        let new = w.content.replace("\r\n", "\n");
        let edits = ferrum_agent::diff::minimal_edits(&old, &new);
        let (pieces, added, removed) = pieces_of(&old, &new);
        let autosave_before = wb.autosave_pending;
        let ctx = EditContext::new(Author::Agent(w.agent), w.group);
        let r = wb.with_edit_context(ctx, |wb| wb.apply_edits(id, &edits, EditOrigin::Command, Some(version_before), UndoGroup::Separate));
        // Agent edits stay in the buffer: they never start Auto Save on their own.
        wb.autosave_pending = autosave_before;
        match r {
            Ok(_) => {}
            Err(crate::workbench::EditError::Stale { expected, actual }) => return Err(HostError::Stale { expected, actual }),
            Err(e) => return Err(HostError::Io(format!("{e:?}"))),
        }
        let d = wb.docs.get_mut(id).ok_or_else(|| HostError::NotFound(w.path.display().to_string()))?;
        d.buffer.flush_ops();
        Ok(HostWriteOutcome {
            version_before,
            version_after: d.buffer.version(),
            pieces,
            lines_added: added,
            lines_removed: removed,
            created,
            opened,
            minimal: true,
            frontier_before,
            frontier_after: d.buffer.committed_frontier(),
            total_lines: ferrum_agent::util::line_count(&new) as u32,
        })
    }

    fn doc_version(&self, path: &Path) -> Option<u64> {
        let id = self.doc_of(path)?;
        self.wb.docs.get(id).filter(|d| d.is_ready()).map(|d| d.buffer.version())
    }

    fn unsaved_agent_documents(&self, agent: AgentId) -> Vec<PathBuf> {
        self.wb
            .docs
            .iter()
            .filter(|d| d.is_dirty() && !d.buffer.ranges_of_author(Author::Agent(agent)).is_empty())
            .filter_map(super::hostfs::doc_path)
            .collect()
    }

    fn terminal_create(&mut self, cmd: &ApprovedCommand) -> Result<HostTerminal, HostError> {
        // A command an agent asks the EDITOR to run would run on this machine: in a window
        // on a remote host that is the wrong machine (the agent and the folder are there).
        if super::hostfs::folder_is_remote(self.wb) {
            return Err(HostError::Io(format!(
                "commands run by the editor for an agent are not available in a window on {} yet (they would run on the editor's machine, not where the folder is); run the command with the agent's own tools",
                self.wb.host.label()
            )));
        }
        let roots: Vec<PathBuf> = super::root(self.wb).into_iter().collect();
        let mut c = terminal_command(cmd, &roots).ok_or_else(|| HostError::Io("empty command".into()))?;
        c.stdout(Stdio::piped()).stderr(Stdio::piped());
        let (mut child, tree) = ferrum_platform::process::spawn_contained(&mut c).map_err(|e| HostError::Io(e.to_string()))?;
        let out = Arc::new(Mutex::new((Vec::new(), false)));
        let limit = cmd.output_byte_limit as usize;
        let streams: Vec<Box<dyn Read + Send>> = [
            child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>),
            child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>),
        ]
        .into_iter()
        .flatten()
        .collect();
        for mut s in streams {
            let (o, waker) = (out.clone(), self.wb.waker.clone());
            let _ = std::thread::Builder::new().name("ferrum-agent-term".into()).spawn(move || {
                let mut buf = [0u8; 8192];
                while let Ok(n) = s.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let mut g = o.lock().unwrap_or_else(|e| e.into_inner());
                    g.0.extend_from_slice(&buf[..n]);
                    if g.0.len() > limit {
                        let cut = g.0.len() - limit;
                        g.0.drain(..cut);
                        g.1 = true;
                    }
                }
                // EOF: the command (most likely) exited; the runtime looks at it on the wake.
                waker();
            });
        }
        let t = &mut self.wb.agent.terms;
        t.next += 1;
        let id = t.next;
        t.list.insert(id, Term { child, tree, out, exit: None });
        Ok(HostTerminal(id))
    }

    fn terminal_output(&mut self, t: HostTerminal) -> Result<TermOutput, HostError> {
        let exit = self.terminal_exit(t);
        let term = self.wb.agent.terms.list.get(&t.0).ok_or(HostError::NotFound("terminal".into()))?;
        let g = term.out.lock().unwrap_or_else(|e| e.into_inner());
        Ok(TermOutput { output: String::from_utf8_lossy(&g.0).into_owned(), truncated: g.1, exit })
    }

    fn terminal_exit(&mut self, t: HostTerminal) -> Option<TermExit> {
        let term = self.wb.agent.terms.list.get_mut(&t.0)?;
        if term.exit.is_none()
            && let Ok(Some(s)) = term.child.try_wait()
        {
            #[cfg(unix)]
            let signal = {
                use std::os::unix::process::ExitStatusExt;
                s.signal()
            };
            #[cfg(not(unix))]
            let signal = None;
            term.exit = Some(TermExit { code: s.code(), signal });
        }
        term.exit
    }

    fn terminal_kill(&mut self, t: HostTerminal) -> Result<(), HostError> {
        if let Some(term) = self.wb.agent.terms.list.get_mut(&t.0) {
            term.tree.kill();
            let _ = term.child.kill();
        }
        Ok(())
    }

    fn terminal_release(&mut self, t: HostTerminal) -> Result<(), HostError> {
        if let Some(mut term) = self.wb.agent.terms.list.remove(&t.0) {
            term.tree.kill();
            let _ = term.child.kill();
            let _ = term.child.wait();
        }
        Ok(())
    }
}

/// The process of an approved `terminal/create` command, built by the shared launcher
/// (`ferrum_platform::cli`): its already resolved program and args, in the
/// approved folder, stdin closed, the agent's environment, and a `PATH` without relative,
/// empty or in-folder entries (the agent's own `PATH`, if it gave one, sanitized the same).
/// `None`: an empty command.
fn terminal_command(cmd: &ApprovedCommand, roots: &[PathBuf]) -> Option<Command> {
    use ferrum_platform::cli;
    let (prog, args) = cmd.argv.split_first()?;
    let path = cmd.env.iter().rev().find(|(k, _)| k == "PATH").map(|(_, v)| std::ffi::OsString::from(v));
    let inv = cli::invocation(&cli::Program { exec: PathBuf::from(prog), pre: Vec::new() }, args, cli::Cwd::Folder(cmd.cwd.clone()), roots, path.as_deref());
    let env: Vec<(String, String)> = cmd.env.iter().filter(|(k, _)| k != "PATH").cloned().collect();
    Some(inv.command_env(false, env))
}

#[cfg(test)]
#[cfg(unix)]
mod terminal_tests {
    use super::*;

    /// An agent's command runs through the shared launcher — the child's
    /// PATH has no relative, empty or in-folder entry (a planted `node` in the folder is
    /// never what a bare name inside the command finds).
    #[test]
    fn terminal_commands_get_a_sanitized_path() {
        let d = tempfile::tempdir().unwrap();
        let ws = std::fs::canonicalize(d.path()).unwrap();
        std::fs::create_dir_all(ws.join("bin")).unwrap();
        let agent_path = format!("rel/bin::{}:/usr/bin", ws.join("bin").display());
        let cmd = ApprovedCommand { argv: vec!["/usr/bin/env".into(), "true".into()], cwd: ws.clone(), env: vec![("PATH".into(), agent_path), ("X".into(), "1".into())], output_byte_limit: 1 };
        let c = terminal_command(&cmd, std::slice::from_ref(&ws)).unwrap();
        let envs: Vec<(String, Option<String>)> = c.get_envs().map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned()))).collect();
        assert!(envs.contains(&("PATH".into(), Some("/usr/bin".into()))), "{envs:?}");
        assert!(envs.contains(&("X".into(), Some("1".into()))), "{envs:?}");
        assert_eq!(c.get_program(), "/usr/bin/env");
        assert_eq!(c.get_current_dir(), Some(ws.as_path()));
        assert!(terminal_command(&ApprovedCommand { argv: vec![], cwd: ws, env: vec![], output_byte_limit: 1 }, &[]).is_none());
    }
}

//! Where an agent's processes and files are: this machine, or a remote host (a WSL
//! distribution behind `ferrum-server`).
//!
//! Everything that touches the agent's file system or processes goes through one of these
//! seams, so that in a remote window NOTHING of it runs on the editor's machine:
//!
//! | What | Seam | Local | Remote (the app implements it over `ferrum-remote`) |
//! |---|---|---|---|
//! | start an agent process (with the project-configuration gate) | [`Spawner`] | [`LocalSpawner`]: `SpawnGate::check`, then [`crate::transport::spawn_local`] | one request: the server scans, compares with the accepted key and spawns in the same step |
//! | program resolution, status / feature probes | [`ProgramHost`] | [`LocalPrograms`] | the server resolves in the distro's login `PATH` and runs the probe there |
//! | path facts for the policy | [`crate::policy::FsProbe`] | [`crate::policy::StdFs`] | answers of the server, fetched off the UI thread |
//! | file text for card diffs | [`crate::bridge::paths::FileView`] | `RootsFileView` (+ the app's policy) | a bounded read by the server (+ the app's policy) |
//! | the project-configuration scan | [`crate::project_config::ScanFn`] | `scan_with` | the same scan run by the server |
//! | folder snapshots for Review | the app (`manifest::snapshot` / `diff`) | this machine | the server walks and compares |
//!
//! The path rules of the host ([`crate::pathrules::PathRules`]) travel with these.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::project_config::SpawnGate;
use crate::registry::ProbeRunner;
use crate::transport::{SpawnSpec, Transport};

/// Why a process was not started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpawnError {
    /// The project configuration is not the one the user accepted (the text contains
    /// [`crate::project_config::GATE_CHANGED`]).
    Gate(String),
    /// The caller gave the child up while the gate's scan ran.
    Cancelled,
    Failed(String),
}

impl std::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SpawnError::Gate(m) | SpawnError::Failed(m) => f.write_str(m),
            SpawnError::Cancelled => f.write_str("the start was cancelled"),
        }
    }
}

/// Starts supervised agent processes on the agent's host.
pub trait Spawner: Send + Sync {
    /// Check the project-configuration gate (when there is one) and start the process of
    /// `spec`, as ONE step as far as the host allows: no process starts for a configuration
    /// the user did not accept. `cancelled` is asked after a local scan (a child given up
    /// meanwhile is not started). Blocking and bounded: never on the UI thread.
    fn spawn(&self, spec: &SpawnSpec, gate: Option<&SpawnGate>, cancelled: &dyn Fn() -> bool) -> Result<Transport, SpawnError>;

    /// Where it starts them, for messages (`None`: this machine).
    fn host_label(&self) -> Option<String> {
        None
    }

    /// Write a file only this user can read on the processes' host (the `--mcp-config` of
    /// a launch): its path there.
    fn write_private(&self, name: &str, text: &str) -> Result<PathBuf, String> {
        crate::customize::ops::write_private(&crate::customize::ops::default_private_dir(), name, text)
    }

    /// Remove a file [`Self::write_private`] wrote (best effort).
    fn remove_private(&self, name: &str) {
        crate::customize::ops::remove_private(&crate::customize::ops::default_private_dir(), name);
    }
}

/// This machine: [`SpawnGate::check`] (a fresh scan), then [`crate::transport::spawn_local`].
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalSpawner;

impl Spawner for LocalSpawner {
    fn spawn(&self, spec: &SpawnSpec, gate: Option<&SpawnGate>, cancelled: &dyn Fn() -> bool) -> Result<Transport, SpawnError> {
        if let Some(g) = gate {
            g.check().map_err(SpawnError::Gate)?;
            if cancelled() {
                return Err(SpawnError::Cancelled);
            }
        }
        crate::transport::spawn_local(spec).map_err(|e| SpawnError::Failed(format!("{e:#}")))
    }
}

/// The spawner of an optional one (`None`: this machine).
pub fn spawner_or_local(s: Option<&Arc<dyn Spawner>>) -> Arc<dyn Spawner> {
    s.cloned().unwrap_or_else(|| Arc::new(LocalSpawner))
}

/// Which program of the agent's host: a built-in agent's fixed program name (searched by
/// the host's program policy) or the `command` of a user-defined agent, which comes from
/// the USER settings layer only.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProgramRef {
    pub name: String,
    pub user_defined: bool,
}

/// A program found on the agent's host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    /// Its absolute path on that host (outside every workspace folder).
    pub path: PathBuf,
    /// Identity of the binary (length, modification time): the key of probe caches.
    pub stamp: Option<(u64, std::time::SystemTime)>,
}

/// Program resolution and probes on the agent's host.
pub trait ProgramHost: ProbeRunner + Send + Sync {
    /// Resolve `program` with the host's program policy: an absolute path outside
    /// `workspace_roots`, no relative `PATH` entries. `Err` text containing "refus" /
    /// "workspace" = found but refused.
    fn resolve(&self, program: &ProgramRef, workspace_roots: &[PathBuf]) -> Result<Resolved, String>;

    /// Run the agent program `program` (through its interpreter when it is an `env`
    /// script) with `args`, in a neutral working directory, bounded. `resolved` is what
    /// [`Self::resolve`] returned for it.
    fn probe(&self, program: &ProgramRef, resolved: &Path, workspace_roots: &[PathBuf], args: &[String], timeout: Duration) -> Option<(i32, String)>;

    /// The host's programs carry `.exe` (Windows).
    fn exe_suffix(&self) -> bool {
        cfg!(windows)
    }
}

/// This machine.
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalPrograms;

impl ProbeRunner for LocalPrograms {
    fn run(&self, program: &Path, args: &[String], timeout: Duration) -> Option<(i32, String)> {
        crate::registry::StdRunner.run(program, args, timeout)
    }
}

impl ProgramHost for LocalPrograms {
    fn resolve(&self, program: &ProgramRef, workspace_roots: &[PathBuf]) -> Result<Resolved, String> {
        let path = crate::registry::resolve_program(&program.name, workspace_roots)?;
        let stamp = std::fs::metadata(&path).ok().and_then(|m| Some((m.len(), m.modified().ok()?)));
        Ok(Resolved { path, stamp })
    }

    fn probe(&self, _program: &ProgramRef, resolved: &Path, workspace_roots: &[PathBuf], args: &[String], timeout: Duration) -> Option<(i32, String)> {
        let (prog, args) = match crate::registry::resolve_interpreter(resolved, workspace_roots, &crate::registry::resolve_program).ok()? {
            Some((interp, mut pre)) => {
                pre.push(resolved.to_string_lossy().into_owned());
                pre.extend(args.iter().cloned());
                (interp, pre)
            }
            None => (resolved.to_path_buf(), args.to_vec()),
        };
        crate::registry::StdRunner.run(&prog, &args, timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_local_spawner_checks_the_gate_before_it_spawns() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::write(root.join("CLAUDE.md"), "do things\n").unwrap();
        let gate = SpawnGate::new(root.clone(), Default::default());
        // nothing accepted: refused before anything is looked up (the program does not exist)
        let spec = SpawnSpec {
            program: root.join("no-such-program"),
            args: vec![],
            env: Default::default(),
            cwd: root.clone(),
            target: crate::transport::SpawnTarget::Local,
            reaper: None,
            chosen_modes: Vec::new(),
        };
        let r = LocalSpawner.spawn(&spec, Some(&gate), &|| false);
        assert!(matches!(&r, Err(SpawnError::Gate(m)) if m.contains(crate::project_config::GATE_CHANGED)), "{:?}", r.as_ref().err());
        // accepted: the gate passes and the spawn itself fails
        let key = crate::project_config::scan_with(&root, gate.profile(), crate::project_config::MAX_WALK, crate::project_config::MAX_TIME).key;
        gate.accept(key, false);
        assert!(matches!(LocalSpawner.spawn(&spec, Some(&gate), &|| false), Err(SpawnError::Failed(_))));
        assert!(matches!(LocalSpawner.spawn(&spec, Some(&gate), &|| true), Err(SpawnError::Cancelled)));
    }
}

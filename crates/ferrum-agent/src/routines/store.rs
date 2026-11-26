//! Where routines and their runs live: Ferrum's user state (`<config>/routines/`), never a
//! folder a workspace controls. Owner-only: the directories are 0700 and every file is
//! written 0600 (Unix; Windows: the per-user profile's ACL), each through a new file and a
//! rename (never a partial file, never through a link).
//!
//! ```text
//! routines/routines.json            {"version": 1, "routines": [...]}
//! routines/runs/<id>/runs.json      the last RUNS_KEPT runs (newest last)
//! routines/runs/<id>/<run>.md       the run's transcript (read-only in an editor tab)
//! routines/runs/<id>/<run>.changes.json   the files the run changed, before / after
//! routines/runs/<id>/run.lock       held (an OS file lock) while a run of it is running
//! ```
//! The run lock is an OS lock (`File::try_lock`): it goes with the process that held it,
//! also after a crash, so a parallel run (the window's scheduler and the OS scheduler at
//! the same minute) is impossible and a stale lock cannot exist.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use super::{Routine, Unix, valid_id};

/// Runs kept per routine.
pub const RUNS_KEPT: usize = 50;
/// Bytes of file content kept per run for Review (before + after of every changed file).
pub const CHANGES_MAX_BYTES: usize = 8 << 20;
/// Transcript bytes kept per run.
pub const TRANSCRIPT_MAX_BYTES: usize = 2 << 20;
const MAX_FILE: u64 = 32 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunStatus {
    Running,
    Completed,
    Failed,
    /// Due while Ferrum was closed or the computer slept, by more than the grace period.
    Missed,
    /// Due while a run of the same routine was still running.
    Skipped,
    /// The folder's agent configuration changed since the user accepted it: not started.
    NeedsApproval,
}

impl RunStatus {
    pub fn id(self) -> &'static str {
        match self {
            RunStatus::Running => "running",
            RunStatus::Completed => "completed",
            RunStatus::Failed => "failed",
            RunStatus::Missed => "missed",
            RunStatus::Skipped => "skipped",
            RunStatus::NeedsApproval => "needsApproval",
        }
    }
    pub fn from_id(s: &str) -> RunStatus {
        match s {
            "running" => RunStatus::Running,
            "completed" => RunStatus::Completed,
            "missed" => RunStatus::Missed,
            "skipped" => RunStatus::Skipped,
            "needsApproval" => RunStatus::NeedsApproval,
            _ => RunStatus::Failed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    Schedule,
    /// Run Now.
    Manual,
    /// Started by the OS scheduler (`ferrum --run-routine`).
    Os,
    /// "Run if missed": once after a missed time.
    CatchUp,
}

impl Trigger {
    pub fn id(self) -> &'static str {
        match self {
            Trigger::Schedule => "schedule",
            Trigger::Manual => "manual",
            Trigger::Os => "os",
            Trigger::CatchUp => "catchUp",
        }
    }
    pub fn from_id(s: &str) -> Trigger {
        match s {
            "manual" => Trigger::Manual,
            "os" => Trigger::Os,
            "catchUp" => Trigger::CatchUp,
            _ => Trigger::Schedule,
        }
    }
}

/// One file a run changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileSummary {
    pub path: String,
    /// "created" / "modified" / "deleted".
    pub kind: String,
}

/// One run (or a missed / skipped time) of a routine.
#[derive(Clone, Debug, PartialEq)]
pub struct RunRecord {
    pub id: String,
    pub started_ms: i64,
    pub ended_ms: Option<i64>,
    pub status: RunStatus,
    pub trigger: Trigger,
    /// The scheduled time this record answers (Unix seconds); `None` for Run Now.
    pub due: Option<Unix>,
    /// Why it failed / was skipped / missed (user-facing).
    pub reason: Option<String>,
    /// Permission requests denied during the run ("needed permission for ...").
    pub denied: Vec<String>,
    pub files: Vec<FileSummary>,
    /// (input, output) tokens when the agent reported them.
    pub usage: Option<(u64, u64)>,
    /// A Codex Cloud task this run submitted.
    pub cloud_task: Option<String>,
    /// How many scheduled times one Missed record stands for.
    pub missed_count: u32,
}

impl RunRecord {
    pub fn new(id: String, started_ms: i64, status: RunStatus, trigger: Trigger, due: Option<Unix>) -> RunRecord {
        RunRecord { id, started_ms, ended_ms: None, status, trigger, due, reason: None, denied: Vec::new(), files: Vec::new(), usage: None, cloud_task: None, missed_count: 0 }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id, "started": self.started_ms, "ended": self.ended_ms, "status": self.status.id(), "trigger": self.trigger.id(),
            "due": self.due, "reason": self.reason, "denied": self.denied,
            "files": self.files.iter().map(|f| json!({"path": f.path, "kind": f.kind})).collect::<Vec<_>>(),
            "usage": self.usage.map(|(i, o)| json!({"input": i, "output": o})), "cloudTask": self.cloud_task, "missed": self.missed_count,
        })
    }

    pub fn from_json(v: &Value) -> Option<RunRecord> {
        Some(RunRecord {
            id: v.get("id")?.as_str()?.to_string(),
            started_ms: v.get("started").and_then(Value::as_i64).unwrap_or(0),
            ended_ms: v.get("ended").and_then(Value::as_i64),
            status: RunStatus::from_id(v.get("status").and_then(Value::as_str).unwrap_or("")),
            trigger: Trigger::from_id(v.get("trigger").and_then(Value::as_str).unwrap_or("")),
            due: v.get("due").and_then(Value::as_i64),
            reason: v.get("reason").and_then(Value::as_str).map(str::to_string),
            denied: v.get("denied").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
            files: v
                .get("files")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|f| Some(FileSummary { path: f.get("path")?.as_str()?.into(), kind: f.get("kind").and_then(Value::as_str).unwrap_or("modified").into() })).collect())
                .unwrap_or_default(),
            usage: v.get("usage").and_then(|u| Some((u.get("input")?.as_u64()?, u.get("output")?.as_u64()?))),
            cloud_task: v.get("cloudTask").and_then(Value::as_str).map(str::to_string),
            missed_count: v.get("missed").and_then(Value::as_u64).unwrap_or(0) as u32,
        })
    }

    pub fn duration_ms(&self) -> Option<i64> {
        self.ended_ms.map(|e| (e - self.started_ms).max(0))
    }
}

/// A changed file with its text before and after (for Review).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileContent {
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
    /// Not text, or over the bound: listed without content.
    pub omitted: Option<String>,
}

impl FileContent {
    pub fn to_json(&self) -> Value {
        json!({"path": self.path, "before": self.before, "after": self.after, "omitted": self.omitted})
    }
    pub fn from_json(v: &Value) -> Option<FileContent> {
        Some(FileContent {
            path: v.get("path")?.as_str()?.into(),
            before: v.get("before").and_then(Value::as_str).map(str::to_string),
            after: v.get("after").and_then(Value::as_str).map(str::to_string),
            omitted: v.get("omitted").and_then(Value::as_str).map(str::to_string),
        })
    }
}

/// The routine store (see the module docs).
#[derive(Clone, Debug)]
pub struct Store {
    pub dir: PathBuf,
}

/// Held while a run of a routine is running (dropping it releases the OS lock).
#[derive(Debug)]
pub struct RunLock {
    _f: File,
}

pub fn read_private(path: &Path) -> io::Result<String> {
    let f = ferrum_platform::private::open_private_read(path)?;
    let mut s = String::new();
    f.take(MAX_FILE).read_to_string(&mut s)?;
    Ok(s)
}

/// Write `text` to `path` owner-only, through a new file and a rename.
pub fn write_private(path: &Path, text: &str) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| io::Error::other("no parent"))?;
    let tmp = dir.join(format!(".{}.{}.tmp", path.file_name().and_then(|n| n.to_str()).unwrap_or("f"), std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    {
        let mut f = ferrum_platform::private::create_new_private(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

impl Store {
    pub fn new(dir: PathBuf) -> Store {
        Store { dir }
    }

    /// `<config>/routines` of Ferrum's user state.
    pub fn at_config(config_dir: &Path) -> Store {
        Store::new(config_dir.join("routines"))
    }

    fn ensure(&self, p: &Path) -> io::Result<()> {
        if let Some(parent) = p.parent()
            && parent != self.dir
            && !parent.exists()
        {
            self.ensure(parent)?;
        }
        ferrum_platform::private::ensure_private_dir(p)
    }

    pub fn file(&self) -> PathBuf {
        self.dir.join("routines.json")
    }

    pub fn load(&self) -> Result<Vec<Routine>, String> {
        let text = match read_private(&self.file()) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("{}: {e}", self.file().display())),
        };
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", self.file().display()))?;
        let mut out = Vec::new();
        for r in v.get("routines").and_then(Value::as_array).into_iter().flatten() {
            match Routine::from_json(r) {
                Ok(r) => out.push(r),
                Err(e) => log::warn!("routines: skipped an entry ({e})"),
            }
        }
        Ok(out)
    }

    pub fn save(&self, routines: &[Routine]) -> io::Result<()> {
        if let Some(parent) = self.dir.parent() {
            std::fs::create_dir_all(parent)?;
        }
        ferrum_platform::private::ensure_private_dir(&self.dir)?;
        let v = json!({"version": 1, "routines": routines.iter().map(Routine::to_json).collect::<Vec<_>>()});
        write_private(&self.file(), &serde_json::to_string_pretty(&v).unwrap_or_default())
    }

    pub fn get(&self, id: &str) -> Result<Option<Routine>, String> {
        Ok(self.load()?.into_iter().find(|r| r.id == id))
    }

    fn run_dir(&self, id: &str) -> io::Result<PathBuf> {
        if !valid_id(id) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a routine id"));
        }
        Ok(self.dir.join("runs").join(id))
    }

    fn ensure_run_dir(&self, id: &str) -> io::Result<PathBuf> {
        let d = self.run_dir(id)?;
        if let Some(parent) = self.dir.parent() {
            std::fs::create_dir_all(parent)?;
        }
        ferrum_platform::private::ensure_private_dir(&self.dir)?;
        self.ensure(&self.dir.join("runs"))?;
        ferrum_platform::private::ensure_private_dir(&d)?;
        Ok(d)
    }

    /// The runs of `id`, oldest first.
    pub fn runs(&self, id: &str) -> Vec<RunRecord> {
        let Ok(d) = self.run_dir(id) else { return Vec::new() };
        let Ok(text) = read_private(&d.join("runs.json")) else { return Vec::new() };
        serde_json::from_str::<Value>(&text).ok().and_then(|v| v.get("runs").and_then(Value::as_array).map(|a| a.iter().filter_map(RunRecord::from_json).collect())).unwrap_or_default()
    }

    /// Insert or replace (by id) a run record; keeps the last [`RUNS_KEPT`] and removes the
    /// files of the runs it drops. Serialised by a short index lock.
    pub fn put_run(&self, routine: &str, rec: &RunRecord) -> io::Result<()> {
        let d = self.ensure_run_dir(routine)?;
        let lock = File::options().create(true).truncate(false).write(true).open(d.join("index.lock"))?;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
                Err(std::fs::TryLockError::WouldBlock) => return Err(io::Error::new(io::ErrorKind::WouldBlock, "the run index is locked")),
                Err(std::fs::TryLockError::Error(e)) => return Err(e),
            }
        }
        let mut runs = self.runs(routine);
        match runs.iter_mut().find(|r| r.id == rec.id) {
            Some(r) => *r = rec.clone(),
            None => runs.push(rec.clone()),
        }
        let drop_n = runs.len().saturating_sub(RUNS_KEPT);
        for old in runs.drain(..drop_n) {
            for ext in ["md", "changes.json"] {
                let _ = std::fs::remove_file(d.join(format!("{}.{ext}", old.id)));
            }
        }
        let v = json!({"runs": runs.iter().map(RunRecord::to_json).collect::<Vec<_>>()});
        let r = write_private(&d.join("runs.json"), &v.to_string());
        let _ = lock.unlock();
        r
    }

    pub fn transcript_path(&self, routine: &str, run: &str) -> Option<PathBuf> {
        safe_run_id(run).then(|| self.run_dir(routine).ok().map(|d| d.join(format!("{run}.md")))).flatten()
    }

    pub fn write_transcript(&self, routine: &str, run: &str, text: &str) -> io::Result<()> {
        let d = self.ensure_run_dir(routine)?;
        if !safe_run_id(run) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a run id"));
        }
        let mut t = text;
        let note;
        if t.len() > TRANSCRIPT_MAX_BYTES {
            let mut cut = t.len() - TRANSCRIPT_MAX_BYTES;
            while !t.is_char_boundary(cut) {
                cut += 1;
            }
            note = format!("(The first {} bytes of this transcript were not kept.)\n\n{}", cut, &t[cut..]);
            t = &note;
        }
        write_private(&d.join(format!("{run}.md")), t)
    }

    pub fn transcript(&self, routine: &str, run: &str) -> Option<String> {
        read_private(&self.transcript_path(routine, run)?).ok()
    }

    pub fn write_changes(&self, routine: &str, run: &str, files: &[FileContent]) -> io::Result<()> {
        let d = self.ensure_run_dir(routine)?;
        if !safe_run_id(run) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a run id"));
        }
        let v = json!({"files": files.iter().map(FileContent::to_json).collect::<Vec<_>>()});
        write_private(&d.join(format!("{run}.changes.json")), &v.to_string())
    }

    pub fn changes(&self, routine: &str, run: &str) -> Vec<FileContent> {
        if !safe_run_id(run) {
            return Vec::new();
        }
        let Ok(d) = self.run_dir(routine) else { return Vec::new() };
        let Ok(text) = read_private(&d.join(format!("{run}.changes.json"))) else { return Vec::new() };
        serde_json::from_str::<Value>(&text).ok().and_then(|v| v.get("files").and_then(Value::as_array).map(|a| a.iter().filter_map(FileContent::from_json).collect())).unwrap_or_default()
    }

    /// Take the run lock of `id` (`None`: a run of it is running in some process).
    pub fn lock_run(&self, id: &str) -> io::Result<Option<RunLock>> {
        let d = self.ensure_run_dir(id)?;
        let f = File::options().create(true).truncate(false).write(true).open(d.join("run.lock"))?;
        match f.try_lock() {
            Ok(()) => Ok(Some(RunLock { _f: f })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }

    /// Is a run of `id` running (in any process)?
    pub fn is_running(&self, id: &str) -> bool {
        let Ok(d) = self.run_dir(id) else { return false };
        let Ok(f) = File::options().write(true).open(d.join("run.lock")) else { return false };
        match f.try_lock() {
            Ok(()) => {
                let _ = f.unlock();
                false
            }
            Err(_) => true,
        }
    }

    /// Forget a routine's runs (its definition is removed by the caller).
    pub fn remove_runs(&self, id: &str) {
        if let Ok(d) = self.run_dir(id) {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

/// Run ids: `YYYYMMDD-HHMMSS-xxxx` (digits, letters, `-`).
pub fn safe_run_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 40 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub fn new_run_id(now_ms: i64, zone: &super::Zone) -> String {
    let c = zone.to_local(now_ms / 1000);
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}-{:04x}", c.y, c.m, c.d, c.hh, c.mm, c.ss, (crate::util::now_ms() ^ std::process::id() as u64) & 0xffff)
}

#[cfg(test)]
mod tests {
    use super::super::{AgentKind, Schedule, Where};
    use super::*;

    fn routine(id: &str) -> Routine {
        Routine {
            id: id.into(),
            name: "n".into(),
            folder: "/f".into(),
            host: None,
            agent: AgentKind::Claude,
            prompt: "p".into(),
            mode: "plan".into(),
            schedule: Schedule::Daily { hh: 9, mm: 0 },
            enabled: true,
            run_if_missed: false,
            notify_success: false,
            when_closed: false,
            place: Where::Local,
            since: 0,
            created: 0,
        }
    }

    #[test]
    fn store_is_private_bounded_and_locked() {
        let t = tempfile::tempdir().unwrap();
        let s = Store::at_config(t.path());
        assert!(s.load().unwrap().is_empty());
        s.save(&[routine("r000000000001")]).unwrap();
        assert_eq!(s.load().unwrap().len(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(s.file()).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(&s.dir).unwrap().permissions().mode() & 0o777, 0o700);
        }
        let id = "r000000000001";
        for i in 0..(RUNS_KEPT + 5) {
            let rec = RunRecord::new(format!("run-{i:03}"), i as i64, RunStatus::Completed, Trigger::Schedule, Some(i as i64));
            s.write_transcript(id, &rec.id, "hello").unwrap();
            s.put_run(id, &rec).unwrap();
        }
        let runs = s.runs(id);
        assert_eq!(runs.len(), RUNS_KEPT);
        assert_eq!(runs[0].id, "run-005");
        assert!(s.transcript(id, "run-000").is_none(), "dropped runs lose their files");
        assert_eq!(s.transcript(id, "run-054").as_deref(), Some("hello"));
        let mut r = runs[49].clone();
        r.status = RunStatus::Failed;
        s.put_run(id, &r).unwrap();
        assert_eq!(s.runs(id).len(), RUNS_KEPT);
        assert_eq!(s.runs(id)[49].status, RunStatus::Failed);
        // one run at a time, released with the holder
        let l = s.lock_run(id).unwrap().expect("free");
        assert!(s.is_running(id));
        assert!(s.lock_run(id).unwrap().is_none());
        drop(l);
        assert!(!s.is_running(id));
        assert!(s.transcript_path(id, "../x").is_none());
        assert!(s.runs("../../etc").is_empty());
        s.remove_runs(id);
        assert!(s.runs(id).is_empty());
    }
}

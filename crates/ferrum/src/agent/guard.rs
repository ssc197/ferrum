//! Two guards around agent work that do not depend on what the agent reports:
//!
//! * **Project agent configuration**: before the first agent
//!   start in a folder, `ferrum_agent::project_config::scan` runs on a background thread;
//!   when the folder has configuration a blocking dialog summarises what it would do
//!   ("Cancel" is the default, "Start Agent" needs a deliberate move). The decision is
//!   remembered per folder for exactly that content (a hash) in
//!   `<config>/agent-project-config.json`; a change asks again.
//! * **What changed during a turn**: a bounded snapshot of the folder is taken
//!   (background thread) BEFORE a chat prompt is sent, and another after the turn's grace
//!   period; every difference not attributed to the agent is listed in the turn's Review as
//!   "unannounced during this turn — not attributed", control files first and flagged
//!   dangerous. Nothing runs while no turn does.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crossbeam_channel::{Receiver, unbounded};
use ferrum_agent::activity::TurnId;
use ferrum_agent::manifest::{self, Diff, Manifest};
use ferrum_agent::project_config::{self, ProjectConfig};
use serde_json::{Value, json};

use super::attribution::Verdict;
use crate::notify::Level;
use crate::workbench::Workbench;

/// Prefix of the error `start` returns while the project-configuration decision is pending.
pub const GATE_PENDING: &str = "Waiting for your decision about this folder's agent configuration";

#[derive(Default)]
pub struct ProjectGate {
    /// The folder the scan / decision belong to.
    root: Option<PathBuf>,
    job: Option<Receiver<ProjectConfig>>,
    cfg: Option<Arc<ProjectConfig>>,
    /// Start allowed for this (folder, content hash).
    accepted: Option<(PathBuf, u64)>,
    asking: bool,
    /// The chat message that waits for the decision.
    pub queued: Option<(String, Vec<Value>)>,
}

fn decisions_file() -> PathBuf {
    ferrum_workspace::settings::config_dir().join("agent-project-config.json")
}

fn load_decision(root: &Path) -> Option<u64> {
    let policy = ferrum_workspace::safe_read::ReadPolicy { max_bytes: 1 << 20, symlinks: ferrum_workspace::safe_read::Symlinks::Refuse };
    let text = ferrum_workspace::safe_read::read_to_string(&decisions_file(), &policy).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let h = v.get("decisions")?.get(root.to_string_lossy().as_ref())?.as_str()?;
    u64::from_str_radix(h, 16).ok()
}

fn store_decision(root: &Path, hash: u64) -> std::io::Result<()> {
    let policy = ferrum_workspace::safe_read::ReadPolicy { max_bytes: 1 << 20, symlinks: ferrum_workspace::safe_read::Symlinks::Refuse };
    let mut v: Value = ferrum_workspace::safe_read::read_to_string(&decisions_file(), &policy).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_else(|| json!({}));
    if !v.get("decisions").is_some_and(Value::is_object) {
        v["decisions"] = json!({});
    }
    v["decisions"][root.to_string_lossy().as_ref()] = json!(format!("{hash:016x}"));
    let f = decisions_file();
    if let Some(d) = f.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = f.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&v).unwrap_or_default())?;
    std::fs::rename(&tmp, &f)
}

/// May an agent start in this folder now? `Err(GATE_PENDING…)` while the scan runs or the
/// dialog waits; the caller keeps what it wanted to send and retries after the decision.
pub fn project_gate(wb: &mut Workbench) -> Result<(), String> {
    let Some(root) = super::root(wb) else { return Ok(()) };
    let g = &mut wb.agent.project;
    if g.root.as_ref() != Some(&root) {
        *g = ProjectGate { queued: g.queued.take(), ..Default::default() };
        g.root = Some(root.clone());
    }
    if let Some(cfg) = g.cfg.clone() {
        if cfg.is_empty() || g.accepted == Some((root.clone(), cfg.hash)) {
            return Ok(());
        }
        if load_decision(&root) == Some(cfg.hash) {
            g.accepted = Some((root, cfg.hash));
            return Ok(());
        }
        if !g.asking {
            g.asking = true;
            show_dialog(wb, root, cfg);
        }
        return Err(format!("{GATE_PENDING}."));
    }
    if g.job.is_none() {
        let (tx, rx) = unbounded();
        let waker = wb.waker.clone();
        let r = root.clone();
        if std::thread::Builder::new()
            .name("ferrum-agent-projcfg".into())
            .spawn(move || {
                let _ = tx.send(project_config::scan(&r));
                waker();
            })
            .is_ok()
        {
            g.job = Some(rx);
        }
    }
    Err(format!("{GATE_PENDING} (checking it)."))
}

fn show_dialog(wb: &mut Workbench, root: PathBuf, cfg: Arc<ProjectConfig>) {
    let mapping: Vec<String> = wb
        .agent
        .entry(&wb.agent.selected.clone())
        .map(ferrum_agent::registry::launch_limits_mapping)
        .unwrap_or_default()
        .into_iter()
        .filter(|m| m.mapped.is_none())
        .map(|m| m.limit.to_string())
        .collect();
    let detail = format!(
        "{}\n\nThe agent follows this configuration when it starts here: it can pre-approve actions, run hooks and start tools with your permissions. Ferrum cannot switch these off for the installed agents (no launch switch for: {}). Start the agent only if you have read these files and trust them. Ferrum asks again when any of them changes.",
        cfg.summary(40),
        if mapping.is_empty() { "none".to_string() } else { mapping.join(", ") }
    );
    let hash = cfg.hash;
    let r2 = root.clone();
    let m = crate::modal::Modal::new(
        "This folder has its own agent configuration",
        &detail,
        &["Start Agent", "Cancel"],
        1,
        move |wb, cx, choice| {
            wb.agent.project.asking = false;
            if super::root(wb).as_ref() != Some(&r2) {
                return;
            }
            if choice == 0 {
                if let Err(e) = store_decision(&r2, hash) {
                    wb.notify(Level::Warning, &format!("The decision could not be saved ({e}); Ferrum asks again next time."));
                }
                wb.agent.project.accepted = Some((r2.clone(), hash));
                if let Some((text, blocks)) = wb.agent.project.queued.take()
                    && let Err(e) = super::submit(wb, &text, blocks)
                {
                    let sel = wb.agent.selected.clone();
                    super::push_extra(wb, &sel, super::Extra::Error(e));
                }
            } else {
                let sel = wb.agent.selected.clone();
                if let Some((text, _)) = wb.agent.project.queued.take() {
                    crate::workbench::views::with_aux_of::<super::chat::ChatView, _>(wb, super::VIEW_ID, |v, _| v.set_input(&text));
                }
                if wb.agent.inline.pending {
                    wb.agent.inline.pending = false;
                    super::inline::failed(wb, &sel, "Not started: you cancelled because of this folder's agent configuration.");
                }
                super::push_extra(wb, &sel, super::Extra::Notice("Not started: the agent was not started because of this folder's agent configuration. Your message was not sent.".into()));
            }
            wb.agent.chat_dirty = true;
            let _ = cx;
        },
    )
    .for_folder(root);
    wb.show_modal(m);
}

/// Poll the scan job (called on every agent wake).
pub fn poll_gate(wb: &mut Workbench) {
    let Some(rx) = &wb.agent.project.job else { return };
    let Ok(cfg) = rx.try_recv() else { return };
    wb.agent.project.job = None;
    wb.agent.project.cfg = Some(Arc::new(cfg));
    // continue what waited: the queued chat message, or a pending inline request
    if let Some((text, blocks)) = wb.agent.project.queued.clone()
        && project_gate(wb).is_ok()
    {
        wb.agent.project.queued = None;
        if let Err(e) = super::submit(wb, &text, blocks) {
            let sel = wb.agent.selected.clone();
            super::push_extra(wb, &sel, super::Extra::Error(e));
        }
    } else if wb.agent.inline.pending {
        let _ = project_gate(wb);
    }
    wb.agent.chat_dirty = true;
}

// ---------------------------------------------------------------- turn manifests

enum Job {
    Before,
    After(String, TurnId),
}

#[derive(Default)]
pub struct TurnScans {
    job: Option<(Job, Receiver<Manifest>)>,
    /// The prompt waiting for its "before" snapshot: (conn, session, text, blocks).
    pending: Option<(String, String, String, Vec<Value>)>,
    before: BTreeMap<(String, TurnId), Arc<Manifest>>,
    /// Turns that ended: (conn, turn, when the after-snapshot is due).
    due: Vec<(String, TurnId, u64)>,
    /// Raw differences per turn (filtered against attribution when read).
    pub results: BTreeMap<(String, TurnId), (Vec<Diff>, bool)>,
}

impl TurnScans {
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }
}

fn spawn_snapshot(wb: &mut Workbench, job: Job) {
    let Some(root) = super::root(wb) else { return };
    let (tx, rx) = unbounded();
    let waker = wb.waker.clone();
    if std::thread::Builder::new()
        .name("ferrum-agent-scan".into())
        .spawn(move || {
            let _ = tx.send(manifest::snapshot(&root, manifest::MAX_ENTRIES));
            waker();
        })
        .is_ok()
    {
        wb.agent.scans.job = Some((job, rx));
    }
}

/// Send a chat prompt once the folder's "before" snapshot exists (the snapshot runs on a
/// background thread; the prompt waits for it so nothing the agent does can precede it).
pub fn send_prompt(wb: &mut Workbench, id: &str, session: &str, text: String, blocks: Vec<Value>) -> Result<(), String> {
    if super::root(wb).is_none() {
        return super::prompt_now(wb, id, session, &text, blocks, None);
    }
    if wb.agent.scans.pending.is_some() {
        return Err("the agent is still preparing the previous request".into());
    }
    wb.agent.scans.pending = Some((id.to_string(), session.to_string(), text, blocks));
    if wb.agent.scans.job.is_none() {
        // an after-snapshot still due serves as this prompt's before-snapshot too
        match wb.agent.scans.due.first().cloned() {
            Some((c, t, _)) => {
                wb.agent.scans.due.remove(0);
                spawn_snapshot(wb, Job::After(c, t));
            }
            None => spawn_snapshot(wb, Job::Before),
        }
    }
    wb.agent.chat_dirty = true;
    Ok(())
}

/// A chat turn ended: its after-snapshot is due after the grace period.
pub fn turn_ended(wb: &mut Workbench, conn: &str, turn: TurnId) {
    let due = ferrum_agent::util::now_ms() + super::attribution::GRACE_MS;
    if wb.agent.scans.before.contains_key(&(conn.to_string(), turn)) {
        wb.agent.scans.due.push((conn.to_string(), turn, due));
    }
}

/// Poll the snapshot job, start due after-snapshots. Returns the delay until the next due
/// one (for a timer), if any.
pub fn poll_scans(wb: &mut Workbench) -> Option<u64> {
    if let Some((_, rx)) = &wb.agent.scans.job
        && let Ok(m) = rx.try_recv()
    {
        let (job, _) = wb.agent.scans.job.take().expect("job");
        let m = Arc::new(m);
        if let Job::After(c, t) = job
            && let Some(b) = wb.agent.scans.before.remove(&(c.clone(), t))
            && let Some(root) = super::root(wb)
        {
            let d = manifest::diff(&root, &b, &m);
            wb.agent.scans.results.insert((c, t), (d, b.truncated || m.truncated));
            while wb.agent.scans.results.len() > 64 {
                let k = wb.agent.scans.results.keys().next().cloned().expect("key");
                wb.agent.scans.results.remove(&k);
            }
            wb.agent.review.invalidate();
        }
        if let Some((id, session, text, blocks)) = wb.agent.scans.pending.take() {
            let _ = super::prompt_now(wb, &id, &session, &text, blocks, Some(m));
        }
        wb.agent.chat_dirty = true;
    }
    let now = ferrum_agent::util::now_ms();
    if wb.agent.scans.job.is_none()
        && let Some(i) = wb.agent.scans.due.iter().position(|d| d.2 <= now)
    {
        let (c, t, _) = wb.agent.scans.due.remove(i);
        spawn_snapshot(wb, Job::After(c, t));
    }
    wb.agent.scans.due.iter().map(|d| d.2.saturating_sub(now)).min()
}

/// Record the before-snapshot of a turn that was just sent.
pub fn note_before(wb: &mut Workbench, conn: &str, turn: TurnId, m: Arc<Manifest>) {
    wb.agent.scans.before.insert((conn.to_string(), turn), m);
    while wb.agent.scans.before.len() > 8 {
        let k = wb.agent.scans.before.keys().next().cloned().expect("key");
        wb.agent.scans.before.remove(&k);
    }
}

/// One change of the folder during a turn that is not attributed to the agent.
#[derive(Clone, Debug)]
pub struct Unannounced {
    pub path: PathBuf,
    pub change: &'static str,
    pub dangerous: Option<&'static str>,
}

/// The unattributed changes of `turn` (None: not compared yet), and whether the folder was
/// larger than the snapshot bound.
pub fn unannounced(wb: &Workbench, conn: &str, turn: TurnId) -> Option<(Vec<Unannounced>, bool)> {
    let (diffs, truncated) = wb.agent.scans.results.get(&(conn.to_string(), turn))?;
    let files = wb.agent.rt(conn).and_then(|rt| rt.turn(turn)).map(|t| t.files.clone()).unwrap_or_default();
    let attributed = |p: &Path| {
        files.contains_key(p) || wb.agent.attribution.records.iter().any(|r| r.conn == conn && r.turn == turn && r.path == p && matches!(r.verdict, Verdict::Agent { .. }))
    };
    // A dangerous file is listed even when attributed: its change matters by itself.
    let v = diffs.iter().filter(|d| d.dangerous.is_some() || !attributed(&d.path)).map(|d| Unannounced { path: d.path.clone(), change: d.change.as_str(), dangerous: d.dangerous }).collect();
    Some((v, *truncated))
}

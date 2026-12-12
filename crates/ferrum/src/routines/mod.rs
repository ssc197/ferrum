//! Routines in the window: the "Routines" section of Agent
//! Customizations, the scheduler, Run Now, the run history, Codex Cloud tasks and the
//! read-only Claude Code (claude.ai) listing.
//!
//! * **Where runs run.** Every local run is a child process `ferrum --run-routine <id>`
//!   ([`headless`]): the same code path as a run the OS scheduler starts, with the same
//!   rules, and nothing of it on the UI thread (a thread waits for the child's exit and
//!   wakes the window). A routine of a folder in a WSL distribution runs through the Ferrum
//!   server there (`AgentRoutine`, protocol 11) from a WSL window of that folder.
//! * **One timer.** [`Routines::armed`] is the one time the scheduler waits for: the next
//!   time of any enabled routine, on the WALL clock (`ferrum_platform::walltimer`: a timerfd
//!   on `CLOCK_REALTIME` / a Windows absolute waitable timer, on its own thread that blocks
//!   while nothing is due). No routine enabled: nothing is armed and the thread (if any)
//!   blocks forever: zero wakeups.
//! * **Catch-up.** At startup, on every fire and after a clock change the plan
//!   (`ferrum_agent::routines::plan`) runs what is due within 10 minutes and marks older
//!   times Missed (or runs them once with "Run if missed").

pub mod cloud_ui;
pub mod editor;
pub mod headless;
pub mod review_ext;
pub mod view;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use crossbeam_channel::{Receiver, Sender, unbounded};
use ferrum_agent::routines::ossched::{self, Backend, CommandRunner};
use ferrum_agent::routines::plan::{self, Action, Facts};
use ferrum_agent::routines::store::{RunRecord, RunStatus, Store, Trigger};
use ferrum_agent::routines::{Routine, Where, Zone};
use ferrum_gfx::Cx;
use serde_json::{Value, json};

use crate::commands::Command;
use crate::notify::{Level, ToastAction};
use crate::workbench::Workbench;

pub const CATEGORY: &str = "Routines";

/// What background work sends back.
pub enum Msg {
    Fired,
    ClockChanged,
    /// A run's process ended (or the remote run answered).
    RunEnded { id: String },
    Os { id: String, result: Result<String, String>, registering: bool },
    Cloud(cloud_ui::CloudMsg),
}

/// A run this window started.
#[derive(Clone, Debug)]
pub struct Running {
    pub started_ms: i64,
    pub trigger: Trigger,
}

struct TimerThread {
    timer: Arc<ferrum_platform::walltimer::WallTimer>,
}

pub struct Routines {
    pub loaded: bool,
    pub list: Vec<Routine>,
    pub runs: BTreeMap<String, Vec<RunRecord>>,
    pub running: BTreeMap<String, Running>,
    /// Routines a run of which another process holds the lock for (seen at the last load).
    pub os_running: BTreeSet<String>,
    pub error: Option<String>,
    pub tx: Sender<Msg>,
    rx: Receiver<Msg>,
    timer: Option<TimerThread>,
    /// The time (Unix seconds) the one timer is armed for.
    pub armed: Option<i64>,
    /// Times the timer was (re-)armed / fired / plans made (tests, diagnostics).
    pub arms: u64,
    pub fires: u64,
    pub plans: u64,
    pub zone: Zone,
    /// The registration result of each routine that runs when Ferrum is closed.
    pub os: BTreeMap<String, Result<String, String>>,
    pub backend: Option<Backend>,
    /// An agent whose project-configuration dialog the user asked for (Review
    /// Configuration...): shown when its scan is ready.
    pub gate_wanted: Option<String>,
    pub cloud: cloud_ui::CloudUi,
    /// Toasts shown for runs (run ids), so a run is announced once.
    pub announced: BTreeSet<String>,
    pub started: u64,
}

impl Default for Routines {
    fn default() -> Self {
        let (tx, rx) = unbounded();
        Routines {
            loaded: false,
            list: Vec::new(),
            runs: BTreeMap::new(),
            running: BTreeMap::new(),
            os_running: BTreeSet::new(),
            error: None,
            tx,
            rx,
            timer: None,
            armed: None,
            arms: 0,
            fires: 0,
            plans: 0,
            zone: Zone::utc(),
            os: BTreeMap::new(),
            backend: None,
            gate_wanted: None,
            cloud: Default::default(),
            announced: BTreeSet::new(),
            started: 0,
        }
    }
}

fn st(wb: &mut Workbench) -> &mut Routines {
    &mut wb.agent.custom.routines
}

pub fn now_s() -> i64 {
    headless::now_ms() / 1000
}

/// The store of this user (Ferrum's config folder).
pub fn store() -> Store {
    headless::store()
}

// ------------------------------------------------------------------ loading and saving

/// Read the routines and their runs (small files; again after every change and run).
pub fn load(wb: &mut Workbench) {
    let s = store();
    let r = st(wb);
    r.zone = Zone::local();
    match s.load() {
        Ok(list) => {
            r.error = None;
            r.runs = list.iter().map(|x| (x.id.clone(), s.runs(&x.id))).collect();
            r.os_running = list.iter().filter(|x| !r.running.contains_key(&x.id) && s.is_running(&x.id)).map(|x| x.id.clone()).collect();
            r.list = list;
        }
        Err(e) => r.error = Some(e),
    }
    r.loaded = true;
}

fn reload_runs(wb: &mut Workbench, id: &str) {
    let s = store();
    let runs = s.runs(id);
    let r = st(wb);
    r.runs.insert(id.to_string(), runs);
    if s.is_running(id) && !r.running.contains_key(id) {
        r.os_running.insert(id.to_string());
    } else {
        r.os_running.remove(id);
    }
}

/// Save the definitions (re-read first: another window may have changed them).
pub fn save(wb: &mut Workbench) -> bool {
    let list = st(wb).list.clone();
    match store().save(&list) {
        Ok(()) => true,
        Err(e) => {
            wb.notify(Level::Error, &format!("The routines could not be saved: {e}"));
            false
        }
    }
}

pub fn get(wb: &Workbench, id: &str) -> Option<Routine> {
    wb.agent.custom.routines.list.iter().find(|r| r.id == id).cloned()
}

/// Insert or replace a routine, save, re-register and plan again.
pub fn put(wb: &mut Workbench, mut r: Routine, schedule_changed: bool) {
    if schedule_changed {
        r.since = now_s();
    }
    let old = get(wb, &r.id);
    {
        let s = st(wb);
        match s.list.iter_mut().find(|x| x.id == r.id) {
            Some(x) => *x = r.clone(),
            None => s.list.push(r.clone()),
        }
    }
    if !save(wb) {
        return;
    }
    let os_before = old.as_ref().is_some_and(|o| o.when_closed && o.enabled);
    let os_now = r.when_closed && r.enabled && r.problem().is_none();
    if os_now && (old.as_ref() != Some(&r) || !os_before) {
        register(wb, &r);
    } else if os_before && !os_now {
        unregister(wb, &r.id);
    }
    replan(wb);
}

pub fn remove(wb: &mut Workbench, id: &str) {
    let r = get(wb, id);
    st(wb).list.retain(|x| x.id != id);
    if !save(wb) {
        return;
    }
    store().remove_runs(id);
    st(wb).runs.remove(id);
    // deleting a routine removes its OS registration (also when it was off)
    if r.is_some_and(|r| r.when_closed) {
        unregister(wb, id);
    }
    replan(wb);
}

// ------------------------------------------------------------------ the scheduler

fn ensure_timer(wb: &mut Workbench) -> Option<Arc<ferrum_platform::walltimer::WallTimer>> {
    if crate::features::refused(wb, crate::features::Feature::Agents, "ensure_timer") {
        return None;
    }
    if let Some(t) = &st(wb).timer {
        return Some(t.timer.clone());
    }
    let timer = match ferrum_platform::walltimer::WallTimer::new() {
        Ok(t) => Arc::new(t),
        Err(e) => {
            log::warn!("routines: no wall-clock timer ({e})");
            return None;
        }
    };
    let (t2, tx, waker) = (timer.clone(), st(wb).tx.clone(), wb.waker.clone());
    let spawned = std::thread::Builder::new().name("ferrum-routines-timer".into()).spawn(move || {
        loop {
            let m = match t2.wait() {
                ferrum_platform::walltimer::Woke::Fired => Msg::Fired,
                ferrum_platform::walltimer::Woke::ClockChanged => Msg::ClockChanged,
                ferrum_platform::walltimer::Woke::Closed => break,
            };
            if tx.send(m).is_err() {
                break;
            }
            waker();
        }
    });
    if spawned.is_err() {
        return None;
    }
    st(wb).timer = Some(TimerThread { timer: timer.clone() });
    Some(timer)
}

/// Arm the one timer for `at` (Unix seconds) or disarm it.
fn arm(wb: &mut Workbench, at: Option<i64>) {
    if st(wb).armed == at {
        return;
    }
    st(wb).armed = at;
    if at.is_none() && st(wb).timer.is_none() {
        return;
    }
    if let Some(t) = ensure_timer(wb) {
        // a fixed test clock never reaches a time: the timer is armed but not waited for
        let fixed = std::env::var_os("FERRUM_ROUTINES_NOW").is_some();
        let _ = t.set(if fixed { None } else { at.map(|s| s * 1000) });
        st(wb).arms += 1;
    }
}

fn facts(wb: &Workbench, r: &Routine) -> Facts {
    let s = &wb.agent.custom.routines;
    Facts {
        handled: s.runs.get(&r.id).and_then(|v| plan::handled(v)),
        running: s.running.contains_key(&r.id) || s.os_running.contains(&r.id),
        os_owned: r.when_closed && s.os.get(&r.id).is_none_or(|x| x.is_ok()),
    }
}

/// Decide what is due now, do it, and arm the timer for the next time.
pub fn replan(wb: &mut Workbench) {
    // what other windows and the OS scheduler did meanwhile (small files)
    load(wb);
    let now = now_s();
    let zone = st(wb).zone.clone();
    // this window schedules the routines it can run: local folders, and in a WSL window the
    // routines of its own folder there (another window of that folder runs them otherwise)
    let remote_key = crate::agent::hostfs::folder_is_remote(wb).then(|| wb.host.key_prefix()).flatten();
    let root = crate::agent::hostfs::root(wb).map(|p| p.to_string_lossy().into_owned());
    let list: Vec<Routine> = st(wb).list.iter().filter(|r| r.host.is_none() || (r.host == remote_key && root.as_deref() == Some(r.folder.as_str()))).cloned().collect();
    let with: Vec<(&Routine, Facts)> = list.iter().map(|r| (r, facts(wb, r))).collect();
    let p = plan::plan(&with, now, &zone);
    st(wb).plans += 1;
    for a in p.actions {
        match a {
            Action::Run { id, due, trigger } => start_run(wb, &id, trigger, Some(due)),
            Action::Missed { id, due, count } => {
                let mut rec = RunRecord::new(ferrum_agent::routines::store::new_run_id(now * 1000, &zone), now * 1000, RunStatus::Missed, Trigger::Schedule, Some(due));
                rec.ended_ms = Some(now * 1000);
                rec.missed_count = count;
                let when = zone.to_local(due).short();
                rec.reason = Some(if count > 1 { format!("{count} times were missed (the last at {when}): Ferrum was closed or the computer was asleep.") } else { format!("Due at {when}: Ferrum was closed or the computer was asleep.") });
                let _ = store().put_run(&id, &rec);
                reload_runs(wb, &id);
            }
            Action::Skipped { id, due } => {
                let mut rec = RunRecord::new(ferrum_agent::routines::store::new_run_id(now * 1000, &zone), now * 1000, RunStatus::Skipped, Trigger::Schedule, Some(due));
                rec.ended_ms = Some(now * 1000);
                rec.reason = Some(format!("Due at {} while the previous run was still running.", zone.to_local(due).short()));
                let _ = store().put_run(&id, &rec);
                reload_runs(wb, &id);
            }
        }
    }
    arm(wb, p.wake);
}

// ------------------------------------------------------------------ runs

/// Start a run of `id` now (Run Now, the scheduler).
pub fn start_run(wb: &mut Workbench, id: &str, trigger: Trigger, due: Option<i64>) {
    if crate::features::refused(wb, crate::features::Feature::Agents, "start_run") {
        return;
    }
    let Some(r) = get(wb, id) else { return };
    if st(wb).running.contains_key(id) || store().is_running(id) {
        if trigger == Trigger::Manual {
            wb.notify(Level::Info, &format!("Routine \u{201c}{}\u{201d} is already running.", r.name));
        } else if due.is_some() && store().runs(id).iter().any(|x| x.due == due) {
            // another window or the OS scheduler runs this very time
        } else {
            let mut rec = RunRecord::new(ferrum_agent::routines::store::new_run_id(headless::now_ms(), &st(wb).zone), headless::now_ms(), RunStatus::Skipped, trigger, due);
            rec.ended_ms = Some(headless::now_ms());
            rec.reason = Some("A run of this routine was still running.".into());
            let _ = store().put_run(id, &rec);
            reload_runs(wb, id);
        }
        return;
    }
    st(wb).running.insert(id.to_string(), Running { started_ms: headless::now_ms(), trigger });
    st(wb).started += 1;
    if r.host.is_some() {
        cloud_ui::start_remote_run(wb, &r, trigger, due);
        return;
    }
    // the shared invocation (`ferrum_platform::cli`): Ferrum's own binary, in the neutral
    // directory, a sanitized PATH (the run resolves the agent itself)
    let mut args: Vec<String> = vec![headless::ARG.into(), id.to_string(), "--trigger".into(), trigger.id().to_string()];
    if let Some(d) = due {
        args.extend(["--due".to_string(), d.to_string()]);
    }
    let me = ferrum_platform::cli::Program { exec: headless::exe(), pre: Vec::new() };
    let mut cmd = ferrum_platform::cli::invocation(&me, &args, ferrum_platform::cli::Cwd::Neutral, &[], None).command();
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
    let (tx, waker, id2) = (st(wb).tx.clone(), wb.waker.clone(), id.to_string());
    match cmd.spawn() {
        Ok(mut child) => {
            let _ = std::thread::Builder::new().name("ferrum-routine-run".into()).spawn(move || {
                let mut err = String::new();
                if let Some(mut e) = child.stderr.take() {
                    use std::io::Read;
                    let _ = (&mut e).take(64 << 10).read_to_string(&mut err);
                }
                let _ = child.wait();
                if !err.trim().is_empty() {
                    log::info!("routine run: {}", err.trim());
                }
                let _ = tx.send(Msg::RunEnded { id: id2 });
                waker();
            });
        }
        Err(e) => {
            st(wb).running.remove(id);
            wb.notify(Level::Error, &format!("Routine \u{201c}{}\u{201d} could not be started: {e}", r.name));
        }
    }
}

fn run_ended(wb: &mut Workbench, id: &str) {
    st(wb).running.remove(id);
    reload_runs(wb, id);
    let Some(r) = get(wb, id) else { return };
    let Some(last) = st(wb).runs.get(id).and_then(|v| v.last()).cloned() else { return };
    if !st(wb).announced.insert(last.id.clone()) {
        return;
    }
    let args = json!({"id": id, "run": last.id});
    let show = ToastAction::new("Show Run", "routines.showRun", args.clone());
    let key = format!("routine.{id}");
    match last.status {
        RunStatus::Failed => {
            let msg = format!("Routine \u{201c}{}\u{201d} failed: {}", r.name, last.reason.clone().unwrap_or_default());
            wb.toasts.push_keyed(&key, Level::Error, &msg, vec![show], false);
        }
        RunStatus::NeedsApproval => {
            let msg = format!("Routine \u{201c}{}\u{201d} did not start: {}.", r.name, ferrum_agent::routines::run::NEEDS_APPROVAL);
            wb.toasts.push_keyed(&key, Level::Warning, &msg, vec![ToastAction::new("Review Configuration...", "routines.approve", json!({"id": id})), show], false);
            // the title bar's Chat button counts it until the chat is shown
            crate::agent::note_attention(wb, &format!("routine.{id}.{}", last.id), None);
        }
        RunStatus::Completed if r.notify_success => {
            let files = if last.files.is_empty() { String::new() } else { format!(" ({} file{} changed)", last.files.len(), if last.files.len() == 1 { "" } else { "s" }) };
            let mut acts = vec![show];
            if !last.files.is_empty() {
                acts.push(ToastAction::new("Review Changes", "routines.reviewRun", args));
            }
            wb.toasts.push_keyed(&key, Level::Info, &format!("Routine \u{201c}{}\u{201d} completed{files}.", r.name), acts, false);
        }
        _ => {}
    }
    log::info!("routine {} {}", id, last.status.id());
}

// ------------------------------------------------------------------ OS registration

/// The runner of OS-scheduler commands: the real commands, or (tests) a log of them
/// (`FERRUM_ROUTINES_OS_LOG=<file>`: every command is appended there and succeeds).
pub fn os_runner() -> Box<dyn CommandRunner> {
    struct LogRunner(PathBuf);
    impl CommandRunner for LogRunner {
        fn run(&self, program: &str, args: &[String], stdin: Option<&[u8]>) -> Result<(i32, String, String), String> {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&self.0).map_err(|e| e.to_string())?;
            let line = json!({"program": program, "args": args, "stdin": stdin.map(|s| String::from_utf8_lossy(s).into_owned())});
            let _ = writeln!(f, "{line}");
            Ok((0, String::new(), String::new()))
        }
    }
    match std::env::var_os("FERRUM_ROUTINES_OS_LOG") {
        Some(p) => Box::new(LogRunner(PathBuf::from(p))),
        None => Box::new(ossched::StdRunner),
    }
}

fn unit_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).or_else(|| dirs::home_dir().map(|h| h.join(".config"))).unwrap_or_else(|| PathBuf::from(".config")).join("systemd").join("user")
}

fn os_job(wb: &mut Workbench, id: String, routine: Option<Routine>) {
    // Registering with the OS scheduler is refused with Agents off; removing a registration never
    // is (a switch that turns Agents off must be able to take its routines out of the scheduler).
    if routine.is_some() && crate::features::refused(wb, crate::features::Feature::Agents, "os_job") {
        return;
    }
    let (tx, waker, zone) = (st(wb).tx.clone(), wb.waker.clone(), st(wb).zone.clone());
    let temp = store().dir;
    os_queue::run(Box::new(move || {
        let runner = os_runner();
        let backend = if std::env::var_os("FERRUM_ROUTINES_OS_LOG").is_some() && !cfg!(windows) { Backend::Systemd } else { ossched::detect(&*runner) };
        let reg = ossched::Registrar { backend, exe: headless::exe(), unit_dir: unit_dir(), temp_dir: temp, runner: &*runner };
        let registering = routine.is_some();
        let result = match routine {
            Some(r) => {
                let next = r.schedule.next_after(plan::handled(&[]).unwrap_or(r.since).max(r.since), &zone).map(|t| {
                    let c = zone.to_local(t);
                    format!("{:04}-{:02}-{:02}T{:02}:{:02}:00", c.y, c.m, c.d, c.hh, c.mm)
                });
                reg.register(&r, &next.unwrap_or_default()).map(|what| format!("{what} ({})", backend.name()))
            }
            None => reg.unregister(&id).map(|()| String::new()),
        };
        let _ = tx.send(Msg::Os { id, result, registering });
        waker();
    }));
}

/// Called at window start with Agents off: Agents may have been turned off while Ferrum was closed
/// (a settings edit), which leaves the routines that run while Ferrum is closed registered with the
/// system scheduler, each firing refused. They are taken out once per process, on the scheduler
/// queue's own thread (it reads the store; nothing waits for it and nothing is polled). Turning
/// Agents on registers them again, as after a switch in a window.
pub fn leave_os_scheduler_at_start() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    let s = store();
    os_queue::run(Box::new(move || {
        let Ok(list) = s.load() else { return };
        let ids: Vec<String> = list.iter().filter(|r| r.enabled && r.when_closed && r.host.is_none()).map(|r| r.id.clone()).collect();
        if ids.is_empty() {
            return;
        }
        let runner = os_runner();
        let backend = if std::env::var_os("FERRUM_ROUTINES_OS_LOG").is_some() && !cfg!(windows) { Backend::Systemd } else { ossched::detect(&*runner) };
        let reg = ossched::Registrar { backend, exe: headless::exe(), unit_dir: unit_dir(), temp_dir: s.dir.clone(), runner: &*runner };
        for id in ids {
            if let Err(e) = reg.unregister(&id) {
                log::warn!("routine {id}: could not be removed from the system scheduler: {e}");
            }
        }
    }));
}

/// OS-scheduler jobs run one after another, in the order they were asked, on one `ferrum-routine-os`
/// thread that exists only while jobs are queued (it ends when the queue is empty: no timer, no idle
/// thread). A quick unregister then register of one routine (Agents off and on) can therefore never
/// finish in the opposite order.
mod os_queue {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    pub type Job = Box<dyn FnOnce() + Send>;

    struct Queue {
        jobs: VecDeque<Job>,
        running: bool,
    }

    static QUEUE: Mutex<Queue> = Mutex::new(Queue { jobs: VecDeque::new(), running: false });

    fn lock() -> std::sync::MutexGuard<'static, Queue> {
        QUEUE.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn run(job: Job) {
        let mut q = lock();
        q.jobs.push_back(job);
        if q.running {
            return;
        }
        q.running = true;
        if std::thread::Builder::new().name("ferrum-routine-os".into()).spawn(worker).is_err() {
            q.running = false;
            q.jobs.clear();
        }
    }

    /// If a job panics, the queue must not stay "running" for the rest of the process: later jobs
    /// start a new thread.
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            if std::thread::panicking() {
                lock().running = false;
            }
        }
    }

    fn worker() {
        let _reset = Reset;
        loop {
            let job = {
                let mut q = lock();
                match q.jobs.pop_front() {
                    Some(j) => j,
                    None => {
                        q.running = false;
                        return;
                    }
                }
            };
            job();
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::{Arc, mpsc};

        #[test]
        fn jobs_run_in_the_order_they_were_asked_and_the_thread_ends() {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let (tx, rx) = mpsc::channel();
            for i in 0..40u64 {
                let (seen, tx) = (seen.clone(), tx.clone());
                run(Box::new(move || {
                    // the earlier jobs are the slow ones: a parallel run would finish them last
                    std::thread::sleep(std::time::Duration::from_millis(40u64.saturating_sub(i)));
                    seen.lock().unwrap().push(i);
                    let _ = tx.send(());
                }));
            }
            for _ in 0..40 {
                rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
            }
            assert_eq!(*seen.lock().unwrap(), (0..40).collect::<Vec<_>>());
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while lock().running && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(!lock().running, "the thread ends when the queue is empty");
        }

        #[test]
        fn a_job_that_panics_does_not_stall_the_queue() {
            let (tx, rx) = mpsc::channel();
            run(Box::new(|| panic!("a job failed (expected in this test)")));
            // jobs asked after the panic still run, whether or not the old thread is gone yet
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let mut ran = false;
            while !ran && std::time::Instant::now() < deadline {
                let tx = tx.clone();
                run(Box::new(move || {
                    let _ = tx.send(());
                }));
                ran = rx.recv_timeout(std::time::Duration::from_millis(500)).is_ok();
            }
            assert!(ran, "the queue stalled after a panic");
        }
    }
}

pub fn register(wb: &mut Workbench, r: &Routine) {
    if r.host.is_some() {
        st(wb).os.insert(r.id.clone(), Err("Runs of a WSL folder while Ferrum is closed are not supported yet: open a WSL window of the folder.".into()));
        return;
    }
    os_job(wb, r.id.clone(), Some(r.clone()));
}

pub fn unregister(wb: &mut Workbench, id: &str) {
    st(wb).os.remove(id);
    os_job(wb, id.to_string(), None);
}

// ------------------------------------------------------------------ wakes

/// Drain what background work sent (called on every agent / customizations wake).
pub fn on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let msgs: Vec<Msg> = st(wb).rx.try_iter().collect();
    let mut any = !msgs.is_empty();
    let agents_off = !wb.features.on(crate::features::Feature::Agents);
    for m in msgs {
        // Agents is off: a run that was in flight just ends (its own process wrote its record), and
        // nothing is announced (its buttons are Agents' commands) or planned again.
        if agents_off {
            match m {
                Msg::RunEnded { id } => {
                    st(wb).running.remove(&id);
                    log::info!("routine {id}: its run ended while Agents is off");
                }
                // (A removal that failed is still told: the routine would go on starting.)
                Msg::Os { result: Err(e), .. } => wb.notify(Level::Error, &format!("Routine OS registration: {e}")),
                Msg::Os { .. } | Msg::Fired | Msg::ClockChanged | Msg::Cloud(_) => {}
            }
            continue;
        }
        match m {
            Msg::Fired => {
                st(wb).fires += 1;
                st(wb).armed = None;
                replan(wb);
            }
            Msg::ClockChanged => {
                st(wb).armed = None;
                replan(wb);
            }
            Msg::RunEnded { id } => {
                run_ended(wb, &id);
                replan(wb);
            }
            Msg::Os { id, result, registering } => {
                if let Err(e) = &result {
                    wb.notify(Level::Error, &format!("Routine OS registration: {e}"));
                }
                if registering {
                    st(wb).os.insert(id, result);
                }
            }
            Msg::Cloud(c) => cloud_ui::on_msg(wb, cx, c),
        }
    }
    // the project-configuration dialog the user asked for, once its scan is ready
    if let Some(agent) = st(wb).gate_wanted.clone()
        && !wb.agent.project.busy()
    {
        st(wb).gate_wanted = None;
        match crate::agent::guard::project_gate(wb, &agent) {
            Ok(_) => wb.notify(Level::Info, "This folder's agent configuration is accepted: the routine runs at its next time (or Run Now)."),
            Err(_) if wb.agent.project.busy() => {}
            Err(e) => wb.notify(Level::Warning, &e),
        }
        any = true;
    }
    if any {
        cx.request_redraw();
    }
    any
}

// ------------------------------------------------------------------ actions

fn arg_id(a: &Value) -> Option<String> {
    a.get("id").and_then(Value::as_str).map(str::to_string)
}

fn with_routine(wb: &mut Workbench, a: &Value, f: impl FnOnce(&mut Workbench, Routine)) {
    if !st(wb).loaded {
        load(wb);
    }
    match arg_id(a).and_then(|id| get(wb, &id)) {
        Some(r) => f(wb, r),
        None => wb.notify(Level::Warning, "No such routine."),
    }
}

pub fn pause(wb: &mut Workbench, r: Routine, on: bool) {
    let mut r = r;
    r.enabled = on;
    // resumed: the times while it was paused are not missed
    put(wb, r, on);
}

pub fn duplicate(wb: &mut Workbench, r: Routine) {
    let mut d = r.clone();
    d.id = ferrum_agent::routines::new_id(st(wb).list.len() as u64 + 7);
    d.name = format!("{} (copy)", r.name);
    d.enabled = false;
    d.when_closed = false;
    d.created = now_s();
    put(wb, d, true);
}

pub fn confirm_delete(wb: &mut Workbench, r: Routine) {
    let detail = if r.when_closed { "Its run history and its registration with the OS scheduler are removed too." } else { "Its run history is removed too." };
    let id = r.id.clone();
    let m = crate::modal::Modal::new(&format!("Delete the routine \u{201c}{}\u{201d}?", r.name), detail, &["Delete", "Cancel"], 1, move |wb, _cx, choice| {
        if choice == 0 {
            remove(wb, &id);
        }
    });
    wb.show_modal(m);
}

/// Review Configuration...: the project-configuration dialog of the routine's folder (it
/// must be the open folder: the dialog belongs to it).
pub fn approve(wb: &mut Workbench, r: Routine) {
    let open = crate::agent::hostfs::root(wb).map(|p| p.to_string_lossy().into_owned());
    let same = open.as_deref().is_some_and(|o| ferrum_platform::paths::eq(std::path::Path::new(o), std::path::Path::new(&r.folder))) && r.host.is_none() == !crate::agent::hostfs::folder_is_remote(wb);
    if !same {
        wb.notify(Level::Info, &format!("Open the folder {} to review its agent configuration; the routine runs once you accept it.", r.folder));
        return;
    }
    if !wb.is_trusted() {
        wb.notify(Level::Warning, "This folder is not trusted: routines never run here.");
        return;
    }
    let agent = r.agent.id().to_string();
    match crate::agent::guard::project_gate(wb, &agent) {
        Ok(_) => wb.notify(Level::Info, "This folder's agent configuration is accepted: the routine runs at its next time (or Run Now)."),
        Err(_) => st(wb).gate_wanted = Some(agent),
    }
}

/// The transcript of a run in a read-only editor tab.
pub fn open_transcript(wb: &mut Workbench, cx: &mut Cx, id: &str, run: &str) {
    let r = get(wb, id);
    let text = store().transcript(id, run).unwrap_or_else(|| "This run has no transcript.".into());
    let rec = st(wb).runs.get(id).and_then(|v| v.iter().find(|x| x.id == run)).cloned();
    let mut t = text;
    if let Some(rec) = &rec {
        t.push_str(&format!("\n\n---\n\n{}\n", view::run_summary(wb, rec)));
        if !rec.files.is_empty() {
            t.push_str("\nFiles changed:\n");
            for f in &rec.files {
                t.push_str(&format!("- {} ({})\n", f.path, f.kind));
            }
        }
        if let Some((i, o)) = rec.usage {
            t.push_str(&format!("\nTokens: {i} in, {o} out\n"));
        }
    }
    let title = format!("{} \u{2014} run {}", r.as_ref().map(|r| r.name.as_str()).unwrap_or("Routine"), rec.as_ref().map(|x| st(wb).zone.to_local(x.started_ms / 1000).short()).unwrap_or_default());
    let doc = wb.docs.open_virtual(&format!("routine-run:{id}:{run}"), &title, "Read-only: a routine's run transcript");
    let _ = wb.replace_text(doc, &ferrum_text::Rope::from(t.as_str()), crate::docs::bus::EditOrigin::Virtual);
    wb.docs.mark_clean(doc);
    let lang = wb.docs.registry.detect(Some(std::path::Path::new("run.md")), None);
    wb.docs.set_language(doc, lang);
    wb.open_doc(cx, doc, crate::workbench::OpenOptions { preview: false, focus: true, ..Default::default() });
    cx.request_redraw();
}

/// Show Runs: the history, newest first; a run opens its transcript (and its changes).
pub fn show_runs(wb: &mut Workbench, r: Routine) {
    reload_runs(wb, &r.id);
    let runs = st(wb).runs.get(&r.id).cloned().unwrap_or_default();
    if runs.is_empty() {
        wb.notify(Level::Info, &format!("Routine \u{201c}{}\u{201d} has not run yet.", r.name));
        return;
    }
    let items: Vec<crate::quick_input::QuickItem> = runs
        .iter()
        .rev()
        .map(|x| crate::quick_input::QuickItem { label: view::run_title(wb, x), description: view::run_detail(x), detail: x.reason.clone().unwrap_or_default(), id: x.id.clone(), ..Default::default() })
        .collect();
    let id = r.id.clone();
    crate::quick_input::open_pick(wb, &format!("Runs of \u{201c}{}\u{201d} (last {})", r.name, ferrum_agent::routines::store::RUNS_KEPT), items, move |wb, cx, it| show_run(wb, cx, &id, &it.id));
}

/// One run: its transcript, and Review when it changed files.
pub fn show_run(wb: &mut Workbench, cx: &mut Cx, id: &str, run: &str) {
    open_transcript(wb, cx, id, run);
    let files = st(wb).runs.get(id).and_then(|v| v.iter().find(|x| x.id == run)).is_some_and(|x| !x.files.is_empty());
    if files {
        review_ext::show_run(wb, cx, id, run);
    }
}

fn register_commands(wb: &mut Workbench) {
    let c = &mut wb.commands;
    c.register(Command::new("routines.new", "New Routine...", |wb, _cx, _| editor::new_routine(wb)).category(CATEGORY));
    c.register(Command::new("routines.edit", "Edit Routine...", |wb, _cx, a| with_routine(wb, a, editor::edit)).category(CATEGORY));
    c.register(Command::new("routines.changeTime", "Change Time...", |wb, _cx, a| with_routine(wb, a, editor::change_time)).category(CATEGORY));
    c.register(Command::new("routines.runNow", "Run Now", |wb, _cx, a| with_routine(wb, a, |wb, r| start_run(wb, &r.id, Trigger::Manual, None))).category(CATEGORY));
    c.register(Command::new("routines.pause", "Pause", |wb, _cx, a| with_routine(wb, a, |wb, r| pause(wb, r, false))).category(CATEGORY));
    c.register(Command::new("routines.resume", "Resume", |wb, _cx, a| with_routine(wb, a, |wb, r| pause(wb, r, true))).category(CATEGORY));
    c.register(Command::new("routines.duplicate", "Duplicate", |wb, _cx, a| with_routine(wb, a, duplicate)).category(CATEGORY));
    c.register(Command::new("routines.delete", "Delete...", |wb, _cx, a| with_routine(wb, a, confirm_delete)).category(CATEGORY));
    c.register(Command::new("routines.deleteNow", "Delete (no question)", |wb, _cx, a| with_routine(wb, a, |wb, r| remove(wb, &r.id))).category(CATEGORY).hidden());
    c.register(Command::new("routines.showRuns", "Show Runs", |wb, _cx, a| with_routine(wb, a, show_runs)).category(CATEGORY));
    c.register(Command::new("routines.showRun", "Show Run", |wb, cx, a| {
        if let (Some(id), Some(run)) = (arg_id(a), a.get("run").and_then(Value::as_str)) {
            show_run(wb, cx, &id, run);
        }
    }).category(CATEGORY).hidden());
    c.register(Command::new("routines.openTranscript", "Open Transcript", |wb, cx, a| {
        if let (Some(id), Some(run)) = (arg_id(a), a.get("run").and_then(Value::as_str)) {
            open_transcript(wb, cx, &id, run);
        }
    }).category(CATEGORY).hidden());
    c.register(Command::new("routines.reviewRun", "Review Changes", |wb, cx, a| {
        if let (Some(id), Some(run)) = (arg_id(a), a.get("run").and_then(Value::as_str)) {
            review_ext::show_run(wb, cx, &id, run);
        }
    }).category(CATEGORY).hidden());
    c.register(Command::new("routines.approve", "Review Configuration...", |wb, _cx, a| with_routine(wb, a, approve)).category(CATEGORY).hidden());
    c.register(Command::new("routines.refresh", "Refresh Routines", |wb, _cx, _| {
        load(wb);
        replan(wb);
    }).category(CATEGORY));
    // scripted tests: put a routine as JSON (the same checks as the editor's Save)
    c.register(Command::new("routines.test.put", "Put Routine (tests)", |wb, _cx, a| {
        match Routine::from_json(a) {
            Ok(r) => put(wb, r, false),
            Err(e) => wb.notify(Level::Error, &e),
        }
    }).hidden());
    cloud_ui::register_commands(wb);
}

pub fn install(wb: &mut Workbench) {
    register_commands(wb);
    cloud_ui::load_state(wb);
    // the scheduler starts with the window: times missed while Ferrum was closed are marked,
    // what is due runs, and the one timer is armed (nothing when no routine is enabled)
    if store().file().exists() {
        replan(wb);
    } else {
        st(wb).loaded = true;
        st(wb).zone = Zone::local();
    }
}

pub fn dump(wb: &Workbench) -> Value {
    let s = &wb.agent.custom.routines;
    let now = now_s();
    json!({
        "loaded": s.loaded,
        "error": s.error,
        "timers": u32::from(s.armed.is_some()),
        "armed": s.armed,
        "armedLocal": s.armed.map(|t| s.zone.to_local(t).long()),
        "arms": s.arms, "fires": s.fires, "plans": s.plans, "started": s.started,
        "zone": s.zone.rule,
        "routines": s.list.iter().map(|r| {
            let runs = s.runs.get(&r.id).cloned().unwrap_or_default();
            json!({
                "id": r.id, "name": r.name, "enabled": r.enabled, "schedule": r.schedule.describe(),
                "state": view::state_of(s, r, now).label(&s.zone),
                "next": plan::next_time(r, plan::handled(&runs), &s.zone).map(|t| s.zone.to_local(t).long()),
                "running": s.running.contains_key(&r.id) || s.os_running.contains(&r.id),
                "os": s.os.get(&r.id).map(|x| match x { Ok(v) => json!({"ok": v}), Err(e) => json!({"error": e}) }),
                "runs": runs.iter().map(RunRecord::to_json).collect::<Vec<_>>(),
            })
        }).collect::<Vec<_>>(),
        "cloud": cloud_ui::dump(wb),
    })
}

/// Shut down (window closing): the timer thread ends; runs that are running go on (they
/// are their own processes and write their own records).
pub fn shutdown(wb: &mut Workbench) {
    if let Some(t) = st(wb).timer.take() {
        t.timer.close();
    }
}

/// Agents is switched off: the wall-clock timer and its thread end and nothing stays armed. Runs that
/// are running go on (they are their own processes, as at shutdown). The routines stay in the store.
pub fn stop(wb: &mut Workbench) {
    shutdown(wb);
    st(wb).armed = None;
}

/// Agents is switched on again: the scheduler starts as it does with the window (what is due runs, the
/// one timer is armed for the next time). The OS registrations that turning Agents off took out are
/// made again by `features::turn_on`, which asks `register` for each enabled routine.
pub fn resume(wb: &mut Workbench) {
    if store().file().exists() {
        replan(wb);
    }
}

pub fn local_routine_folder_matches(wb: &Workbench, r: &Routine) -> bool {
    matches!(r.place, Where::Local | Where::CodexCloud { .. }) && crate::agent::hostfs::root(wb).is_some_and(|p| ferrum_platform::paths::eq(&p, std::path::Path::new(&r.folder)))
}
/// Test entry (`workbench.test.featureEntry`): the guarded starters, called directly.
pub(crate) fn entry_probe(wb: &mut Workbench, what: &str, a: &Value) {
    let id = a.get("id").and_then(Value::as_str).unwrap_or("none").to_string();
    match what {
        "register" => {
            if let Ok(r) = Routine::from_json(&a["routine"]) {
                register(wb, &r);
            }
        }
        "unregister" => unregister(wb, &id),
        // A run's end, as its watcher thread reports it.
        "endRun" => {
            let _ = st(wb).tx.send(Msg::RunEnded { id });
            (wb.waker)();
        }
        "run" => start_run(wb, &id, Trigger::Manual, None),
        "timer" => {
            let _ = ensure_timer(wb);
        }
        _ => {
            if let Ok(r) = Routine::from_json(&a["routine"]) {
                cloud_ui::entry_probe(wb, &r);
            }
        }
    }
}

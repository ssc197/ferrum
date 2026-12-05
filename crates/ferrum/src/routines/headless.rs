//! `ferrum --run-routine <id>`: runs exactly one routine and exits (the OS scheduler starts
//! it; the window starts it too, for every local run, with `--trigger` / `--due`). It
//! reads the same user state a window reads (the routine store, workspace trust, the
//! accepted project-configuration decisions, the user settings) and applies the same rules
//! (`ferrum_agent::routines::run`): trusted folders only, the routine's unattended mode,
//! the gate before the spawn, every permission request denied. A lock (an OS file lock on
//! the routine's run lock) keeps a second run of the same routine from starting while one
//! runs, whoever started either.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use ferrum_agent::bridge::{BridgeKind, BridgeOptions};
use ferrum_agent::policy::PolicyConfig;
use ferrum_agent::registry::{self, AgentKind as RegKind, Installed, SignedIn};
use ferrum_agent::routines::run::{self as rrun, RunOutcome, RunSpec};
use ferrum_agent::routines::store::{RunRecord, RunStatus, Store, Trigger, new_run_id};
use ferrum_agent::routines::{AgentKind, Routine, Zone, plan};
use serde_json::Value;

pub const ARG: &str = "--run-routine";

/// Wall-clock milliseconds; `FERRUM_ROUTINES_NOW` (Unix ms) fixes it for tests.
pub fn now_ms() -> i64 {
    if let Some(v) = std::env::var_os("FERRUM_ROUTINES_NOW").and_then(|v| v.to_str().and_then(|s| s.parse::<i64>().ok())) {
        return v;
    }
    ferrum_platform::walltimer::now_ms()
}

pub fn store() -> Store {
    Store::at_config(&ferrum_workspace::settings::config_dir())
}

/// The registry entry a routine's agent runs through (always the built-in bridge).
pub fn entry(agent: AgentKind) -> registry::AgentEntry {
    match agent {
        AgentKind::Claude => registry::claude_code_native(),
        AgentKind::Codex => registry::builtin().into_iter().find(|e| e.id == "codex").expect("codex entry"),
    }
}

fn bridge(agent: AgentKind) -> BridgeKind {
    match agent {
        AgentKind::Claude => BridgeKind::Claude,
        AgentKind::Codex => BridgeKind::Codex,
    }
}

/// Is the folder trusted (exactly this folder, as when it is opened as the workspace)?
pub fn trusted(root: &Path) -> bool {
    // a scratch folder is never trusted (whatever a record says): routines cannot target one
    !crate::agent_mode::scratch::is_scratch(root) && crate::trust::decide_open_folder(root) == crate::trust::Decision::Trusted
}

fn user_settings() -> (ferrum_workspace::Settings, crate::agent::settings::AgentSettings) {
    let s = ferrum_workspace::Settings::load(ferrum_workspace::settings::config_dir().join("settings.json"), None);
    let a = crate::agent::settings::AgentSettings::from_user(&s);
    (s, a)
}

/// Everything a local run needs, read from the user's state (`Err`: why it cannot run).
pub fn local_spec(r: &Routine) -> Result<RunSpec, String> {
    if r.host.is_some() {
        return Err("This routine's folder is in a WSL distribution: it runs from a WSL window of that folder (through the Ferrum server there).".into());
    }
    let root = ferrum_platform::paths::canonicalize(Path::new(&r.folder)).map_err(|e| format!("The folder {} cannot be opened: {e}", r.folder))?;
    let is_trusted = trusted(&root);
    let (settings, agent) = user_settings();
    if !agent.enabled {
        return Err("Agents are turned off in your settings (ferrum.agent.enabled).".into());
    }
    // Claude Code's Auto runs only after the user accepted the chat's one-time Auto dialog
    if r.agent == AgentKind::Claude && r.mode == "auto" && ferrum_workspace::settings::lookup(settings.user_layer(), "ferrum.agent.autoModeAccepted").and_then(|v| v.as_bool()) != Some(true) {
        return Err("Claude Code's Auto mode needs your one-time confirmation: choose Auto once in the chat's mode picker, then run the routine again.".into());
    }
    let e = entry(r.agent);
    let roots = vec![root.clone()];
    let (det, _) = registry::detect_on(&e, &roots, &ferrum_agent::hostops::LocalPrograms);
    let program = match (det.installed, det.signed_in) {
        (Installed::No { hint }, _) => return Err(format!("{} is not installed. {hint}", e.display_name)),
        (Installed::Refused { reason }, _) => return Err(format!("{}: {reason}", e.display_name)),
        (Installed::Yes { .. }, SignedIn::No { hint }) => return Err(format!("{} is not signed in. {hint}", e.display_name)),
        (Installed::Yes { program }, _) => program,
    };
    let mut spawn = registry::spawn_spec(&e, program, &root, &roots, &registry::resolve_program).map_err(|x| format!("{} could not be started: {x}", e.display_name))?;
    spawn.reaper = std::env::current_exe().ok().filter(|_| cfg!(target_os = "linux"));
    let (editor_dirs, home) = (vec![ferrum_workspace::settings::config_dir(), crate::journal::state_dir()], dirs::home_dir());
    let mut policy = PolicyConfig { trusted: is_trusted, roots: roots.clone(), editor_dirs, home, ..Default::default() };
    agent.apply_policy(&mut policy);
    // the user's MCP / switch choices for this folder, exactly as a chat's launch
    let key = root.to_string_lossy().into_owned();
    let mcp_setting = ferrum_workspace::settings::lookup(settings.user_layer(), crate::agent::customize::SETTING).unwrap_or(Value::Null);
    let ctx = crate::agent::customize::launch_ctx_from(&mcp_setting, Some(&key), agent.claude_project_settings, is_trusted);
    let (_, profile) = crate::agent::guard::launch_profile(e.id.as_str(), Some(&e.kind), &agent, &crate::agent::customize::gate_tag_of(&ctx));
    let options = bridge_options(&agent, &e.id, &policy);
    if matches!(e.kind, RegKind::Native { bridge: BridgeKind::Claude, .. }) {
        let (r1, c1) = (root.clone(), ctx.clone());
        options.claude.mcp.set_source(Some(Arc::new(move || {
            let inv = ferrum_agent::customize::scan(Some(&r1), ferrum_agent::customize::Homes::from_env().as_ref());
            ferrum_agent::customize::mcp::claude_launch_config(&inv, &c1).map(|v| v.to_string())
        })));
        let (r2, c2) = (root.clone(), ctx);
        options.claude.settings.set_source(Some(Arc::new(move || {
            let inv = ferrum_agent::customize::scan(Some(&r2), ferrum_agent::customize::Homes::from_env().as_ref());
            Some(ferrum_agent::customize::control::claude_launch_settings(&inv, &c2).to_string())
        })));
    }
    Ok(RunSpec {
        routine: r.clone(),
        root: root.clone(),
        trusted: is_trusted,
        spawn,
        bridge: bridge(r.agent),
        options,
        profile,
        accepted: crate::agent::guard::load_decision(&key),
        policy,
        deadline: rrun::DEFAULT_DEADLINE,
    })
}

/// The bridge options of a run. A routine runs with nobody to answer a card, so it never gets
/// Ferrum's hub: its hub cell is set empty here, explicitly, and is
/// never one the window fills.
fn bridge_options(agent: &crate::agent::settings::AgentSettings, id: &str, policy: &PolicyConfig) -> BridgeOptions {
    let options = BridgeOptions {
        client_version: env!("CARGO_PKG_VERSION").into(),
        claude: agent.claude_options(id),
        file_view: Some(Arc::new(crate::agent::PolicyFileView { cfg: policy.clone() })),
        gate: None,
        host: Default::default(),
    };
    options.claude.hub.set(Vec::new());
    options
}

/// Write the outcome of a run into its record, transcript and changes.
pub fn finish(store: &Store, r: &Routine, mut rec: RunRecord, out: RunOutcome) -> RunRecord {
    rec.ended_ms = Some(now_ms());
    rec.status = out.status.unwrap_or(RunStatus::Failed);
    rec.reason = out.reason;
    rec.denied = out.denied;
    rec.files = out.files;
    rec.usage = out.usage;
    rec.cloud_task = out.cloud_task;
    let head = format!("# Routine \u{201c}{}\u{201d}\n\n{} \u{00b7} {} \u{00b7} {}\n\n", r.name, r.agent_label(), r.folder, rec.status.id());
    if let Err(e) = store.write_transcript(&r.id, &rec.id, &format!("{head}{}", out.transcript)) {
        log::warn!("routine {}: transcript not written: {e}", r.id);
    }
    if !out.contents.is_empty()
        && let Err(e) = store.write_changes(&r.id, &rec.id, &out.contents)
    {
        log::warn!("routine {}: changes not written: {e}", r.id);
    }
    if let Err(e) = store.put_run(&r.id, &rec) {
        log::warn!("routine {}: run record not written: {e}", r.id);
    }
    rec
}

struct Args {
    id: String,
    trigger: Trigger,
    due: Option<i64>,
}

fn parse(args: &[String]) -> Option<Args> {
    let mut it = args.iter();
    let id = it.next()?.clone();
    let mut a = Args { id, trigger: Trigger::Os, due: None };
    while let Some(x) = it.next() {
        match x.as_str() {
            "--trigger" => a.trigger = Trigger::from_id(it.next()?),
            "--due" => a.due = it.next()?.parse().ok(),
            _ => return None,
        }
    }
    Some(a)
}

/// The entry point. Returns the process exit code (0: ran and completed, or nothing was
/// due; 1: the run failed / was not started; 2: bad arguments or no such routine).
pub fn main(args: &[String]) -> i32 {
    let Some(a) = parse(args) else {
        eprintln!("usage: ferrum --run-routine <id>");
        return 2;
    };
    if !ferrum_agent::routines::valid_id(&a.id) {
        eprintln!("ferrum: `{}` is not a routine id", a.id);
        return 2;
    }
    let store = store();
    let r = match store.get(&a.id) {
        Ok(Some(r)) => r,
        Ok(None) => {
            eprintln!("ferrum: no routine {}", a.id);
            return 2;
        }
        Err(e) => {
            eprintln!("ferrum: {e}");
            return 2;
        }
    };
    let zone = Zone::local();
    let now = now_ms();
    let due = match a.trigger {
        Trigger::Os => {
            if !r.enabled {
                eprintln!("ferrum: routine {} is paused", r.id);
                return 0;
            }
            let handled = plan::handled(&store.runs(&r.id));
            match plan::due_for(&r, handled, now / 1000, &zone) {
                Some(d) => Some(d),
                None => {
                    // e.g. a crontab line of a one-time routine in another year
                    eprintln!("ferrum: nothing of routine {} is due now", r.id);
                    return 0;
                }
            }
        }
        _ => a.due,
    };
    let run_id = new_run_id(now, &zone);
    let lock = match store.lock_run(&r.id) {
        Ok(Some(l)) => l,
        Ok(None) => {
            // another window (or the OS scheduler) took this very time: nothing to record
            if due.is_some() && a.trigger != Trigger::Manual && store.runs(&r.id).iter().any(|x| x.due == due) {
                eprintln!("ferrum: routine {} runs already for this time", r.id);
                return 0;
            }
            let mut rec = RunRecord::new(run_id, now, RunStatus::Skipped, a.trigger, due);
            rec.ended_ms = Some(now);
            rec.reason = Some("A run of this routine was still running.".into());
            let _ = store.put_run(&r.id, &rec);
            eprintln!("ferrum: routine {} is already running", r.id);
            return 1;
        }
        Err(e) => {
            eprintln!("ferrum: {e}");
            return 1;
        }
    };
    // answered already (another window's run of the same time ended before this one got
    // the lock): never twice
    if a.trigger != Trigger::Manual
        && let (Some(d), Some(h)) = (due, plan::handled(&store.runs(&r.id)))
        && h >= d
    {
        eprintln!("ferrum: routine {} already ran for this time", r.id);
        return 0;
    }
    let mut rec = RunRecord::new(run_id, now, RunStatus::Running, a.trigger, due);
    let _ = store.put_run(&r.id, &rec);
    rec.status = RunStatus::Failed;
    let out = match local_spec(&r) {
        Ok(spec) => rrun::run(spec, &AtomicBool::new(false)),
        Err(e) => RunOutcome { status: Some(RunStatus::Failed), reason: Some(e.clone()), transcript: format!("Not run: {e}\n"), ..Default::default() },
    };
    let rec = finish(&store, &r, rec, out);
    drop(lock);
    eprintln!("ferrum: routine {} {}{}", r.id, rec.status.id(), rec.reason.as_ref().map(|x| format!(": {x}")).unwrap_or_default());
    i32::from(rec.status != RunStatus::Completed)
}

/// Ferrum's own executable (what OS registrations point at).
pub fn exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ferrum"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A routine's `claude` is told no hub server.
    #[test]
    fn a_routine_gets_no_hub() {
        let agent = crate::agent::settings::AgentSettings::default();
        let o = bridge_options(&agent, "claude-code", &PolicyConfig::default());
        assert!(o.claude.hub.get().is_empty());
        // not a cell the window shares: filling another leaves it empty
        let other = ferrum_agent::bridge::claude::hub::HubCell::default();
        other.set(vec![crate::vault::hub::hub_server()]);
        assert!(o.claude.hub != other && o.claude.hub.get().is_empty());
    }
}

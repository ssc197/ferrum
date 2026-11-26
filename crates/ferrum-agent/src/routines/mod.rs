//! Routines: prompts Ferrum runs unattended on a schedule with
//! Claude Code or Codex in a trusted folder, or submits to Codex Cloud.
//!
//! Headless parts, shared by the editor window, the `ferrum --run-routine <id>` entry
//! point and the Ferrum server in a WSL distribution:
//! * [`tz`] / [`schedule`]: local time (POSIX TZ rules, DST) and the schedules;
//! * [`store`]: the routines and their run history in Ferrum's user state (never in a
//!   folder; owner-only files);
//! * [`plan`]: which routine is due next, catch-up after sleep / a closed Ferrum;
//! * [`run`]: one unattended run (the same gate, trust, mode and launch rules as a chat;
//!   every permission request is denied and recorded);
//! * [`ossched`]: registrations with the OS scheduler (Windows Task Scheduler, systemd user
//!   timers, crontab) for "Also runs when Ferrum is closed";
//! * [`cloud`]: `codex cloud` and the Claude Code (claude.ai) routine listing.

pub mod cloud;
pub mod ossched;
pub mod plan;
pub mod run;
pub mod schedule;
pub mod store;
pub mod tz;

use serde_json::{Value, json};

pub use schedule::{Cron, Schedule};
pub use tz::{Civil, Unix, Zone};

/// The agent a routine runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AgentKind {
    Claude,
    Codex,
}

impl AgentKind {
    /// The registry id.
    pub fn id(self) -> &'static str {
        match self {
            AgentKind::Claude => "claude-code",
            AgentKind::Codex => "codex",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            AgentKind::Claude => "Claude Code",
            AgentKind::Codex => "Codex",
        }
    }
    pub fn from_id(s: &str) -> Option<AgentKind> {
        match s {
            "claude-code" | "claude" => Some(AgentKind::Claude),
            "codex" => Some(AgentKind::Codex),
            _ => None,
        }
    }
}

/// The modes a routine may run in, per agent: `(mode id, label, what it does unattended)`.
/// Ask cannot run unattended (nobody answers it) and the bypass modes are never offered.
/// An "Auto" mode joins this list when the chat offers one.
pub fn unattended_modes(agent: AgentKind) -> &'static [(&'static str, &'static str, &'static str)] {
    match agent {
        AgentKind::Claude => &[
            ("plan", "Plan", "reads and plans; edits nothing (Claude Code's plan mode)"),
            ("acceptEdits", "Auto-edit", "edits files in the folder without asking; commands that would ask are denied"),
            ("auto", "Auto", "Claude Code's auto mode: its safety check approves what it judges safe; what would ask is denied"),
        ],
        AgentKind::Codex => &[
            ("read-only", "Read-only", "reads and runs read-only commands; edits are denied"),
            ("auto-edit", "Auto-edit", "edits in the folder and runs sandboxed commands; leaving the sandbox is denied"),
            ("auto-sandboxed", "Auto (sandboxed)", "never asks: edits and commands inside the sandbox (no network); what it blocks fails"),
        ],
    }
}

pub fn mode_label(agent: AgentKind, mode: &str) -> String {
    unattended_modes(agent).iter().find(|m| m.0 == mode).map(|m| m.1.to_string()).unwrap_or_else(|| mode.to_string())
}

/// Is `mode` one a routine may run in (never Ask, never a bypass mode)?
pub fn is_unattended_mode(agent: AgentKind, mode: &str) -> bool {
    // Claude Code's `auto` only as the user's own choice for this routine (the bridge passes
    // it as a chosen mode); every other forbidden mode never
    unattended_modes(agent).iter().any(|m| m.0 == mode) && (!crate::launchguard::FORBIDDEN_MODES.contains(&mode) || crate::launchguard::USER_CHOOSABLE_MODES.contains(&mode))
}

/// Where a routine runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Where {
    /// A headless agent session on the folder's host.
    Local,
    /// `codex cloud exec --env <env> [--branch <b>] [--attempts <n>] <prompt>` (Codex only).
    CodexCloud { env: String, branch: Option<String>, attempts: u32 },
}

/// One routine (the user's definition).
#[derive(Clone, Debug, PartialEq)]
pub struct Routine {
    /// `r` + 12 hex digits (the OS registrations and file names use it).
    pub id: String,
    pub name: String,
    /// The folder, as a path on its host.
    pub folder: String,
    /// `None`: this machine; `Some("wsl+Ubuntu")`: a WSL distribution.
    pub host: Option<String>,
    pub agent: AgentKind,
    pub prompt: String,
    pub mode: String,
    pub schedule: Schedule,
    pub enabled: bool,
    /// After a missed run (Ferrum closed, the computer asleep): run once when noticed.
    pub run_if_missed: bool,
    pub notify_success: bool,
    /// Registered with the OS scheduler ("Also runs when Ferrum is closed").
    pub when_closed: bool,
    pub place: Where,
    /// The schedule counts from here (set when created, edited or resumed).
    pub since: Unix,
    pub created: Unix,
}

/// Is `id` a routine id (safe in file names, unit names and task names)?
pub fn valid_id(id: &str) -> bool {
    id.len() == 13 && id.starts_with('r') && id[1..].bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub fn new_id(seed: u64) -> String {
    let mut r = crate::util::XorShift::new(seed ^ crate::util::now_ms() ^ ((std::process::id() as u64) << 32));
    r.next();
    format!("r{:012x}", r.next() & 0xffff_ffff_ffff)
}

impl Routine {
    pub fn to_json(&self) -> Value {
        let place = match &self.place {
            Where::Local => json!({"kind": "local"}),
            Where::CodexCloud { env, branch, attempts } => json!({"kind": "codexCloud", "env": env, "branch": branch, "attempts": attempts}),
        };
        json!({
            "id": self.id, "name": self.name, "folder": self.folder, "host": self.host, "agent": self.agent.id(),
            "prompt": self.prompt, "mode": self.mode, "schedule": self.schedule.to_json(), "enabled": self.enabled,
            "runIfMissed": self.run_if_missed, "notifySuccess": self.notify_success, "whenClosed": self.when_closed,
            "where": place, "since": self.since, "created": self.created,
        })
    }

    pub fn from_json(v: &Value) -> Result<Routine, String> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        let b = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
        let id = s("id").filter(|i| valid_id(i)).ok_or("a routine without a valid id")?;
        let agent = s("agent").as_deref().and_then(AgentKind::from_id).ok_or("unknown agent")?;
        let place = match v.get("where").and_then(|w| w.get("kind")).and_then(Value::as_str) {
            Some("codexCloud") => {
                let w = &v["where"];
                Where::CodexCloud {
                    env: w.get("env").and_then(Value::as_str).unwrap_or("").to_string(),
                    branch: w.get("branch").and_then(Value::as_str).map(str::to_string),
                    attempts: w.get("attempts").and_then(Value::as_u64).unwrap_or(1).clamp(1, 4) as u32,
                }
            }
            _ => Where::Local,
        };
        Ok(Routine {
            id,
            name: s("name").unwrap_or_default(),
            folder: s("folder").ok_or("a routine without a folder")?,
            host: s("host"),
            agent,
            prompt: s("prompt").unwrap_or_default(),
            mode: s("mode").unwrap_or_default(),
            schedule: Schedule::from_json(v.get("schedule").unwrap_or(&Value::Null))?,
            enabled: b("enabled"),
            run_if_missed: b("runIfMissed"),
            notify_success: b("notifySuccess"),
            when_closed: b("whenClosed"),
            place,
            since: v.get("since").and_then(Value::as_i64).unwrap_or(0),
            created: v.get("created").and_then(Value::as_i64).unwrap_or(0),
        })
    }

    /// Why this routine cannot run as defined (`None`: it can).
    pub fn problem(&self) -> Option<String> {
        if self.name.trim().is_empty() {
            return Some("The routine has no name.".into());
        }
        if self.prompt.trim().is_empty() {
            return Some("The routine has no prompt.".into());
        }
        match &self.place {
            Where::Local if !is_unattended_mode(self.agent, &self.mode) => Some(format!("{} cannot run unattended in the mode `{}`: choose {}.", self.agent.name(), self.mode, unattended_modes(self.agent).iter().map(|m| m.1).collect::<Vec<_>>().join(" or "))),
            Where::CodexCloud { .. } if self.agent != AgentKind::Codex => Some("Only Codex routines can be submitted to Codex Cloud.".into()),
            Where::CodexCloud { env, .. } if env.trim().is_empty() => Some("Codex Cloud needs an environment id (`codex cloud exec --env`).".into()),
            _ => None,
        }
    }

    /// "Claude Code · Plan" / "Codex · Codex Cloud".
    pub fn agent_label(&self) -> String {
        match &self.place {
            Where::Local => format!("{} · {}", self.agent.name(), mode_label(self.agent, &self.mode)),
            Where::CodexCloud { .. } => format!("{} · Codex Cloud", self.agent.name()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routines_round_trip_and_modes() {
        let r = Routine {
            id: "r0123456789ab".into(),
            name: "Nightly triage".into(),
            folder: "/home/me/p".into(),
            host: Some("wsl+Ubuntu".into()),
            agent: AgentKind::Codex,
            prompt: "Look at the failing tests".into(),
            mode: "read-only".into(),
            schedule: Schedule::Weekdays { hh: 9, mm: 0 },
            enabled: true,
            run_if_missed: true,
            notify_success: false,
            when_closed: true,
            place: Where::CodexCloud { env: "env_1".into(), branch: Some("main".into()), attempts: 2 },
            since: 5,
            created: 4,
        };
        assert_eq!(Routine::from_json(&r.to_json()).unwrap(), r);
        assert!(valid_id(&new_id(1)));
        assert!(!valid_id("r../../etc/pa"));
        assert!(is_unattended_mode(AgentKind::Claude, "plan"));
        for m in ["default", "manual", "bypassPermissions", "dontAsk", "ask", "danger-full-access"] {
            assert!(!is_unattended_mode(AgentKind::Claude, m) && !is_unattended_mode(AgentKind::Codex, m), "{m}");
        }
        // the user's Auto, per agent (Claude Code's own `auto` is a user-choosable mode)
        assert!(is_unattended_mode(AgentKind::Claude, "auto") && !is_unattended_mode(AgentKind::Codex, "auto"));
        assert!(is_unattended_mode(AgentKind::Codex, "auto-sandboxed") && !is_unattended_mode(AgentKind::Claude, "auto-sandboxed"));
        let mut l = r.clone();
        l.place = Where::Local;
        l.mode = "ask".into();
        assert!(l.problem().unwrap().contains("cannot run unattended"));
    }
}

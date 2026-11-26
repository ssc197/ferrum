//! The scheduler's decisions (pure: a clock and a zone are passed in).
//!
//! * A routine's next time is the first scheduled time after the later of `since` (when it
//!   was created, edited or resumed) and the last time a record answered.
//! * At or after a time: within [`GRACE_SECS`] (10 minutes) it runs; later (Ferrum was
//!   closed, the computer slept, the clock jumped) it is marked Missed and does not run,
//!   unless the routine has "Run if missed" (then it runs ONCE, however many times were
//!   missed). Several missed times make one Missed record that counts them.
//! * A time that comes while a run of the same routine runs is Skipped (recorded).
//! * Routines registered with the OS scheduler are started by it; the window only marks
//!   their missed times (and leaves "Run if missed" to the OS: systemd `Persistent=true`,
//!   Task Scheduler `StartWhenAvailable`).
//! * [`Plan::wake`] is the ONE time the window's timer is armed for; `None` when nothing is
//!   enabled.

use super::store::{RunRecord, Trigger};
use super::{Routine, Unix, Zone};

/// How late a scheduled run may start.
pub const GRACE_SECS: i64 = 600;
/// Bound on the times counted for one missed stretch.
const MAX_COUNT: usize = 100_000;

/// What the scheduler knows about one routine besides its definition.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    /// The latest scheduled time a record answers.
    pub handled: Option<Unix>,
    /// A run of it is running.
    pub running: bool,
    /// The OS scheduler starts it (registered).
    pub os_owned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Run { id: String, due: Unix, trigger: Trigger },
    Missed { id: String, due: Unix, count: u32 },
    Skipped { id: String, due: Unix },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub actions: Vec<Action>,
    /// When to look again (the earliest next time of any enabled routine).
    pub wake: Option<Unix>,
}

/// The latest scheduled time answered by a record.
pub fn handled(runs: &[RunRecord]) -> Option<Unix> {
    runs.iter().filter_map(|r| r.due).max()
}

/// The next scheduled time of `r` (enabled or not).
pub fn next_time(r: &Routine, handled: Option<Unix>, zone: &Zone) -> Option<Unix> {
    let from = handled.map_or(r.since, |h| h.max(r.since));
    r.schedule.next_after(from, zone)
}

/// The scheduled time a run that starts at `now` answers (the OS scheduler's runs).
pub fn due_for(r: &Routine, handled: Option<Unix>, now: Unix, zone: &Zone) -> Option<Unix> {
    let mut last = None;
    let mut t = handled.map_or(r.since, |h| h.max(r.since));
    for _ in 0..MAX_COUNT {
        match r.schedule.next_after(t, zone) {
            Some(x) if x <= now + 60 => {
                last = Some(x);
                t = x;
            }
            _ => break,
        }
    }
    last
}

/// Decide what to do at `now`.
pub fn plan(routines: &[(&Routine, Facts)], now: Unix, zone: &Zone) -> Plan {
    let mut p = Plan::default();
    let wake = |t: Unix, p: &mut Plan| p.wake = Some(p.wake.map_or(t, |w| w.min(t)));
    for (r, f) in routines {
        if !r.enabled || r.problem().is_some() {
            continue;
        }
        let Some(first) = next_time(r, f.handled, zone) else { continue };
        if first > now {
            wake(first, &mut p);
            continue;
        }
        // every time from `first` up to now
        let (mut latest, mut count) = (first, 1u32);
        let mut t = first;
        while (count as usize) < MAX_COUNT {
            match r.schedule.next_after(t, zone) {
                Some(x) if x <= now => {
                    latest = x;
                    count += 1;
                    t = x;
                }
                _ => break,
            }
        }
        let late = now - latest;
        if f.os_owned {
            if late > GRACE_SECS && !f.running && !r.run_if_missed {
                p.actions.push(Action::Missed { id: r.id.clone(), due: latest, count });
            } else if late <= GRACE_SECS {
                // look again when the OS run should have left its record
                wake(latest + GRACE_SECS + 1, &mut p);
            }
        } else if late <= GRACE_SECS {
            if count > 1 {
                // the earlier ones are missed
                let earlier = r.schedule.upcoming(first - 1, zone, count as usize - 1).last().copied().unwrap_or(first);
                p.actions.push(Action::Missed { id: r.id.clone(), due: earlier, count: count - 1 });
            }
            p.actions.push(if f.running { Action::Skipped { id: r.id.clone(), due: latest } } else { Action::Run { id: r.id.clone(), due: latest, trigger: Trigger::Schedule } });
        } else if r.run_if_missed && !f.running {
            p.actions.push(Action::Run { id: r.id.clone(), due: latest, trigger: Trigger::CatchUp });
        } else if f.running {
            p.actions.push(Action::Skipped { id: r.id.clone(), due: latest });
        } else {
            p.actions.push(Action::Missed { id: r.id.clone(), due: latest, count });
        }
        // and the time after this one
        if let Some(n) = r.schedule.next_after(latest, zone) {
            wake(n, &mut p);
        }
    }
    p
}

#[cfg(test)]
mod tests {
    use super::super::{AgentKind, Civil, Schedule, Where};
    use super::*;

    fn r(id: &str, s: Schedule, since: Unix) -> Routine {
        Routine {
            id: id.into(),
            name: "n".into(),
            folder: "/f".into(),
            host: None,
            agent: AgentKind::Claude,
            prompt: "p".into(),
            mode: "plan".into(),
            schedule: s,
            enabled: true,
            run_if_missed: false,
            notify_success: false,
            when_closed: false,
            place: Where::Local,
            since,
            created: since,
        }
    }

    fn t(d: u32, hh: u32, mm: u32) -> Unix {
        Civil::new(2026, 11, d, hh, mm).as_secs()
    }

    #[test]
    fn one_wake_for_the_next_due_and_none_when_nothing_is_enabled() {
        let z = Zone::utc();
        let a = r("r00000000000a", Schedule::Daily { hh: 9, mm: 0 }, t(26, 10, 0));
        let b = r("r00000000000b", Schedule::Daily { hh: 7, mm: 30 }, t(26, 10, 0));
        let p = plan(&[(&a, Facts::default()), (&b, Facts::default())], t(26, 10, 0), &z);
        assert!(p.actions.is_empty());
        assert_eq!(p.wake, Some(t(27, 7, 30)));
        let mut off = b.clone();
        off.enabled = false;
        let mut off2 = a.clone();
        off2.enabled = false;
        assert_eq!(plan(&[(&off, Facts::default()), (&off2, Facts::default())], t(26, 10, 0), &z), Plan::default());
        assert_eq!(plan(&[], t(26, 10, 0), &z).wake, None);
    }

    #[test]
    fn due_runs_late_is_missed_unless_run_if_missed_and_overlaps_are_skipped() {
        let z = Zone::utc();
        let a = r("r00000000000a", Schedule::Daily { hh: 9, mm: 0 }, t(25, 10, 0));
        // on time (5 minutes late is within the grace)
        let p = plan(&[(&a, Facts::default())], t(26, 9, 5), &z);
        assert_eq!(p.actions, [Action::Run { id: a.id.clone(), due: t(26, 9, 0), trigger: Trigger::Schedule }]);
        assert_eq!(p.wake, Some(t(27, 9, 0)));
        // 11 minutes late: missed
        let p = plan(&[(&a, Facts::default())], t(26, 9, 11), &z);
        assert_eq!(p.actions, [Action::Missed { id: a.id.clone(), due: t(26, 9, 0), count: 1 }]);
        // closed for three days: one record for three times
        let p = plan(&[(&a, Facts::default())], t(28, 12, 0), &z);
        assert_eq!(p.actions, [Action::Missed { id: a.id.clone(), due: t(28, 9, 0), count: 3 }]);
        // run if missed: once
        let mut m = a.clone();
        m.run_if_missed = true;
        let p = plan(&[(&m, Facts::default())], t(28, 12, 0), &z);
        assert_eq!(p.actions, [Action::Run { id: a.id.clone(), due: t(28, 9, 0), trigger: Trigger::CatchUp }]);
        // answered: nothing more until the next time
        let p = plan(&[(&m, Facts { handled: Some(t(28, 9, 0)), ..Default::default() })], t(28, 12, 0), &z);
        assert!(p.actions.is_empty());
        assert_eq!(p.wake, Some(t(29, 9, 0)));
        // still running at the next time
        let p = plan(&[(&a, Facts { running: true, handled: Some(t(25, 9, 0)), ..Default::default() })], t(26, 9, 0), &z);
        assert_eq!(p.actions, [Action::Skipped { id: a.id.clone(), due: t(26, 9, 0) }]);
        // the OS starts it: the window only marks what was missed
        let os = Facts { os_owned: true, ..Default::default() };
        assert!(plan(&[(&a, os.clone())], t(26, 9, 1), &z).actions.is_empty());
        assert_eq!(plan(&[(&a, os.clone())], t(26, 9, 1), &z).wake, Some(t(26, 9, 10) + 1));
        assert_eq!(plan(&[(&a, os)], t(26, 9, 20), &z).actions, [Action::Missed { id: a.id.clone(), due: t(26, 9, 0), count: 1 }]);
        // a run started by the OS a little early or late answers that time
        assert_eq!(due_for(&a, None, t(26, 8, 59) + 30, &z), Some(t(26, 9, 0)));
        assert_eq!(due_for(&a, Some(t(26, 9, 0)), t(26, 9, 2), &z), None);
    }

    #[test]
    fn edits_and_resume_count_from_since() {
        let z = Zone::utc();
        // paused over the time and resumed after it: nothing missed
        let a = r("r00000000000a", Schedule::Daily { hh: 9, mm: 0 }, t(26, 9, 30));
        let p = plan(&[(&a, Facts::default())], t(26, 9, 31), &z);
        assert!(p.actions.is_empty());
        assert_eq!(p.wake, Some(t(27, 9, 0)));
    }
}

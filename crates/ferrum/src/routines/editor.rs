//! The routine editor: a Quick Input form (VS Code's multi-step Quick Input idiom: a list
//! of fields, each opening its own pick or input box and coming back to the list), and the
//! time editor with presets, cron text with an inline error, and a live "Next runs:"
//! preview in the user's local time zone.

use std::rc::Rc;

use ferrum_agent::routines::schedule::{Cron, MIN_INTERVAL_MINUTES, Schedule, day_index};
use ferrum_agent::routines::tz::{Civil, parse_hhmm};
use ferrum_agent::routines::{AgentKind, Routine, Where, Zone, mode_label, new_id, unattended_modes};

use super::st;
use crate::notify::Level;
use crate::quick_input::{QuickItem, open_pick, open_prompt};
use crate::workbench::Workbench;

#[derive(Clone)]
pub struct Draft {
    pub r: Routine,
    pub is_new: bool,
    schedule_changed: bool,
}

fn item(id: &str, label: String, description: String) -> QuickItem {
    QuickItem { label, description, id: id.into(), ..Default::default() }
}

fn on_off(b: bool) -> &'static str {
    if b { "On" } else { "Off" }
}

pub fn new_routine(wb: &mut Workbench) {
    if !st(wb).loaded {
        super::load(wb);
    }
    let now = super::now_s();
    let agent = AgentKind::from_id(&wb.agent.settings.default_agent).unwrap_or(AgentKind::Claude);
    let remote = crate::agent::hostfs::folder_is_remote(wb);
    let folder = crate::agent::hostfs::root(wb).filter(|_| wb.is_trusted()).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let r = Routine {
        id: new_id(st(wb).list.len() as u64),
        name: String::new(),
        folder,
        host: if remote { wb.host.key_prefix() } else { None },
        agent,
        prompt: String::new(),
        mode: unattended_modes(agent)[0].0.to_string(),
        schedule: Schedule::Weekdays { hh: 9, mm: 0 },
        enabled: true,
        run_if_missed: false,
        notify_success: false,
        when_closed: false,
        place: Where::Local,
        since: now,
        created: now,
    };
    form(wb, Draft { r, is_new: true, schedule_changed: true });
}

pub fn edit(wb: &mut Workbench, r: Routine) {
    form(wb, Draft { r, is_new: false, schedule_changed: false });
}

/// The form: one row per field, then Save.
pub fn form(wb: &mut Workbench, d: Draft) {
    let r = &d.r;
    let zone = st(wb).zone.clone();
    let now = super::now_s();
    let mut items = vec![
        item("name", format!("Name: {}", if r.name.is_empty() { "(required)" } else { &r.name }), String::new()),
        item("agent", format!("Agent: {}", r.agent.name()), String::new()),
    ];
    match &r.place {
        Where::Local => items.push(item("mode", format!("Mode: {}", mode_label(r.agent, &r.mode)), unattended_modes(r.agent).iter().find(|m| m.0 == r.mode).map(|m| m.2.to_string()).unwrap_or_default())),
        Where::CodexCloud { env, .. } => items.push(item("where", format!("Runs: Submit to Codex Cloud (environment {env})"), "codex cloud exec".into())),
    }
    if r.agent == AgentKind::Codex && r.place == Where::Local {
        items.push(item("where", "Runs: Here (a headless Codex session in the folder)".into(), "or submit it to Codex Cloud".into()));
    }
    items.push(item("folder", format!("Folder: {}", if r.folder.is_empty() { "(required: a trusted folder)" } else { &r.folder }), String::new()));
    items.push(item("prompt", format!("Prompt: {}", if r.prompt.is_empty() { "(required)" } else { r.prompt.lines().next().unwrap_or("") }), String::new()));
    items.push(item("schedule", format!("Schedule: {}", r.schedule.describe()), r.schedule.preview(now, &zone, 3)));
    items.push(item("missed", format!("Run if missed: {}", on_off(r.run_if_missed)), "a time missed by more than 10 minutes runs once when noticed".into()));
    items.push(item("closed", format!("Also runs when Ferrum is closed: {}", on_off(r.when_closed)), "registers with the OS scheduler (ferrum --run-routine)".into()));
    items.push(item("notify", format!("Notify on success: {}", on_off(r.notify_success)), "failures always notify".into()));
    let problem = if r.folder.is_empty() { Some("Choose a trusted folder.".to_string()) } else { r.problem() };
    items.push(item("save", if d.is_new { "Create Routine".into() } else { "Save Routine".into() }, problem.clone().unwrap_or_default()));
    let title = if d.is_new { "New Routine" } else { "Edit Routine" };
    open_pick(wb, &format!("{title}: choose a field to change, then {}", if d.is_new { "Create Routine" } else { "Save Routine" }), items, move |wb, _cx, it| field(wb, d, &it.id));
    if let Some(q) = wb.quick.as_mut() {
        q.title = title.into();
    }
}

fn field(wb: &mut Workbench, mut d: Draft, id: &str) {
    match id {
        "name" => {
            let cur = d.r.name.clone();
            open_prompt(wb, "The routine's name", &cur, Some(0..cur.len()), move |wb, _cx, t| {
                d.r.name = t.trim().chars().take(80).collect();
                form(wb, d);
            });
        }
        "agent" => {
            let items = [AgentKind::Claude, AgentKind::Codex].iter().map(|a| item(a.id(), a.name().into(), String::new())).collect();
            open_pick(wb, "Which agent runs it", items, move |wb, _cx, it| {
                if let Some(a) = AgentKind::from_id(&it.id)
                    && a != d.r.agent
                {
                    d.r.agent = a;
                    d.r.mode = unattended_modes(a)[0].0.to_string();
                    if a != AgentKind::Codex {
                        d.r.place = Where::Local;
                    }
                }
                form(wb, d);
            });
        }
        "mode" => {
            let items = unattended_modes(d.r.agent).iter().map(|m| item(m.0, m.1.into(), m.2.into())).collect();
            open_pick(wb, "Mode (Manual cannot run unattended: nobody would answer it; requests beyond the mode are denied)", items, move |wb, _cx, it| {
                d.r.mode = it.id.clone();
                form(wb, d);
            });
        }
        "where" => {
            let items = vec![
                item("local", "Here: a headless session in the folder".into(), String::new()),
                item("cloud", "Submit to Codex Cloud".into(), "codex cloud exec --env <environment>".into()),
            ];
            open_pick(wb, "Where the routine runs", items, move |wb, _cx, it| {
                if it.id == "local" {
                    d.r.place = Where::Local;
                    form(wb, d);
                    return;
                }
                let cur = match &d.r.place {
                    Where::CodexCloud { env, .. } => env.clone(),
                    Where::Local => String::new(),
                };
                open_prompt(wb, "Codex Cloud environment id (see `codex cloud` for yours)", &cur, None, move |wb, _cx, env| {
                    let env = env.trim().to_string();
                    if !env.is_empty() && !env.starts_with('-') && !env.contains(char::is_whitespace) {
                        d.r.place = Where::CodexCloud { env, branch: None, attempts: 1 };
                    } else {
                        wb.notify(Level::Warning, "Type the environment id (letters, digits, - and _).");
                    }
                    form(wb, d);
                });
            });
        }
        "folder" => {
            let mut items = Vec::new();
            if let Some(root) = crate::agent::hostfs::root(wb).filter(|_| wb.is_trusted()) {
                items.push(item("open", format!("This folder: {}", root.display()), "trusted".into()));
            }
            items.push(item("type", "Type a folder path...".into(), "it must be a trusted folder".into()));
            open_pick(wb, "The folder the routine works in", items, move |wb, _cx, it| {
                if it.id == "open" {
                    if let Some(root) = crate::agent::hostfs::root(wb) {
                        d.r.folder = root.to_string_lossy().into_owned();
                        d.r.host = if crate::agent::hostfs::folder_is_remote(wb) { wb.host.key_prefix() } else { None };
                    }
                    form(wb, d);
                    return;
                }
                let cur = d.r.folder.clone();
                open_prompt(wb, "Folder path (a trusted folder)", &cur, None, move |wb, _cx, t| {
                    let p = std::path::PathBuf::from(t.trim());
                    match ferrum_platform::paths::canonicalize(&p) {
                        Ok(c) if super::headless::trusted(&c) => {
                            d.r.folder = c.to_string_lossy().into_owned();
                            d.r.host = None;
                        }
                        Ok(c) => wb.notify(Level::Warning, &format!("{} is not a trusted folder: routines never run in Restricted Mode. Open it and trust it first.", c.display())),
                        Err(e) => wb.notify(Level::Warning, &format!("{}: {e}", p.display())),
                    }
                    form(wb, d);
                });
            });
        }
        "prompt" => {
            let cur = d.r.prompt.clone();
            open_prompt(wb, "What the agent should do (the message it gets at every run)", &cur, Some(0..cur.len()), move |wb, _cx, t| {
                d.r.prompt = t.trim().to_string();
                if d.r.name.is_empty() {
                    d.r.name = d.r.prompt.split_whitespace().take(5).collect::<Vec<_>>().join(" ");
                }
                form(wb, d);
            });
        }
        "schedule" => schedule_pick(wb, d, Then::Form),
        "missed" => {
            d.r.run_if_missed = !d.r.run_if_missed;
            form(wb, d);
        }
        "closed" => {
            d.r.when_closed = !d.r.when_closed;
            form(wb, d);
        }
        "notify" => {
            d.r.notify_success = !d.r.notify_success;
            form(wb, d);
        }
        "save" => {
            let problem = if d.r.folder.is_empty() { Some("Choose a trusted folder.".to_string()) } else { d.r.problem() };
            if let Some(p) = problem {
                wb.notify(Level::Warning, &p);
                form(wb, d);
                return;
            }
            let zone = st(wb).zone.clone();
            let next = d.r.schedule.next_after(super::now_s(), &zone).map(|t| zone.to_local(t).short());
            let name = d.r.name.clone();
            let new = d.is_new;
            super::put(wb, d.r, d.schedule_changed);
            wb.notify(Level::Info, &format!("Routine \u{201c}{name}\u{201d} {}. {}", if new { "created" } else { "saved" }, next.map(|n| format!("Next run: {n}.")).unwrap_or_else(|| "It has no future runs.".into())));
        }
        _ => {}
    }
}

#[derive(Clone, Copy)]
enum Then {
    Form,
    /// "Change Time...": save right away.
    Save,
}

/// The kinds of the time editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Daily,
    Weekdays,
    Weekly,
    Hours,
    Minutes,
    Once,
    Cron,
}

impl Kind {
    const ALL: [Kind; 7] = [Kind::Daily, Kind::Weekdays, Kind::Weekly, Kind::Hours, Kind::Minutes, Kind::Once, Kind::Cron];
    fn label(self) -> &'static str {
        match self {
            Kind::Daily => "Every day at...",
            Kind::Weekdays => "Weekdays at...",
            Kind::Weekly => "Every [weekdays] at...",
            Kind::Hours => "Every N hours",
            Kind::Minutes => "Every N minutes",
            Kind::Once => "Once at [date time]",
            Kind::Cron => "Cron expression (for power users)",
        }
    }
    fn ask(self) -> &'static str {
        match self {
            Kind::Daily => "Every day at: type the time (HH:MM, 24-hour)",
            Kind::Weekdays => "Weekdays (Mon-Fri) at: type the time (HH:MM)",
            Kind::Weekly => "Days and time, e.g. Mon, Wed, Fri 09:00",
            Kind::Hours => "Every how many hours (1-24)",
            Kind::Minutes => "Every how many minutes (at least 15)",
            Kind::Once => "Date and time, e.g. 2026-12-01 08:30",
            Kind::Cron => "Cron: minute hour day-of-month month day-of-week (e.g. 0 9 * * 1-5)",
        }
    }
    fn of(s: &Schedule) -> Kind {
        match s {
            Schedule::Daily { .. } => Kind::Daily,
            Schedule::Weekdays { .. } => Kind::Weekdays,
            Schedule::Weekly { .. } => Kind::Weekly,
            Schedule::Every { minutes, .. } if minutes % 60 == 0 => Kind::Hours,
            Schedule::Every { .. } => Kind::Minutes,
            Schedule::Once { .. } => Kind::Once,
            Schedule::Cron(_) => Kind::Cron,
        }
    }
    /// The text a schedule of this kind is typed as.
    fn text(self, s: &Schedule, zone: &Zone, now: i64) -> String {
        match (self, s) {
            (Kind::Daily | Kind::Weekdays, Schedule::Daily { hh, mm } | Schedule::Weekdays { hh, mm } | Schedule::Weekly { hh, mm, .. }) => format!("{hh:02}:{mm:02}"),
            (Kind::Weekly, Schedule::Weekly { days, hh, mm }) => {
                let d: Vec<&str> = [1, 2, 3, 4, 5, 6, 0].iter().filter(|d| days & (1 << *d) != 0).map(|d| ferrum_agent::routines::tz::DAY_NAMES[*d as usize]).collect();
                format!("{} {hh:02}:{mm:02}", d.join(", "))
            }
            (Kind::Weekly, _) => "Mon, Wed, Fri 09:00".into(),
            (Kind::Hours, Schedule::Every { minutes, .. }) if minutes % 60 == 0 => (minutes / 60).to_string(),
            (Kind::Hours, _) => "2".into(),
            (Kind::Minutes, Schedule::Every { minutes, .. }) => minutes.to_string(),
            (Kind::Minutes, _) => "30".into(),
            (Kind::Once, Schedule::Once { at }) => at.iso(),
            (Kind::Once, _) => {
                let c = zone.to_local(now + 3600);
                Civil::new(c.y, c.m, c.d, c.hh, 0).iso()
            }
            (Kind::Cron, Schedule::Cron(c)) => c.text.clone(),
            (Kind::Cron, _) => "0 9 * * 1-5".into(),
            _ => "09:00".into(),
        }
    }
}

/// Parse what was typed for `kind` (`now`: the interval's anchor).
pub fn parse(kind: Kind, text: &str, now: i64) -> Result<Schedule, String> {
    let t = text.trim();
    match kind {
        Kind::Daily => parse_hhmm(t).map(|(hh, mm)| Schedule::Daily { hh, mm }),
        Kind::Weekdays => parse_hhmm(t).map(|(hh, mm)| Schedule::Weekdays { hh, mm }),
        Kind::Weekly => {
            let (days_txt, time) = t.rsplit_once(' ').ok_or("Type the days and then the time, e.g. Mon, Wed 09:00")?;
            let (hh, mm) = parse_hhmm(time)?;
            let mut days = 0u8;
            for d in days_txt.split([',', ' ']).filter(|d| !d.trim().is_empty()) {
                days |= 1 << day_index(d).ok_or_else(|| format!("`{}` is not a day (Mon, Tue, ...)", d.trim()))?;
            }
            if days == 0 {
                return Err("Name at least one day".into());
            }
            Ok(Schedule::Weekly { days, hh, mm })
        }
        Kind::Hours => {
            let n: u32 = t.parse().map_err(|_| format!("`{t}` is not a number of hours"))?;
            if !(1..=24).contains(&n) {
                return Err("Type 1 to 24 hours".into());
            }
            Ok(Schedule::Every { minutes: n * 60, anchor: now })
        }
        Kind::Minutes => {
            let n: u32 = t.parse().map_err(|_| format!("`{t}` is not a number of minutes"))?;
            if n < MIN_INTERVAL_MINUTES {
                return Err(format!("Routines run at most every {MIN_INTERVAL_MINUTES} minutes"));
            }
            if n > 24 * 60 {
                return Err("At most every 1440 minutes (a day): use Every day at... instead".into());
            }
            Ok(Schedule::Every { minutes: n, anchor: now })
        }
        Kind::Once => Civil::parse_iso(t).map(|at| Schedule::Once { at }),
        Kind::Cron => Cron::parse(t).map(Schedule::Cron),
    }
}

/// The live line under the input: the next runs, or what is wrong.
pub fn preview_line(kind: Kind, text: &str, now: i64, zone: &Zone) -> String {
    match parse(kind, text, now) {
        Ok(s) => {
            let p = s.preview(now, zone, 5);
            if p.starts_with("No future") { "Error: that time is in the past.".into() } else { p }
        }
        Err(e) => format!("Error: {e}"),
    }
}

fn schedule_pick(wb: &mut Workbench, d: Draft, then: Then) {
    let cur = Kind::of(&d.r.schedule);
    let mut items: Vec<QuickItem> = Kind::ALL.iter().map(|k| item(&format!("{k:?}"), k.label().into(), String::new())).collect();
    if let Some(i) = Kind::ALL.iter().position(|k| *k == cur) {
        items[i].description = format!("current: {}", d.r.schedule.describe());
    }
    open_pick(wb, "When the routine runs (your local time)", items, move |wb, _cx, it| {
        let kind = Kind::ALL.iter().copied().find(|k| format!("{k:?}") == it.id).unwrap_or(Kind::Daily);
        let zone = st(wb).zone.clone();
        let text = kind.text(&d.r.schedule, &zone, super::now_s());
        time_prompt(wb, d, kind, text, then);
    });
}

fn time_prompt(wb: &mut Workbench, d: Draft, kind: Kind, initial: String, then: Then) {
    let zone = st(wb).zone.clone();
    let now = super::now_s();
    open_prompt(wb, &preview_line(kind, &initial, now, &zone), &initial, Some(0..initial.len()), move |wb, _cx, text| {
        let now = super::now_s();
        match parse(kind, &text, now) {
            Ok(s) if s.has_future(now, &st(wb).zone.clone()) => {
                let mut d = d;
                d.r.schedule = s;
                d.schedule_changed = true;
                match then {
                    Then::Form => form(wb, d),
                    Then::Save => {
                        let name = d.r.name.clone();
                        let zone = st(wb).zone.clone();
                        let next = d.r.schedule.next_after(now, &zone).map(|t| zone.to_local(t).short()).unwrap_or_default();
                        super::put(wb, d.r, true);
                        wb.notify(Level::Info, &format!("Routine \u{201c}{name}\u{201d}: next run {next}."));
                    }
                }
            }
            Ok(_) => time_prompt(wb, d, kind, text, then),
            Err(_) => time_prompt(wb, d, kind, text, then),
        }
    });
    if let Some(q) = wb.quick.as_mut() {
        q.title = kind.ask().into();
        q.hooks.on_change = Some(Rc::new(move |wb: &mut Workbench, text: &str| {
            let line = preview_line(kind, text, super::now_s(), &zone);
            if let Some(q) = wb.quick.as_mut() {
                q.message = line;
            }
        }));
    }
}

/// "Change Time...": the time editor for one routine, saved on Enter.
pub fn change_time(wb: &mut Workbench, r: Routine) {
    schedule_pick(wb, Draft { r, is_new: false, schedule_changed: true }, Then::Save);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_editor_parses_every_kind_and_previews_in_local_time() {
        let z = Zone::posix("GMT0BST,M3.5.0/1,M10.5.0").unwrap();
        let now = z.resolve(&Civil::new(2026, 11, 26, 10, 0));
        assert_eq!(preview_line(Kind::Weekdays, "09:00", now, &z), "Next runs: Fri 27 Nov 09:00, Mon 30 Nov 09:00, Tue 1 Dec 09:00, Wed 2 Dec 09:00, Thu 3 Dec 09:00");
        assert_eq!(parse(Kind::Weekly, "Mon, Wed 18:30", now).unwrap(), Schedule::Weekly { days: 0b1010, hh: 18, mm: 30 });
        assert!(preview_line(Kind::Minutes, "5", now, &z).starts_with("Error: Routines run at most every 15 minutes"));
        assert!(preview_line(Kind::Cron, "61 * * * *", now, &z).starts_with("Error: minute: 61 is out of range"));
        assert!(preview_line(Kind::Once, "2020-01-01 09:00", now, &z).contains("in the past"));
        assert_eq!(parse(Kind::Hours, "2", now).unwrap(), Schedule::Every { minutes: 120, anchor: now });
        assert!(parse(Kind::Daily, "25:00", now).is_err());
        assert_eq!(Kind::Weekly.text(&Schedule::Weekly { days: 0b1000010, hh: 7, mm: 5 }, &z, now), "Mon, Sat 07:05");
    }
}

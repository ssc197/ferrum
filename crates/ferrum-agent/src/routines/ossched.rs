//! "Also runs when Ferrum is closed": a registration with the OS scheduler that starts
//! `ferrum --run-routine <id>` (Ferrum's own executable and the routine id, nothing else:
//! no prompt, no folder, no token, no environment) at the routine's times.
//!
//! * Linux: a systemd USER timer, `~/.config/systemd/user/ferrum-routine-<id>.{service,timer}`
//!   (`systemctl --user daemon-reload`, `enable --now` / `disable --now`); when there is no
//!   systemd user instance (`systemctl --user show-environment` fails, e.g. WSL without
//!   systemd), one crontab line tagged `# ferrum-routine <id>` (`crontab -l`, `crontab -`).
//! * Windows: Task Scheduler, task `\Ferrum\Routine <id>` from an XML definition
//!   (`schtasks /Create /TN ... /XML <file> /F`, `/Delete /TN ... /F`): runs as the user,
//!   only while the user is logged on (`InteractiveToken`), least privilege, a second
//!   start while one runs is ignored.
//!
//! Every command goes through a [`CommandRunner`] (tests use a fake; nothing is
//! registered on the machine running the tests). The generated texts are pure functions.

use std::path::{Path, PathBuf};

use super::schedule::{Calendar, Schedule};
use super::{Routine, valid_id};

/// Runs one OS command: (exit code, stdout, stderr).
pub trait CommandRunner: Send + Sync {
    fn run(&self, program: &str, args: &[String], stdin: Option<&[u8]>) -> Result<(i32, String, String), String>;
}

/// The real one (no shell; stdin piped when given).
pub struct StdRunner;

impl CommandRunner for StdRunner {
    fn run(&self, program: &str, args: &[String], stdin: Option<&[u8]>) -> Result<(i32, String, String), String> {
        use std::io::Write;
        use ferrum_platform::cli;
        use std::process::Stdio;
        // the shared invocation: `systemctl` / `crontab` / `schtasks` by Ferrum's program
        // policy (never a relative PATH entry), in the neutral directory, a sanitized PATH
        let p = cli::Program::resolve(program, &[])?;
        let mut c = cli::invocation(&p, args, cli::Cwd::Neutral, &[], None).command();
        c.stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() });
        let mut child = c.spawn().map_err(|e| format!("{program}: {e}"))?;
        if let (Some(data), Some(mut si)) = (stdin, child.stdin.take()) {
            let _ = si.write_all(data);
        }
        let out = child.wait_with_output().map_err(|e| format!("{program}: {e}"))?;
        Ok((out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Systemd,
    Crontab,
    TaskScheduler,
}

impl Backend {
    pub fn name(self) -> &'static str {
        match self {
            Backend::Systemd => "a systemd user timer",
            Backend::Crontab => "your crontab",
            Backend::TaskScheduler => "Windows Task Scheduler",
        }
    }
}

/// Which scheduler this machine offers.
pub fn detect(runner: &dyn CommandRunner) -> Backend {
    if cfg!(windows) {
        return Backend::TaskScheduler;
    }
    match runner.run("systemctl", &["--user".into(), "show-environment".into()], None) {
        Ok((0, _, _)) => Backend::Systemd,
        _ => Backend::Crontab,
    }
}

pub const DAY_UNIT: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const DAY_XML: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

pub fn unit_name(id: &str) -> String {
    format!("ferrum-routine-{id}")
}

pub fn task_name(id: &str) -> String {
    format!("\\Ferrum\\Routine {id}")
}

/// A path for a systemd `ExecStart=` (quoted; `%` and `\` escaped).
fn unit_quote(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%");
    format!("\"{s}\"")
}

fn days_list(days: u8) -> Vec<&'static str> {
    (0..7).filter(|d| days & (1 << d) != 0).map(|d| DAY_UNIT[d as usize]).collect()
}

/// `OnCalendar=` lines for a schedule (`Err`: it cannot be said exactly).
pub fn on_calendar(s: &Schedule) -> Result<Vec<String>, String> {
    let join = |v: &[u32], w: usize| v.iter().map(|x| format!("{x:0w$}")).collect::<Vec<_>>().join(",");
    Ok(match s {
        Schedule::Daily { hh, mm } => vec![format!("*-*-* {hh:02}:{mm:02}:00")],
        Schedule::Weekdays { hh, mm } => vec![format!("Mon..Fri *-*-* {hh:02}:{mm:02}:00")],
        Schedule::Weekly { days, hh, mm } => vec![format!("{} *-*-* {hh:02}:{mm:02}:00", days_list(*days).join(","))],
        Schedule::Every { minutes, anchor } => {
            let m = *minutes;
            let anchor_min = (anchor.rem_euclid(3600) / 60) as u32;
            if 60 % m == 0 {
                vec![format!("*-*-* *:{:02}/{m}:00", anchor_min % m)]
            } else if m % 60 == 0 && 24 % (m / 60) == 0 {
                vec![format!("*-*-* 00/{}:{anchor_min:02}:00", m / 60)]
            } else {
                return Err(format!("Every {m} minutes cannot be given to the OS scheduler exactly: choose an interval that divides an hour or a day"));
            }
        }
        Schedule::Once { at } => vec![format!("{:04}-{:02}-{:02} {:02}:{:02}:00", at.y, at.m, at.d, at.hh, at.mm)],
        Schedule::Cron(c) => {
            let (mins, hours, doms, months, dows) = c.lists();
            let time = format!("{}:{}:00", join(&hours, 2), join(&mins, 2));
            let month = if months.len() == 12 { "*".to_string() } else { join(&months, 2) };
            match (doms, dows) {
                (None, None) => vec![format!("*-{month}-* {time}")],
                (Some(d), None) => vec![format!("*-{month}-{} {time}", join(&d, 2))],
                (None, Some(w)) => vec![format!("{} *-{month}-* {time}", w.iter().map(|d| DAY_UNIT[*d as usize]).collect::<Vec<_>>().join(","))],
                // cron: either one matches
                (Some(d), Some(w)) => vec![format!("*-{month}-{} {time}", join(&d, 2)), format!("{} *-{month}-* {time}", w.iter().map(|d| DAY_UNIT[*d as usize]).collect::<Vec<_>>().join(","))],
            }
        }
    })
}

/// The `.service` unit.
pub fn systemd_service(id: &str, exe: &Path) -> String {
    format!("[Unit]\nDescription=Ferrum routine {id}\n\n[Service]\nType=oneshot\nExecStart={} --run-routine {id}\n", unit_quote(exe))
}

/// The `.timer` unit.
pub fn systemd_timer(r: &Routine) -> Result<String, String> {
    let lines = on_calendar(&r.schedule)?;
    let cal: String = lines.iter().map(|l| format!("OnCalendar={l}\n")).collect();
    Ok(format!(
        "[Unit]\nDescription=Ferrum routine {} (schedule)\n\n[Timer]\n{cal}AccuracySec=1min\nPersistent={}\nUnit={}.service\n\n[Install]\nWantedBy=timers.target\n",
        r.id,
        r.run_if_missed,
        unit_name(&r.id)
    ))
}

/// The crontab line (`Err`: the schedule cannot be said in cron).
pub fn crontab_line(r: &Routine, exe: &Path) -> Result<String, String> {
    let fields = match &r.schedule {
        Schedule::Daily { hh, mm } => format!("{mm} {hh} * * *"),
        Schedule::Weekdays { hh, mm } => format!("{mm} {hh} * * 1-5"),
        Schedule::Weekly { days, hh, mm } => format!("{mm} {hh} * * {}", (0..7).filter(|d| days & (1 << d) != 0).map(|d| d.to_string()).collect::<Vec<_>>().join(",")),
        Schedule::Every { minutes, anchor } => {
            let m = *minutes;
            let anchor_min = (anchor.rem_euclid(3600) / 60) as u32;
            if 60 % m == 0 {
                format!("{}-59/{m} * * * *", anchor_min % m)
            } else if m % 60 == 0 && 24 % (m / 60) == 0 {
                format!("{anchor_min} */{} * * *", m / 60)
            } else {
                return Err(format!("Every {m} minutes cannot be written as a crontab line: choose an interval that divides an hour or a day"));
            }
        }
        // cron has no year: `--run-routine` runs it only when it is due
        Schedule::Once { at } => format!("{} {} {} {} *", at.mm, at.hh, at.d, at.m),
        Schedule::Cron(c) => c.text.clone(),
    };
    let exe = exe.to_string_lossy().replace('\'', "'\\''").replace('%', "\\%");
    Ok(format!("{fields} '{exe}' --run-routine {} # ferrum-routine {}", r.id, r.id))
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// The Task Scheduler definition. `start`: the first local start time, `YYYY-MM-DDTHH:MM:SS`
/// (Task Scheduler reads a time without an offset as local time).
pub fn task_xml(r: &Routine, exe: &Path, start: &str) -> Result<String, String> {
    let week = |c: Calendar| -> String {
        let days: String = (0..7).filter(|d| c.days & (1 << d) != 0).map(|d| format!("<{} />", DAY_XML[d as usize])).collect();
        format!("      <ScheduleByWeek>\n        <DaysOfWeek>{days}</DaysOfWeek>\n        <WeeksInterval>1</WeeksInterval>\n      </ScheduleByWeek>\n")
    };
    let trigger = match &r.schedule {
        Schedule::Daily { .. } => format!("    <CalendarTrigger>\n      <StartBoundary>{start}</StartBoundary>\n      <Enabled>true</Enabled>\n      <ScheduleByDay>\n        <DaysInterval>1</DaysInterval>\n      </ScheduleByDay>\n    </CalendarTrigger>\n"),
        s @ (Schedule::Weekdays { .. } | Schedule::Weekly { .. }) => {
            let c = s.calendar().ok_or("no calendar")?;
            format!("    <CalendarTrigger>\n      <StartBoundary>{start}</StartBoundary>\n      <Enabled>true</Enabled>\n{}    </CalendarTrigger>\n", week(c))
        }
        Schedule::Every { minutes, .. } => format!(
            "    <TimeTrigger>\n      <Repetition>\n        <Interval>PT{minutes}M</Interval>\n        <StopAtDurationEnd>false</StopAtDurationEnd>\n      </Repetition>\n      <StartBoundary>{start}</StartBoundary>\n      <Enabled>true</Enabled>\n    </TimeTrigger>\n"
        ),
        Schedule::Once { .. } => format!("    <TimeTrigger>\n      <StartBoundary>{start}</StartBoundary>\n      <Enabled>true</Enabled>\n    </TimeTrigger>\n"),
        Schedule::Cron(_) => return Err("A cron schedule cannot be given to Windows Task Scheduler: choose a preset (every day, weekdays, days of the week, every N hours / minutes, once)".into()),
    };
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Ferrum routine {id}: runs "ferrum --run-routine {id}"</Description>
  </RegistrationInfo>
  <Triggers>
{trigger}  </Triggers>
  <Principals>
    <Principal id="Author">
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>{missed}</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <ExecutionTimeLimit>PT4H</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
      <Arguments>--run-routine {id}</Arguments>
    </Exec>
  </Actions>
</Task>
"#,
        id = r.id,
        missed = r.run_if_missed,
        exe = xml_escape(&exe.to_string_lossy()),
    ))
}

/// UTF-16 LE with a byte-order mark (what `schtasks /XML` reads).
pub fn utf16_bom(s: &str) -> Vec<u8> {
    let mut v = vec![0xFF, 0xFE];
    for u in s.encode_utf16() {
        v.extend_from_slice(&u.to_le_bytes());
    }
    v
}

/// Registers and unregisters routines with one backend.
pub struct Registrar<'a> {
    pub backend: Backend,
    /// Ferrum's own executable.
    pub exe: PathBuf,
    /// `~/.config/systemd/user`.
    pub unit_dir: PathBuf,
    /// Where the Task Scheduler XML is written for a moment (Ferrum's state).
    pub temp_dir: PathBuf,
    pub runner: &'a dyn CommandRunner,
}

impl Registrar<'_> {
    fn ok(&self, program: &str, args: &[&str], stdin: Option<&[u8]>) -> Result<String, String> {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        match self.runner.run(program, &args, stdin)? {
            (0, out, _) => Ok(out),
            (code, _, err) => Err(format!("`{program} {}` failed ({code}): {}", args.join(" "), err.trim())),
        }
    }

    /// Register (or update) `r`. `start`: its next local time `YYYY-MM-DDTHH:MM:SS`
    /// (Task Scheduler). Returns what was done, for the Output channel.
    pub fn register(&self, r: &Routine, start: &str) -> Result<String, String> {
        if !valid_id(&r.id) {
            return Err("not a routine id".into());
        }
        match self.backend {
            Backend::Systemd => {
                let timer = systemd_timer(r)?;
                std::fs::create_dir_all(&self.unit_dir).map_err(|e| format!("{}: {e}", self.unit_dir.display()))?;
                let name = unit_name(&r.id);
                for (ext, text) in [("service", systemd_service(&r.id, &self.exe)), ("timer", timer)] {
                    let p = self.unit_dir.join(format!("{name}.{ext}"));
                    std::fs::write(&p, text).map_err(|e| format!("{}: {e}", p.display()))?;
                }
                self.ok("systemctl", &["--user", "daemon-reload"], None)?;
                self.ok("systemctl", &["--user", "enable", "--now", &format!("{name}.timer")], None)?;
                Ok(format!("systemd user timer {name}.timer in {}", self.unit_dir.display()))
            }
            Backend::Crontab => {
                let line = crontab_line(r, &self.exe)?;
                let cur = self.runner.run("crontab", &["-l".into()], None).map(|(c, o, _)| if c == 0 { o } else { String::new() }).unwrap_or_default();
                let mut text = without_routine(&cur, &r.id);
                text.push_str(&line);
                text.push('\n');
                self.ok("crontab", &["-"], Some(text.as_bytes()))?;
                Ok(format!("crontab line: {line}"))
            }
            Backend::TaskScheduler => {
                let xml = task_xml(r, &self.exe, start)?;
                let _ = std::fs::create_dir_all(&self.temp_dir);
                let file = self.temp_dir.join(format!("task-{}.xml", r.id));
                std::fs::write(&file, utf16_bom(&xml)).map_err(|e| format!("{}: {e}", file.display()))?;
                let res = self.ok("schtasks", &["/Create", "/TN", &task_name(&r.id), "/XML", &file.to_string_lossy(), "/F"], None);
                let _ = std::fs::remove_file(&file);
                res?;
                Ok(format!("Task Scheduler task {}", task_name(&r.id)))
            }
        }
    }

    /// Remove `id`'s registration (nothing registered: fine).
    pub fn unregister(&self, id: &str) -> Result<(), String> {
        if !valid_id(id) {
            return Err("not a routine id".into());
        }
        match self.backend {
            Backend::Systemd => {
                let name = unit_name(id);
                let _ = self.runner.run("systemctl", &["--user".into(), "disable".into(), "--now".into(), format!("{name}.timer")], None);
                for ext in ["service", "timer"] {
                    let _ = std::fs::remove_file(self.unit_dir.join(format!("{name}.{ext}")));
                }
                self.ok("systemctl", &["--user", "daemon-reload"], None).map(|_| ())
            }
            Backend::Crontab => {
                let cur = match self.runner.run("crontab", &["-l".into()], None)? {
                    (0, o, _) => o,
                    _ => return Ok(()),
                };
                if !cur.contains(&format!("# ferrum-routine {id}")) {
                    return Ok(());
                }
                self.ok("crontab", &["-"], Some(without_routine(&cur, id).as_bytes())).map(|_| ())
            }
            Backend::TaskScheduler => match self.runner.run("schtasks", &["/Delete".into(), "/TN".into(), task_name(id), "/F".into()], None)? {
                (0, _, _) => Ok(()),
                (_, _, err) if err.contains("cannot find") || err.contains("does not exist") => Ok(()),
                (code, _, err) => Err(format!("schtasks /Delete failed ({code}): {}", err.trim())),
            },
        }
    }
}

/// The crontab without `id`'s line.
pub fn without_routine(crontab: &str, id: &str) -> String {
    let tag = format!("# ferrum-routine {id}");
    let mut s: String = crontab.lines().filter(|l| !l.trim_end().ends_with(&tag)).map(|l| format!("{l}\n")).collect();
    if s.trim().is_empty() {
        s.clear();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::super::{AgentKind, Civil, Cron, Where};
    use super::*;
    use std::sync::Mutex;

    type Call = (String, Vec<String>, Option<String>);

    #[derive(Default)]
    pub struct Fake {
        pub calls: Mutex<Vec<Call>>,
        pub crontab: Mutex<String>,
    }
    impl CommandRunner for Fake {
        fn run(&self, program: &str, args: &[String], stdin: Option<&[u8]>) -> Result<(i32, String, String), String> {
            let input = stdin.map(|s| String::from_utf8_lossy(s).into_owned());
            self.calls.lock().unwrap().push((program.into(), args.to_vec(), input.clone()));
            if program == "crontab" {
                if args == ["-l"] {
                    return Ok((0, self.crontab.lock().unwrap().clone(), String::new()));
                }
                *self.crontab.lock().unwrap() = input.unwrap_or_default();
            }
            Ok((0, String::new(), String::new()))
        }
    }

    fn routine(s: Schedule) -> Routine {
        Routine {
            id: "r0123456789ab".into(),
            name: "Name; rm -rf / \n[Service]".into(),
            folder: "/home/me/p".into(),
            host: None,
            agent: AgentKind::Claude,
            prompt: "secret prompt text".into(),
            mode: "plan".into(),
            schedule: s,
            enabled: true,
            run_if_missed: false,
            notify_success: false,
            when_closed: true,
            place: Where::Local,
            since: 0,
            created: 0,
        }
    }

    #[test]
    fn systemd_units_exact() {
        let r = routine(Schedule::Weekdays { hh: 9, mm: 0 });
        assert_eq!(systemd_service(&r.id, Path::new("/opt/Ferrum 1/ferrum")), "[Unit]\nDescription=Ferrum routine r0123456789ab\n\n[Service]\nType=oneshot\nExecStart=\"/opt/Ferrum 1/ferrum\" --run-routine r0123456789ab\n");
        assert_eq!(
            systemd_timer(&r).unwrap(),
            "[Unit]\nDescription=Ferrum routine r0123456789ab (schedule)\n\n[Timer]\nOnCalendar=Mon..Fri *-*-* 09:00:00\nAccuracySec=1min\nPersistent=false\nUnit=ferrum-routine-r0123456789ab.service\n\n[Install]\nWantedBy=timers.target\n"
        );
        let cases = [
            (Schedule::Daily { hh: 7, mm: 5 }, vec!["*-*-* 07:05:00"]),
            (Schedule::Weekly { days: 0b1000010, hh: 18, mm: 30 }, vec!["Mon,Sat *-*-* 18:30:00"]),
            (Schedule::Every { minutes: 15, anchor: 7 * 60 }, vec!["*-*-* *:07/15:00"]),
            (Schedule::Every { minutes: 120, anchor: 20 * 60 }, vec!["*-*-* 00/2:20:00"]),
            (Schedule::Once { at: Civil::new(2026, 12, 1, 8, 15) }, vec!["2026-12-01 08:15:00"]),
            (Schedule::Cron(Cron::parse("0 9 * * 1-5").unwrap()), vec!["Mon,Tue,Wed,Thu,Fri *-*-* 09:00:00"]),
            (Schedule::Cron(Cron::parse("30 8,17 1,15 * 0").unwrap()), vec!["*-*-01,15 08,17:30:00", "Sun *-*-* 08,17:30:00"]),
        ];
        for (s, want) in cases {
            assert_eq!(on_calendar(&s).unwrap(), want, "{s:?}");
        }
        assert!(on_calendar(&Schedule::Every { minutes: 45, anchor: 0 }).is_err());
        let mut m = r.clone();
        m.run_if_missed = true;
        assert!(systemd_timer(&m).unwrap().contains("Persistent=true\n"));
        // nothing of the user's text reaches the units
        let all = format!("{}{}", systemd_service(&r.id, Path::new("/x")), systemd_timer(&r).unwrap());
        assert!(!all.contains("secret") && !all.contains("rm -rf") && !all.contains("/home/me/p"));
    }

    #[test]
    fn task_scheduler_xml_exact() {
        let r = routine(Schedule::Weekly { days: (1 << 1) | (1 << 3), hh: 9, mm: 0 });
        let xml = task_xml(&r, Path::new(r"C:\Program Files\Ferrum & Co\ferrum.exe"), "2026-11-30T09:00:00").unwrap();
        let want = r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Ferrum routine r0123456789ab: runs "ferrum --run-routine r0123456789ab"</Description>
  </RegistrationInfo>
  <Triggers>
    <CalendarTrigger>
      <StartBoundary>2026-11-30T09:00:00</StartBoundary>
      <Enabled>true</Enabled>
      <ScheduleByWeek>
        <DaysOfWeek><Monday /><Wednesday /></DaysOfWeek>
        <WeeksInterval>1</WeeksInterval>
      </ScheduleByWeek>
    </CalendarTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <ExecutionTimeLimit>PT4H</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>C:\Program Files\Ferrum &amp; Co\ferrum.exe</Command>
      <Arguments>--run-routine r0123456789ab</Arguments>
    </Exec>
  </Actions>
</Task>
"#;
        assert_eq!(xml, want);
        let d = task_xml(&routine(Schedule::Daily { hh: 9, mm: 0 }), Path::new("f.exe"), "2026-11-27T09:00:00").unwrap();
        assert!(d.contains("<ScheduleByDay>\n        <DaysInterval>1</DaysInterval>\n      </ScheduleByDay>"));
        let e = task_xml(&routine(Schedule::Every { minutes: 45, anchor: 0 }), Path::new("f.exe"), "2026-11-27T09:00:00").unwrap();
        assert!(e.contains("<TimeTrigger>\n      <Repetition>\n        <Interval>PT45M</Interval>"));
        assert!(task_xml(&routine(Schedule::Cron(Cron::parse("0 9 * * *").unwrap())), Path::new("f.exe"), "x").is_err());
        assert!(!xml.contains("secret") && !xml.contains("rm -rf"));
        assert_eq!(&utf16_bom("<")[..4], &[0xFF, 0xFE, b'<', 0]);
    }

    #[test]
    fn registration_commands_through_the_runner() {
        let t = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let r = routine(Schedule::Daily { hh: 9, mm: 0 });
        let reg = |b| Registrar { backend: b, exe: PathBuf::from("/usr/bin/ferrum"), unit_dir: t.path().join("systemd/user"), temp_dir: t.path().join("tmp"), runner: &fake };
        reg(Backend::Systemd).register(&r, "2026-11-27T09:00:00").unwrap();
        assert!(t.path().join("systemd/user/ferrum-routine-r0123456789ab.timer").exists());
        reg(Backend::Systemd).unregister(&r.id).unwrap();
        assert!(!t.path().join("systemd/user/ferrum-routine-r0123456789ab.service").exists());
        *fake.crontab.lock().unwrap() = "0 1 * * * backup\n".into();
        reg(Backend::Crontab).register(&r, "").unwrap();
        assert_eq!(*fake.crontab.lock().unwrap(), "0 1 * * * backup\n0 9 * * * '/usr/bin/ferrum' --run-routine r0123456789ab # ferrum-routine r0123456789ab\n");
        reg(Backend::Crontab).register(&r, "").unwrap();
        assert_eq!(fake.crontab.lock().unwrap().matches("ferrum-routine").count(), 1, "updated, not added twice");
        reg(Backend::Crontab).unregister(&r.id).unwrap();
        assert_eq!(*fake.crontab.lock().unwrap(), "0 1 * * * backup\n");
        reg(Backend::TaskScheduler).register(&r, "2026-11-27T09:00:00").unwrap();
        reg(Backend::TaskScheduler).unregister(&r.id).unwrap();
        let calls: Vec<String> = fake.calls.lock().unwrap().iter().map(|(p, a, _)| format!("{p} {}", a.join(" "))).collect();
        let xml_path = t.path().join("tmp/task-r0123456789ab.xml");
        assert_eq!(
            calls,
            [
                "systemctl --user daemon-reload".to_string(),
                "systemctl --user enable --now ferrum-routine-r0123456789ab.timer".into(),
                "systemctl --user disable --now ferrum-routine-r0123456789ab.timer".into(),
                "systemctl --user daemon-reload".into(),
                "crontab -l".into(),
                "crontab -".into(),
                "crontab -l".into(),
                "crontab -".into(),
                "crontab -l".into(),
                "crontab -".into(),
                format!("schtasks /Create /TN \\Ferrum\\Routine r0123456789ab /XML {} /F", xml_path.display()),
                "schtasks /Delete /TN \\Ferrum\\Routine r0123456789ab /F".into(),
            ]
        );
        assert!(!xml_path.exists(), "the XML file is removed after the registration");
    }
}

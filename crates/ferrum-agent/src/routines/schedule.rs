//! When a routine runs: presets ("Every day at 09:00", "Weekdays at", "Every Mon, Wed at",
//! "Every N hours / minutes" (at least 15 minutes), "Once at <date time>") and 5-field cron
//! text for power users, all in the user's local time zone ([`Zone`]).
//!
//! DST: a preset's wall-clock time that is skipped on the day DST starts runs at the same
//! distance after the change (02:30 -> 03:30); a time that exists twice when DST ends runs
//! once, at its first occurrence. Cron times inside a skipped hour do not exist and are
//! skipped (only the minutes that exist on the clock match); repeated ones run once.
//! "Every N hours / minutes" counts real elapsed time from when it was set, so DST changes
//! do not move it.

use serde_json::{Value, json};

use super::tz::{Civil, DAY_NAMES, Unix, Zone, parse_hhmm};

/// Shortest interval between runs.
pub const MIN_INTERVAL_MINUTES: u32 = 15;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Schedule {
    Daily { hh: u32, mm: u32 },
    Weekdays { hh: u32, mm: u32 },
    /// `days`: bit 0 = Sunday ... bit 6 = Saturday.
    Weekly { days: u8, hh: u32, mm: u32 },
    /// Every `minutes`, counted from `anchor` (Unix seconds).
    Every { minutes: u32, anchor: Unix },
    Once { at: Civil },
    Cron(Cron),
}

impl Schedule {
    /// The next run strictly after `after`.
    pub fn next_after(&self, after: Unix, zone: &Zone) -> Option<Unix> {
        match self {
            Schedule::Daily { hh, mm } => daily(after, zone, *hh, *mm, |_| true),
            Schedule::Weekdays { hh, mm } => daily(after, zone, *hh, *mm, |wd| (1..=5).contains(&wd)),
            Schedule::Weekly { days, hh, mm } => {
                if *days & 0x7f == 0 {
                    return None;
                }
                daily(after, zone, *hh, *mm, |wd| days & (1 << wd) != 0)
            }
            Schedule::Every { minutes, anchor } => {
                let p = (*minutes).max(MIN_INTERVAL_MINUTES) as i64 * 60;
                if after < *anchor {
                    return Some(*anchor);
                }
                Some(anchor + ((after - anchor) / p + 1) * p)
            }
            Schedule::Once { at } => Some(zone.resolve(at)).filter(|t| *t > after),
            Schedule::Cron(c) => c.next_after(after, zone),
        }
    }

    /// The next `n` runs after `after`.
    pub fn upcoming(&self, after: Unix, zone: &Zone, n: usize) -> Vec<Unix> {
        let mut v = Vec::new();
        let mut t = after;
        while v.len() < n {
            match self.next_after(t, zone) {
                Some(x) => {
                    v.push(x);
                    t = x;
                }
                None => break,
            }
        }
        v
    }

    /// "Next runs: Thu 27 Nov 09:00, Fri 28 Nov 09:00, ..." (local time).
    pub fn preview(&self, after: Unix, zone: &Zone, n: usize) -> String {
        let v = self.upcoming(after, zone, n);
        if v.is_empty() {
            return "No future runs.".into();
        }
        let s: Vec<String> = v.iter().map(|t| zone.to_local(*t).short()).collect();
        format!("Next runs: {}", s.join(", "))
    }

    /// The schedule in words: "Weekdays at 09:00".
    pub fn describe(&self) -> String {
        match self {
            Schedule::Daily { hh, mm } => format!("Every day at {hh:02}:{mm:02}"),
            Schedule::Weekdays { hh, mm } => format!("Weekdays at {hh:02}:{mm:02}"),
            Schedule::Weekly { days, hh, mm } => format!("Every {} at {hh:02}:{mm:02}", day_list(*days)),
            Schedule::Every { minutes, .. } => {
                if minutes % 60 == 0 {
                    let h = minutes / 60;
                    if h == 1 { "Every hour".into() } else { format!("Every {h} hours") }
                } else {
                    format!("Every {minutes} minutes")
                }
            }
            Schedule::Once { at } => format!("Once, {}", at.long()),
            Schedule::Cron(c) => format!("Cron: {}", c.text),
        }
    }

    pub fn to_json(&self) -> Value {
        let at = |hh: &u32, mm: &u32| format!("{hh:02}:{mm:02}");
        match self {
            Schedule::Daily { hh, mm } => json!({"kind": "daily", "at": at(hh, mm)}),
            Schedule::Weekdays { hh, mm } => json!({"kind": "weekdays", "at": at(hh, mm)}),
            Schedule::Weekly { days, hh, mm } => {
                json!({"kind": "weekly", "days": (0..7).filter(|d| days & (1 << d) != 0).map(|d| DAY_NAMES[d as usize].to_lowercase()).collect::<Vec<_>>(), "at": at(hh, mm)})
            }
            Schedule::Every { minutes, anchor } => json!({"kind": "every", "minutes": minutes, "anchor": anchor}),
            Schedule::Once { at } => json!({"kind": "once", "at": at.iso()}),
            Schedule::Cron(c) => json!({"kind": "cron", "cron": c.text}),
        }
    }

    pub fn from_json(v: &Value) -> Result<Schedule, String> {
        let at = || parse_hhmm(v.get("at").and_then(Value::as_str).unwrap_or(""));
        Ok(match v.get("kind").and_then(Value::as_str).unwrap_or("") {
            "daily" => {
                let (hh, mm) = at()?;
                Schedule::Daily { hh, mm }
            }
            "weekdays" => {
                let (hh, mm) = at()?;
                Schedule::Weekdays { hh, mm }
            }
            "weekly" => {
                let (hh, mm) = at()?;
                let mut days = 0u8;
                for d in v.get("days").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
                    days |= 1 << day_index(d).ok_or_else(|| format!("unknown day `{d}`"))?;
                }
                Schedule::Weekly { days, hh, mm }
            }
            "every" => {
                let minutes = v.get("minutes").and_then(Value::as_u64).unwrap_or(0) as u32;
                if minutes < MIN_INTERVAL_MINUTES {
                    return Err(format!("Routines run at most every {MIN_INTERVAL_MINUTES} minutes"));
                }
                Schedule::Every { minutes, anchor: v.get("anchor").and_then(Value::as_i64).unwrap_or(0) }
            }
            "once" => Schedule::Once { at: Civil::parse_iso(v.get("at").and_then(Value::as_str).unwrap_or(""))? },
            "cron" => Schedule::Cron(Cron::parse(v.get("cron").and_then(Value::as_str).unwrap_or(""))?),
            k => return Err(format!("unknown schedule kind `{k}`")),
        })
    }

    /// Whether the schedule can still run after `now`.
    pub fn has_future(&self, now: Unix, zone: &Zone) -> bool {
        self.next_after(now, zone).is_some()
    }

    /// For the OS schedulers: the calendar it fires on, when one can say it exactly.
    pub fn calendar(&self) -> Option<Calendar> {
        match self {
            Schedule::Daily { hh, mm } => Some(Calendar { days: 0x7f, hh: *hh, mm: *mm }),
            Schedule::Weekdays { hh, mm } => Some(Calendar { days: 0b0111110, hh: *hh, mm: *mm }),
            Schedule::Weekly { days, hh, mm } => Some(Calendar { days: *days, hh: *hh, mm: *mm }),
            _ => None,
        }
    }
}

/// Weekly calendar times (days bit 0 = Sunday).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Calendar {
    pub days: u8,
    pub hh: u32,
    pub mm: u32,
}

pub fn day_index(d: &str) -> Option<u32> {
    let d = d.trim().to_ascii_lowercase();
    let d = d.get(..3)?;
    DAY_NAMES.iter().position(|n| n.to_ascii_lowercase() == d).map(|i| i as u32)
}

fn day_list(days: u8) -> String {
    let order = [1, 2, 3, 4, 5, 6, 0];
    let v: Vec<&str> = order.iter().filter(|d| days & (1 << *d) != 0).map(|d| DAY_NAMES[*d as usize]).collect();
    if v.is_empty() { "(no day)".into() } else { v.join(", ") }
}

fn daily(after: Unix, zone: &Zone, hh: u32, mm: u32, day_ok: impl Fn(u32) -> bool) -> Option<Unix> {
    let start = zone.to_local(after).days() - 1;
    for day in start..start + 16 {
        let (y, m, d) = super::tz::civil_from_days(day);
        if !day_ok(super::tz::weekday(day)) {
            continue;
        }
        let t = zone.resolve(&Civil::new(y, m, d, hh, mm));
        if t > after {
            return Some(t);
        }
    }
    None
}

/// A 5-field cron expression: minute, hour, day of month, month, day of week.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cron {
    pub text: String,
    minutes: u64,
    hours: u32,
    doms: u32,
    months: u16,
    dows: u8,
    dom_star: bool,
    dow_star: bool,
}

const FIELDS: [(&str, u32, u32); 5] = [("minute", 0, 59), ("hour", 0, 23), ("day of month", 1, 31), ("month", 1, 12), ("day of week", 0, 7)];
const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

fn value(field: usize, s: &str) -> Result<u32, String> {
    let (name, lo, hi) = FIELDS[field];
    let l = s.to_ascii_lowercase();
    let v = if field == 3 && let Some(i) = MONTHS.iter().position(|m| *m == l) {
        i as u32 + 1
    } else if field == 4 && l.len() == 3 && let Some(i) = day_index(&l) {
        i
    } else {
        s.parse::<u32>().map_err(|_| format!("{name}: `{s}` is not a number"))?
    };
    if v < lo || v > hi {
        return Err(format!("{name}: {v} is out of range {lo}-{hi}"));
    }
    Ok(v)
}

fn field_bits(field: usize, text: &str) -> Result<(u64, bool), String> {
    let (name, lo, hi) = FIELDS[field];
    let mut bits = 0u64;
    let star = text == "*";
    for part in text.split(',') {
        if part.is_empty() {
            return Err(format!("{name}: an empty list item"));
        }
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => (r, s.parse::<u32>().ok().filter(|s| *s > 0).ok_or_else(|| format!("{name}: `/{s}` is not a step"))?),
            None => (part, 1),
        };
        let (a, b) = if range == "*" {
            (lo, hi)
        } else if let Some((a, b)) = range.split_once('-') {
            let (a, b) = (value(field, a)?, value(field, b)?);
            if a > b {
                return Err(format!("{name}: the range {a}-{b} is backwards"));
            }
            (a, b)
        } else {
            let a = value(field, range)?;
            (a, if part.contains('/') { hi } else { a })
        };
        let mut v = a;
        while v <= b {
            bits |= 1 << v;
            v += step;
        }
    }
    Ok((bits, star))
}

impl Cron {
    pub fn parse(text: &str) -> Result<Cron, String> {
        let t = text.trim();
        let expanded = match t {
            "@hourly" => "0 * * * *",
            "@daily" | "@midnight" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@monthly" => "0 0 1 * *",
            "@yearly" | "@annually" => "0 0 1 1 *",
            other => other,
        };
        let parts: Vec<&str> = expanded.split_whitespace().collect();
        if parts.len() != 5 {
            return Err(format!("A cron expression has 5 fields (minute hour day-of-month month day-of-week); this one has {}", parts.len()));
        }
        let mut b = [(0u64, false); 5];
        for (i, p) in parts.iter().enumerate() {
            b[i] = field_bits(i, p)?;
        }
        let mut dows = b[4].0 as u8;
        if dows & 0x80 != 0 {
            dows = (dows | 1) & 0x7f; // 7 = Sunday
        }
        let c = Cron { text: t.to_string(), minutes: b[0].0, hours: b[1].0 as u32, doms: b[2].0 as u32, months: b[3].0 as u16, dows, dom_star: b[2].1, dow_star: b[4].1 };
        // never more often than every 15 minutes
        let mins: Vec<u32> = (0..60).filter(|m| c.minutes & (1 << m) != 0).collect();
        let consecutive = (0..24).any(|h| c.hours & (1 << h) != 0 && c.hours & (1 << ((h + 1) % 24)) != 0);
        let mut gaps: Vec<u32> = mins.windows(2).map(|w| w[1] - w[0]).collect();
        if consecutive {
            gaps.push(60 - mins.last().copied().unwrap_or(0) + mins.first().copied().unwrap_or(0));
        }
        if let Some(g) = gaps.iter().copied().filter(|g| *g < MIN_INTERVAL_MINUTES).min() {
            return Err(format!("This runs every {g} minute{} at times; routines run at most every {MIN_INTERVAL_MINUTES} minutes", if g == 1 { "" } else { "s" }));
        }
        if c.next_after(0, &Zone::utc()).is_none() {
            return Err("This expression never matches a date (e.g. 31 February)".into());
        }
        Ok(c)
    }

    /// The values of each field: (minutes, hours, days of month or `None` for `*`,
    /// months, days of week (0 = Sunday) or `None` for `*`).
    #[allow(clippy::type_complexity)]
    pub fn lists(&self) -> (Vec<u32>, Vec<u32>, Option<Vec<u32>>, Vec<u32>, Option<Vec<u32>>) {
        let bits = |b: u64, lo: u32, hi: u32| -> Vec<u32> { (lo..=hi).filter(|i| b & (1 << i) != 0).collect() };
        (
            bits(self.minutes, 0, 59),
            bits(self.hours as u64, 0, 23),
            (!self.dom_star).then(|| bits(self.doms as u64, 1, 31)),
            bits(self.months as u64, 1, 12),
            (!self.dow_star).then(|| bits(self.dows as u64, 0, 6)),
        )
    }

    fn day_matches(&self, y: i64, m: u32, d: u32, wd: u32) -> bool {
        let _ = y;
        if self.months & (1 << m) == 0 {
            return false;
        }
        let dom = self.doms & (1 << d) != 0;
        let dow = self.dows & (1 << wd) != 0;
        match (self.dom_star, self.dow_star) {
            (false, false) => dom || dow,
            (true, false) => dow,
            (false, true) => dom,
            (true, true) => true,
        }
    }

    pub fn next_after(&self, after: Unix, zone: &Zone) -> Option<Unix> {
        let start = zone.to_local(after).days() - 1;
        // 8 years covers 29 February
        for day in start..start + 366 * 8 + 2 {
            let (y, m, d) = super::tz::civil_from_days(day);
            if !self.day_matches(y, m, d, super::tz::weekday(day)) {
                continue;
            }
            for hh in (0..24).filter(|h| self.hours & (1 << h) != 0) {
                for mm in (0..60).filter(|x| self.minutes & (1 << x) != 0) {
                    let c = Civil::new(y, m, d, hh, mm);
                    // a skipped wall-clock time does not exist: no run; a repeated one runs once
                    if let Some(t) = zone.instants(&c).first().copied()
                        && t > after
                    {
                        return Some(t);
                    }
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn london() -> Zone {
        Zone::posix("GMT0BST,M3.5.0/1,M10.5.0").unwrap()
    }
    fn ny() -> Zone {
        Zone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap()
    }
    fn at(z: &Zone, y: i64, m: u32, d: u32, hh: u32, mm: u32) -> Unix {
        z.resolve(&Civil::new(y, m, d, hh, mm))
    }
    fn locals(z: &Zone, v: &[Unix]) -> Vec<String> {
        v.iter().map(|t| z.to_local(*t).short()).collect()
    }

    #[test]
    fn presets_next_runs() {
        let z = london();
        let now = at(&z, 2026, 11, 26, 10, 0); // Thu
        let s = Schedule::Daily { hh: 9, mm: 0 };
        assert_eq!(s.preview(now, &z, 3), "Next runs: Fri 27 Nov 09:00, Sat 28 Nov 09:00, Sun 29 Nov 09:00");
        let s = Schedule::Weekdays { hh: 9, mm: 0 };
        assert_eq!(locals(&z, &s.upcoming(now, &z, 3)), ["Fri 27 Nov 09:00", "Mon 30 Nov 09:00", "Tue 1 Dec 09:00"]);
        assert_eq!(s.describe(), "Weekdays at 09:00");
        let s = Schedule::Weekly { days: (1 << 1) | (1 << 3), hh: 18, mm: 30 };
        assert_eq!(s.describe(), "Every Mon, Wed at 18:30");
        assert_eq!(locals(&z, &s.upcoming(now, &z, 2)), ["Mon 30 Nov 18:30", "Wed 2 Dec 18:30"]);
        // the same day when still ahead
        let s = Schedule::Daily { hh: 10, mm: 1 };
        assert_eq!(locals(&z, &s.upcoming(now, &z, 1)), ["Thu 26 Nov 10:01"]);
        let s = Schedule::Every { minutes: 120, anchor: now };
        assert_eq!(s.next_after(now, &z), Some(now + 7200));
        assert_eq!(s.describe(), "Every 2 hours");
        let s = Schedule::Once { at: Civil::new(2026, 12, 1, 8, 15) };
        assert_eq!(s.describe(), "Once, Tue 1 Dec 2026 08:15");
        assert_eq!(s.upcoming(now, &z, 5).len(), 1);
        assert!(!s.has_future(at(&z, 2026, 12, 2, 0, 0), &z));
        for s in [Schedule::Daily { hh: 9, mm: 5 }, Schedule::Weekly { days: 0b1010, hh: 1, mm: 2 }, Schedule::Every { minutes: 45, anchor: 7 }, Schedule::Once { at: Civil::new(2027, 1, 2, 3, 4) }, Schedule::Cron(Cron::parse("0 9 * * 1-5").unwrap())] {
            assert_eq!(Schedule::from_json(&s.to_json()).unwrap(), s);
        }
        assert!(Schedule::from_json(&json!({"kind": "every", "minutes": 5})).is_err());
    }

    #[test]
    fn dst_spring_forward_and_fall_back() {
        let z = ny();
        // 2026-03-08: 02:00 EST -> 03:00 EDT; 02:30 does not exist
        let s = Schedule::Daily { hh: 2, mm: 30 };
        let v = s.upcoming(at(&z, 2026, 3, 7, 3, 0), &z, 3);
        assert_eq!(locals(&z, &v), ["Sun 8 Mar 03:30", "Mon 9 Mar 02:30", "Tue 10 Mar 02:30"]);
        // the gap shifts by its length: exactly 23 h between the 7th and the 8th
        let before = s.next_after(at(&z, 2026, 3, 6, 3, 0), &z).unwrap();
        assert_eq!(v[0] - before, 24 * 3600);
        // 2026-11-01: 01:30 happens twice; runs once (EDT)
        let s = Schedule::Daily { hh: 1, mm: 30 };
        let v = s.upcoming(at(&z, 2026, 10, 31, 12, 0), &z, 2);
        assert_eq!(locals(&z, &v), ["Sun 1 Nov 01:30", "Mon 2 Nov 01:30"]);
        assert_eq!(v[1] - v[0], 25 * 3600);
        assert_eq!(z.offset_at(v[0]), -4 * 3600);
        // intervals are elapsed time: across the change every 60 minutes stays 3600 s apart
        let anchor = at(&z, 2026, 11, 1, 0, 0);
        let s = Schedule::Every { minutes: 60, anchor };
        let v = s.upcoming(anchor, &z, 3);
        assert_eq!(v.windows(2).map(|w| w[1] - w[0]).collect::<Vec<_>>(), [3600, 3600]);
        assert_eq!(locals(&z, &v), ["Sun 1 Nov 01:00", "Sun 1 Nov 01:00", "Sun 1 Nov 02:00"]);
        // cron: the skipped hour has no runs, the repeated hour runs once
        let c = Schedule::Cron(Cron::parse("30 2 * * *").unwrap());
        assert_eq!(locals(&z, &c.upcoming(at(&z, 2026, 3, 7, 3, 0), &z, 2)), ["Mon 9 Mar 02:30", "Tue 10 Mar 02:30"]);
        let c = Schedule::Cron(Cron::parse("30 1 * * *").unwrap());
        let v = c.upcoming(at(&z, 2026, 10, 31, 12, 0), &z, 2);
        assert_eq!(v[1] - v[0], 25 * 3600);
        // London too (the machine's own zone in CI here)
        let l = london();
        let s = Schedule::Daily { hh: 1, mm: 15 };
        assert_eq!(locals(&l, &s.upcoming(at(&l, 2026, 3, 28, 12, 0), &l, 2)), ["Sun 29 Mar 02:15", "Mon 30 Mar 01:15"]);
    }

    #[test]
    fn cron_parsing_and_errors() {
        let z = Zone::utc();
        let c = Cron::parse("0 9 * * mon-fri").unwrap();
        let now = Civil::new(2026, 11, 26, 10, 0).as_secs();
        assert_eq!(locals(&z, &Schedule::Cron(c).upcoming(now, &z, 2)), ["Fri 27 Nov 09:00", "Mon 30 Nov 09:00"]);
        let c = Cron::parse("*/30 8-9 1,15 * *").unwrap();
        assert_eq!(locals(&z, &Schedule::Cron(c).upcoming(now, &z, 4)), ["Tue 1 Dec 08:00", "Tue 1 Dec 08:30", "Tue 1 Dec 09:00", "Tue 1 Dec 09:30"]);
        // day of month OR day of week when both are given
        let c = Cron::parse("0 12 13 * 5").unwrap();
        assert_eq!(locals(&z, &Schedule::Cron(c).upcoming(now, &z, 2)), ["Fri 27 Nov 12:00", "Fri 4 Dec 12:00"]);
        let c = Cron::parse("0 0 29 feb *").unwrap();
        assert_eq!(z.to_local(c.next_after(now, &z).unwrap()).iso(), "2028-02-29 00:00");
        assert_eq!(Cron::parse("@weekly").unwrap().text, "@weekly");
        assert!(Cron::parse("0 7 * * 7").is_ok());
        for (bad, says) in [
            ("0 9 * *", "5 fields"),
            ("61 9 * * *", "minute: 61 is out of range 0-59"),
            ("0 24 * * *", "hour: 24 is out of range"),
            ("0 9 * 13 *", "month: 13"),
            ("x 9 * * *", "not a number"),
            ("* 9 * * *", "every 1 minute"),
            ("*/5 * * * *", "every 5 minutes"),
            ("0 9 30 feb *", "never matches"),
            ("0 9 5-1 * *", "backwards"),
        ] {
            let e = Cron::parse(bad).unwrap_err();
            assert!(e.contains(says), "{bad}: {e}");
        }
        // every 15 minutes is allowed, also across the hour
        assert!(Cron::parse("*/15 * * * *").is_ok());
        assert!(Cron::parse("50,5 * * * *").is_ok());
        assert!(Cron::parse("55,5 * * * *").is_err());
    }
}

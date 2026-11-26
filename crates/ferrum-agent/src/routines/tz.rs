//! Local time without a time-zone crate: civil-date arithmetic and a POSIX TZ rule
//! (`EST5EDT,M3.2.0,M11.1.0`, `CET-1CEST,M3.5.0,M10.5.0/3`, `<+0530>-5:30`), which is what
//! the footer of every TZif v2+ file (`/etc/localtime`, `/usr/share/zoneinfo/*`) holds for
//! the current and future years and what Windows' `GetTimeZoneInformation` describes. A
//! routine's times are always in the FUTURE, so the current rule is the right one.
//!
//! Wall-clock times that do not exist (the hour skipped when DST starts) and times that
//! exist twice (the hour repeated when DST ends) are resolved by [`Zone::resolve`]:
//! a skipped time moves forward by the length of the gap (02:30 on a day the clocks jump
//! from 02:00 to 03:00 is 03:30), a repeated time is its FIRST occurrence.

/// Seconds since 1970-01-01 00:00:00 UTC.
pub type Unix = i64;

/// Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant's algorithm).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// The date of a day number (inverse of [`days_from_civil`]).
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// 0 = Sunday ... 6 = Saturday.
pub fn weekday(days: i64) -> u32 {
    (days + 4).rem_euclid(7) as u32
}

pub fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

pub fn month_days(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if is_leap(y) => 29,
        _ => 28,
    }
}

pub const DAY_NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
pub const MONTH_NAMES: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// A wall-clock time (no zone).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Civil {
    pub y: i64,
    pub m: u32,
    pub d: u32,
    pub hh: u32,
    pub mm: u32,
    pub ss: u32,
}

impl Civil {
    pub fn new(y: i64, m: u32, d: u32, hh: u32, mm: u32) -> Civil {
        Civil { y, m, d, hh, mm, ss: 0 }
    }
    pub fn days(&self) -> i64 {
        days_from_civil(self.y, self.m, self.d)
    }
    /// Seconds of this wall-clock time as if it were UTC.
    pub fn as_secs(&self) -> i64 {
        self.days() * 86400 + (self.hh * 3600 + self.mm * 60 + self.ss) as i64
    }
    pub fn from_secs(s: i64) -> Civil {
        let days = s.div_euclid(86400);
        let rem = s.rem_euclid(86400) as u32;
        let (y, m, d) = civil_from_days(days);
        Civil { y, m, d, hh: rem / 3600, mm: rem / 60 % 60, ss: rem % 60 }
    }
    pub fn weekday(&self) -> u32 {
        weekday(self.days())
    }
    /// "Thu 27 Nov 09:00".
    pub fn short(&self) -> String {
        format!("{} {} {} {:02}:{:02}", DAY_NAMES[self.weekday() as usize], self.d, MONTH_NAMES[(self.m - 1) as usize], self.hh, self.mm)
    }
    /// "Thu 27 Nov 2026 09:00".
    pub fn long(&self) -> String {
        format!("{} {} {} {} {:02}:{:02}", DAY_NAMES[self.weekday() as usize], self.d, MONTH_NAMES[(self.m - 1) as usize], self.y, self.hh, self.mm)
    }
    /// "2026-11-27 09:00".
    pub fn iso(&self) -> String {
        format!("{:04}-{:02}-{:02} {:02}:{:02}", self.y, self.m, self.d, self.hh, self.mm)
    }
    /// Parse "2026-11-27 09:00" (also with `T`).
    pub fn parse_iso(s: &str) -> Result<Civil, String> {
        let s = s.trim();
        let (date, time) = s.split_once([' ', 'T']).ok_or("Type a date and time like 2026-11-27 09:00")?;
        let mut dp = date.split('-');
        let (y, m, d) = (dp.next(), dp.next(), dp.next());
        let (Some(y), Some(m), Some(d), None) = (y, m, d, dp.next()) else { return Err("Type the date as YYYY-MM-DD".into()) };
        let y: i64 = y.parse().map_err(|_| "The year is not a number")?;
        let m: u32 = m.parse().map_err(|_| "The month is not a number")?;
        let d: u32 = d.parse().map_err(|_| "The day is not a number")?;
        if !(1..=12).contains(&m) || d == 0 || d > month_days(y, m) || !(1970..=9999).contains(&y) {
            return Err(format!("{date} is not a date"));
        }
        let (hh, mm) = parse_hhmm(time)?;
        Ok(Civil::new(y, m, d, hh, mm))
    }
}

/// "09:00" / "9:00" / "21:30".
pub fn parse_hhmm(s: &str) -> Result<(u32, u32), String> {
    let s = s.trim();
    let (h, m) = s.split_once(':').ok_or_else(|| format!("Type the time as HH:MM (24-hour), not `{s}`"))?;
    let h: u32 = h.trim().parse().map_err(|_| format!("`{s}` is not a time (HH:MM)"))?;
    let m: u32 = m.trim().parse().map_err(|_| format!("`{s}` is not a time (HH:MM)"))?;
    if h > 23 || m > 59 || s.split_once(':').is_some_and(|(_, mm)| mm.trim().len() != 2) {
        return Err(format!("`{s}` is not a time (00:00 to 23:59)"));
    }
    Ok((h, m))
}

/// When a DST rule switches: `Mm.w.d` (day `d` of week `w` (5 = last) of month `m`),
/// `Jn` (day 1..365, Feb 29 never counted), `n` (day 0..365).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    M { m: u32, w: u32, d: u32 },
    J(u32),
    N(u32),
}

impl Rule {
    /// Day number (since the epoch) of this rule in year `y`.
    fn day(&self, y: i64) -> i64 {
        match *self {
            Rule::M { m, w, d } => {
                let first = days_from_civil(y, m, 1);
                let wd = weekday(first);
                let mut day = 1 + (d + 7 - wd) % 7; // first weekday d of the month
                day += 7 * (w - 1);
                while day > month_days(y, m) {
                    day -= 7;
                }
                first + day as i64 - 1
            }
            Rule::J(n) => {
                let mut n = n as i64;
                if is_leap(y) && n >= 60 {
                    n += 1;
                }
                days_from_civil(y, 1, 1) + n - 1
            }
            Rule::N(n) => days_from_civil(y, 1, 1) + n as i64,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Dst {
    /// Seconds east of UTC while DST is in effect.
    off: i32,
    start: Rule,
    /// Seconds after local (standard) midnight.
    start_time: i32,
    end: Rule,
    /// Seconds after local (daylight) midnight.
    end_time: i32,
}

/// A time zone as a POSIX TZ rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Zone {
    /// The rule text it was made from (shown in diagnostics and tests).
    pub rule: String,
    /// Seconds east of UTC (standard time).
    std_off: i32,
    dst: Option<Dst>,
}

struct P<'a> {
    s: &'a [u8],
    i: usize,
}

impl P<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }
    fn name(&mut self) -> Result<(), String> {
        if self.peek() == Some(b'<') {
            while let Some(c) = self.peek() {
                self.i += 1;
                if c == b'>' {
                    return Ok(());
                }
            }
            return Err("unterminated <name>".into());
        }
        let st = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            self.i += 1;
        }
        if self.i - st < 3 { Err("a zone name needs 3 letters".into()) } else { Ok(()) }
    }
    fn num(&mut self) -> Result<i32, String> {
        let st = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        std::str::from_utf8(&self.s[st..self.i]).ok().and_then(|t| t.parse().ok()).ok_or_else(|| "a number was expected".to_string())
    }
    /// `[+-]hh[:mm[:ss]]` in seconds.
    fn hms(&mut self) -> Result<i32, String> {
        let neg = match self.peek() {
            Some(b'-') => {
                self.i += 1;
                true
            }
            Some(b'+') => {
                self.i += 1;
                false
            }
            _ => false,
        };
        let mut v = self.num()? * 3600;
        if self.peek() == Some(b':') {
            self.i += 1;
            v += self.num()? * 60;
            if self.peek() == Some(b':') {
                self.i += 1;
                v += self.num()?;
            }
        }
        Ok(if neg { -v } else { v })
    }
    fn rule(&mut self) -> Result<(Rule, i32), String> {
        let r = match self.peek() {
            Some(b'M') => {
                self.i += 1;
                let m = self.num()? as u32;
                self.eat(b'.')?;
                let w = self.num()? as u32;
                self.eat(b'.')?;
                let d = self.num()? as u32;
                if !(1..=12).contains(&m) || !(1..=5).contains(&w) || d > 6 {
                    return Err("bad M rule".into());
                }
                Rule::M { m, w, d }
            }
            Some(b'J') => {
                self.i += 1;
                Rule::J(self.num()? as u32)
            }
            _ => Rule::N(self.num()? as u32),
        };
        let t = if self.peek() == Some(b'/') {
            self.i += 1;
            self.hms()?
        } else {
            7200
        };
        Ok((r, t))
    }
    fn eat(&mut self, c: u8) -> Result<(), String> {
        if self.peek() == Some(c) {
            self.i += 1;
            Ok(())
        } else {
            Err(format!("`{}` expected", c as char))
        }
    }
}

impl Zone {
    pub fn utc() -> Zone {
        Zone { rule: "UTC0".into(), std_off: 0, dst: None }
    }

    /// Parse a POSIX TZ rule.
    pub fn posix(rule: &str) -> Result<Zone, String> {
        let mut p = P { s: rule.trim().as_bytes(), i: 0 };
        p.name()?;
        let std_off = -p.hms()?;
        let mut dst = None;
        if p.peek().is_some() && p.peek() != Some(b',') {
            p.name()?;
            let off = if p.peek().is_some_and(|c| c == b'+' || c == b'-' || c.is_ascii_digit()) { -p.hms()? } else { std_off + 3600 };
            // no rule: the US rule of POSIX's default
            let ((start, start_time), (end, end_time)) = if p.peek() == Some(b',') {
                p.i += 1;
                let s = p.rule()?;
                p.eat(b',')?;
                (s, p.rule()?)
            } else {
                ((Rule::M { m: 3, w: 2, d: 0 }, 7200), (Rule::M { m: 11, w: 1, d: 0 }, 7200))
            };
            dst = Some(Dst { off, start, start_time, end, end_time });
        }
        if p.i != p.s.len() {
            return Err(format!("unexpected text in the TZ rule `{rule}`"));
        }
        Ok(Zone { rule: rule.trim().into(), std_off, dst })
    }

    /// The POSIX rule in the footer of a TZif (v2+) file.
    pub fn from_tzif(data: &[u8]) -> Result<Zone, String> {
        if data.len() < 5 || &data[..4] != b"TZif" || data[4] < b'2' {
            return Err("not a TZif v2+ file".into());
        }
        let end = data.len().saturating_sub(1);
        if data.get(end) != Some(&b'\n') {
            return Err("no TZ rule in the file".into());
        }
        let start = data[..end].iter().rposition(|&c| c == b'\n').ok_or("no TZ rule in the file")? + 1;
        let rule = std::str::from_utf8(&data[start..end]).map_err(|_| "the TZ rule is not text")?;
        if rule.is_empty() {
            return Err("the file has no TZ rule".into());
        }
        Zone::posix(rule)
    }

    /// Seconds east of UTC at instant `t`.
    pub fn offset_at(&self, t: Unix) -> i32 {
        let Some(d) = &self.dst else { return self.std_off };
        let (y, _, _) = civil_from_days((t + self.std_off as i64).div_euclid(86400));
        let start = d.start.day(y) * 86400 + d.start_time as i64 - self.std_off as i64;
        let end = d.end.day(y) * 86400 + d.end_time as i64 - d.off as i64;
        let in_dst = if start < end { t >= start && t < end } else { t >= start || t < end };
        if in_dst { d.off } else { self.std_off }
    }

    pub fn to_local(&self, t: Unix) -> Civil {
        Civil::from_secs(t + self.offset_at(t) as i64)
    }

    /// Every instant whose local time is `c` (0: skipped by a DST change, 2: repeated).
    pub fn instants(&self, c: &Civil) -> Vec<Unix> {
        let local = c.as_secs();
        let mut offs = vec![self.std_off];
        if let Some(d) = &self.dst {
            offs.push(d.off);
        }
        let mut v: Vec<Unix> = offs.iter().map(|o| local - *o as i64).filter(|u| self.offset_at(*u) as i64 == local - u).collect();
        v.sort();
        v.dedup();
        v
    }

    /// The instant of wall-clock time `c`: the first one when it is repeated; when it is
    /// skipped, moved forward by the gap (the offset before the change applies).
    pub fn resolve(&self, c: &Civil) -> Unix {
        let v = self.instants(c);
        if let Some(u) = v.first() {
            return *u;
        }
        let local = c.as_secs();
        let lo = local - self.std_off.max(self.dst.as_ref().map_or(self.std_off, |d| d.off)) as i64;
        local - self.offset_at(lo - 1) as i64
    }

    /// The machine's local zone: `TZ` (a rule or a zone name), else `/etc/localtime`
    /// (Unix), else the system's zone (Windows); UTC when none can be read.
    pub fn local() -> Zone {
        match Zone::local_checked() {
            Ok(z) => z,
            Err(e) => {
                log::warn!("routines: the local time zone could not be read ({e}); using UTC");
                Zone::utc()
            }
        }
    }

    pub fn local_checked() -> Result<Zone, String> {
        if let Ok(tz) = std::env::var("TZ")
            && !tz.is_empty()
        {
            let name = tz.trim_start_matches(':');
            let file = if name.starts_with('/') { std::path::PathBuf::from(name) } else { std::path::Path::new("/usr/share/zoneinfo").join(name) };
            if !name.contains("..")
                && let Ok(data) = std::fs::read(&file)
            {
                return Zone::from_tzif(&data);
            }
            return Zone::posix(name);
        }
        if let Some(rule) = ferrum_platform::timezone::system_rule() {
            return Zone::posix(&rule);
        }
        let data = std::fs::read("/etc/localtime").map_err(|e| format!("/etc/localtime: {e}"))?;
        Zone::from_tzif(&data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(y: i64, m: u32, d: u32, hh: u32, mm: u32) -> Unix {
        Civil::new(y, m, d, hh, mm).as_secs()
    }

    #[test]
    fn civil_round_trip_and_weekdays() {
        for z in [-800_000i64, -1, 0, 1, 19_000, 20_418, 2_000_000] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m, d), z);
        }
        assert_eq!(weekday(days_from_civil(2026, 11, 26)), 4, "2026-11-26 is a Thursday");
        assert_eq!(Civil::new(2026, 11, 27, 9, 0).short(), "Fri 27 Nov 09:00");
    }

    #[test]
    fn posix_rules_and_dst_edges() {
        let ny = Zone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap();
        // 2026: DST from Sun 8 Mar 02:00 EST to Sun 1 Nov 02:00 EDT
        assert_eq!(ny.offset_at(utc(2026, 3, 8, 6, 59)), -5 * 3600);
        assert_eq!(ny.offset_at(utc(2026, 3, 8, 7, 0)), -4 * 3600);
        assert_eq!(ny.offset_at(utc(2026, 11, 1, 5, 59)), -4 * 3600);
        assert_eq!(ny.offset_at(utc(2026, 11, 1, 6, 0)), -5 * 3600);
        // skipped: 02:30 on 8 Mar is 03:30 EDT
        let c = Civil::new(2026, 3, 8, 2, 30);
        assert!(ny.instants(&c).is_empty());
        assert_eq!(ny.to_local(ny.resolve(&c)), Civil::new(2026, 3, 8, 3, 30));
        // repeated: 01:30 on 1 Nov exists twice; the first (EDT) is used
        let c = Civil::new(2026, 11, 1, 1, 30);
        assert_eq!(ny.instants(&c).len(), 2);
        assert_eq!(ny.resolve(&c), utc(2026, 11, 1, 5, 30));
        // southern hemisphere: DST across the new year
        let syd = Zone::posix("AEST-10AEDT,M10.1.0,M4.1.0/3").unwrap();
        assert_eq!(syd.offset_at(utc(2026, 1, 15, 0, 0)), 11 * 3600);
        assert_eq!(syd.offset_at(utc(2026, 6, 15, 0, 0)), 10 * 3600);
        // half-hour zone, no DST, and the <...> name form
        let ind = Zone::posix("<+0530>-5:30").unwrap();
        assert_eq!(ind.offset_at(0), 5 * 3600 + 1800);
        assert!(Zone::posix("garbage!").is_err());
    }

    #[test]
    fn tzif_footer() {
        let mut data = b"TZif2".to_vec();
        data.extend_from_slice(&[0; 40]);
        data.extend_from_slice(b"\nGMT0BST,M3.5.0/1,M10.5.0\n");
        let z = Zone::from_tzif(&data).unwrap();
        assert_eq!(z.rule, "GMT0BST,M3.5.0/1,M10.5.0");
        assert_eq!(z.offset_at(utc(2026, 7, 1, 12, 0)), 3600);
        // the machine's own file, when it has one
        if let Ok(d) = std::fs::read("/usr/share/zoneinfo/Europe/Berlin") {
            assert_eq!(Zone::from_tzif(&d).unwrap().rule, "CET-1CEST,M3.5.0,M10.5.0/3");
        }
    }
}

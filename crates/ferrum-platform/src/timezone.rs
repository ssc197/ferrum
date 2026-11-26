//! The system's time zone as a POSIX TZ rule, where the system does not keep it in a TZif
//! file (Windows: `GetTimeZoneInformation`). Unix reads `/etc/localtime` itself (the caller
//! does: `ferrum_agent::routines::tz`), so [`system_rule`] is `None` there.

/// One `SYSTEMTIME` transition of a Windows time zone: the month, the week of the month
/// (1-5, 5 = last), the weekday (0 = Sunday) and the local time it happens at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct WinDate {
    pub year: u16,
    pub month: u16,
    pub day_of_week: u16,
    pub week: u16,
    pub hour: u16,
    pub minute: u16,
}

/// `TIME_ZONE_INFORMATION` in plain numbers (minutes: UTC = local + bias).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct WinZone {
    pub bias: i32,
    pub standard_bias: i32,
    pub daylight_bias: i32,
    pub standard_date: WinDate,
    pub daylight_date: WinDate,
}

fn hm(minutes_west: i32) -> String {
    let sign = if minutes_west < 0 { "-" } else { "" };
    let m = minutes_west.abs();
    format!("{sign}{}:{:02}", m / 60, m % 60)
}

/// The POSIX rule of a Windows zone (pure; tested everywhere). A zone whose transitions
/// are given for one year only (`wYear != 0`) or without a month has no DST rule.
pub fn rule_of(z: &WinZone) -> String {
    let std = format!("<WST>{}", hm(z.bias + z.standard_bias));
    let (s, d) = (z.standard_date, z.daylight_date);
    if s.month == 0 || d.month == 0 || s.year != 0 || d.year != 0 {
        return std;
    }
    let when = |x: WinDate| format!("M{}.{}.{}/{}:{:02}", x.month, x.week.clamp(1, 5), x.day_of_week.min(6), x.hour, x.minute);
    format!("{std}<WDT>{},{},{}", hm(z.bias + z.daylight_bias), when(d), when(s))
}

/// The system's zone as a POSIX rule (Windows), `None` elsewhere.
pub fn system_rule() -> Option<String> {
    #[cfg(windows)]
    {
        windows_zone().map(|z| rule_of(&z))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(windows)]
fn windows_zone() -> Option<WinZone> {
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    // SAFETY: a plain out-parameter of the documented size.
    let mut tzi: TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
    let r = unsafe { GetTimeZoneInformation(&mut tzi) };
    if r == u32::MAX {
        return None;
    }
    let date = |s: &windows_sys::Win32::Foundation::SYSTEMTIME| WinDate { year: s.wYear, month: s.wMonth, day_of_week: s.wDayOfWeek, week: s.wDay, hour: s.wHour, minute: s.wMinute };
    Some(WinZone { bias: tzi.Bias, standard_bias: tzi.StandardBias, daylight_bias: tzi.DaylightBias, standard_date: date(&tzi.StandardDate), daylight_date: date(&tzi.DaylightDate) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_zones_become_posix_rules() {
        // W. Europe Standard Time: UTC+1, DST last Sunday of March 02:00 to last Sunday of October 03:00
        let z = WinZone {
            bias: -60,
            standard_bias: 0,
            daylight_bias: -60,
            standard_date: WinDate { year: 0, month: 10, day_of_week: 0, week: 5, hour: 3, minute: 0 },
            daylight_date: WinDate { year: 0, month: 3, day_of_week: 0, week: 5, hour: 2, minute: 0 },
        };
        assert_eq!(rule_of(&z), "<WST>-1:00<WDT>-2:00,M3.5.0/2:00,M10.5.0/3:00");
        // India: no DST
        let z = WinZone { bias: -330, ..Default::default() };
        assert_eq!(rule_of(&z), "<WST>-5:30");
        // Eastern
        let z = WinZone {
            bias: 300,
            daylight_bias: -60,
            standard_date: WinDate { month: 11, week: 1, hour: 2, ..Default::default() },
            daylight_date: WinDate { month: 3, week: 2, hour: 2, ..Default::default() },
            ..Default::default()
        };
        assert_eq!(rule_of(&z), "<WST>5:00<WDT>4:00,M3.2.0/2:00,M11.1.0/2:00");
    }
}

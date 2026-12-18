//! A key's budget (`Limits::per_day`): agents' calls counted per hour, summed over the last
//! 24 hours (a rolling window: no midnight and no time zone).
//!
//! * Only numbers: a key's name, an hour, how many calls were sent and how many more the user
//!   allowed on a card in that hour. Never a request, a path or a secret.
//! * The count a budget is judged on is kept inside `vault.bin` (`VaultFile::usage`), written
//!   under the vault's write lock after each counted call, so windows sharing a vault folder
//!   share it and a program that cannot open the vault cannot take a call off it or add room.
//! * `usage.json`, in the vault folder, holds the same numbers in the clear. It is written
//!   after each count and read before each check, and believed only where it counts MORE
//!   calls than the vault (a window of an older version counts only there); what it says the
//!   user allowed is never read. A missing or damaged file says nothing.
//! * The clock is the system's: a program that can set it back can move the window.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// The file, in the vault folder.
pub const USAGE_FILE: &str = "usage.json";
/// The window, in hours.
pub const HOURS: u64 = 24;
/// What one "Allow More" on a budget card adds, at most (the budget itself when it is smaller).
pub const MORE: u32 = 100;
/// The largest file read (a few hundred keys of 24 hours each are far below it).
const MAX_FILE: u64 = 1 << 20;

/// One hour of one key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hour {
    #[serde(default)]
    pub used: u32,
    /// Calls the user allowed past the budget on a card in this hour (they leave the window with it).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub extra: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Every key's hours (by hours since 1970, UTC).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub keys: BTreeMap<String, BTreeMap<u64, Hour>>,
}

/// The hour `t` is in.
pub fn hour_of(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() / 3600)
}

/// A key's count against its budget at an hour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spent {
    /// Calls sent in the last 24 hours.
    pub used: u32,
    /// The budget plus what the user allowed on cards in the last 24 hours.
    pub allowed: u32,
}

impl Spent {
    /// One more call fits.
    pub fn fits(&self) -> bool {
        self.used < self.allowed
    }
}

impl Usage {
    /// Hours older than the window go, and keys with none left.
    pub fn prune(&mut self, now: u64) {
        let first = now.saturating_sub(HOURS - 1);
        for hours in self.keys.values_mut() {
            hours.retain(|h, _| *h >= first && *h <= now);
        }
        self.keys.retain(|_, hours| !hours.is_empty());
    }

    fn sum(&self, key: &str, now: u64) -> (u32, u32) {
        let first = now.saturating_sub(HOURS - 1);
        self.keys.get(key).map_or((0, 0), |hours| {
            hours.range(first..=now).fold((0u32, 0u32), |(u, e), (_, h)| (u.saturating_add(h.used), e.saturating_add(h.extra)))
        })
    }

    /// Calls of `key` sent in the 24 hours up to `now`.
    pub fn used(&self, key: &str, now: u64) -> u32 {
        self.sum(key, now).0
    }

    /// `key` against `per_day` at `now`.
    pub fn spent(&self, key: &str, per_day: u32, now: u64) -> Spent {
        let (used, extra) = self.sum(key, now);
        Spent { used, allowed: per_day.saturating_add(extra) }
    }

    /// One call of `key` sent.
    pub fn count(&mut self, key: &str, now: u64) {
        let h = self.keys.entry(key.to_string()).or_default().entry(now).or_default();
        h.used = h.used.saturating_add(1);
    }

    /// The user allowed `n` more calls of `key` on a card.
    pub fn allow_more(&mut self, key: &str, n: u32, now: u64) {
        let h = self.keys.entry(key.to_string()).or_default().entry(now).or_default();
        h.extra = h.extra.saturating_add(n);
    }

    /// Every hour of `other` added to this count.
    pub fn add(&mut self, other: &Usage) {
        for (key, hours) in &other.keys {
            for (hour, o) in hours {
                let h = self.keys.entry(key.clone()).or_default().entry(*hour).or_default();
                h.used = h.used.saturating_add(o.used);
                h.extra = h.extra.saturating_add(o.extra);
            }
        }
    }
}

/// How many one "Allow More" adds for a budget of `per_day`.
pub fn more_for(per_day: u32) -> u32 {
    per_day.clamp(1, MORE)
}

/// `usage.json` of the vault folder `root`; empty when it is missing or cannot be read (logged).
pub fn load(root: &Path) -> Usage {
    use std::io::Read;
    let p = root.join(USAGE_FILE);
    let f = match ferrum_platform::private::open_private_read(&p) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Usage::default(),
        Err(e) => {
            log::warn!("vault: {USAGE_FILE} could not be read ({e}); counting from 0");
            return Usage::default();
        }
    };
    let mut b = Vec::new();
    if f.take(MAX_FILE + 1).read_to_end(&mut b).is_err() || b.len() as u64 > MAX_FILE {
        log::warn!("vault: {USAGE_FILE} could not be read; counting from 0");
        return Usage::default();
    }
    serde_json::from_slice(&b).unwrap_or_else(|e| {
        log::warn!("vault: {USAGE_FILE} is damaged ({e}); counting from 0");
        Usage::default()
    })
}

/// Write `usage.json` (pruned to `now`'s window).
pub fn save(root: &Path, u: &Usage, now: u64) -> std::io::Result<()> {
    let mut u = u.clone();
    u.prune(now);
    let mut b = serde_json::to_vec_pretty(&u).map_err(std::io::Error::other)?;
    b.push(b'\n');
    crate::vault_file::write_atomic(root, USAGE_FILE, &b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_is_the_last_24_hours() {
        let mut u = Usage::default();
        u.count("a", 100);
        u.count("a", 100);
        u.count("a", 110);
        assert_eq!(u.used("a", 110), 3);
        assert_eq!(u.used("a", 123), 3, "hour 100 is still the 24th hour");
        assert_eq!(u.used("a", 124), 1, "hour 100 has left the window");
        assert_eq!(u.used("a", 134), 0);
        assert_eq!(u.used("b", 110), 0);
    }

    #[test]
    fn allowed_more_counts_while_its_hour_is_in_the_window() {
        let mut u = Usage::default();
        for _ in 0..5 {
            u.count("a", 10);
        }
        assert!(!u.spent("a", 5, 10).fits());
        u.allow_more("a", 2, 10);
        assert_eq!(u.spent("a", 5, 10), Spent { used: 5, allowed: 7 });
        assert!(u.spent("a", 5, 10).fits());
        assert_eq!(u.spent("a", 5, 34), Spent { used: 0, allowed: 5 }, "both left the window together");
    }

    #[test]
    fn a_count_added_to_another_keeps_both() {
        let mut u = Usage::default();
        u.count("a", 10);
        let mut more = Usage::default();
        more.count("a", 10);
        more.count("a", 11);
        more.allow_more("b", 3, 11);
        u.add(&more);
        assert_eq!((u.used("a", 11), u.spent("b", 1, 11)), (3, Spent { used: 0, allowed: 4 }));
    }

    #[test]
    fn prune_drops_old_hours() {
        let mut u = Usage::default();
        u.count("a", 1);
        u.count("b", 50);
        u.prune(50);
        assert!(!u.keys.contains_key("a"));
        assert!(u.keys.contains_key("b"));
        assert_eq!(more_for(20), 20);
        assert_eq!(more_for(5000), MORE);
    }

    #[test]
    fn the_file_round_trips_and_a_damaged_one_counts_from_zero() {
        let d = tempfile::tempdir().unwrap();
        let mut u = Usage::default();
        u.count("a", 7);
        save(d.path(), &u, 7).unwrap();
        assert_eq!(load(d.path()), u);
        std::fs::write(d.path().join(USAGE_FILE), b"{not json").unwrap();
        assert_eq!(load(d.path()), Usage::default());
    }
}

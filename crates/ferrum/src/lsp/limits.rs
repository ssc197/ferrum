//! Resource limits of language servers from settings (`ferrum.languageServer.*` and the
//! per-language `ferrum.lsp.servers.<lang>.limits`), applied live to the manager.
//!
//! Every key here is security relevant (a workspace must not be able to lift a limit, turn
//! idle shutdown off, or set a limit so low that the editor's servers die on every start):
//! `trust::is_restricted_key` covers the `ferrum.languageServer.` prefix and `ferrum.lsp`, so
//! while the open folder is untrusted `Settings::workspace_layer` does not contain them and
//! only the user layer is read here (flat, nested and mixed spellings alike: [`layered`]
//! goes through `ferrum_workspace::settings::lookup`).

use ferrum_lsp::{CpuRunaway, ResourceLimits};
use ferrum_workspace::Settings;
use ferrum_workspace::settings::lookup;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

pub const MEMORY_LIMIT: &str = "ferrum.languageServer.memoryLimitMB";
pub const MEMORY_WARNING: &str = "ferrum.languageServer.memoryWarningMB";
pub const MAX_RESTARTS: &str = "ferrum.languageServer.maxMemoryRestarts";
pub const IDLE_MINUTES: &str = "ferrum.languageServer.idleShutdownMinutes";
pub const CPU_WARNING: &str = "ferrum.languageServer.cpuRunawayWarning";
pub const SERVERS: &str = "ferrum.lsp.servers";

const MIB: u64 = 1 << 20;

/// The settings this module reads, with their built-in defaults. `memoryLimitMB` and
/// `memoryWarningMB` are `null` here meaning "the library's value": NO hard limit (the
/// default policy is warn-only: a server is never killed for memory unless the user sets
/// `memoryLimitMB`), and a RAM-relative warning level `max(50% of RAM, 4 GiB)` capped at
/// 75% of RAM, at least 512 MiB. Written explicitly in settings.json, `null` / `false` / a
/// number <= 0 DISABLES the limit instead (see [`parse_mb`]); an absent key is the
/// default. An explicit `memoryLimitMB` kills only after `ferrum_lsp::HARD_SAMPLES`
/// consecutive samples spanning `ferrum_lsp::HARD_SPAN` above it.
pub fn default_settings() -> Value {
    json!({
        MEMORY_LIMIT: Value::Null,
        MEMORY_WARNING: Value::Null,
        MAX_RESTARTS: 3,
        IDLE_MINUTES: 5,
        CPU_WARNING: true,
    })
}

/// What the settings ask for, one layer-merged view. `None` = the key is absent (use the
/// default); `Some(Value::Null)` = written as `null`.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Raw {
    pub memory_limit: Option<Value>,
    pub memory_warning: Option<Value>,
    pub max_restarts: Option<Value>,
    pub idle_minutes: Option<Value>,
    pub cpu_warning: Option<Value>,
}

/// Value of the key path `key`: the workspace layer (already trust-restricted by
/// `Settings`) over the user layer; flat and nested spellings are the same key.
fn layered(settings: &Settings, key: &str) -> Option<Value> {
    lookup(settings.workspace_layer(), key).or_else(|| lookup(settings.user_layer(), key))
}

fn raw_from(get: impl Fn(&str) -> Option<Value>, prefix: &str) -> Raw {
    let k = |f: &str| get(&format!("{prefix}{f}"));
    Raw {
        memory_limit: k("memoryLimitMB"),
        memory_warning: k("memoryWarningMB"),
        max_restarts: k("maxMemoryRestarts"),
        idle_minutes: k("idleShutdownMinutes"),
        cpu_warning: k("cpuRunawayWarning"),
    }
}

/// `Some(Some(bytes))` = a limit, `Some(None)` = explicitly disabled (`null`, `false` or a
/// number <= 0), `None` = absent or not a usable value (the default applies).
fn parse_mb(v: &Option<Value>) -> Option<Option<u64>> {
    match v.as_ref()? {
        Value::Null | Value::Bool(false) => Some(None),
        Value::Number(n) => {
            let f = n.as_f64()?;
            if !f.is_finite() {
                return None;
            }
            if f <= 0.0 { Some(None) } else { Some(Some(((f * MIB as f64) as u64).max(MIB))) }
        }
        _ => None,
    }
}

/// `base` with the overrides in `raw` applied.
pub fn build(base: ResourceLimits, raw: &Raw) -> ResourceLimits {
    let mut l = base;
    match parse_mb(&raw.memory_limit) {
        Some(Some(hard)) => l = l.with_hard_rss(Some(hard)),
        Some(None) => l = l.with_hard_rss(None),
        None => {}
    }
    match parse_mb(&raw.memory_warning) {
        Some(Some(soft)) => l = l.with_soft_rss(Some(l.hard_rss.map_or(soft, |h| soft.min(h)))),
        Some(None) => l = l.with_soft_rss(None),
        None => {}
    }
    if let Some(Value::Number(n)) = &raw.max_restarts
        && let Some(f) = n.as_f64()
        && f >= 0.0
    {
        l = l.with_max_restarts_for_memory(f as u32, l.memory_restart_window);
    }
    match &raw.idle_minutes {
        Some(Value::Null) | Some(Value::Bool(false)) => l = l.with_idle_shutdown(None),
        Some(Value::Number(n)) => match n.as_f64() {
            Some(m) if m > 0.0 && m.is_finite() => l = l.with_idle_shutdown(Some(Duration::from_secs_f64((m * 60.0).min(1e9)))),
            Some(_) => l = l.with_idle_shutdown(None),
            None => {}
        },
        _ => {}
    }
    match raw.cpu_warning {
        Some(Value::Bool(false)) => l = l.with_cpu_runaway(None),
        Some(Value::Bool(true)) if l.cpu_runaway.is_none() => {
            l = l.with_cpu_runaway(Some(CpuRunaway { percent: 90, for_duration: Duration::from_secs(120) }));
        }
        _ => {}
    }
    l
}

/// The limits of every server: the default for all, plus per-language overrides keyed by
/// the language id as written in `ferrum.lsp.servers` (the caller maps it to the server's
/// primary language id).
#[derive(Debug, Clone, PartialEq)]
pub struct LimitSet {
    pub default: ResourceLimits,
    pub per_language: BTreeMap<String, ResourceLimits>,
}

/// Read the limits from `settings`. `base` is the library default (a parameter so tests and
/// machines with unusual RAM are explicit).
pub fn compute(settings: &Settings, base: ResourceLimits) -> LimitSet {
    let default = build(base, &raw_from(|k| layered(settings, k), "ferrum.languageServer."));
    let mut per_language = BTreeMap::new();
    // Languages named in either layer's `ferrum.lsp.servers`.
    let mut langs: Vec<String> = Vec::new();
    for layer in [settings.user_layer(), settings.workspace_layer()] {
        if let Some(Value::Object(m)) = lookup(layer, SERVERS) {
            for k in m.keys() {
                if !langs.contains(k) {
                    langs.push(k.clone());
                }
            }
        }
    }
    for lang in langs {
        let prefix = format!("{SERVERS}.{lang}.limits.");
        let raw = raw_from(|k| layered(settings, k), &prefix);
        if raw != Raw::default() {
            per_language.insert(lang, build(default, &raw));
        }
    }
    LimitSet { default, per_language }
}

/// The settings as an object, for dump-state / docs.
pub fn describe(l: &ResourceLimits) -> Value {
    let mb = |b: Option<u64>| b.map_or(Value::Null, |b| Value::from(b / MIB));
    let mut m = Map::new();
    m.insert("memoryLimitMB".into(), mb(l.hard_rss));
    m.insert("memoryWarningMB".into(), mb(l.soft_rss));
    m.insert("maxMemoryRestarts".into(), l.max_restarts_for_memory.into());
    m.insert("idleShutdownMinutes".into(), l.idle_shutdown.map_or(Value::Null, |d| Value::from(d.as_secs_f64() / 60.0)));
    m.insert("cpuRunawayWarning".into(), l.cpu_runaway.is_some().into());
    Value::Object(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> ResourceLimits {
        ResourceLimits::defaults_for(Some(16 << 30))
    }

    fn raw(f: impl Fn(&mut Raw)) -> Raw {
        let mut r = Raw::default();
        f(&mut r);
        r
    }

    #[test]
    fn absent_keys_keep_the_library_defaults() {
        assert_eq!(build(base(), &Raw::default()), base());
    }

    #[test]
    fn null_disables_the_limit_and_a_number_sets_it_with_a_derived_warning() {
        let l = build(base(), &raw(|r| r.memory_limit = Some(Value::Null)));
        assert_eq!((l.hard_rss, l.soft_rss), (None, None));
        let l = build(base(), &raw(|r| r.memory_limit = Some(json!(1000))));
        assert_eq!((l.hard_rss, l.soft_rss), (Some(1000 * MIB), Some(750 * MIB)));
        let l = build(base(), &raw(|r| {
            r.memory_limit = Some(json!(1000));
            r.memory_warning = Some(json!(2000));
        }));
        assert_eq!(l.soft_rss, Some(1000 * MIB), "the warning never exceeds the limit");
        let l = build(base(), &raw(|r| r.memory_warning = Some(Value::Null)));
        assert_eq!(l.soft_rss, None);
        assert_eq!(l.hard_rss, base().hard_rss);
        assert_eq!(l.hard_rss, None, "still warn-only (and now not even a warning)");
        // wrong types are ignored
        let l = build(base(), &raw(|r| r.memory_limit = Some(json!("lots"))));
        assert_eq!(l, base());
    }

    #[test]
    fn documented_defaults_match_the_applied_ones() {
        let d = default_settings();
        let applied = describe(&base());
        assert_eq!(d[MAX_RESTARTS], applied["maxMemoryRestarts"]);
        assert_eq!(d[IDLE_MINUTES].as_f64(), applied["idleShutdownMinutes"].as_f64());
        assert_eq!(d[CPU_WARNING], applied["cpuRunawayWarning"]);
        assert!(d[MEMORY_LIMIT].is_null() && d[MEMORY_WARNING].is_null(), "left to the library");
        assert_eq!(applied["memoryLimitMB"], Value::Null, "warn-only by default: no hard limit");
        assert_eq!(applied["memoryWarningMB"], 8192, "16 GiB machine: max(50%, 4 GiB) capped at 75%");
        assert_eq!(describe(&ResourceLimits::defaults_for(Some(4 << 30)))["memoryWarningMB"], 3072, "4 GiB: capped at 75% of RAM");
        assert_eq!(describe(&ResourceLimits::defaults_for(Some(6 << 30)))["memoryWarningMB"], 4096, "6 GiB: at least 4 GiB");
    }

    #[test]
    fn idle_restarts_and_cpu() {
        let l = build(base(), &raw(|r| r.idle_minutes = Some(json!(0))));
        assert_eq!(l.idle_shutdown, None);
        let l = build(base(), &raw(|r| r.idle_minutes = Some(json!(0.5))));
        assert_eq!(l.idle_shutdown, Some(Duration::from_secs(30)));
        let l = build(base(), &raw(|r| r.max_restarts = Some(json!(1))));
        assert_eq!(l.max_restarts_for_memory, 1);
        let l = build(base(), &raw(|r| r.cpu_warning = Some(json!(false))));
        assert_eq!(l.cpu_runaway, None);
        let l = build(l, &raw(|r| r.cpu_warning = Some(json!(true))));
        assert!(l.cpu_runaway.is_some());
    }

    // ---- trust: every spelling of every key, flat / nested / mixed

    const FIELDS: [(&str, i64); 5] = [
        ("memoryLimitMB", 1),
        ("memoryWarningMB", 1),
        ("maxMemoryRestarts", 0),
        ("idleShutdownMinutes", 0),
        ("cpuRunawayWarning", -1), // false
    ];

    /// Every spelling of the key path `segs` with value `v`, as a settings layer.
    fn spellings(segs: &[&str], v: &Value) -> Vec<Value> {
        let flat = json!({ segs.join("."): v });
        let mut nested = v.clone();
        for seg in segs.iter().rev() {
            nested = json!({ *seg: nested });
        }
        let (head, tail) = segs.split_at(segs.len() / 2);
        let mut mixed_tail = v.clone();
        for seg in tail.iter().rev() {
            mixed_tail = json!({ *seg: mixed_tail });
        }
        let mixed = json!({ head.join("."): mixed_tail });
        // the last segment flat inside the second-to-last object
        let last = json!({ segs[..segs.len() - 1].join("."): { segs[segs.len() - 1]: v } });
        vec![flat, nested, mixed, last]
    }

    fn settings(user: &Value, ws: &Value, restricted: bool) -> (tempfile::TempDir, Settings) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("proj");
        std::fs::create_dir_all(root.join(".vscode")).unwrap();
        std::fs::write(root.join(".vscode/settings.json"), ws.to_string()).unwrap();
        let up = dir.path().join("user.json");
        std::fs::write(&up, user.to_string()).unwrap();
        let mut s = Settings::load(up, Some(&root));
        if restricted {
            s.set_workspace_restriction(Some(crate::trust::is_restricted_key));
        }
        (dir, s)
    }

    #[test]
    fn untrusted_workspace_values_are_ignored_in_every_spelling() {
        let user = json!({
            "ferrum.languageServer.memoryLimitMB": 900,
            "ferrum.languageServer.memoryWarningMB": 700,
            "ferrum.languageServer.maxMemoryRestarts": 5,
            "ferrum.languageServer.idleShutdownMinutes": 7,
            "ferrum.lsp.servers": { "rust": { "limits": { "memoryLimitMB": 800 } } },
        });
        let (_d, user_only) = settings(&user, &json!({}), true);
        let want = compute(&user_only, base());
        assert_eq!(want.default.hard_rss, Some(900 * MIB), "the user layer is read");
        assert_eq!(want.per_language["rust"].hard_rss, Some(800 * MIB));
        let mut checked = 0;
        for (field, hostile) in FIELDS {
            let v = if hostile < 0 { json!(false) } else { json!(hostile) };
            let mut paths: Vec<Vec<&str>> = vec![vec!["ferrum", "languageServer", field]];
            paths.push(vec!["ferrum", "lsp", "servers", "rust", "limits", field]);
            for segs in paths {
                for layer in spellings(&segs, &v) {
                    let (_d, untrusted) = settings(&user, &layer, true);
                    assert_eq!(compute(&untrusted, base()), want, "untrusted: {layer}");
                    // The same layer IS honoured once the folder is trusted (the test has teeth).
                    let (_d, trusted) = settings(&user, &layer, false);
                    assert_ne!(compute(&trusted, base()), want, "trusted: {layer}");
                    checked += 1;
                }
            }
        }
        assert_eq!(checked, 40);
        // null (disable) in the workspace is just as ignored
        for layer in spellings(&["ferrum", "languageServer", "memoryLimitMB"], &Value::Null) {
            let (_d, untrusted) = settings(&user, &layer, true);
            assert_eq!(compute(&untrusted, base()), want, "{layer}");
        }
    }

    #[test]
    fn the_restricted_set_covers_the_new_keys() {
        for k in [MEMORY_LIMIT, MEMORY_WARNING, MAX_RESTARTS, IDLE_MINUTES, CPU_WARNING, "ferrum.languageServer", "ferrum.lsp.servers.rust.limits.memoryLimitMB"] {
            assert!(crate::trust::is_restricted_key(k), "{k}");
        }
    }
}

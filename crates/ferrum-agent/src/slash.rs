//! Slash commands in the chat: what the chat's agent reports
//! (Claude Code's `initialize` commands and skills, Codex's skills, an ACP agent's
//! `available_commands_update`), the commands Ferrum implements through the bridges' own
//! protocol (`/usage`, `/status`, `/model`, Codex's `/compact` and `/review`), the cards
//! Ferrum's commands show, and the rules for agent text (names and descriptions are
//! untrusted: sanitised, display only).
//!
//! How each one runs:
//! * an agent command goes to the agent as the prompt text `/<name> <args>` (Claude Code
//!   runs its own commands and skills from a prompt in stream-JSON mode, checked live with
//!   2.1.333; an ACP agent's commands are prompt text by the spec; a Codex skill is turned
//!   into Codex's `skill` input by the bridge);
//! * a [`Run::Card`] command is the extension request [`COMMAND_METHOD`] to the bridge,
//!   answered with a [`Card`] (never a prompt, nothing is sent to the model);
//! * a [`Run::Prompt`] command (Codex `/compact`, `/review`) is a prompt turn the Codex
//!   bridge sends as `thread/compact/start` / `review/start` (the turn runs with every
//!   permission rule of a normal turn);
//! * [`Run::Picker`] (`/model`) is the chat's own model picker (`session/set_config_option`).

use crate::bridge::BridgeKind;
use serde_json::{Value, json};

/// The extension request for a [`Run::Card`] command: `{sessionId, command}` -> a [`Card`]
/// as JSON. Answered by Ferrum's Claude Code and Codex bridges only.
pub const COMMAND_METHOD: &str = "_ferrum/command";

/// How a Ferrum command runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Run {
    /// Answered by the bridge ([`COMMAND_METHOD`]), shown as a card in the chat.
    Card,
    /// A prompt turn the bridge translates (Codex `thread/compact/start`, `review/start`).
    Prompt,
    /// The chat's own picker (`/model`).
    Picker,
}

/// A command Ferrum implements for an agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FerrumCommand {
    pub name: &'static str,
    pub description: &'static str,
    pub hint: &'static str,
    pub run: Run,
}

const USAGE: FerrumCommand = FerrumCommand { name: "usage", description: "Plan usage and rate limits", hint: "", run: Run::Card };
const STATUS: FerrumCommand = FerrumCommand { name: "status", description: "Version, session, model and mode", hint: "", run: Run::Card };
const MODEL: FerrumCommand = FerrumCommand { name: "model", description: "Choose the model for this chat", hint: "[model]", run: Run::Picker };

const CLAUDE: [FerrumCommand; 3] = [USAGE, STATUS, MODEL];
const CODEX: [FerrumCommand; 4] = [
    USAGE,
    STATUS,
    FerrumCommand { name: "compact", description: "Summarise the conversation to free context", hint: "", run: Run::Prompt },
    FerrumCommand { name: "review", description: "Review the uncommitted changes", hint: "[instructions]", run: Run::Prompt },
];

/// The commands Ferrum implements for an agent of this bridge (none for other agents).
pub fn ferrum_commands(kind: Option<BridgeKind>) -> &'static [FerrumCommand] {
    match kind {
        Some(BridgeKind::Claude) => &CLAUDE,
        Some(BridgeKind::Codex) => &CODEX,
        None => &[],
    }
}

/// Commands an agent reports that do not work in Ferrum's chat, or that Ferrum does
/// itself: not listed. Claude Code 2.1.333 in stream-JSON mode (checked live): `/focus`
/// answers "isn't available here yet", `/fast` "not available in the Agent SDK"; `/color`
/// colours the terminal's prompt bar (nothing in Ferrum); `/clear` starts another session
/// behind the chat (Ferrum's New Chat does that); `/config` sets terminal settings and
/// the permission mode (the mode picker does that; the bridge refuses
/// `/config permissionMode`); `extra-usage` is a renamed stub; names
/// starting with `__` and `workflow-launch-exec` are internal.
pub fn hidden(kind: Option<BridgeKind>, name: &str) -> bool {
    if name.starts_with("__") {
        return true;
    }
    match kind {
        Some(BridgeKind::Claude) => matches!(name, "focus" | "fast" | "color" | "clear" | "config" | "extra-usage" | "workflow-launch-exec"),
        _ => false,
    }
}

/// A command name from an agent or a file: letters, digits, `-`, `_`, `.`, `:` only (a
/// plugin's `ns:name`), 1-80 characters, not starting with `-` or `.`. Anything else is
/// not listed (and never sent).
pub fn sanitize_name(s: &str) -> Option<String> {
    let ok = !s.is_empty()
        && s.chars().count() <= 80
        && !s.starts_with(['-', '.', ':'])
        && s.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'));
    ok.then(|| s.to_string())
}

/// A description from an agent or a file: one line, hidden characters made visible, at most
/// `max` characters (an ellipsis when cut). Display only.
pub fn sanitize_text(s: &str, max: usize) -> String {
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let shown = crate::policy::reveal(&one);
    if shown.chars().count() <= max {
        return shown;
    }
    let mut t: String = shown.chars().take(max.saturating_sub(1)).collect();
    t.push('\u{2026}');
    t
}

/// `/name rest` -> (name, rest trimmed). `None`: not a slash command (no name right after
/// the `/`, or a name with characters a command cannot have).
pub fn parse(text: &str) -> Option<(String, String)> {
    let t = text.trim_start();
    let rest = t.strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let name = sanitize_name(&rest[..end])?;
    Some((name, rest[end..].trim().to_string()))
}

// ---------------------------------------------------------------- cards

/// One row of a card: a label, a value, and a share in percent (drawn as a bar).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub label: String,
    pub value: String,
    pub pct: Option<u8>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Section {
    pub title: String,
    pub rows: Vec<Row>,
}

/// What a [`Run::Card`] command shows in the chat.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Card {
    pub title: String,
    pub sections: Vec<Section>,
    /// A line under the card (where the numbers come from, what is not available).
    pub note: String,
}

const MAX_SECTIONS: usize = 12;
const MAX_ROWS: usize = 40;

impl Card {
    pub fn to_json(&self) -> Value {
        json!({
            "title": self.title,
            "sections": self.sections.iter().map(|s| json!({
                "title": s.title,
                "rows": s.rows.iter().map(|r| json!({ "label": r.label, "value": r.value, "pct": r.pct })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "note": self.note,
        })
    }

    /// Lenient and bounded: every text is sanitised (it can carry agent text).
    pub fn from_json(v: &Value) -> Card {
        let s = |v: &Value, k: &str, max: usize| sanitize_text(v.get(k).and_then(Value::as_str).unwrap_or(""), max);
        let arr = |v: &Value, k: &str, max: usize| v.get(k).and_then(Value::as_array).map(|a| a.iter().take(max).cloned().collect::<Vec<_>>()).unwrap_or_default();
        Card {
            title: s(v, "title", 120),
            sections: arr(v, "sections", MAX_SECTIONS)
                .iter()
                .map(|sec| Section {
                    title: s(sec, "title", 120),
                    rows: arr(sec, "rows", MAX_ROWS)
                        .iter()
                        .map(|r| Row { label: s(r, "label", 80), value: s(r, "value", 300), pct: r.get("pct").and_then(Value::as_u64).map(|p| p.min(100) as u8) })
                        .collect(),
                })
                .collect(),
            note: s(v, "note", 400),
        }
    }

    fn section(&mut self, title: &str) -> &mut Section {
        self.sections.push(Section { title: title.into(), rows: Vec::new() });
        self.sections.last_mut().expect("pushed")
    }
}

impl Section {
    fn row(&mut self, label: &str, value: impl Into<String>) {
        self.rows.push(Row { label: sanitize_text(label, 80), value: sanitize_text(&value.into(), 300), pct: None });
    }
    fn meter(&mut self, label: &str, pct: f64, resets: Option<String>) {
        let p = pct.clamp(0.0, 100.0);
        let value = match resets {
            Some(r) => format!("{p:.0}% used \u{b7} resets {r}"),
            None => format!("{p:.0}% used"),
        };
        self.rows.push(Row { label: sanitize_text(label, 80), value: sanitize_text(&value, 300), pct: Some(p.round() as u8) });
    }
}

/// Days since 1970-01-01 -> (year, month, day) (proleptic Gregorian; H. Hinnant's
/// `civil_from_days`).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Unix seconds -> `2026-12-01 10:29 UTC`.
pub fn utc(secs: i64) -> String {
    let (y, m, d) = civil(secs.div_euclid(86_400));
    let s = secs.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} UTC", s / 3600, (s % 3600) / 60)
}

/// An ISO 8601 time as Claude Code sends it (`2026-12-01T10:29:59.99+00:00`) ->
/// `2026-12-01 10:29 UTC` when it is UTC; otherwise the text as sent (sanitised).
fn iso(s: &str) -> String {
    let b = s.as_bytes();
    let utc_suffix = s.ends_with("+00:00") || s.ends_with('Z');
    if b.len() >= 16 && b[4] == b'-' && b[7] == b'-' && b[10] == b'T' && b[13] == b':' && utc_suffix {
        return format!("{} {} UTC", &s[..10], &s[11..16]);
    }
    sanitize_text(s, 40)
}

fn num(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(Value::as_f64)
}

fn text<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// Claude Code's `get_usage` answer (control request, CLI 2.1.333; shape from its own
/// schema: `session {total_cost_usd, ...}`, `subscription_type`, `rate_limits_available`,
/// `rate_limits {five_hour, seven_day, seven_day_opus, seven_day_sonnet: {utilization,
/// resets_at}, model_scoped [{display_name, utilization, resets_at}], extra_usage}`).
pub fn claude_usage_card(r: &Value) -> Card {
    let mut c = Card { title: "Usage \u{2014} Claude Code".into(), ..Default::default() };
    let plan = text(r, "subscription_type").map(|p| {
        let mut ch = p.chars();
        ch.next().map(|f| f.to_uppercase().collect::<String>() + ch.as_str()).unwrap_or_default()
    });
    let limits = r.get("rate_limits").filter(|v| v.is_object());
    {
        let s = c.section("Plan");
        s.row("Plan", plan.clone().unwrap_or_else(|| "none (API key or another provider)".into()));
        if let Some(l) = limits {
            for (k, label) in [("five_hour", "Current session (5 hours)"), ("seven_day", "Current week (all models)"), ("seven_day_opus", "Current week (Opus)"), ("seven_day_sonnet", "Current week (Sonnet)")] {
                if let Some(w) = l.get(k).filter(|w| w.is_object())
                    && let Some(u) = num(w, "utilization")
                {
                    s.meter(label, u, text(w, "resets_at").map(iso));
                }
            }
            for m in l.get("model_scoped").and_then(Value::as_array).map(|a| &a[..a.len().min(8)]).unwrap_or(&[]) {
                if let Some(u) = num(m, "utilization") {
                    let name = sanitize_text(text(m, "display_name").unwrap_or("model"), 40);
                    s.meter(&format!("Current week ({name})"), u, text(m, "resets_at").map(iso));
                }
            }
            if let Some(x) = l.get("extra_usage").filter(|v| v.is_object()) {
                let on = x.get("is_enabled").and_then(Value::as_bool) == Some(true);
                let used = num(x, "used_credits");
                let limit = num(x, "monthly_limit");
                let v = match (on, used, limit) {
                    (false, _, _) => "off".to_string(),
                    (true, Some(u), Some(l)) => format!("{u:.2} of {l:.2} this month"),
                    (true, Some(u), None) => format!("{u:.2} used this month"),
                    (true, None, _) => "on".to_string(),
                };
                s.row("Extra usage", v);
            }
        }
    }
    if let Some(sess) = r.get("session").filter(|v| v.is_object()) {
        let s = c.section("This chat");
        if let Some(cost) = num(sess, "total_cost_usd") {
            s.row("Cost (estimated)", format!("${cost:.4}"));
        }
        if let Some(ms) = num(sess, "total_api_duration_ms") {
            s.row("API time", format!("{:.0} s", ms / 1000.0));
        }
        let added = num(sess, "total_lines_added").unwrap_or(0.0);
        let removed = num(sess, "total_lines_removed").unwrap_or(0.0);
        s.row("Code changes", format!("{added:.0} lines added, {removed:.0} removed"));
    }
    c.note = if limits.is_some() {
        "From Claude Code (`get_usage`, the data of its /usage).".into()
    } else if r.get("rate_limits_available").and_then(Value::as_bool) == Some(false) {
        "Plan limits do not apply to this sign-in (API key, Bedrock, Vertex), or Claude Code could not read them.".into()
    } else {
        "Claude Code did not report plan limits.".into()
    };
    c
}

/// Rows of Claude Code's `get_status` answer that name the account: never shown or kept
/// (the bridge never reads `account`).
const ACCOUNT_ROWS: [&str; 4] = ["email", "organization", "peer address", "account"];

/// Claude Code's `get_status` answer (`sections [{title, rows [{label?, value}]}]`), the
/// account rows left out, plus what the bridge knows itself.
pub fn claude_status_card(r: &Value, facts: &[(&str, String)]) -> Card {
    let mut c = Card { title: "Status \u{2014} Claude Code".into(), ..Default::default() };
    {
        let s = c.section("Ferrum");
        for (k, v) in facts {
            s.row(k, v.clone());
        }
    }
    for sec in r.get("sections").and_then(Value::as_array).map(|a| &a[..a.len().min(MAX_SECTIONS)]).unwrap_or(&[]) {
        let title = sanitize_text(text(sec, "title").unwrap_or(""), 80);
        let rows: Vec<&Value> = sec
            .get("rows")
            .and_then(Value::as_array)
            .map(|a| a.iter().take(MAX_ROWS).filter(|row| !text(row, "label").is_some_and(|l| ACCOUNT_ROWS.contains(&l.to_lowercase().as_str()))).collect())
            .unwrap_or_default();
        if rows.is_empty() {
            continue;
        }
        let s = c.section(&title);
        for row in rows {
            s.row(text(row, "label").unwrap_or(""), text(row, "value").unwrap_or("").to_string());
        }
    }
    c.note = "From Claude Code (`get_status`, the rows of its /status); the account's e-mail and organization are left out.".into();
    c
}

/// Codex's `account/rateLimits/read` answer (codex-cli 0.145.0 schema
/// `GetAccountRateLimitsResponse`: `rateLimits` / `rateLimitsByLimitId` of
/// `{limitId, limitName, planType, primary, secondary: {usedPercent, windowDurationMins,
/// resetsAt}, credits {hasCredits, unlimited, balance}}`).
pub fn codex_usage_card(r: &Value) -> Card {
    let mut c = Card { title: "Usage \u{2014} Codex".into(), ..Default::default() };
    let mut buckets: Vec<&Value> = r.get("rateLimitsByLimitId").and_then(Value::as_object).map(|m| m.values().take(8).collect()).unwrap_or_default();
    if buckets.is_empty()
        && let Some(b) = r.get("rateLimits").filter(|v| v.is_object())
    {
        buckets.push(b);
    }
    let window = |mins: Option<f64>| match mins {
        Some(m) if m >= 1440.0 && (m / 1440.0).fract() == 0.0 => format!("{:.0}-day window", m / 1440.0),
        Some(m) if m >= 60.0 && (m / 60.0).fract() == 0.0 => format!("{:.0}-hour window", m / 60.0),
        Some(m) => format!("{m:.0}-minute window"),
        None => "window".into(),
    };
    for b in buckets {
        let name = text(b, "limitName").or_else(|| text(b, "limitId")).unwrap_or("Codex");
        let s = c.section(&format!("Limits ({})", sanitize_text(name, 40)));
        if let Some(p) = text(b, "planType") {
            s.row("Plan", p.to_string());
        }
        for (k, which) in [("primary", "Primary"), ("secondary", "Secondary")] {
            if let Some(w) = b.get(k).filter(|w| w.is_object())
                && let Some(u) = num(w, "usedPercent")
            {
                let resets = w.get("resetsAt").and_then(Value::as_i64).map(utc);
                s.meter(&format!("{which} ({})", window(num(w, "windowDurationMins"))), u, resets);
            }
        }
        if let Some(cr) = b.get("credits").filter(|v| v.is_object()) {
            let v = if cr.get("unlimited").and_then(Value::as_bool) == Some(true) {
                "unlimited".to_string()
            } else if cr.get("hasCredits").and_then(Value::as_bool) == Some(true) {
                text(cr, "balance").map(|b| format!("balance {b}")).unwrap_or_else(|| "yes".into())
            } else {
                "none".to_string()
            };
            s.row("Credits", v);
        }
        if let Some(t) = text(b, "rateLimitReachedType") {
            s.row("Limit reached", t.to_string());
        }
    }
    if let Some(n) = r.pointer("/rateLimitResetCredits/availableCount").and_then(Value::as_u64) {
        c.section("Resets").row("Free resets available", n.to_string());
    }
    c.note = if c.sections.is_empty() { "Codex reported no rate limits for this sign-in.".into() } else { "From Codex (`account/rateLimits/read`).".into() };
    c
}

/// Codex's status: what the bridge knows (no account text).
pub fn codex_status_card(facts: &[(&str, String)]) -> Card {
    let mut c = Card { title: "Status \u{2014} Codex".into(), ..Default::default() };
    let s = c.section("Session");
    for (k, v) in facts {
        s.row(k, v.clone());
    }
    c.note = "From Ferrum's Codex bridge (`codex app-server`).".into();
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_sanitised_and_hostile_ones_dropped() {
        assert_eq!(sanitize_name("myplugin:brainstorming").as_deref(), Some("myplugin:brainstorming"));
        assert_eq!(sanitize_name("code-review").as_deref(), Some("code-review"));
        for bad in ["", "-rf", "a b", "x\u{202e}y", "a/b", "a\nb", "\u{200b}", "rm;ls", "$(x)", &"a".repeat(81)] {
            assert_eq!(sanitize_name(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn descriptions_are_one_line_revealed_and_capped() {
        assert_eq!(sanitize_text("a\n\nb\tc", 50), "a b c");
        assert!(sanitize_text("x\u{202e}evil", 50).contains("\\u{202e}"));
        let long = sanitize_text(&"y".repeat(500), 20);
        assert_eq!(long.chars().count(), 20);
        assert!(long.ends_with('\u{2026}'));
    }

    #[test]
    fn parse_splits_the_name_and_the_rest() {
        assert_eq!(parse("/review  fix the parser "), Some(("review".into(), "fix the parser".into())));
        assert_eq!(parse("/usage"), Some(("usage".into(), String::new())));
        assert_eq!(parse("/ usage"), None);
        assert_eq!(parse("hello /usage"), None);
        assert_eq!(parse("/a$b"), None);
    }

    #[test]
    fn each_bridge_has_its_ferrum_commands() {
        let names = |k| ferrum_commands(k).iter().map(|c| c.name).collect::<Vec<_>>();
        assert_eq!(names(Some(BridgeKind::Claude)), ["usage", "status", "model"]);
        assert_eq!(names(Some(BridgeKind::Codex)), ["usage", "status", "compact", "review"]);
        assert!(names(None).is_empty());
        assert!(hidden(Some(BridgeKind::Claude), "focus") && hidden(None, "__x") && !hidden(Some(BridgeKind::Claude), "compact"));
    }

    #[test]
    fn utc_dates() {
        assert_eq!(utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(utc(1_798_014_361), "2026-12-23 08:26 UTC");
        assert_eq!(iso("2026-12-01T10:29:59.993490+00:00"), "2026-12-01 10:29 UTC");
    }

    #[test]
    fn claude_usage_card_from_the_live_shape() {
        let r = json!({"session": {"total_cost_usd": 0.0123, "total_api_duration_ms": 4000, "total_duration_ms": 9000, "total_lines_added": 3, "total_lines_removed": 1, "model_usage": {}},
            "subscription_type": "team", "rate_limits_available": true,
            "rate_limits": {"five_hour": {"utilization": 12, "resets_at": "2026-12-01T10:29:59.993490+00:00"}, "seven_day": {"utilization": 68, "resets_at": "2026-12-01T22:59:59.99+00:00"},
                "seven_day_opus": null, "extra_usage": {"is_enabled": false}, "model_scoped": [{"display_name": "Fable", "utilization": 11, "resets_at": null}]}});
        let c = claude_usage_card(&r);
        let j = c.to_json().to_string();
        assert!(j.contains("Team") && j.contains("12% used") && j.contains("2026-12-01 10:29 UTC") && j.contains("68% used") && j.contains("Fable") && j.contains("$0.0123"), "{j}");
        assert_eq!(c.sections[0].rows.iter().filter(|r| r.pct.is_some()).count(), 3);
        assert_eq!(Card::from_json(&c.to_json()), c);
        let none = claude_usage_card(&json!({"subscription_type": null, "rate_limits_available": false, "rate_limits": null}));
        assert!(none.note.contains("do not apply"), "{}", none.note);
    }

    #[test]
    fn claude_status_card_leaves_the_account_out() {
        let r = json!({"sections": [{"title": "Session", "rows": [{"label": "Version", "value": "2.1.333"}, {"label": "Email", "value": "me@example.com"}, {"label": "Organization", "value": "Org"}]}]});
        let j = claude_status_card(&r, &[("Mode", "Manual".into())]).to_json().to_string();
        assert!(j.contains("2.1.333") && j.contains("Manual"), "{j}");
        assert!(!j.contains("example.com") && !j.contains("\"Org\""), "{j}");
    }

    #[test]
    fn codex_usage_card_from_the_live_shape() {
        let r = json!({"rateLimits": {"limitId": "codex", "primary": {"usedPercent": 7, "windowDurationMins": 300, "resetsAt": 1798014361}, "secondary": {"usedPercent": 40, "windowDurationMins": 10080, "resetsAt": null},
            "credits": {"hasCredits": false, "unlimited": false, "balance": null}, "planType": "plus"}, "rateLimitsByLimitId": null, "rateLimitResetCredits": {"availableCount": 1}});
        let j = codex_usage_card(&r).to_json().to_string();
        assert!(j.contains("plus") && j.contains("5-hour window") && j.contains("7% used") && j.contains("7-day window") && j.contains("40% used") && j.contains("2026-12-23"), "{j}");
        assert!(codex_usage_card(&json!({})).note.contains("no rate limits"));
    }

    #[test]
    fn card_text_from_json_is_sanitised_and_bounded() {
        let rows: Vec<Value> = (0..100).map(|i| json!({"label": format!("l{i}\u{202e}"), "value": "v\nw", "pct": 400})).collect();
        let c = Card::from_json(&json!({"title": "t", "sections": [{"title": "s", "rows": rows}]}));
        assert_eq!(c.sections[0].rows.len(), MAX_ROWS);
        assert_eq!(c.sections[0].rows[0].pct, Some(100));
        assert!(c.sections[0].rows[0].label.contains("\\u{202e}") && c.sections[0].rows[0].value == "v w");
    }
}

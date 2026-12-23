//! The Vault section's rows (templates, projects, environments) and the selection;
//! dumped as `/vault/tree`. Rows are built from the service's snapshot and cached:
//! nothing is rebuilt unless an input changed. No row holds a secret value.

use crate::workbench::Workbench;
use ferrum_vault::filter::Filter;
use ferrum_vault::model::Instance;
use ferrum_vault::service::Snapshot;
use ferrum_gfx::Rect;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CKind {
    Banner,
    Link,
    /// The status row (how the vault unlocks): plain text, no link, no accent.
    Status,
    Progress,
    Template,
    /// A single connection (`model::is_single`): its template and its one instance as ONE row.
    Key,
    Project,
    Environment,
    Detail,
    Empty,
    /// The card of the selected key (`vault/card.rs`): its question, a sentence, a switch.
    CardTitle,
    CardText,
    Choice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CState {
    None,
    Ok,
    Failed,
    Protected,
    NoKeys,
    /// The Protection row of a locked vault: the lock glyph before its text.
    Locked,
}

/// One row of the section.
#[derive(Clone, Debug, PartialEq)]
pub struct CRow {
    pub kind: CKind,
    /// `t:<template>`, `p:<template>/<project>`, `i:<reference>` (an environment row: the
    /// instance `<template>[/<project>]/<env>`).
    pub key: String,
    pub indent: u8,
    pub label: String,
    pub text: String,
    pub state: CState,
    pub count: Option<(u32, u32)>,
    pub expanded: Option<bool>,
    pub on: Option<bool>,
    pub command: Option<(&'static str, Value)>,
    /// What a sentence wider than one row paints in this one (see [`wrapped`]).
    pub part: Option<String>,
}

impl CRow {
    pub(super) fn new(kind: CKind, key: String, indent: u8, label: String) -> CRow {
        CRow {
            kind,
            key,
            indent,
            label,
            text: String::new(),
            state: CState::None,
            count: None,
            expanded: None,
            on: None,
            command: None,
            part: None,
        }
    }

    /// A later row of a wrapped sentence: its words are the first row's.
    pub fn continuation(&self) -> bool {
        self.part.is_some() && self.text.is_empty()
    }
}

/// `row`'s sentence over as many rows as it takes at `chars` characters: a row is one line.
/// The first keeps the whole sentence as its `text` and paints its first piece; the others
/// only paint theirs.
pub(super) fn wrapped(row: CRow, chars: usize) -> Vec<CRow> {
    let mut pieces = super::form_view::wrap(&row.text, chars.max(8)).into_iter();
    if pieces.len() <= 1 {
        return vec![row];
    }
    let mut first = row.clone();
    first.part = pieces.next();
    let rest: Vec<CRow> = pieces.enumerate().map(|(n, p)| CRow { key: format!("{}+{n}", row.key), text: String::new(), part: Some(p), ..row.clone() }).collect();
    std::iter::once(first).chain(rest).collect()
}

/// What other files add around the tree: the vault banner rows, the progress row, the lines
/// under the selected row.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Extra {
    pub banner: Vec<CRow>,
    pub progress: Option<CRow>,
    pub details: Vec<String>,
    /// The selected key's card, above its details.
    pub card: Vec<CRow>,
    /// Characters of a sentence's row at the view's width.
    pub chars: usize,
}

pub struct TreeInput<'a> {
    pub snap: &'a Snapshot,
    pub filter: &'a Filter,
    pub folder: Option<&'a str>,
    pub now_secs: u64,
    pub extra: &'a Extra,
}

/// Everything a build depends on.
#[derive(PartialEq)]
struct BuildKey {
    rev: u64,
    filter: Filter,
    folder: Option<String>,
    expansion: u64,
    selected: Option<String>,
    extra: Extra,
    minute: u64,
}

/// Templates with more projects than this start collapsed.
const LAZY_PROJECTS: usize = 30;

/// A row the last frame painted: its index, its rect, its twistie's, its actions'
/// (`(command, label, rect)`, left to right; "more" for a row's More) and its folder
/// switch's.
#[derive(Clone, Debug, PartialEq)]
pub struct PaintedRow {
    pub i: usize,
    pub rect: Rect,
    pub twistie: Option<Rect>,
    pub actions: Vec<(&'static str, &'static str, Rect)>,
    pub switch: Option<Rect>,
    /// A link row's link (its text).
    pub link: Option<Rect>,
}

#[derive(Default)]
pub struct Tree {
    /// The selected row's key: a mirror of the view's selection (set at each paint).
    pub selected: Option<String>,
    /// A selection asked for by a command (`vault.test.select`); the view takes it at
    /// its next paint, so the mirror above never overwrites it.
    pub select_request: Option<String>,
    /// The rows the last frame painted.
    pub painted: Vec<PaintedRow>,
    /// The view's action buttons the last frame painted: (command, label, rect), left to right.
    pub painted_acts: Vec<(&'static str, &'static str, Rect)>,
    /// How many times the rows were built (tests).
    pub builds: u64,
    /// Instances shown, and all instances.
    pub shown: usize,
    pub total: usize,
    open: BTreeSet<String>,
    closed: BTreeSet<String>,
    /// Template keys that are expanded by default (set by the last build).
    default_open: BTreeSet<String>,
    expansion: u64,
    built_for: Option<BuildKey>,
    rows: Vec<CRow>,
}

impl Tree {
    pub fn toggle(&mut self, key: &str) {
        let now = self.is_expanded(key);
        self.open.remove(key);
        self.closed.remove(key);
        if now {
            self.closed.insert(key.to_string());
        } else {
            self.open.insert(key.to_string());
        }
        self.expansion += 1;
    }

    pub fn is_expanded(&self, key: &str) -> bool {
        if self.open.contains(key) {
            true
        } else if self.closed.contains(key) {
            false
        } else {
            self.default_open.contains(key)
        }
    }

    /// Rebuilt only when the snapshot's rev, the filter, the folder, the expansion, the
    /// selection, `extra` or the minute of `now_secs` changed.
    pub fn rows(&mut self, input: &TreeInput) -> &[CRow] {
        let key = BuildKey {
            rev: input.snap.rev,
            filter: input.filter.clone(),
            folder: input.folder.map(str::to_string),
            expansion: self.expansion,
            selected: self.selected.clone(),
            extra: input.extra.clone(),
            minute: input.now_secs / 60,
        };
        if self.built_for.as_ref() != Some(&key) {
            self.build(input);
            self.builds += 1;
            self.built_for = Some(key);
        }
        &self.rows
    }

    pub fn cached(&self) -> &[CRow] {
        &self.rows
    }

    /// Forget the rows and what they were built from (the service that made them is gone; a new
    /// one counts its revisions from the start, so a build key could match by chance). What the
    /// user chose to expand stays.
    pub fn forget(&mut self) {
        self.rows.clear();
        self.built_for = None;
        self.painted.clear();
        self.shown = 0;
        self.total = 0;
    }

    /// The row a key sits under: an environment's project (or template), a project's template.
    pub fn parent(&self, key: &str) -> Option<String> {
        if let Some(rest) = key.strip_prefix("i:") {
            let (head, _) = rest.rsplit_once('/')?;
            if head.contains('/') {
                return Some(format!("p:{head}"));
            }
            return Some(format!("t:{head}"));
        }
        let rest = key.strip_prefix("p:")?;
        let (t, _) = rest.split_once('/')?;
        Some(format!("t:{t}"))
    }

    fn build(&mut self, input: &TreeInput) {
        let snap = input.snap;
        let conns = &snap.connections;
        let filtered = !input.filter.is_empty();
        let mut spare = Spare(std::mem::take(&mut self.rows));
        // the folder switch of each template, looked up once (not once per instance)
        let on: Vec<bool> = conns.templates.iter().map(|t| input.folder.is_some_and(|f| snap.folders.is_on(f, &t.name))).collect();

        // Group the instances once, per template (by its index): project ("" without
        // projects) -> its matching instances. Every project has an entry, matching or not
        // (the "of 52" and the lazy rule). Hashed, and sorted only where a template is open:
        // a key typed in the filter regroups up to 10 000 instances.
        let index: HashMap<&str, usize> = conns.templates.iter().enumerate().map(|(n, t)| (t.name.as_str(), n)).collect();
        let mut groups: Vec<HashMap<&str, Vec<&Instance>>> = vec![HashMap::new(); conns.templates.len()];
        // per template: the instances, and those that match
        let mut counts = vec![(0usize, 0usize); conns.templates.len()];
        let mut shown = 0usize;
        let matchers: Vec<_> = conns.templates.iter().zip(&on).map(|(t, on)| input.filter.for_template(t, *on)).collect();
        for i in &conns.instances {
            let Some(&n) = index.get(i.template.as_str()) else { continue };
            let insts = groups[n].entry(i.project.as_deref().unwrap_or("")).or_default();
            counts[n].0 += 1;
            if !filtered || matchers[n].matches(i) {
                shown += 1;
                counts[n].1 += 1;
                insts.push(i);
            }
        }
        self.shown = shown;
        self.total = conns.instances.len();
        self.default_open.clear();

        let mut out = Vec::new();
        // (no row of the Vault's own on top: the view's title is its header, and the count of
        // instances is in no chrome; `shown` and `total` are for the dump)
        out.extend(input.extra.banner.iter().cloned());
        out.extend(input.extra.progress.iter().cloned());
        if conns.templates.is_empty() {
            // (the empty view's main action is Add key)
            out.push(CRow::new(CKind::Empty, "empty".into(), 0, "No keys yet.".into()));
            let mut add = CRow::new(CKind::Link, "link:addKey".into(), 0, "Add key".into());
            add.command = Some(("vault.addKey", Value::Null));
            out.push(add);
            self.rows = out;
            return;
        }

        let now = input.now_secs;
        for (n, t) in conns.templates.iter().enumerate() {
            let tkey = format!("t:{}", t.name);
            let ((all, matching), on_for) = (counts[n], on[n]);
            if filtered && matching == 0 && !(all == 0 && input.filter.matches_template(t, on_for)) {
                continue;
            }
            let all_p = groups[n].len();
            if all_p <= LAZY_PROJECTS {
                self.default_open.insert(tkey.clone());
            }
            let expanded = filtered || self.is_expanded(&tkey);
            let secrets = t.secret_fields();
            let lacks = |i: &Instance| secrets.iter().any(|f| !i.fields_set.contains_key(*f));

            // One row for a single connection: the template and its
            // one instance, however it was made (Add key, or by hand with one environment and no
            // projects), with no environment row under it. Expanded, its details.
            if ferrum_vault::model::is_single(t) {
                let env = &t.environments[0];
                let inst = conns.instances_of(&t.name).find(|i| i.project.is_none() && i.environment == env.name);
                // (collapsed unless the user opened it: a key is one tidy row)
                self.default_open.remove(&tkey);
                let kexp = self.open.contains(&tkey);
                let mut row = CRow::new(CKind::Key, tkey.clone(), 0, t.name.clone());
                env_state(&mut row, env.protected, inst, inst.is_some_and(&lacks), now);
                if input.folder.is_some() {
                    row.text = format!("{} \u{b7} {}", row.text, if on_for { "on" } else { "off" });
                }
                row.on = Some(on_for);
                row.expanded = Some(kexp);
                out.push(row);
                if kexp {
                    // the card says who may use it: not said twice
                    let carded = self.selected.as_deref() == Some(tkey.as_str()) && !input.extra.card.is_empty();
                    let lines = key_lines(t, inst, input.folder.is_some(), on_for, inst.is_some_and(|i| input.snap.previous.contains(&i.reference().to_string())), mark_confirmed(input.snap, &t.name));
                    for (k, l) in lines.into_iter().filter(|l| !carded || !(l.starts_with(READS_LINE) || l.starts_with(AGENTS_HERE))).enumerate() {
                        let mut d = CRow::new(CKind::Detail, format!("{tkey}#k{k}"), 1, String::new());
                        d.text = l;
                        out.extend(wrapped(d, input.extra.chars));
                    }
                }
                continue;
            }

            let mut row = CRow::new(CKind::Template, tkey.clone(), 0, t.name.clone());
            let mut parts: Vec<String> = Vec::new();
            // first, so a long description never pushes it out of sight
            if input.folder.is_some() {
                parts.push(if on_for { "on" } else { "off" }.into());
            }
            if !t.description.is_empty() {
                parts.push(t.description.clone());
            }
            parts.push(if t.has_projects { plural(all_p, "project") } else { plural(t.environments.len(), "environment") });
            row.text = parts.join(" · ");
            row.on = Some(on_for);
            row.expanded = Some(expanded);
            if filtered && t.has_projects {
                let shown_p = groups[n].values().filter(|v| !v.is_empty()).count();
                row.count = Some((shown_p as u32, all_p as u32));
            }
            if filtered && !t.has_projects {
                row.count = Some((matching as u32, all as u32));
            }
            out.push(row);
            if expanded {
                if t.has_projects {
                    // the projects with a matching instance, by name
                    let mut projects: Vec<(&str, &Vec<&Instance>)> = groups[n].iter().filter(|(_, v)| !v.is_empty()).map(|(p, v)| (*p, v)).collect();
                    projects.sort_unstable_by_key(|(p, _)| *p);
                    out.reserve(projects.len() * (1 + t.environments.len()));
                    for (pname, insts) in projects {
                        let label = insts.iter().find_map(|i| i.label.as_deref()).unwrap_or(pname);
                        let mut prow = spare.row(CKind::Project, &["p:", &t.name, "/", pname], 1, label);
                        let pexp = filtered || self.is_expanded(&prow.key);
                        let nokeys = insts.iter().filter(|i| lacks(i)).count();
                        let with_keys = insts.len() - nokeys;
                        prow.count = Some(if filtered {
                            (insts.len() as u32, t.environments.len() as u32)
                        } else {
                            (with_keys as u32, t.environments.len() as u32)
                        });
                        if nokeys > 0 {
                            prow.text = format!("! {nokeys} without keys");
                        }
                        prow.expanded = Some(pexp);
                        out.push(prow);
                        if pexp {
                            for env in &t.environments {
                                let inst = insts.iter().rev().find(|i| i.environment == env.name).copied();
                                if filtered && inst.is_none() {
                                    continue;
                                }
                                let mut r = spare.row(CKind::Environment, &["i:", &t.name, "/", pname, "/", &env.name], 2, &env.name);
                                env_state(&mut r, env.protected, inst, inst.is_some_and(&lacks), now);
                                out.push(r);
                            }
                        }
                    }
                } else {
                    let insts = groups[n].get("").cloned().unwrap_or_default();
                    for env in &t.environments {
                        let inst = insts.iter().rev().find(|i| i.environment == env.name).copied();
                        if filtered && inst.is_none() {
                            continue;
                        }
                        let ekey = format!("i:{}/{}", t.name, env.name);
                        out.push(env_row(ekey, 1, env.name.clone(), env.protected, inst, inst.is_some_and(&lacks), now));
                    }
                }
            }
        }

        if !(input.extra.details.is_empty() && input.extra.card.is_empty())
            && let Some(at) = out.iter().position(|r| Some(&r.key) == self.selected.as_ref())
        {
            let indent = out[at].indent + 1;
            let key = out[at].key.clone();
            let details = input.extra.details.iter().enumerate().flat_map(|(n, d)| {
                let mut r = CRow::new(CKind::Detail, format!("{key}#{n}"), indent, String::new());
                r.text = d.clone();
                wrapped(r, input.extra.chars)
            });
            let tail: Vec<CRow> = out.split_off(at + 1);
            out.extend(input.extra.card.iter().cloned());
            out.extend(details);
            out.extend(tail);
        }
        self.rows = out;
    }
}

/// Whether the files' mark of template `name` is the sealed copy's: the vault is open (the copy can
/// be compared) and the drift has no row of the mark and none hidden past its bounds.
fn mark_confirmed(snap: &Snapshot, name: &str) -> bool {
    let row = format!("{name}: proposal mark");
    matches!(snap.vault, ferrum_vault::service::VaultState::Open) && !snap.drift.iter().any(|d| d.what.starts_with(&row) || d.what.ends_with(" more differences not shown"))
}

/// How [`key_lines`]' two lines about who may use the key begin (the card says it instead).
const READS_LINE: &str = "Reads:";
const AGENTS_HERE: &str = "Agents here:";

/// The details of an expanded single connection: where requests go, how the key is sent, whether
/// agents read without asking, whether agents in this folder may use it. Never a key; the Basic
/// user name is a plain value the vault keeps as such.
/// `sealed_mark`: the template's mark is the sealed copy's too (the files alone may have
/// been written by another program, and then no mark is shown).
pub fn key_lines(t: &ferrum_vault::model::Template, inst: Option<&Instance>, folder: bool, on: bool, previous: bool, sealed_mark: bool) -> Vec<String> {
    use ferrum_vault::model::{Auth, Reads};
    let env = t.environments.first();
    let address = match inst {
        Some(i) => t.effective_base_url(i).unwrap_or_else(|_| t.base_url.clone()),
        None => t.base_url.clone(),
    };
    let sent = match &t.auth {
        Auth::Bearer { .. } => "a bearer token".to_string(),
        Auth::Basic { username, username_is_secret: false, .. } => match inst.and_then(|i| i.plain.get(username)) {
            Some(u) => format!("Basic, user name {u}"),
            None => "Basic".to_string(),
        },
        Auth::Basic { password, username_is_secret: true, .. } if password.is_empty() => "Basic, the key as the user name".to_string(),
        Auth::Basic { .. } => "Basic".to_string(),
        Auth::Header { header, .. } => format!("the header {header}"),
        Auth::Query { param, .. } => format!("the query parameter {param}"),
        Auth::None => "not sent".to_string(),
    };
    let mut out = vec![format!("Address: {address}"), format!("Key sent as: {sent}")];
    out.push(match env.map(|e| e.reads) {
        Some(Reads::Allow) => format!("{READS_LINE} without asking. Changes ask."),
        _ => format!("{READS_LINE} ask first. Changes ask."),
    });
    out.push(format!("Methods: {}", t.methods.join(", ")));
    if folder {
        out.push(format!("{AGENTS_HERE} {}", if on { "on" } else { "off" }));
    }
    if previous {
        out.push("Previous keys are kept".to_string());
    }
    if let Some(p) = t.proposed.as_ref().filter(|_| sealed_mark) {
        out.push(super::quick::mark_line(p));
    }
    if let Some(l) = inst.and_then(|i| i.last_test.as_ref()) {
        out.push(format!("Last test: {}", match (l.status, &l.error) {
            (Some(s), _) => s.to_string(),
            (None, Some(e)) => e.clone(),
            (None, None) => if l.ok { "passed" } else { "failed" }.to_string(),
        }));
    }
    out
}

/// The parts as one string, allocated once (`format!` costs more, per row of 13 000).
fn join(parts: &[&str]) -> String {
    let mut s = String::with_capacity(parts.iter().map(|p| p.len()).sum());
    for p in parts {
        s.push_str(p);
    }
    s
}

/// The rows of the last build: a build takes their strings (cleared) instead of allocating,
/// and later freeing, three per row (13 000 rows per key typed in the filter).
struct Spare(Vec<CRow>);

impl Spare {
    /// A row with this key (the parts joined), indent and label; nothing else set.
    fn row(&mut self, kind: CKind, key: &[&str], indent: u8, label: &str) -> CRow {
        let Some(CRow { key: mut k, label: mut l, mut text, .. }) = self.0.pop() else {
            return CRow::new(kind, join(key), indent, label.to_string());
        };
        k.clear();
        for p in key {
            k.push_str(p);
        }
        l.clear();
        l.push_str(label);
        text.clear();
        CRow { text, ..CRow::new(kind, k, indent, l) }
    }
}

/// `s` = `v`, in its own buffer.
fn set(s: &mut String, v: &str) {
    s.clear();
    s.push_str(v);
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 { format!("1 {word}") } else { format!("{n} {word}s") }
}

/// One environment row; `inst` is none when the project has no instance for it.
fn env_row(key: String, indent: u8, name: String, protected: bool, inst: Option<&Instance>, lacks: bool, now: u64) -> CRow {
    let mut r = CRow::new(CKind::Environment, key, indent, name);
    env_state(&mut r, protected, inst, lacks, now);
    r
}

/// An environment row's state and text.
fn env_state(r: &mut CRow, protected: bool, inst: Option<&Instance>, lacks: bool, now: u64) {
    let last = inst.and_then(|i| i.last_test.as_ref());
    if let Some(l) = last.filter(|l| !l.ok) {
        r.state = CState::Failed;
        r.text = match (l.status, &l.error) {
            (Some(s), _) => s.to_string(),
            (None, Some(e)) => e.clone(),
            (None, None) => "failed".into(),
        };
    } else if inst.is_none() || lacks {
        r.state = CState::NoKeys;
        set(&mut r.text, "no keys");
    } else if let Some(l) = last {
        r.state = CState::Ok;
        let mut t = format!("tested {}", ago(now, &l.at));
        if let Some(s) = l.status {
            t.push_str(&format!(" · {s}"));
        }
        r.text = if protected { format!("protected · {t}") } else { t };
    } else if protected {
        r.state = CState::Protected;
        set(&mut r.text, "protected · not tested");
    } else {
        set(&mut r.text, "not tested");
    }
}

/// "just now" under 60 s, "5 min ago", "3 h ago", "2 d ago". An unreadable time gives "".
pub fn ago(now_secs: u64, at_rfc3339: &str) -> String {
    let Some(at) = parse_utc(at_rfc3339) else { return String::new() };
    let d = now_secs.saturating_sub(at);
    if d < 60 {
        "just now".into()
    } else if d < 3600 {
        format!("{} min ago", d / 60)
    } else if d < 86_400 {
        format!("{} h ago", d / 3600)
    } else {
        format!("{} d ago", d / 86_400)
    }
}

/// `YYYY-MM-DDTHH:MM:SS` (a trailing `Z`, fraction or offset is ignored) as Unix seconds.
fn parse_utc(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (h, mi, se) = (n(11..13)?, n(14..16)?, n(17..19)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    // Civil date to days (H. Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + h * 3600 + mi * 60 + se).ok()
}

/// Register this part's commands (none yet).
pub fn register(_wb: &mut Workbench) {}

/// The rows of the dump: the first [`LISTED`] and every row the last frame painted.
const LISTED: usize = 400;

/// This part's dump-state (`/vault/tree`): the counts, the selection and the rows
/// (names, states and counts; never a secret), each painted one with its rect, twistie and
/// actions.
pub fn dump(wb: &Workbench) -> Value {
    let t = &wb.agent.custom.vault.tree;
    let rows = t.cached();
    let rj = |r: Rect| json!([r.x, r.y, r.w, r.h]);
    let painted: BTreeMap<usize, &PaintedRow> = t.painted.iter().map(|p| (p.i, p)).collect();
    // a wrapped sentence is listed once, whole
    let listed: BTreeSet<usize> = (0..rows.len().min(LISTED)).chain(painted.keys().copied().filter(|i| *i < rows.len())).filter(|i| !rows[*i].continuation()).collect();
    let filtered = !wb.agent.custom.vault.filter.trim().is_empty();
    let switch = super::actions::switch_state(wb);
    let list: Vec<Value> = listed
        .into_iter()
        .map(|i| {
            let r = &rows[i];
            let p = painted.get(&i);
            let selectable = matches!(r.kind, CKind::Template | CKind::Key | CKind::Project | CKind::Environment);
            json!({"i": i, "key": r.key, "kind": format!("{:?}", r.kind), "indent": r.indent, "label": r.label, "text": r.text,
                   "state": format!("{:?}", r.state).to_lowercase(), "count": r.count.map(|(a, b)| json!([a, b])),
                   "expanded": r.expanded, "on": r.on, "rect": p.map(|p| rj(p.rect)), "twistie": p.and_then(|p| p.twistie).map(rj), "link": p.and_then(|p| p.link).map(rj),
                   "name": p.filter(|_| selectable).map(|_| super::view::accessible_name(r, filtered)),
                   "actions": p.map(|p| p.actions.iter().map(|(id, label, r)| json!({"id": id, "label": label, "rect": rj(*r)})).collect::<Vec<_>>()),
                   "switch": p.and_then(|p| p.switch).map(|sw| json!({"rect": rj(sw), "on": r.on == Some(true),
                       "enabled": switch == super::actions::SwitchState::Enabled, "reason": switch.reason(),
                       "dimmed": switch != super::actions::SwitchState::Enabled || super::view::vault_locked(wb),
                       "tooltip": super::view::tooltip(wb, &super::view::CHit::Switch(r.key.clone()))}))})
        })
        .collect();
    json!({"rows": rows.len(), "painted": t.painted.len(), "builds": t.builds, "selected": t.selected,
           "actions": t.painted_acts.iter().map(|(id, label, r)| json!({"id": id, "label": label, "rect": rj(*r)})).collect::<Vec<_>>(), "shown": t.shown, "total": t.total, "list": list})
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_vault::model::{FieldInfo, Folders, LastTest, Reference, Template};
    use ferrum_vault::service::VaultState;
    use std::time::Instant;

    const NOW: u64 = 1_800_000_000;

    fn template(name: &str, desc: &str, has_projects: bool, envs: &[(&str, bool)]) -> Template {
        let envs: Vec<Value> = envs.iter().map(|(n, p)| json!({"name": n, "protected": p})).collect();
        serde_json::from_value(json!({"name": name, "description": desc, "base_url": "https://x.example",
            "has_projects": has_projects, "environments": envs, "auth": {"scheme": "bearer"}}))
        .unwrap()
    }

    fn inst(t: &str, p: Option<&str>, e: &str, keys: bool) -> Instance {
        let mut i = Instance::new(&Reference::new(t, p, e).unwrap());
        if keys {
            i.fields_set.insert("token".into(), FieldInfo { len: 43, changed: "2026-12-01".into() });
        }
        i
    }

    fn passed(i: &mut Instance, secs_ago: u64) {
        i.last_test = Some(LastTest {
            at: ferrum_vault::log::format_utc(NOW - secs_ago),
            status: Some(200),
            ms: Some(5),
            ok: true,
            error: None,
        });
    }

    fn snap(rev: u64, templates: Vec<Template>, instances: Vec<Instance>, on: &[&str]) -> Snapshot {
        let mut folders = Folders::default();
        for t in on {
            folders.set_on("/w", t, true);
        }
        let c = ferrum_vault::model::Connections { templates, instances, ..Default::default() };
        Snapshot { rev, connections: c, folders, covered: Default::default(), terminals: Default::default(), vault: VaultState::Locked, kind: None, elsewhere: false, form_changed: false, key_leftover: None, recoverable: false, idle_lock_at: None, auto_lock: None, user_key_offered: false, user_key_hardware: None, budget_used: Default::default(), only_counted: false, previous: Default::default(), drift: Vec::new(), agent_mode: None, log_error: None, dir: None, notices: Vec::new() } // the new Snapshot field (the new Snapshot field agent_mode) // (the new Snapshot member covered) // (the new Snapshot members form_changed and key_leftover) (recoverable) (idle_lock_at and auto_lock)
    }

    fn input<'a>(s: &'a Snapshot, f: &'a Filter, folder: Option<&'a str>, now: u64, x: &'a Extra) -> TreeInput<'a> {
        TreeInput { snap: s, filter: f, folder, now_secs: now, extra: x }
    }

    fn example() -> Snapshot {
        let loremapi = template("loremapi", "Prompt management", true, &[("stage", false), ("tst", false), ("prod", true)]);
        let mut instances = Vec::new();
        for (p, label) in [("billing", "Billing"), ("catalog", "Catalog"), ("onboarding", "Onboarding")] {
            for e in ["stage", "tst", "prod"] {
                let mut i = inst("loremapi", Some(p), e, !(p == "onboarding" && e == "prod"));
                i.label = Some(label.into());
                if p == "catalog" && e != "prod" {
                    passed(&mut i, 120);
                }
                instances.push(i);
            }
        }
        let stripe = template("stripe", "Payments", false, &[("live", false), ("test", false)]);
        snap(1, vec![loremapi, stripe], instances, &["loremapi"])
    }

    #[test]
    fn the_example_of_section_3_1() {
        let s = example();
        let f = Filter::default();
        let x = Extra::default();
        let mut t = Tree::default();
        t.toggle("p:loremapi/catalog"); // projects are closed by default: this opens it
        let rows = t.rows(&input(&s, &f, Some("/w"), NOW, &x)).to_vec();
        let got: Vec<(CKind, u8, &str, &str, CState)> =
            rows.iter().map(|r| (r.kind, r.indent, r.label.as_str(), r.text.as_str(), r.state)).collect();
        assert_eq!(rows[0].kind, CKind::Template, "the view's title is the header: no row of its own on top");
        assert_eq!((t.shown, t.total), (9, 9));
        assert_eq!(
            got,
            [
                (CKind::Template, 0, "loremapi", "on · Prompt management · 3 projects", CState::None),
                (CKind::Project, 1, "Billing", "", CState::None),
                (CKind::Project, 1, "Catalog", "", CState::None),
                (CKind::Environment, 2, "stage", "tested 2 min ago · 200", CState::Ok),
                (CKind::Environment, 2, "tst", "tested 2 min ago · 200", CState::Ok),
                (CKind::Environment, 2, "prod", "protected · not tested", CState::Protected),
                (CKind::Project, 1, "Onboarding", "! 1 without keys", CState::None),
                (CKind::Template, 0, "stripe", "off · Payments · 2 environments", CState::None),
                (CKind::Environment, 1, "live", "no keys", CState::NoKeys),
                (CKind::Environment, 1, "test", "no keys", CState::NoKeys),
            ]
        );
        assert_eq!(rows[1].count, Some((3, 3)));
        assert_eq!(rows[6].count, Some((2, 3)));
        assert_eq!(rows[0].on, Some(true));
        assert_eq!(rows[7].on, Some(false));
    }

    #[test]
    fn more_than_30_projects_start_collapsed() {
        let t = template("loremapi", "", true, &[("prod", false)]);
        let insts = (0..52).map(|n| inst("loremapi", Some(&format!("p{n:02}")), "prod", true)).collect();
        let s = snap(1, vec![t], insts, &[]);
        let (f, x) = (Filter::default(), Extra::default());
        let mut tree = Tree::default();
        assert_eq!(tree.rows(&input(&s, &f, None, NOW, &x)).len(), 1);
        tree.toggle("t:loremapi");
        assert_eq!(tree.rows(&input(&s, &f, None, NOW, &x)).len(), 53);
    }

    #[test]
    fn a_filter_expands_matches_hides_the_rest_and_counts() {
        let t = template("loremapi", "", true, &[("stage", false), ("tst", false), ("prod", false)]);
        let mut insts = Vec::new();
        for n in 0..52 {
            for e in ["stage", "tst", "prod"] {
                insts.push(inst("loremapi", Some(&format!("p{n:02}")), e, true));
            }
        }
        let s = snap(1, vec![t], insts, &[]);
        let (f, x) = (Filter::parse("env:prod"), Extra::default());
        let mut tree = Tree::default();
        let rows = tree.rows(&input(&s, &f, None, NOW, &x)).to_vec();
        assert_eq!(rows.iter().filter(|r| r.kind == CKind::Environment).count(), 52);
        assert_eq!(rows.iter().filter(|r| r.kind == CKind::Project).count(), 52);
        assert_eq!((tree.shown, tree.total), (52, 156));
        assert_eq!(rows[0].count, Some((52, 52)));
        assert_eq!(rows[1].count, Some((1, 3)));
    }

    #[test]
    fn the_state_precedence_table() {
        let mut ok = inst("a", None, "x", true);
        passed(&mut ok, 30);
        let r = env_row("k".into(), 1, "x".into(), false, Some(&ok), false, NOW);
        assert_eq!((r.state, r.text.as_str()), (CState::Ok, "tested just now · 200"));
        let r = env_row("k".into(), 1, "x".into(), true, Some(&ok), false, NOW);
        assert_eq!((r.state, r.text.as_str()), (CState::Ok, "protected · tested just now · 200"));

        let mut failed = inst("a", None, "x", false);
        failed.last_test = Some(LastTest { at: String::new(), status: Some(401), ms: None, ok: false, error: None });
        let r = env_row("k".into(), 1, "x".into(), true, Some(&failed), true, NOW);
        assert_eq!((r.state, r.text.as_str()), (CState::Failed, "401"));
        failed.last_test = Some(LastTest { at: String::new(), status: None, ms: None, ok: false, error: Some("timed out".into()) });
        let r = env_row("k".into(), 1, "x".into(), false, Some(&failed), true, NOW);
        assert_eq!((r.state, r.text.as_str()), (CState::Failed, "timed out"));

        let nokeys = inst("a", None, "x", false);
        let r = env_row("k".into(), 1, "x".into(), true, Some(&nokeys), true, NOW);
        assert_eq!((r.state, r.text.as_str()), (CState::NoKeys, "no keys"));
        let r = env_row("k".into(), 1, "x".into(), false, None, false, NOW);
        assert_eq!((r.state, r.text.as_str()), (CState::NoKeys, "no keys"));

        let set = inst("a", None, "x", true);
        let r = env_row("k".into(), 1, "x".into(), true, Some(&set), false, NOW);
        assert_eq!((r.state, r.text.as_str()), (CState::Protected, "protected · not tested"));
        let r = env_row("k".into(), 1, "x".into(), false, Some(&set), false, NOW);
        assert_eq!((r.state, r.text.as_str()), (CState::None, "not tested"));
    }

    #[test]
    fn a_template_without_projects_has_environments_at_indent_1() {
        let t = template("stripe", "", false, &[("live", false)]);
        let s = snap(1, vec![t], vec![inst("stripe", None, "live", true)], &[]);
        let (f, x) = (Filter::default(), Extra::default());
        let mut tree = Tree::default();
        let rows = tree.rows(&input(&s, &f, None, NOW, &x)).to_vec();
        // one environment and no projects is ONE row (a single connection)
        assert_eq!((rows.len(), rows[0].kind, rows[0].label.as_str()), (1, CKind::Key, "stripe"));
        let t2 = template("stripe", "", false, &[("live", false), ("test", false)]);
        let s2 = snap(1, vec![t2], vec![inst("stripe", None, "live", true)], &[]);
        let rows = Tree::default().rows(&input(&s2, &f, None, NOW, &x)).to_vec();
        assert_eq!(rows[0].text, "2 environments");
        assert_eq!((rows[1].kind, rows[1].indent, rows[1].key.as_str()), (CKind::Environment, 1, "i:stripe/live"));
        assert_eq!(tree.parent("i:stripe/live").as_deref(), Some("t:stripe"));
        assert_eq!(tree.parent("i:loremapi/catalog/tst").as_deref(), Some("p:loremapi/catalog"));
        assert_eq!(tree.parent("p:loremapi/catalog").as_deref(), Some("t:loremapi"));
        assert_eq!(tree.parent("t:loremapi"), None);
    }

    #[test]
    fn empty_connections_show_one_hint_row() {
        let s = snap(1, vec![], vec![], &[]);
        let (f, x) = (Filter::default(), Extra::default());
        let rows = Tree::default().rows(&input(&s, &f, None, NOW, &x)).to_vec();
        assert_eq!(rows.len(), 2); // the hint and the Add key link
        // the empty view says so and offers Add key
        assert_eq!((rows[0].kind, rows[0].label.as_str()), (CKind::Empty, "No keys yet."));
        assert_eq!((rows[1].kind, rows[1].label.as_str(), rows[1].command.as_ref().map(|c| c.0)), (CKind::Link, "Add key", Some("vault.addKey")));
    }

    #[test]
    fn details_follow_the_selected_row() {
        let s = example();
        let f = Filter::default();
        let x = Extra { details: vec!["a".into(), "b".into()], ..Extra::default() };
        let mut t = Tree { selected: Some("t:stripe".into()), ..Tree::default() };
        let rows = t.rows(&input(&s, &f, None, NOW, &x)).to_vec();
        let at = rows.iter().position(|r| r.key == "t:stripe").unwrap();
        assert_eq!((rows[at + 1].kind, rows[at + 1].text.as_str(), rows[at + 1].indent), (CKind::Detail, "a", 1));
        assert_eq!(rows[at + 2].text, "b");
        assert_eq!(rows[at + 3].kind, CKind::Environment);
    }

    #[test]
    fn the_cache_rebuilds_only_on_a_change() {
        let s = example();
        let s2 = Snapshot { rev: 2, ..s.clone() };
        let (f, x) = (Filter::default(), Extra::default());
        let mut t = Tree::default();
        t.rows(&input(&s, &f, None, NOW, &x));
        t.rows(&input(&s, &f, None, NOW, &x));
        assert_eq!(t.builds, 1);
        t.toggle("t:stripe");
        t.rows(&input(&s, &f, None, NOW, &x));
        assert_eq!(t.builds, 2);
        t.rows(&input(&s2, &f, None, NOW, &x));
        assert_eq!(t.builds, 3);
        t.rows(&input(&s2, &f, None, NOW + 10, &x));
        assert_eq!(t.builds, 3);
        t.rows(&input(&s2, &f, None, NOW + 70, &x));
        assert_eq!(t.builds, 4);
        t.selected = Some("t:stripe".into());
        t.rows(&input(&s2, &f, None, NOW + 70, &x));
        assert_eq!(t.builds, 5);
    }

    #[test]
    fn ten_thousand_instances_build_quickly() {
        let mut templates = Vec::new();
        let mut insts = Vec::new();
        for k in 0..5 {
            let name = format!("t{k}");
            templates.push(template(&name, "", true, &[("stage", false), ("tst", false), ("prod", false)]));
            for p in 0..666 {
                for e in ["stage", "tst", "prod"] {
                    insts.push(inst(&name, Some(&format!("p{p}")), e, true));
                }
            }
        }
        let s = snap(1, templates, insts, &[]);
        let (f, x) = (Filter::parse("p"), Extra::default());
        let mut t = Tree::default();
        let start = Instant::now();
        let n = t.rows(&input(&s, &f, None, NOW, &x)).len();
        let took = start.elapsed();
        assert!(n > 9990, "{n} rows");
        assert_eq!(t.shown, 9990);
        // wall clock: only with `FERRUM_PERF=1`, on a quiet machine
        if std::env::var("FERRUM_PERF").is_ok_and(|v| v == "1") {
            assert!(took.as_millis() < 100, "{took:?}");
        }
    }

    #[test]
    fn ago_texts() {
        let at = |back: u64| ferrum_vault::log::format_utc(NOW - back);
        assert_eq!(ago(NOW, &at(0)), "just now");
        assert_eq!(ago(NOW, &at(59)), "just now");
        assert_eq!(ago(NOW, &at(300)), "5 min ago");
        assert_eq!(ago(NOW, &at(3 * 3600 + 5)), "3 h ago");
        assert_eq!(ago(NOW, &at(2 * 86_400 + 9)), "2 d ago");
        assert_eq!(ago(NOW, &at(0)[..10]), "");
        assert_eq!(ago(NOW - 100, &at(0)), "just now");
    }
}

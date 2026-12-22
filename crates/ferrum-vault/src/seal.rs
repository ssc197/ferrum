//! The sealed copy of the security model.
//!
//! `vault.bin`'s authenticated plaintext carries a copy of what decides where a key goes and
//! what an agent may do: every template as the user last saved or confirmed it (through
//! [`sealable`]), each instance's label, base URL, variables and plain values, the folder
//! switches and read grants (each grant with the instances it was given for), and the SHA-256
//! of each CA file. The plain files
//! (`connections.json`, `folders.json`) are for display and for the forms; agents and
//! key-bearing calls are judged against the copy only.
//!
//! * The copy is written only by the vault service, on the user's own action, with the vault
//!   open. A save applies its own change to the copy, never the files' model.
//! * [`drift`] compares the files with the copy, one row per field, old and new values shown
//!   (never a key: neither side holds one). A difference where the copy has the entry (an
//!   entry missing from the files included) is **changed** and refuses saving; an entry only
//!   in the files is **unconfirmed** and exists for nobody until the user reviewed it.
//! * Of `limits` only the daily budget (`per_day`) is sealed: the files can lower it for agents,
//!   never raise or remove it ([`stricter_budget`]). The rate, the number at once and the
//!   timeout are not sealed (the worst an edit does is more or fewer requests at a time to the
//!   same sealed address); members this build does not know (`extra`) are not sealed by it, but
//!   one a newer build sealed is compared.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::engine::path_rules::PathRule;
use crate::model::{Connections, FolderState, Folders, Instance, LastTest, Limits, MAX_FOLDERS, OpenApiRef, Reads, Reference, Template};
use crate::openapi::sha256_hex;
use crate::secret::Bound;
use crate::vault_file::{Change, VaultFile, VaultFileError};

/// The largest CA file read (larger is refused, never cut).
pub const MAX_CA_FILE: u64 = 1024 * 1024;

/// The drift list's bounds: past this many rows, or this many bytes of shown text
/// (`what`, `was`, `now`), the rest is ONE row ([`NOT_SHOWN`]) that Confirm does not confirm.
pub const MAX_DRIFT_ROWS: usize = 100_000;
pub const MAX_DRIFT_BYTES: usize = 32 * 1024 * 1024;

/// Text values shown in a drift row are cut at this many characters (with the count).
const SHOWN_CHARS: usize = 200;

/// The value of the side of a row whose entry the copy does not hold.
pub const NOT_CONFIRMED: &str = "(not confirmed)";
/// A side that has no value.
pub const NONE: &str = "(none)";
/// The first row of the drift of a vault written before the sealed copy existed (no copy): nothing is confirmed.
pub const CONFIRM_ONCE: &str = "Confirm your connections for agents";
/// That row's text.
pub const CONFIRM_ONCE_NOW: &str = "Ferrum now protects these settings. Review and confirm them once.";
/// The `now` of the row that sums up the rows past the list's bounds.
pub const NOT_SHOWN: &str = "not shown: Confirm leaves them unconfirmed and removes their switches and grants";
/// The field text of the row that comes FIRST in the list while `connections.json` or
/// `folders.json` cannot be read (`<file> could not be read`, [`unreadable_row`]; its `now`
/// says why). Changed: Confirm cannot succeed then, Restore can. The rest
/// of the list is built against an empty model of that file, never the last one read.
pub const UNREADABLE_ROW: &str = "could not be read";
/// The field text of the row of a `folders.json` that is not there while the copy holds a
/// switch or a read grant (`folders.json is missing`, [`missing_row`]): changed, its `now`
/// counts what is off for agents meanwhile. A missing file is never read as "every switch off".
pub const MISSING_ROW: &str = "is missing";
/// The field text of the row of `connections.json` saying Vault in Agent Mode is on while the
/// copy says off: pushed FIRST by [`drift_list`], changed, `was` "off" and
/// `now` "on" (the plain values; what Confirm and Restore do is the app's fixed text: both end
/// with it off). A copy on with the file off has no row (the open adopts the off).
pub const AGENT_MODE_ROW: &str = "Vault in Agent Mode";
/// The `now` of the one row of a `folders.json` entry over a bound (see `model::MAX_FOLDERS`).
pub const OUTSIDE_REMOVED: &str = "added outside Ferrum; will be removed";

/// The copy. See the module docs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Sealed {
    /// The whole Template as the user last saved or confirmed it, through [`sealable`]
    /// (limits but the daily budget and unknown members cleared, `openapi` reduced to its
    /// `sha256`; every other member kept, `description` included, so a member added later is
    /// sealed by default).
    #[serde(default)]
    pub templates: BTreeMap<String, Template>,
    /// Reference (as text) → its sealed fields.
    #[serde(default)]
    pub instances: BTreeMap<String, SealedInstance>,
    /// Vault in Agent Mode: the user's choice to let chats
    /// of Agent Mode windows on a trusted project folder use the connections on for that folder.
    /// Off by default, and absent (off) in every copy written before it. On only where
    /// `connections.json` says on too ([`agent_mode_on`]).
    #[serde(default)]
    pub agent_mode: bool,
    /// Folder key → its switches and read grants.
    #[serde(default)]
    pub folders: BTreeMap<String, FolderSeal>,
    /// Folder key → template → what the programs of that folder's Vault terminals may use. Here
    /// only: no plain file holds any of it, so an edit of one turns nothing on. Absent (all
    /// off) in every copy written before it; a build that does not know it drops it with its
    /// next write of the copy, which turns the switches off.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub terminals: BTreeMap<String, BTreeMap<String, TerminalUse>>,
    /// Reference (as text) → the normalised bound its keys had when their previous values were
    /// stored. Restore Previous Keys refuses an instance whose
    /// entry is missing (a vault written before this was recorded) or is not its bound now.
    /// Written in the same vault write as the keys; outside every digest of a form.
    #[serde(default)]
    pub prev_bounds: BTreeMap<String, String>,
    /// CA path → SHA-256 (hex) of its bytes when sealed.
    #[serde(default)]
    pub ca: BTreeMap<String, String>,
    /// This copy was read from a vault file that holds no daily budgets for it (written before
    /// budgets were kept): [`adopt_budgets`] takes the files' once and clears this. While it
    /// is false the copy holds the budgets (`limits.per_day` of its templates): a template
    /// without one has no budget by the user's choice, and a budget only the files hold is a
    /// row to confirm. Not a member of the copy as it is written: `vault.bin` keeps the
    /// budgets beside the copy (`budgets`, key → calls), where a build that does not know
    /// them leaves them as they are, and the templates inside the copy are written without
    /// them, as such a build expects (see `vault_file`).
    #[serde(skip)]
    pub budgets_to_take: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedInstance {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub vars: BTreeMap<String, String>,
    #[serde(default)]
    pub plain: BTreeMap<String, String>,
}

impl SealedInstance {
    pub fn of(i: &Instance) -> Self {
        SealedInstance { label: i.label.clone(), base_url: i.base_url.clone(), vars: i.vars.clone(), plain: i.plain.clone() }
    }

    /// The instance `r` with these fields (nothing else set).
    pub fn to_instance(&self, r: &Reference) -> Instance {
        let mut i = Instance::new(r);
        i.label = self.label.clone();
        i.base_url = self.base_url.clone();
        i.vars = self.vars.clone();
        i.plain = self.plain.clone();
        i
    }
}

/// One key's settings for the Vault terminals of one folder.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalUse {
    /// Programs in Vault terminals may use the key.
    #[serde(default)]
    pub on: bool,
    /// The environment variable a new Vault terminal gets the key's address in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// The environment variable that gets a fixed fake key, for a program that wants one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dummy: Option<String>,
}

impl TerminalUse {
    fn is_empty(&self) -> bool {
        *self == TerminalUse::default()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderSeal {
    #[serde(default)]
    pub on: Vec<String>,
    /// Read grant pattern → the references (as text) of the sealed instances it covered when the
    /// user gave it: a read
    /// through an instance not in the list asks on a card, as if there were no grant, until the
    /// user gives the grant again ("Always Allow Reads" covers every instance it matches then).
    /// Lives only in the copy (no plain file holds it, no drift row). A grant without an entry
    /// (a copy written before this was kept) covers nothing until the first vault write of this
    /// build records it as covering the instances sealed at that moment ([`keep_covered`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub covered: BTreeMap<String, BTreeSet<String>>,
    /// Read grant patterns (`folders.json`'s `reads` entries set to `allow`).
    #[serde(default)]
    pub grants: Vec<String>,
}

impl Sealed {
    /// The sealed instance `r` as an [`Instance`].
    pub fn instance(&self, r: &Reference) -> Option<Instance> {
        self.instances.get(&r.to_string()).map(|s| s.to_instance(r))
    }

    /// Where the keys of `reference` may go: the effective base URL of the sealed instance
    /// against the sealed template, normalised. Unsealed when either is not in the copy or
    /// the base does not parse.
    pub fn bound(&self, reference: &str) -> Bound {
        let Ok(r) = Reference::parse(reference) else { return Bound::Unsealed };
        match (self.templates.get(&r.template), self.instance(&r)) {
            (Some(t), Some(i)) => bound_of(t, &i),
            _ => Bound::Unsealed,
        }
    }

    /// Remove a template and everything of it: its instances, switches and grants.
    pub fn remove_template(&mut self, name: &str) {
        self.templates.remove(name);
        self.instances.retain(|r, _| r.split('/').next() != Some(name));
        self.drop_switches(name);
        for f in self.terminals.values_mut() {
            f.remove(name);
        }
        self.terminals.retain(|_, f| !f.is_empty());
    }

    /// Change the template's settings for the Vault terminals of `folder`; empty entries go.
    pub fn edit_terminal(&mut self, folder: &str, template: &str, edit: impl FnOnce(&mut TerminalUse)) {
        let f = self.terminals.entry(folder.to_string()).or_default();
        let u = f.entry(template.to_string()).or_default();
        edit(u);
        if u.is_empty() {
            f.remove(template);
        }
        if f.is_empty() {
            self.terminals.remove(folder);
        }
    }

    /// Drop the template's folder switches and read grants (a moved base URL or a
    /// deleted template), and the grants' covered lists. Empty folders go. Its switch for
    /// Vault terminals goes off too; the names of its variables stay (they give nothing).
    pub fn drop_switches(&mut self, name: &str) {
        for f in self.folders.values_mut() {
            f.on.retain(|t| t != name);
            f.grants.retain(|g| g.split('/').next() != Some(name));
            f.covered.retain(|g, _| g.split('/').next() != Some(name));
        }
        self.folders.retain(|_, f| !f.on.is_empty() || !f.grants.is_empty());
        for f in self.terminals.values_mut() {
            if let Some(u) = f.get_mut(name) {
                u.on = false;
            }
            f.retain(|_, u| !u.is_empty());
        }
        self.terminals.retain(|_, f| !f.is_empty());
    }

    /// Remove the instance `reference` (as text) and take it out of every grant's covered list:
    /// an instance added again under the same reference later is a new instance, which the old
    /// list does not cover.
    pub fn remove_instance(&mut self, reference: &str) {
        self.instances.remove(reference);
        for f in self.folders.values_mut() {
            for refs in f.covered.values_mut() {
                refs.remove(reference);
            }
        }
    }

    /// The sealed instances the grant `pattern` matches now (by [`Folders::read_grant`]'s rule).
    pub fn covering(&self, pattern: &str) -> BTreeSet<String> {
        let one = one_grant(pattern);
        self.instances.keys().filter(|r| Reference::parse(r).is_ok_and(|x| one.read_grant("", &x) == Some(Reads::Allow))).cloned().collect()
    }

    /// Give the read grant `pattern` in `folder` (the user's "Always Allow Reads"): added when
    /// missing, and covering every sealed instance it matches now, whether it was there before
    /// or not (given again, it covers the instances added since).
    pub fn give_grant(&mut self, folder: &str, pattern: &str) {
        let covered = self.covering(pattern);
        let f = self.folders.entry(folder.to_string()).or_default();
        if !f.grants.iter().any(|g| g == pattern) {
            f.grants.push(pattern.to_string());
        }
        f.covered.insert(pattern.to_string(), covered);
    }

    /// A grant without a covered list (a copy written by an earlier build).
    pub fn has_uncovered_grants(&self) -> bool {
        self.folders.values().any(|f| f.grants.iter().any(|g| !f.covered.contains_key(g)))
    }

    /// Each grant without a covered list gets one: the instances sealed in this copy now that
    /// it matches (the migration of a copy written by an earlier build; it never covers an
    /// instance this copy does not hold).
    pub fn cover_old_grants(&mut self) {
        let mut todo: Vec<(String, String)> = Vec::new();
        for (k, f) in &self.folders {
            for g in f.grants.iter().filter(|g| !f.covered.contains_key(*g)) {
                todo.push((k.clone(), g.clone()));
            }
        }
        for (k, g) in todo {
            let covered = self.covering(&g);
            if let Some(f) = self.folders.get_mut(&k) {
                f.covered.insert(g, covered);
            }
        }
    }
}

/// A `Folders` holding the one grant `pattern` under the folder key "" (its matching is
/// [`Folders::read_grant`]'s, the one rule).
fn one_grant(pattern: &str) -> Folders {
    let mut f = Folders::default();
    f.0.insert(String::new(), FolderState { on: Vec::new(), reads: BTreeMap::from([(pattern.to_string(), Reads::Allow)]), extra: Map::new() });
    f
}

/// Applied to every vault write that carries the copy ([`write_sealed`]):
///
/// * A grant of `new` without a covered list takes the one `old` (the copy in `vault.bin` before
///   this write) has for the same folder and pattern; without one there either (a copy written
///   before this build), it covers the instances `old` holds that it matches: never one this
///   write adds. A copy that is not written leaves its old grants covering nothing.
/// * Then each list keeps only references `new` holds and patterns `new` grants.
pub(crate) fn keep_covered(old: Option<&Sealed>, new: &mut Sealed) {
    let empty = Sealed::default();
    let base = old.unwrap_or(&empty);
    for (k, f) in new.folders.iter_mut() {
        let FolderSeal { covered, grants, .. } = f;
        for g in grants.iter() {
            if covered.contains_key(g) {
                continue;
            }
            let was = base.folders.get(k).and_then(|o| o.covered.get(g)).cloned().unwrap_or_else(|| base.covering(g));
            covered.insert(g.clone(), was);
        }
    }
    let instances = &new.instances;
    for f in new.folders.values_mut() {
        let FolderSeal { covered, grants, .. } = f;
        covered.retain(|g, _| grants.contains(g));
        for refs in covered.values_mut() {
            refs.retain(|r| instances.contains_key(r));
        }
    }
}

// ---------------------------------------------------------------------------------------
// Previous keys

/// Why the previous values of an instance cannot be restored (see [`previous_refused`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviousRefused {
    /// The copy records another address for them (or the instance has no sealed address now).
    Elsewhere,
    /// No record: stored before Ferrum recorded it (an older vault), or no copy at all.
    Unrecorded,
}

/// Can the previous values of `reference` be restored? Only when the copy records the address
/// they were stored for ([`Sealed::prev_bounds`]) and that is the instance's sealed bound now:
/// None. Else why not (fail closed).
pub fn previous_refused(copy: Option<&Sealed>, reference: &str) -> Option<PreviousRefused> {
    let Some(c) = copy else { return Some(PreviousRefused::Unrecorded) };
    match (c.prev_bounds.get(reference), c.bound(reference)) {
        (Some(e), Bound::Sealed { base }) if *e == base => None,
        (Some(_), _) => Some(PreviousRefused::Elsewhere),
        (None, _) => Some(PreviousRefused::Unrecorded),
    }
}

/// Connections a refusal names; the rest are counted.
const REFUSAL_NAMES: usize = 3;

/// The refusal of Restore Previous Keys: one sentence per case, each naming its connections as the
/// Vault view shows them (`template / project / environment`, escaped; the first
/// [`REFUSAL_NAMES`], then "and N more"), never an address. None when nothing is refused.
pub fn previous_refusal(refused: &[(Reference, PreviousRefused)]) -> Option<String> {
    let names = |why: PreviousRefused| -> Option<String> {
        let all: Vec<String> = refused
            .iter()
            .filter(|(_, w)| *w == why)
            .map(|(r, _)| {
                let mut parts = vec![escape(&r.template)];
                parts.extend(r.project.as_deref().map(escape));
                parts.push(escape(&r.environment));
                parts.join(" / ")
            })
            .collect();
        if all.is_empty() {
            return None;
        }
        let mut s = all.iter().take(REFUSAL_NAMES).cloned().collect::<Vec<_>>().join(", ");
        if all.len() > REFUSAL_NAMES {
            s.push_str(&format!(" and {} more", all.len() - REFUSAL_NAMES));
        }
        Some(s)
    };
    let mut out = Vec::new();
    if let Some(n) = names(PreviousRefused::Elsewhere) {
        out.push(format!("These previous keys were stored for another address and were not restored: {n}."));
    }
    if let Some(n) = names(PreviousRefused::Unrecorded) {
        out.push(format!("These previous keys were stored before Ferrum recorded where they belong (an older vault) and were not restored: {n}. Rotate the key again or forget the previous keys."));
    }
    (!out.is_empty()).then(|| out.join(" "))
}

/// One rule, applied to every vault write that carries the copy ([`write_sealed`]):
/// a key's previous value is kept only for the address it was stored for.
///
/// * A `Set` that keeps the current value as the previous one keeps it only when the instance's
///   sealed bound is the same before (`vault`'s copy) and after (`new`); that bound is recorded in
///   `new.prev_bounds`. Else nothing is kept.
/// * A previous value already stored is forgotten (first in the write, so a `Set` of the same
///   write can keep a fresh one) when its instance's record is not the bound `new` gives it (a
///   moved base: an import, an Edit, the template's base or an environment, a renamed project in
///   the base, a confirmed outside edit, an instance gone). Without a record (a vault written
///   before this was kept) it is forgotten when the bound moves, or when a fresh previous value of
///   the same instance is recorded; else it stays, and Restore refuses it.
/// * Records whose instance has no sealed bound now, or another one, go.
pub(crate) fn previous_rule(vault: &VaultFile, changes: &mut Vec<Change>, new: &mut Sealed) {
    let old = vault.sealed();
    // The records are the vault's, not the caller's: a copy built from the files
    // (Confirm) or from scratch has none. Each is then checked like any other below: a record the
    // caller renamed wins; one that no longer applies goes.
    if let Some(o) = old {
        for (r, e) in &o.prev_bounds {
            new.prev_bounds.entry(r.clone()).or_insert_with(|| e.clone());
        }
    }
    let mut fresh: BTreeMap<String, String> = BTreeMap::new();
    for c in changes.iter_mut() {
        let Change::Set { id, keep_previous: keep @ true, .. } = c else { continue };
        let Some((r, _)) = id.conn_parts() else { continue };
        match (old.map(|o| o.bound(r)), new.bound(r)) {
            (Some(Bound::Sealed { base: was }), Bound::Sealed { base }) if was == base => {
                fresh.insert(r.to_string(), base);
            }
            _ => *keep = false,
        }
    }
    let mut forget = Vec::new();
    for id in vault.ids() {
        if vault.previous(&id).is_none() {
            continue;
        }
        let Some((r, _)) = id.conn_parts() else { continue };
        let now = new.bound(r);
        let keep = match new.prev_bounds.get(r) {
            Some(e) => matches!(&now, Bound::Sealed { base } if base == e),
            None => !fresh.contains_key(r) && old.is_none_or(|o| o.bound(r) == now),
        };
        if !keep {
            forget.push(Change::ForgetPrevious(id.clone()));
        }
    }
    let stale: Vec<String> = new.prev_bounds.iter().filter(|(r, e)| !matches!(new.bound(r), Bound::Sealed { base } if base == **e)).map(|(r, _)| r.clone()).collect();
    for r in stale {
        new.prev_bounds.remove(&r);
    }
    new.prev_bounds.extend(fresh);
    changes.splice(0..0, forget);
}

/// Applied to every vault write that carries the copy ([`write_sealed`]): the switch of the Vault
/// terminals was given for the service a key had then. It goes off (the names of the variables
/// stay) when any address of the key's settings changes, whether or not an environment of it is
/// saved now, when a saved environment's address moves, and when the last saved one goes.
fn terminals_keep_their_address(old: Option<&Sealed>, new: &mut Sealed) {
    let Some(old) = old else { return };
    let address = |u: &str| normalise_base(u).unwrap_or_else(|| u.to_string());
    let addresses = |t: &Template| (address(&t.base_url), t.environments.iter().map(|e| (e.name.clone(), e.base_url.as_deref().map(address))).collect::<Vec<_>>());
    let refs = |c: &Sealed, name: &str| c.instances.keys().filter(|r| r.split('/').next() == Some(name)).cloned().collect::<Vec<_>>();
    let on: BTreeSet<String> = new.terminals.values().flat_map(|f| f.iter().filter(|(_, u)| u.on).map(|(t, _)| t.clone())).collect();
    for name in on {
        // (a name the old copy does not have is a renamed key: a rename moves no address)
        let (Some(was), Some(is)) = (old.templates.get(&name), new.templates.get(&name)) else { continue };
        let saved = refs(old, &name);
        let gone = !saved.is_empty() && refs(new, &name).is_empty();
        let moved = saved.iter().any(|r| new.instances.contains_key(r) && old.bound(r) != new.bound(r));
        if gone || moved || addresses(was) != addresses(is) {
            for f in new.terminals.values_mut() {
                if let Some(u) = f.get_mut(&name) {
                    u.on = false;
                }
                f.retain(|_, u| !u.is_empty());
            }
        }
    }
    new.terminals.retain(|_, f| !f.is_empty());
}

/// The one way the vault service and the import write keys with the copy: [`previous_rule`],
/// [`keep_covered`] and [`terminals_keep_their_address`], then ONE vault write. Without a copy to write, the vault's own copy carries the records (a
/// vault without one, written before the sealed copy existed, is written as it is).
pub(crate) fn write_sealed(vault: &mut VaultFile, mut changes: Vec<Change>, copy: Option<Sealed>) -> Result<(), VaultFileError> {
    let copy = copy.or_else(|| vault.sealed().cloned()).map(|mut c| {
        previous_rule(vault, &mut changes, &mut c);
        keep_covered(vault.sealed(), &mut c);
        terminals_keep_their_address(vault.sealed(), &mut c);
        c
    });
    vault.apply_sealed(changes, copy)
}

/// [`Sealed::bound`] of the instance `i` against the template `t`.
pub fn bound_of(t: &Template, i: &Instance) -> Bound {
    match t.effective_base_url(i).ok().and_then(|u| normalise_base(&u)) {
        Some(base) => Bound::Sealed { base },
        None => Bound::Unsealed,
    }
}

/// A template as the copy holds it: of `limits` only the daily budget kept, unknown members
/// (`extra`, also of each environment) cleared, `openapi` reduced to its `sha256` and `source`
/// (what Refresh reads again: an edit of it is a changed row); every other member kept.
pub fn sealable(t: &Template) -> Template {
    let mut s = t.clone();
    s.limits = Limits { per_day: t.limits.per_day, ..Limits::default() };
    s.extra = Map::new();
    for e in &mut s.environments {
        e.extra = Map::new();
    }
    s.openapi = t.openapi.as_ref().map(|o| OpenApiRef { source: o.source.clone(), fetched: None, sha256: o.sha256.clone(), operations: None, extra: Map::new() });
    s
}

/// What a form of the instance `i` opened on: the SHA-256 of its sealed
/// fields (label, base URL, variables, plain values). A save carries it; the service compares
/// it with the copy's own entry, so a form started from values the copy does not hold cannot
/// save them.
pub fn instance_digest(i: &Instance) -> String {
    sealed_instance_digest(&SealedInstance::of(i))
}

/// [`instance_digest`] of the copy's own entry.
pub fn sealed_instance_digest(s: &SealedInstance) -> String {
    json_digest(s).1
}

/// What a template form opened on: the SHA-256 of [`sealable`] of it,
/// without the OpenAPI reference (a save never takes the form's: only Attach and Remove
/// change it). The same for the files' template and for the copy's.
pub fn template_digest(t: &Template) -> String {
    let mut s = sealable(t);
    s.openapi = None;
    json_digest(&s).1
}

/// A copy sealed before the document's source was: the copy's `openapi` has the
/// files' digest and an empty source while the files name one. That source is not confirmed
/// (a row the review adopts), never a change and never taken in silently.
fn unsealed_source<'a>(copy: &Template, file: &'a Template) -> Option<&'a str> {
    let (c, f) = (copy.openapi.as_ref()?, file.openapi.as_ref()?);
    (c.source.is_empty() && !f.source.is_empty() && c.sha256 == f.sha256).then_some(f.source.as_str())
}

/// The file's template is the one the copy holds (`sealable(file) == *copy`), a source the
/// copy was sealed without (see [`unsealed_source`]) and a budget only the file holds (it
/// applies as it is, and has its own row or is taken by [`adopt_budgets`]) left aside: agents
/// are not refused for either.
pub fn same_as_sealed(file: &Template, copy: &Template) -> bool {
    let mut s = sealable(file);
    if copy.limits.per_day.is_none() {
        s.limits.per_day = None;
    }
    if s == *copy {
        return true;
    }
    if unsealed_source(copy, file).is_none() {
        return false;
    }
    if let Some(o) = s.openapi.as_mut() {
        o.source = String::new();
    }
    s == *copy
}

/// A document's source as shown: a URL (it starts with `http://` or `https://`, any case)
/// without user info or fragment; anything else is a path, shown whole. Escaped.
fn show_source(s: &str) -> String {
    let lower = s.get(..8).unwrap_or(s).to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") { show_base(s) } else { escape(s) }
}

/// One read of a CA file: a regular file of at most 1 MiB (larger or unreadable: Err).
pub fn read_ca(path: &Path) -> io::Result<Vec<u8>> {
    if !std::fs::metadata(path)?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // never wait on a FIFO swapped in after the check
        o.custom_flags(libc::O_NONBLOCK);
    }
    let f = o.open(path)?;
    if !f.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    let mut b = Vec::new();
    f.take(MAX_CA_FILE + 1).read_to_end(&mut b)?;
    if b.len() as u64 > MAX_CA_FILE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "larger than 1 MiB"));
    }
    Ok(b)
}

/// One read of a CA file ([`read_ca`]) and the SHA-256 (hex) of those bytes.
pub fn ca_digest(path: &Path) -> io::Result<String> {
    read_ca(path).map(|b| sha256_hex(&b))
}

/// A base URL as keys are bound to it: parsed (host lower case and in ASCII form, default
/// port omitted); None for one with user info or a fragment, or one that does not parse.
pub fn normalise_base(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if !u.username().is_empty() || u.password().is_some() || u.fragment().is_some() || u.host_str().is_none() {
        return None;
    }
    Some(u.to_string())
}

/// The daily budget agents' calls are judged on: the stricter of the copy's and the files'
/// (None, no budget, is the loosest). The files can lower a key's budget, never raise or remove it.
pub fn stricter_budget(copy: Option<u32>, file: Option<u32>) -> Option<u32> {
    match (copy, file) {
        (Some(c), Some(f)) => Some(c.min(f)),
        (c, f) => c.or(f),
    }
}

/// The first time a vault is opened by a build that keeps budgets in the copy, the copy
/// takes each key's budget from the files, once: a template of it without a budget gets the
/// one `files` hold for it, and the copy is marked as holding the budgets
/// ([`Sealed::budgets_to_take`] cleared). It only adds a budget where the copy has none (the stricter
/// direction, which needs no confirmation). A copy that is marked is left as it is: from
/// then on a budget only the files hold applies to agents at once and is a row to confirm,
/// never taken silently. True: the copy changed.
pub fn adopt_budgets(copy: &mut Sealed, files: &Connections) -> bool {
    if !copy.budgets_to_take {
        return false;
    }
    for (name, t) in copy.templates.iter_mut() {
        if t.limits.per_day.is_none() {
            t.limits.per_day = files.template(name).and_then(|f| f.limits.per_day);
        }
    }
    copy.budgets_to_take = false;
    true
}

/// [`adopt_budgets`] has not run on `copy` yet.
pub fn budgets_to_adopt(copy: &Sealed) -> bool {
    copy.budgets_to_take
}

/// The field text of the row of a key's daily budget.
pub const BUDGET_ROW: &str = "calls per 24 hours";

/// One difference between the files and the copy. See [`drift`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Drift {
    /// The field: `catalogs: fixed headers X-Api`, `catalogs/catalog/tst: base URL`,
    /// `folder "/w": catalogs switch`. Escaped (control, bidi and zero-width characters
    /// as `\u{..}`), never cut: folder keys, grant patterns and header names are shown whole.
    pub what: String,
    /// The copy's value ([`NOT_CONFIRMED`] when the copy does not have the entry).
    pub was: String,
    /// The files' value ([`NONE`] when the files do not have it).
    pub now: String,
    /// SHA-256 (hex) of the canonical JSON of the field and its two whole values, whatever
    /// the shown text leaves out (a cut, user info of a URL): the review's digest covers it.
    pub hash: String,
    /// The copy has the entry (a missing file side included): saving is refused.
    pub changed: bool,
    /// Confirming this row turns a folder switch or a read grant on (a vault written before
    /// the sealed copy existed only): it is adopted only when the user ticked it (`ConfirmSettings.allow`). These
    /// rows come first in the list. A vault with a copy never adopts a switch or grant
    /// only `folders.json` has: its row says it will be removed.
    pub grants_access: bool,
    /// The instance may have stored keys: decided from the ids in `vault.bin` (never from
    /// the files), and true when they cannot be read (the vault locked).
    pub has_keys: bool,
    /// Confirming this row deletes the instance's keys (it is missing from the files).
    pub removes_keys: bool,
}

/// `s` with control, bidi and zero-width characters written as `\u{..}`.
pub(crate) fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_control() || crate::hub::is_format_char(c) {
            o.push_str(&format!("\\u{{{:x}}}", c as u32));
        } else {
            o.push(c);
        }
    }
    o
}

/// Text escaped and cut at 200 characters, saying so with the whole count when cut.
fn cut(s: &str) -> String {
    let n = s.chars().count();
    if n <= SHOWN_CHARS {
        return escape(s);
    }
    let head: String = s.chars().take(SHOWN_CHARS).collect();
    format!("{}… ({n} characters)", escape(&head))
}

/// A base URL as shown, never cut: no user info, no fragment, the host in ASCII form
/// (placeholders kept; a host that does not parse is shown escaped as it is).
fn show_base(s: &str) -> String {
    let Some(i) = s.find("://") else { return escape(s) };
    let (scheme, rest) = (&s[..i + 3], &s[i + 3..]);
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if (h.ends_with(']') || !h.contains(':')) && p.bytes().all(|b| b.is_ascii_digit()) => (h, format!(":{p}")),
        _ => (authority, String::new()),
    };
    let host = url::Host::parse(host).map(|h| h.to_string()).unwrap_or_else(|_| host.to_ascii_lowercase());
    let tail = tail.split('#').next().unwrap_or("");
    escape(&format!("{scheme}{host}{port}{tail}"))
}

fn label_of(member: &str) -> &str {
    match member {
        "description" => "description",
        "base_url" => "base URL",
        "has_projects" => "projects",
        "auth" => "auth",
        "extra_secret_headers" => "secret headers",
        "methods" => "methods",
        "read_posts" => "read POSTs",
        "fixed_headers" => "fixed headers",
        "agent_headers" => "agent headers",
        "test" => "test request",
        "notes" => "notes",
        "proposed" => "proposal mark",
        "openapi" => "OpenAPI document",
        "allow_http" => "plain HTTP",
        "allow_encoded_slash" => "encoded slashes",
        "ca_file" => "CA file",
        "log_bodies" => "log bodies",
        "log_query_values" => "log query values",
        "allow_in_routines" => "routines",
        "vars" => "variables",
        "path_rules" => "path rules",
        m => m,
    }
}

/// Members shown one row per item (an object's keys, a list's positions from 1), each
/// item whole: what decides where a key goes or what an agent may send is never cut.
const ITEMISED: [&str; 9] = ["auth", "extra_secret_headers", "methods", "read_posts", "fixed_headers", "agent_headers", "test", "vars", "path_rules"];

/// The copy's side of a path rule that only the files hold while the copy has none for the
/// key: the rules are not applied, and until the user confirms every read of the key asks.
pub const RULES_DROPPED: &str = "(dropped from the confirmed settings: every read asks until you confirm)";

/// One path rule as shown: `GET /customers/* -> allow`, whole and escaped (anything that is
/// not a rule of that shape as its JSON).
fn rule_item(v: Option<&Value>) -> String {
    let text = |m: &str| v.and_then(|v| v.get(m)).and_then(Value::as_str);
    match (v, text("method"), text("path"), text("then")) {
        (Some(Value::Object(o)), Some(method), Some(path), Some(then)) if o.len() == 3 => escape(&format!("{method} {path} -> {then}")),
        _ => item(v),
    }
}

/// Members whose text is only shown to people (cut past 200 characters, saying so).
const PROSE: [&str; 2] = ["description", "notes"];

/// A member's value as shown.
fn show(member: &str, v: Option<&Value>) -> String {
    let Some(v) = v else { return NONE.into() };
    match (member, v) {
        (_, Value::Null) => NONE.into(),
        ("base_url", Value::String(s)) => show_base(s),
        ("openapi", Value::Object(o)) => match (o.get("sha256").and_then(Value::as_str), o.get("source").and_then(Value::as_str).filter(|s| !s.is_empty())) {
            (Some(h), Some(src)) => format!("{} from {}", escape(h), show_source(src)),
            (Some(h), None) => escape(h),
            (None, _) => NONE.into(),
        },
        (m, Value::String(s)) if PROSE.contains(&m) => cut(s),
        (_, v) => item(Some(v)),
    }
}

/// One item, whole and escaped.
fn item(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => NONE.into(),
        Some(Value::String(s)) => escape(s),
        Some(v) => escape(&v.to_string()),
    }
}

/// The items of an itemised member: (name, value), objects by key, lists by position.
fn items(v: Option<&Value>) -> Vec<(String, &Value)> {
    match v {
        Some(Value::Object(o)) => o.iter().map(|(k, v)| (k.clone(), v)).collect(),
        Some(Value::Array(a)) => a.iter().enumerate().map(|(i, v)| ((i + 1).to_string(), v)).collect(),
        _ => Vec::new(),
    }
}

fn members(t: &Template) -> Map<String, Value> {
    match serde_json::to_value(t) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

/// Members compared with their own rows elsewhere, or never.
const SKIPPED: [&str; 3] = ["name", "limits", "environments"];

/// The rows being built, within [`MAX_DRIFT_ROWS`] and [`MAX_DRIFT_BYTES`].
struct Out {
    rows: Vec<Drift>,
    bytes: usize,
    /// Rows past the bounds: their count, whether one is changed, and the SHA-256 of their
    /// canonical JSON in order (the summing row's hash).
    more: usize,
    more_changed: bool,
    more_hash: ring::digest::Context,
    /// The template or reference whose rows are being built (None: no owner).
    owner: Option<String>,
    unshown: BTreeSet<String>,
    access: BTreeMap<String, (String, String, bool)>,
}

/// `io::Write` into a digest (a value hashed as its JSON, never held whole).
struct HashW<'a>(&'a mut ring::digest::Context);

impl io::Write for HashW<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.update(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn hex(d: ring::digest::Digest) -> String {
    d.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-256 (hex) and length of the canonical JSON of `v`, streamed.
fn json_digest(v: &impl Serialize) -> (usize, String) {
    struct Counted<'a>(HashW<'a>, usize);
    impl io::Write for Counted<'_> {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.1 += b.len();
            self.0.write(b)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut c = ring::digest::Context::new(&ring::digest::SHA256);
    let mut w = Counted(HashW(&mut c), 0);
    let _ = serde_json::to_writer(&mut w, v);
    let n = w.1;
    (n, hex(c.finish()))
}

impl Out {
    fn new() -> Out {
        Out { rows: Vec::new(), bytes: 0, more: 0, more_changed: false, more_hash: ring::digest::Context::new(&ring::digest::SHA256), owner: None, unshown: BTreeSet::new(), access: BTreeMap::new() }
    }

    /// Past a bound: every later row is summed up too.
    fn full(&self) -> bool {
        self.more > 0 || self.rows.len() >= MAX_DRIFT_ROWS
    }

    /// A row. `raw` is the field's two whole values (copy, files) for the row's hash. None:
    /// past the bounds, summed up (its owner is then not confirmed).
    fn push(&mut self, what: String, was: String, now: String, changed: bool, raw: Value) -> Option<&mut Drift> {
        let shown = escape(&what);
        let size = shown.len() + was.len() + now.len();
        if self.full() || self.bytes + size > MAX_DRIFT_BYTES {
            self.past(&serde_json::json!([what, raw]), changed);
            return None;
        }
        self.bytes += size;
        let hash = row_hash(&what, &raw);
        self.rows.push(Drift { what: shown, was, now, hash, changed, grants_access: false, has_keys: false, removes_keys: false });
        self.rows.last_mut()
    }

    /// One thing past the bounds (`v`: its whole values).
    fn past(&mut self, v: &impl Serialize, changed: bool) {
        self.more += 1;
        self.more_changed |= changed;
        let _ = serde_json::to_writer(HashW(&mut self.more_hash), v);
        if let Some(o) = &self.owner {
            self.unshown.insert(o.clone());
        }
    }

    fn finish(mut self) -> DriftList {
        // The rows that would grant access come first (each is ticked on its own).
        self.rows.sort_by_key(|d| !d.grants_access);
        if self.more > 0 {
            let what = format!("{} more differences not shown", self.more);
            let hash = row_hash(&what, &serde_json::json!([hex(self.more_hash.finish())]));
            self.rows.push(Drift { what, was: NOT_CONFIRMED.into(), now: NOT_SHOWN.into(), hash, changed: self.more_changed, grants_access: false, has_keys: false, removes_keys: false });
        }
        DriftList { rows: self.rows, unshown: self.unshown, access: self.access }
    }
}

/// The drift list and what Confirm needs that its rows do not say.
#[derive(Clone, Debug, Default)]
pub struct DriftList {
    pub rows: Vec<Drift>,
    /// Templates and references with a row past the bounds: Confirm leaves them as the copy
    /// has them.
    pub unshown: BTreeSet<String>,
    /// Each row that may grant access, by hash: (folder, switch or grant, is a grant).
    pub access: BTreeMap<String, (String, String, bool)>,
}

/// A row's hash: SHA-256 of the canonical JSON of its field and its whole values.
fn row_hash(what: &str, raw: &Value) -> String {
    sha256_hex(&serde_json::to_vec(&serde_json::json!([what, raw])).unwrap_or_default())
}

fn env_rows(out: &mut Out, name: &str, copy: Option<&Template>, file: Option<&Template>) {
    let names = |t: Option<&Template>| t.map(|t| t.environments.iter().map(|e| e.name.clone()).collect::<Vec<_>>());
    let (cn, fnames) = (names(copy), names(file));
    let changed = copy.is_some();
    // names are a-z, 0-9 and -: the join is unambiguous (and the hash has the lists)
    let list = |n: &Option<Vec<String>>, missing: &str| n.as_ref().map_or(missing.to_string(), |v| v.join(", "));
    if cn != fnames {
        out.push(format!("{name}: environments"), list(&cn, NOT_CONFIRMED), list(&fnames, NONE), changed, serde_json::json!([cn, fnames]));
    }
    let mut all: Vec<String> = cn.clone().unwrap_or_default();
    for e in fnames.unwrap_or_default() {
        if !all.contains(&e) {
            all.push(e);
        }
    }
    for e in all {
        let ce = copy.and_then(|t| t.environment(&e));
        let fe = file.and_then(|t| t.environment(&e));
        let was_missing = if copy.is_none() { NOT_CONFIRMED } else { NONE };
        let fields: [(&str, Option<String>, Option<String>, Value); 3] = [
            ("protected", ce.map(|x| if x.protected { "yes" } else { "no" }.to_string()), fe.map(|x| if x.protected { "yes" } else { "no" }.to_string()), serde_json::json!([ce.map(|x| x.protected), fe.map(|x| x.protected)])),
            ("reads", ce.map(|x| reads(x.reads)), fe.map(|x| reads(x.reads)), serde_json::json!([ce.map(|x| reads(x.reads)), fe.map(|x| reads(x.reads))])),
            (
                "base URL",
                ce.map(|x| x.base_url.as_deref().map_or(NONE.to_string(), show_base)),
                fe.map(|x| x.base_url.as_deref().map_or(NONE.to_string(), show_base)),
                serde_json::json!([ce.map(|x| &x.base_url), fe.map(|x| &x.base_url)]),
            ),
        ];
        for (field, c, f, raw) in fields {
            let raw_differs = match (ce, fe) {
                (Some(a), Some(b)) => match field {
                    "protected" => a.protected != b.protected,
                    "reads" => a.reads != b.reads,
                    _ => a.base_url != b.base_url,
                },
                _ => true,
            };
            if raw_differs {
                let was = c.unwrap_or_else(|| was_missing.to_string());
                let now = f.unwrap_or_else(|| NONE.to_string());
                out.push(format!("{name}: environment {e} {field}"), was, now, changed, raw);
            }
        }
    }
}

fn reads(r: Reads) -> String {
    match r {
        Reads::Ask => "ask".into(),
        Reads::Allow => "allow".into(),
    }
}

fn template_rows(out: &mut Out, name: &str, copy: Option<&Template>, file: Option<&Template>, sealed: Option<&Sealed>, keyed: Option<&BTreeSet<String>>, ca_bytes: &dyn Fn(&str) -> Option<Vec<u8>>) {
    let Some(file) = file else {
        if let Some(c) = copy {
            // Confirming it deletes the keys of every instance of it in `vault.bin`.
            if let Some(d) = out.push(format!("{name}: template"), "present".into(), NONE.into(), true, serde_json::json!([c, null])) {
                d.removes_keys = true;
                d.has_keys = keyed.is_none_or(|k| k.iter().any(|r| r.split('/').next() == Some(name)));
            }
        }
        return;
    };
    let fm = members(&sealable(file));
    let raw = members(file);
    let cm = copy.map(members).unwrap_or_default();
    let changed = copy.is_some();
    // Every member of the copy (struct members and any a newer build sealed), and every
    // struct member of the file; a member only in the file's unknown ones is not compared.
    let mut keys: Vec<&String> = cm.keys().collect();
    for k in fm.keys() {
        if !cm.contains_key(k) {
            keys.push(k);
        }
    }
    for k in keys {
        if SKIPPED.contains(&k.as_str()) {
            continue;
        }
        let c = cm.get(k);
        let f = fm.get(k).or_else(|| raw.get(k));
        if copy.is_some() && c == f {
            continue;
        }
        // A copy sealed before sources were: the source is not confirmed, not a change.
        if k == "openapi"
            && let Some(src) = copy.and_then(|ct| unsealed_source(ct, file))
        {
            out.push(format!("{name}: OpenAPI document source"), NOT_CONFIRMED.into(), show_source(src), false, serde_json::json!([c, f]));
            continue;
        }
        let label = label_of(k);
        if ITEMISED.contains(&k.as_str()) {
            let (ci, fi) = (items(c), items(f));
            if copy.is_none() && fi.is_empty() {
                out.push(format!("{name}: {label}"), NOT_CONFIRMED.into(), NONE.into(), false, serde_json::json!([null, f]));
                continue;
            }
            // one lookup per item (a list of 100 000 is linear)
            let (cmap, fmap): (BTreeMap<&String, &Value>, BTreeMap<&String, &Value>) = (ci.iter().map(|(n, v)| (n, *v)).collect(), fi.iter().map(|(n, v)| (n, *v)).collect());
            let mut subs: Vec<&String> = ci.iter().map(|(n, _)| n).collect();
            for (n, _) in &fi {
                if !cmap.contains_key(n) {
                    subs.push(n);
                }
            }
            for sub in subs {
                let cv = cmap.get(sub).copied();
                let fv = fmap.get(sub).copied();
                if copy.is_some() && cv == fv {
                    continue;
                }
                let rules = k == "path_rules";
                let shown = |v: Option<&Value>| if rules { rule_item(v) } else { item(v) };
                let was = if copy.is_none() {
                    NOT_CONFIRMED.to_string()
                } else if rules && ci.is_empty() {
                    RULES_DROPPED.to_string()
                } else {
                    shown(cv)
                };
                out.push(format!("{name}: {label} {sub}"), was, shown(fv), changed, serde_json::json!([cv, fv]));
            }
            continue;
        }
        let was = if copy.is_none() { NOT_CONFIRMED.to_string() } else { show(k, c) };
        out.push(format!("{name}: {label}"), was, show(k, f), changed, serde_json::json!([c, f]));
    }
    // The daily budget, the one sealed member of `limits`.
    // (a copy that does not hold budgets yet takes the file's when the vault opens,
    // [`adopt_budgets`]: no row until then)
    let (c, f) = (copy.map(|t| t.limits.per_day), file.limits.per_day);
    let to_adopt = c == Some(None) && sealed.is_some_and(|s| s.budgets_to_take);
    if !to_adopt && c.map_or(f.is_some(), |c| c != f) {
        let shown = |n: Option<u32>| n.map_or(NONE.to_string(), |n| n.to_string());
        out.push(format!("{name}: {BUDGET_ROW}"), c.map_or(NOT_CONFIRMED.to_string(), shown), shown(f), changed, serde_json::json!([c.flatten(), f]));
    }
    env_rows(out, name, copy, Some(file));
    if let Some(p) = &file.ca_file {
        let now = ca_bytes(p).map(|b| sha256_hex(&b));
        let was = sealed.filter(|_| copy.is_some()).and_then(|s| s.ca.get(p)).cloned();
        if copy.is_none() || was != now {
            let whole = |h: &Option<String>, missing: &str| h.as_ref().map_or(missing.to_string(), |h| format!("{} {}", escape(p), escape(h)));
            let shown_was = if copy.is_none() { NOT_CONFIRMED.to_string() } else { whole(&was, NONE) };
            out.push(format!("{name}: CA file content"), shown_was, whole(&now, "(unreadable)"), changed, serde_json::json!([p, was, now]));
        }
    }
}

fn instance_rows(out: &mut Out, r: &str, copy: Option<&SealedInstance>, file: Option<&Instance>, has_keys: bool) {
    let start = out.rows.len();
    match (copy, file) {
        (Some(c), None) => {
            if let Some(d) = out.push(format!("{r}: instance"), "present".into(), NONE.into(), true, serde_json::json!([c, null])) {
                d.removes_keys = true;
            }
        }
        (c, Some(f)) => {
            let f = SealedInstance::of(f);
            let changed = c.is_some();
            let was = |s: String| if c.is_some() { s } else { NOT_CONFIRMED.to_string() };
            let cs = c.cloned().unwrap_or_default();
            let opt = |v: &Option<String>, base: bool| match v {
                Some(s) if base => show_base(s),
                Some(s) => cut(s),
                None => NONE.to_string(),
            };
            if (c.is_none() || cs.label != f.label) && (c.is_some() || f.label.is_some()) {
                out.push(format!("{r}: label"), was(opt(&cs.label, false)), opt(&f.label, false), changed, serde_json::json!([cs.label, f.label]));
            }
            if c.is_none() || cs.base_url != f.base_url {
                out.push(format!("{r}: base URL"), was(opt(&cs.base_url, true)), opt(&f.base_url, true), changed, serde_json::json!([cs.base_url, f.base_url]));
            }
            // one row per variable and per plain value, each whole
            for (field, cm, fm) in [("variable", &cs.vars, &f.vars), ("user name", &cs.plain, &f.plain)] {
                let keys: BTreeSet<&String> = cm.keys().chain(fm.keys()).collect();
                for k in keys {
                    let (cv, fv) = (cm.get(k), fm.get(k));
                    if c.is_some() && cv == fv {
                        continue;
                    }
                    let show = |v: Option<&String>| v.map_or(NONE.to_string(), |s| escape(s));
                    out.push(format!("{r}: {field} {k}"), was(show(cv)), show(fv), changed, serde_json::json!([cv, fv]));
                }
            }
        }
        (None, None) => {}
    }
    for d in &mut out.rows[start..] {
        d.has_keys = has_keys;
    }
}

/// A folder key as rows name it: quoted after `folder `, so no key passes as a template's
/// or an instance's row (their names have no space or quote); its `\` and `"` are written
/// `\\` and `\"`, so no key passes as another folder's row either.
fn folder_name(k: &str) -> String {
    format!("folder \"{}\"", k.replace('\\', "\\\\").replace('"', "\\\""))
}

/// What a switch or grant only `folders.json` has shows when the vault has a copy: Confirm
/// removes it (it never enters the copy).
pub const ADDED_OUTSIDE: &str = "on (added outside Ferrum; will be removed)";
/// The same for a read grant.
pub const GRANT_ADDED_OUTSIDE: &str = "allow (added outside Ferrum; will be removed)";

/// The name and raw values of the row of a switch (`grant: false`) or read grant only
/// `folders.json` has; `copyless`: the vault has no copy (the row may grant access).
fn access_row(k: &str, item: &str, grant: bool, copyless: bool) -> (String, Value) {
    let what = if grant { format!("{}: read grant {item}", folder_name(k)) } else { format!("{}: {item} switch", folder_name(k)) };
    let raw = if copyless { serde_json::json!([k, item, false, true]) } else { serde_json::json!([k, item, false, true, "removed"]) };
    (what, raw)
}

/// How a `folders.json` entry is read (`folder_rows`, [`of_files`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Entry {
    /// Within the bounds: a row per switch and grant only the file has.
    Items,
    /// Over a bound of `model::MAX_FOLDER_TEXT` or `MAX_FOLDER_ITEMS`: one row, never adopted.
    Oversized,
    /// Past the first `model::MAX_FOLDERS` entries the copy does not have: one row for them
    /// all, never adopted.
    Excess,
}

/// Each entry of `folders` by key (one pass; entries the copy has are never `Excess`).
fn entries<'a>(folders: &'a Folders, copy: &BTreeMap<String, FolderSeal>) -> BTreeMap<&'a str, Entry> {
    let mut outside = 0usize;
    let mut m = BTreeMap::new();
    for (k, f) in &folders.0 {
        let in_copy = copy.contains_key(k);
        if !in_copy {
            outside += 1;
        }
        let e = if !in_copy && outside > MAX_FOLDERS {
            Entry::Excess
        } else if f.oversized(k) {
            Entry::Oversized
        } else {
            Entry::Items
        };
        m.insert(k.as_str(), e);
    }
    m
}

fn folder_rows(out: &mut Out, folders: &Folders, sealed: Option<&Sealed>) {
    let empty = BTreeMap::new();
    let copy = sealed.map_or(&empty, |s| &s.folders);
    let copyless = sealed.is_none();
    let kinds = entries(folders, copy);
    let keys: BTreeSet<&String> = copy.keys().chain(folders.0.keys()).collect();
    let mut excess = (0usize, ring::digest::Context::new(&ring::digest::SHA256));
    for k in keys {
        let file = folders.0.get(k);
        let kind = kinds.get(k.as_str()).copied().unwrap_or(Entry::Items);
        if kind == Entry::Excess {
            excess.0 += 1;
            let _ = serde_json::to_writer(HashW(&mut excess.1), &(k, file));
            continue;
        }
        // A grant the copy has and the file does not: off for agents (on needs both), and
        // Confirm takes it out of the copy. (On in the copy and off in folders.json: no row.)
        if let Some(c) = copy.get(k) {
            for g in &c.grants {
                if file.is_none_or(|f| f.reads.get(g) != Some(&Reads::Allow)) {
                    out.push(format!("{}: read grant {g}", folder_name(k)), "allow".into(), NONE.into(), true, serde_json::json!([k, g, true, false]));
                }
            }
        }
        let Some(f) = file else { continue };
        if kind == Entry::Oversized {
            // One fixed-size row; its hash covers the whole entry.
            let (n, digest) = json_digest(&(k, f));
            let what = if f.too_long(k) { format!("a folder entry of {n} bytes") } else { format!("a folder entry with {} items", f.on.len() + f.reads.len()) };
            out.push(what, NONE.into(), OUTSIDE_REMOVED.into(), false, serde_json::json!([digest, "removed"]));
            continue;
        }
        if out.full() {
            // A row per item would only be summed up: the entry is, once.
            out.past(&(k, f), false);
            continue;
        }
        let con: BTreeSet<&String> = copy.get(k).map(|c| c.on.iter().collect()).unwrap_or_default();
        let mut seen: BTreeSet<&String> = BTreeSet::new();
        for t in &f.on {
            if !con.contains(t) && seen.insert(t) {
                access_rows(out, k, t, false, copyless);
            }
        }
        let cg: BTreeSet<&String> = copy.get(k).map(|c| c.grants.iter().collect()).unwrap_or_default();
        for (g, r) in &f.reads {
            if *r == Reads::Allow && !cg.contains(g) {
                access_rows(out, k, g, true, copyless);
            }
        }
    }
    if excess.0 > 0 {
        let what = format!("{} more folders", excess.0);
        out.push(what, NONE.into(), OUTSIDE_REMOVED.into(), false, serde_json::json!([hex(excess.1.finish()), "removed"]));
    }
}

/// The row of a switch or grant only `folders.json` has.
fn access_rows(out: &mut Out, k: &str, item: &str, grant: bool, copyless: bool) {
    let (what, raw) = access_row(k, item, grant, copyless);
    if copyless {
        if let Some(d) = out.push(what, NOT_CONFIRMED.into(), if grant { "allow" } else { "on" }.into(), false, raw) {
            d.grants_access = true;
            let h = d.hash.clone();
            out.access.insert(h, (k.to_string(), item.to_string(), grant));
        }
    } else {
        out.push(what, NONE.into(), if grant { GRANT_ADDED_OUTSIDE } else { ADDED_OUTSIDE }.into(), false, raw);
    }
}

/// The templates whose sealed instances' bases (the whole normalised base URL, its path
/// included: the agent is confined to the path, so a new path is a new destination) move when
/// the copy becomes the files: their switches and read grants go at Confirm.
pub fn moved_templates(old: &Sealed, files: &Connections) -> BTreeSet<String> {
    let by_ref = file_instances(files);
    let mut moved = BTreeSet::new();
    for (r, ci) in &old.instances {
        let (Ok(x), Some(fi)) = (Reference::parse(r), by_ref.get(r)) else { continue };
        let (Some(ct), Some(ft)) = (old.templates.get(&x.template), files.template(&x.template)) else { continue };
        if bound_of(ct, &ci.to_instance(&x)) != bound_of(&sealable(ft), &SealedInstance::of(fi).to_instance(&x)) {
            moved.insert(x.template);
        }
    }
    moved
}

/// The templates with a switch or read grant in `folders` (one pass).
fn templates_with_access(folders: &Folders) -> BTreeSet<&str> {
    let mut m = BTreeSet::new();
    for f in folders.0.values() {
        m.extend(f.on.iter().map(String::as_str));
        m.extend(f.reads.keys().filter_map(|g| g.split('/').next()));
    }
    m
}

/// Every difference between the files and the copy, one row per field (see [`Drift`]).
/// `sealed: None` (a vault written before the sealed copy existed) is an empty copy here. `keyed`: the references
/// with secrets in `vault.bin` (None: not known, every instance may have keys). `ca_bytes`
/// reads a CA file once (None: unreadable). Bounded: see [`drift_list`].
pub fn drift(files: &Connections, folders: &Folders, sealed: Option<&Sealed>, keyed: Option<&BTreeSet<String>>, ca_bytes: &dyn Fn(&str) -> Option<Vec<u8>>) -> Vec<Drift> {
    drift_list(files, folders, sealed, keyed, ca_bytes).rows
}

/// [`drift`] with what Confirm needs. At most [`MAX_DRIFT_ROWS`] rows and [`MAX_DRIFT_BYTES`]
/// of text, then ONE row for the rest ([`NOT_SHOWN`]); a `folders.json` entry over a bound
/// of `model` is one row. Linear in the size of the files.
pub fn drift_list(files: &Connections, folders: &Folders, sealed: Option<&Sealed>, keyed: Option<&BTreeSet<String>>, ca_bytes: &dyn Fn(&str) -> Option<Vec<u8>>) -> DriftList {
    let mut out = Out::new();
    if sealed.is_none() {
        // A vault written by an older version: nothing is confirmed until the user reviewed it once.
        out.push(CONFIRM_ONCE.into(), NOT_CONFIRMED.into(), CONFIRM_ONCE_NOW.into(), false, Value::Null);
    }
    // Vault in Agent Mode on in the file and not in the copy: first (it decides whether a whole
    // kind of window gets the hub). Changed when there is a copy (no row of a vault written before
    // the sealed copy existed is). Never tickable: neither answer adopts it as on. On in the copy and off in the file:
    // no row (off for agents; the open adopts it).
    let copy_on = sealed.is_some_and(|s| s.agent_mode);
    if files.agent_mode && !copy_on {
        let was = if sealed.is_some() { "off" } else { NOT_CONFIRMED };
        out.push(AGENT_MODE_ROW.into(), was.into(), "on".into(), sealed.is_some(), serde_json::json!([copy_on, true]));
    }
    let empty = Sealed::default();
    let s = sealed.unwrap_or(&empty);
    let mut names: Vec<&str> = s.templates.keys().map(String::as_str).collect();
    for t in &files.templates {
        if !s.templates.contains_key(&t.name) {
            names.push(&t.name);
        }
    }
    for name in names {
        out.owner = Some(name.to_string());
        template_rows(&mut out, name, s.templates.get(name), files.template(name), Some(s), keyed, ca_bytes);
    }
    let by_ref = file_instances(files);
    let mut refs: Vec<String> = s.instances.keys().cloned().collect();
    for r in by_ref.keys() {
        if !s.instances.contains_key(r) {
            refs.push(r.clone());
        }
    }
    for r in refs {
        let has_keys = keyed.is_none_or(|k| k.contains(&r));
        out.owner = Some(r.clone());
        instance_rows(&mut out, &r, s.instances.get(&r), by_ref.get(&r).copied(), has_keys);
    }
    out.owner = None;
    if let Some(c) = sealed {
        let moved = moved_templates(c, files);
        let in_files = if moved.is_empty() { BTreeSet::new() } else { templates_with_access(folders) };
        for t in moved {
            let in_terminals = c.terminals.values().any(|f| f.get(&t).is_some_and(|u| u.on));
            if in_terminals || c.folders.values().any(|f| f.on.contains(&t) || f.grants.iter().any(|g| g.split('/').next() == Some(t.as_str()))) || in_files.contains(t.as_str()) {
                out.push(format!("{t}: folder switches"), "on".into(), format!("switches for {t} will be turned off"), true, serde_json::json!([t, "switches off"]));
            }
        }
    }
    folder_rows(&mut out, folders, sealed);
    out.finish()
}

/// The rows a save on the template `template` (and the instances `instances`) needs the user
/// to have seen: the template's rows when the copy does not have it, and each instance's
/// when the copy does not have it but the files do.
pub fn review(files: &Connections, folders: &Folders, sealed: Option<&Sealed>, keyed: Option<&BTreeSet<String>>, ca_bytes: &dyn Fn(&str) -> Option<Vec<u8>>, template: &str, instances: &[Reference]) -> Vec<Drift> {
    let has_t = sealed.is_some_and(|s| s.templates.contains_key(template));
    let t_prefix = format!("{template}: ");
    let i_prefixes: Vec<String> = instances
        .iter()
        .filter(|r| !sealed.is_some_and(|s| s.instances.contains_key(&r.to_string())) && files.instance(r).is_some())
        .map(|r| format!("{r}: "))
        .collect();
    drift(files, folders, sealed, keyed, ca_bytes)
        .into_iter()
        .filter(|d| !d.changed && ((!has_t && d.what.starts_with(&t_prefix)) || i_prefixes.iter().any(|p| d.what.starts_with(p.as_str()))))
        .collect()
}

/// SHA-256 (hex) of the canonical JSON of the list (each row's `hash` included: the whole
/// values, not only the text shown).
pub fn drift_digest(d: &[Drift]) -> String {
    sha256_hex(&serde_json::to_vec(d).unwrap_or_default())
}

/// The files' instances by reference (one lookup each, at 10 000 instances too).
fn file_instances(files: &Connections) -> BTreeMap<String, &Instance> {
    files.instances.iter().map(|i| (i.reference().to_string(), i)).collect()
}

/// The copy's template `name` as calls use it: the copy's members, and the files' `limits`
/// (not sealed: the worst an edit does is more or fewer requests at a time to the same sealed
/// address; the defaults when the files lack the template) but the daily budget, which is the
/// stricter of the copy's and the files' ([`stricter_budget`]). A key whose path rules only the
/// files hold gets the one rule that matches nothing (`PathRule::matches_nothing`).
pub fn template_for_calls(sealed: &Sealed, files: &Connections, name: &str) -> Option<Template> {
    let mut t = sealed.templates.get(name)?.clone();
    t.name = name.to_string();
    let budget = t.limits.per_day;
    t.limits = files.template(name).map(|f| f.limits).unwrap_or_default();
    t.limits.per_day = stricter_budget(budget, t.limits.per_day);
    // Path rules come from the copy only: the files can add, change or remove none. Rules that
    // only the files hold (the copy was written without them) are not applied either; they
    // say the key had rules, so until the user confirms it is judged as a key whose rules
    // allow nothing, and every read of it asks.
    if t.path_rules.is_empty() && files.template(name).is_some_and(|f| !f.path_rules.is_empty()) {
        t.path_rules = vec![PathRule::matches_nothing()];
    }
    Some(t)
}

/// Vault in Agent Mode is on: the copy AND `connections.json` both say so (off in either is off;
/// nothing turns it on from one side alone).
pub fn agent_mode_on(sealed: &Sealed, files: &Connections) -> bool {
    sealed.agent_mode && files.agent_mode
}

/// The model agents and key-bearing calls are judged against: the copy's templates,
/// instances, switches and grants only, with their labels, descriptions and notes from the
/// copy. From the files it takes `limits` but a looser daily budget (see [`template_for_calls`]) and, of instances in
/// both, `last_test` reduced to its outcome and status (the agent is told at most "last test
/// failed (<status>)": the files' text and time are not passed on). A folder switch or read
/// grant is ON only where BOTH the copy and `folders.json` say on: off in either is off.
///
/// A read grant covers only the instances it was given for: the folder's
/// `reads` here hold, for each grant on, the references of its covered list that are sealed now
/// and that the grant matches, each as a grant of its own (`Folders::read_grant` matches a
/// reference by itself); never the pattern, so an instance added later is not covered. A grant
/// without a list (a copy written before, not recorded yet) covers nothing. Every door (the hub,
/// and any later one) reads grants from this model only.
pub fn effective(sealed: &Sealed, files: &Connections, folders: &Folders) -> (Connections, Folders) {
    let mut c = Connections { agent_mode: agent_mode_on(sealed, files), ..Connections::default() };
    for name in sealed.templates.keys() {
        c.templates.extend(template_for_calls(sealed, files, name));
    }
    let by_ref = file_instances(files);
    for (r, s) in &sealed.instances {
        let Ok(r) = Reference::parse(r) else { continue };
        let Some(t) = sealed.templates.get(&r.template) else { continue };
        if t.environment(&r.environment).is_none() || r.project.is_some() != t.has_projects {
            continue;
        }
        let mut i = s.to_instance(&r);
        i.last_test = by_ref.get(&r.to_string()).and_then(|f| f.last_test.as_ref()).map(|lt| LastTest { at: String::new(), status: lt.status, ms: None, ok: lt.ok, error: None });
        c.instances.push(i);
    }
    let mut f = Folders::default();
    for (k, s) in &sealed.folders {
        let Some(file) = folders.0.get(k) else { continue };
        // A file entry over a bound is off, never expanded (Confirm removes it).
        if file.oversized(k) {
            continue;
        }
        let mut on: Vec<String> = Vec::new();
        for t in &s.on {
            if file.on.contains(t) && sealed.templates.contains_key(t) && !on.contains(t) {
                on.push(t.clone());
            }
        }
        let mut reads: BTreeMap<String, Reads> = BTreeMap::new();
        for g in s.grants.iter().filter(|g| file.reads.get(*g) == Some(&Reads::Allow)) {
            let Some(refs) = s.covered.get(g) else { continue };
            let one = one_grant(g);
            for r in refs {
                if sealed.instances.contains_key(r) && Reference::parse(r).is_ok_and(|x| one.read_grant("", &x) == Some(Reads::Allow)) {
                    reads.insert(r.clone(), Reads::Allow);
                }
            }
        }
        if !on.is_empty() || !reads.is_empty() {
            f.0.insert(k.clone(), FolderState { on, reads, extra: Map::new() });
        }
    }
    (c, f)
}

/// The folder switches of Vault terminals, in the shape [`effective`] gives the agents': only
/// the copy's own, and with no read grant (one given on an agent's card is for agents).
pub fn terminal_folders(sealed: &Sealed) -> Folders {
    let mut f = Folders::default();
    for (k, keys) in &sealed.terminals {
        let on: Vec<String> = keys.iter().filter(|(t, u)| u.on && sealed.templates.contains_key(*t)).map(|(t, _)| t.clone()).collect();
        if !on.is_empty() {
            f.0.insert(k.clone(), FolderState { on, ..FolderState::default() });
        }
    }
    f
}

/// The read of `r` in `folder` asks only because the instance came after the grant: a grant on in both the copy and `folders.json` matches it, and its recorded covered
/// list does not hold it. The card says so.
pub fn added_after_grant(sealed: &Sealed, folders: &Folders, folder: &str, r: &Reference) -> bool {
    let (Some(s), Some(file)) = (sealed.folders.get(folder), folders.0.get(folder)) else { return false };
    if file.oversized(folder) {
        return false;
    }
    let name = r.to_string();
    s.grants.iter().any(|g| file.reads.get(g) == Some(&Reads::Allow) && s.covered.get(g).is_some_and(|c| !c.contains(&name)) && one_grant(g).read_grant("", r) == Some(Reads::Allow))
}

/// Each grant of the copy that `folders.json` also has, by folder: its covered list (the
/// references it reads without asking). A grant whose list is not recorded yet is left out.
pub fn covered_lists(sealed: &Sealed, folders: &Folders) -> BTreeMap<String, BTreeMap<String, BTreeSet<String>>> {
    let mut out: BTreeMap<String, BTreeMap<String, BTreeSet<String>>> = BTreeMap::new();
    for (k, s) in &sealed.folders {
        let Some(file) = folders.0.get(k).filter(|f| !f.oversized(k)) else { continue };
        for g in s.grants.iter().filter(|g| file.reads.get(*g) == Some(&Reads::Allow)) {
            if let Some(refs) = s.covered.get(g) {
                out.entry(k.clone()).or_default().insert(g.clone(), refs.iter().filter(|r| sealed.instances.contains_key(*r)).cloned().collect());
            }
        }
    }
    out
}

/// The copy equal to the files (Review and confirm), and `folders.json` as it is to be
/// written: every template through [`sealable`], the digest of each CA file from `ca_bytes`
/// (the reads the confirmed list was built from; an unreadable one gets no digest, so
/// key-bearing calls with it are refused), every instance of a template of the files.
/// A template or reference in `list.unshown` (a row of it past the bounds) stays as `old`
/// has it, or out of the copy.
///
/// Vault in Agent Mode: on only where `old` and the files both say on.
///
/// Folder switches and read grants: one in both the copy (`old`) and `folders.json` stays;
/// one only in `folders.json` never enters a copy that exists and is removed from
/// `folders.json`. A vault written before the sealed copy existed (`old: None`) adopts it only when its row of
/// `list` is ticked (its hash in `allow`); otherwise it is removed the same way. An entry
/// over a bound of `model` keeps only what the copy has. A template whose sealed bases move
/// loses its switches and grants in both. A kept grant keeps its covered list.
pub fn of_files(files: &Connections, folders: &Folders, old: Option<&Sealed>, list: &DriftList, allow: &BTreeSet<String>, ca_bytes: &dyn Fn(&str) -> Option<Vec<u8>>) -> (Sealed, Folders) {
    // Vault in Agent Mode: copy AND file. Confirm takes the file's off and never its on.
    let mut s = Sealed { agent_mode: old.is_some_and(|o| o.agent_mode) && files.agent_mode, ..Sealed::default() };
    for t in &files.templates {
        if list.unshown.contains(&t.name) {
            continue;
        }
        s.templates.insert(t.name.clone(), sealable(t));
        if let Some(p) = &t.ca_file
            && let Some(b) = ca_bytes(p)
        {
            s.ca.insert(p.clone(), sha256_hex(&b));
        }
    }
    if let Some(o) = old {
        for (name, t) in o.templates.iter().filter(|(n, _)| list.unshown.contains(*n)) {
            s.templates.insert(name.clone(), t.clone());
            if let Some(p) = &t.ca_file
                && let Some(h) = o.ca.get(p)
            {
                s.ca.entry(p.clone()).or_insert_with(|| h.clone());
            }
        }
        for (r, i) in o.instances.iter().filter(|(r, _)| list.unshown.contains(*r)) {
            s.instances.insert(r.clone(), i.clone());
        }
    }
    for i in &files.instances {
        let r = i.reference().to_string();
        if s.templates.contains_key(&i.template) && !list.unshown.contains(&r) {
            s.instances.insert(r, SealedInstance::of(i));
        }
    }
    let empty = BTreeMap::new();
    let copy = old.map_or(&empty, |o| &o.folders);
    let kinds = entries(folders, copy);
    let adopt: BTreeSet<(&str, &str, bool)> = allow.iter().filter_map(|h| list.access.get(h)).map(|(k, i, g)| (k.as_str(), i.as_str(), *g)).collect();
    let mut json = Folders::default();
    for (k, f) in &folders.0 {
        let c = copy.get(k);
        let items = kinds.get(k.as_str()) == Some(&Entry::Items);
        // one in the copy stays; a ticked one of a pre-seal list (within the bounds) is adopted
        let kept = |item: &str, grant: bool| match old {
            Some(_) => c.is_some_and(|c| if grant { c.grants.iter().any(|g| g == item) } else { c.on.iter().any(|t| t == item) }),
            None => items && adopt.contains(&(k.as_str(), item, grant)),
        };
        let mut on: Vec<String> = Vec::new();
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for t in &f.on {
            if seen.insert(t) && kept(t, false) {
                on.push(t.clone());
            }
        }
        let mut reads: BTreeMap<String, Reads> = BTreeMap::new();
        let mut grants: Vec<String> = Vec::new();
        for (g, r) in &f.reads {
            if *r != Reads::Allow {
                // "ask" is no access: kept, unless the entry is over a bound
                if items {
                    reads.insert(g.clone(), *r);
                }
            } else if kept(g, true) {
                grants.push(g.clone());
                reads.insert(g.clone(), Reads::Allow);
            }
        }
        // a folder left with nothing in it goes (the user's own empty entries stay)
        let was_empty = f.on.is_empty() && f.reads.is_empty();
        if !on.is_empty() || !reads.is_empty() || (items && (!f.extra.is_empty() || was_empty)) {
            json.0.insert(k.clone(), FolderState { on: on.clone(), reads, extra: if items { f.extra.clone() } else { Map::new() } });
        }
        // Each kept grant keeps the list the copy has (an instance confirmed now
        // is not in it); a grant of a vault written before the sealed copy existed the user ticked now covers what is
        // sealed now.
        let covered: BTreeMap<String, BTreeSet<String>> = grants
            .iter()
            .filter_map(|g| match old {
                Some(_) => c.and_then(|c| c.covered.get(g)).map(|x| (g.clone(), x.clone())),
                None => Some((g.clone(), s.covering(g))),
            })
            .collect();
        if !on.is_empty() || !grants.is_empty() {
            s.folders.insert(k.clone(), FolderSeal { on, covered, grants });
        }
    }
    if let Some(o) = old {
        // the terminals' settings are the copy's own: kept for each template still in it
        for (k, f) in &o.terminals {
            let kept: BTreeMap<String, TerminalUse> = f.iter().filter(|(t, _)| s.templates.contains_key(*t)).map(|(t, u)| (t.clone(), u.clone())).collect();
            if !kept.is_empty() {
                s.terminals.insert(k.clone(), kept);
            }
        }
        let moved = moved_templates(o, files);
        if !moved.is_empty() {
            for t in &moved {
                s.drop_switches(t);
            }
            let first = |g: &str| g.split('/').next().is_some_and(|t| moved.contains(t));
            for f in json.0.values_mut() {
                f.on.retain(|x| !moved.contains(x));
                f.reads.retain(|g, _| !first(g));
            }
            json.0.retain(|k, f| !(f.on.is_empty() && f.reads.is_empty() && f.extra.is_empty()) || folders.0.get(k).is_some_and(|o| o.on.is_empty() && o.reads.is_empty()));
        }
    }
    (s, json)
}

/// The row [`UNREADABLE_ROW`] of `file` (`connections.json` or `folders.json`); `why` is the
/// reason (no value of the file: the store's message). Its hash covers the reason.
pub fn unreadable_row(file: &str, why: &str) -> Drift {
    let what = format!("{file} {UNREADABLE_ROW}");
    let hash = row_hash(&what, &serde_json::json!([why]));
    Drift { what: escape(&what), was: NONE.into(), now: cut(why), hash, changed: true, grants_access: false, has_keys: false, removes_keys: false }
}

/// The row [`MISSING_ROW`] of `file`: `switches` switches and `grants` read grants of the copy
/// are off for agents while it is missing (a fact for either answer; what each answer does is
/// the app's text). Changed; its hash covers the counts.
pub fn missing_row(file: &str, switches: usize, grants: usize) -> Drift {
    let what = format!("{file} {MISSING_ROW}");
    let hash = row_hash(&what, &serde_json::json!([switches, grants]));
    Drift { what: escape(&what), was: "present".into(), now: format!("{switches} folder switches and {grants} read grants are off"), hash, changed: true, grants_access: false, has_keys: false, removes_keys: false }
}

/// Restore the confirmed settings: `connections.json` and `folders.json` as
/// they are to be written from the copy. `files` and `folders`: the files as read (None: the file
/// could not be read; it counts as empty). `keys`: each reference's stored fields as `vault.bin`
/// holds them (`fields_set` is rebuilt from it, never taken from the files). Pure.
///
/// * Templates: each one of the copy as it holds it, with the files' `limits` (the defaults when
///   the files lack it) but the daily budget, which is the copy's when it holds one, and, when the files' `openapi.sha256` is the copy's, the files'
///   `openapi.fetched` and `operations` (not sealed: shown only).
/// * Instances: each one of the copy (label, base URL, variables, plain values) whose template
///   and environment the copy holds, with the files' `last_test`.
/// * Folders: a switch is written only where the copy has it AND `folders.json` still has it on
///   (an entry over a bound has nothing on): Restore never turns one on. Each read grant of the
///   copy is written back (a grant missing from the file has a changed row saying so).
///   `folders: None` writes no switch and no grant.
/// * Vault in Agent Mode: on only where the copy AND the files say on (`files: None` is off).
/// * Everything else is dropped: entries only in the files, members the copy does not hold.
pub fn restored(copy: &Sealed, files: Option<&Connections>, folders: Option<&Folders>, keys: &dyn Fn(&Reference) -> BTreeMap<String, crate::model::FieldInfo>) -> (Connections, Folders) {
    // copy AND file: never on from the copy alone (a file that cannot be read, or an empty model
    // of a missing one, is off)
    let mut c = Connections { agent_mode: copy.agent_mode && files.is_some_and(|f| f.agent_mode), ..Connections::default() };
    for (name, t) in &copy.templates {
        let mut t = t.clone();
        t.name = name.clone();
        let file = files.and_then(|f| f.template(name));
        let budget = t.limits.per_day;
        t.limits = file.map(|f| f.limits).unwrap_or_default();
        // (a copy that does not hold budgets yet leaves the file's: see `adopt_budgets`)
        if !copy.budgets_to_take || budget.is_some() {
            t.limits.per_day = budget;
        }
        if let (Some(o), Some(fo)) = (t.openapi.as_mut(), file.and_then(|f| f.openapi.as_ref()))
            && o.sha256.is_some()
            && fo.sha256 == o.sha256
        {
            o.fetched = fo.fetched.clone();
            o.operations = fo.operations;
        }
        c.templates.push(t);
    }
    let by_ref = files.map(file_instances).unwrap_or_default();
    for (r, s) in &copy.instances {
        let Ok(x) = Reference::parse(r) else { continue };
        let Some(t) = copy.templates.get(&x.template) else { continue };
        if t.environment(&x.environment).is_none() || x.project.is_some() != t.has_projects {
            continue;
        }
        let mut i = s.to_instance(&x);
        i.last_test = by_ref.get(r).and_then(|f| f.last_test.clone());
        i.fields_set = keys(&x);
        c.instances.push(i);
    }
    let mut f = Folders::default();
    let Some(folders) = folders else { return (c, f) };
    for (k, s) in &copy.folders {
        let file = folders.0.get(k).filter(|e| !e.oversized(k));
        let mut on: Vec<String> = Vec::new();
        for t in &s.on {
            if file.is_some_and(|e| e.on.contains(t)) && copy.templates.contains_key(t) && !on.contains(t) {
                on.push(t.clone());
            }
        }
        let reads: BTreeMap<String, Reads> = s.grants.iter().map(|g| (g.clone(), Reads::Allow)).collect();
        if !on.is_empty() || !reads.is_empty() {
            f.0.insert(k.clone(), FolderState { on, reads, extra: Map::new() });
        }
    }
    (c, f)
}
